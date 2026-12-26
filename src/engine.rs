//! 引擎：索引的生命周期（加载、重扫、实时更新、排名、保存）和对外的搜索接口。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::config::{Config, Rescan, index_path};
use crate::index::{F_DIR, F_NOREC, Index, NONE};
use crate::query::{self, Query, SortCol};
use crate::scan::{SubEntry, insert_subtree, is_ssd, join, scan_root, scan_subtree_with_cancel, should_recurse, stat, subtree_pool, threads_for};
use crate::store;
use crate::util::{fold, fold_into, group_digits, pinyin_initials, split_parent};
use crate::watch::{Ev, Info, Watchers};

const ATTR_DIR: u32 = 0x10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Notice {
    /// 整个索引被替换（加载完成 / 重扫完成），之前的结果编号失效
    Replaced,
    /// 实时更新改动了索引
    Changed,
}

pub struct Hits {
    pub ids: Vec<u32>,
    pub generation: u64,
    pub millis: f64,
}

pub struct Engine {
    cfg: RwLock<Arc<Config>>,
    pub index: RwLock<Index>,
    /// 索引整体替换的次数
    pub generation: AtomicU64,
    /// 实时更新的次数
    pub changes: AtomicU64,
    pub scanning: AtomicBool,
    pub scan_progress: AtomicUsize,
    scan_cancel: AtomicBool,
    shutting_down: AtomicBool,
    /// 重扫期间收到的事件，扫完后补到新索引上；同时作为“应用变更”的串行锁
    replay: Mutex<Option<Vec<Ev>>>,
    pending_roots: Mutex<Vec<String>>,
    rescan_after: Mutex<Vec<String>>,
    watchers: Mutex<Option<Watchers>>,
    /// 串行化“停旧监视、开新监视”，本身不在界面线程上等待
    watch_gate: Mutex<()>,
    tx: Sender<Ev>,
    rx: Mutex<Option<Receiver<Ev>>>,
    status: Mutex<String>,
    dirty: AtomicBool,
    save_lock: Mutex<()>,
    notify: Mutex<Option<Box<dyn Fn(Notice) + Send + Sync>>>,
    pub ready: AtomicBool,
    /// 排名计算单飞标志与补算请求标志，避免多盘同时扫完时重复并发全量排名
    ranking: AtomicBool,
    rank_again: AtomicBool,
    pub rank_computations: AtomicUsize,
}

impl Engine {
    pub fn new(cfg: Config) -> Arc<Engine> {
        let (tx, rx) = channel();
        Arc::new(Engine {
            cfg: RwLock::new(Arc::new(cfg)),
            index: RwLock::new(Index::new()),
            generation: AtomicU64::new(1),
            changes: AtomicU64::new(0),
            scanning: AtomicBool::new(false),
            scan_progress: AtomicUsize::new(0),
            scan_cancel: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            replay: Mutex::new(None),
            pending_roots: Mutex::new(Vec::new()),
            rescan_after: Mutex::new(Vec::new()),
            watchers: Mutex::new(None),
            watch_gate: Mutex::new(()),
            tx,
            rx: Mutex::new(Some(rx)),
            status: Mutex::new(String::new()),
            dirty: AtomicBool::new(false),
            save_lock: Mutex::new(()),
            notify: Mutex::new(None),
            ready: AtomicBool::new(false),
            ranking: AtomicBool::new(false),
            rank_again: AtomicBool::new(false),
            rank_computations: AtomicUsize::new(0),
        })
    }

    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap().clone()
    }

    pub fn set_notify(&self, f: Box<dyn Fn(Notice) + Send + Sync>) {
        *self.notify.lock().unwrap() = Some(f);
    }

    fn notify(&self, n: Notice) {
        if let Some(f) = self.notify.lock().unwrap().as_ref() {
            f(n);
        }
    }

    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }

    fn set_status(&self, s: impl Into<String>) {
        *self.status.lock().unwrap() = s.into();
    }

    /// 后台启动：加载索引 → 开始监视 → （按配置）全量重扫
    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("anything-init".into())
            .spawn(move || me.init())
            .unwrap();
    }

    fn init(self: Arc<Self>) {
        self.set_status("正在加载索引…");
        let t = Instant::now();
        let loaded = match store::load(&index_path()) {
            Ok(ix) => {
                let n = ix.alive();
                self.replace_index(ix);
                self.set_status(format!("已加载索引：{} 个对象（{:.1} 秒）", group_digits(n as u64), t.elapsed().as_secs_f64()));
                true
            }
            Err(_) => false,
        };
        if loaded {
            self.spawn_rank();
        }
        let rx = self.rx.lock().unwrap().take().unwrap();
        let me = self.clone();
        std::thread::Builder::new().name("anything-update".into()).spawn(move || me.update_loop(rx)).unwrap();
        let me = self.clone();
        std::thread::Builder::new().name("anything-maint".into()).spawn(move || me.maint_loop()).unwrap();
        self.restart_watchers();
        let cfg = self.cfg();
        let roots = cfg.effective_roots();
        let have: Vec<Vec<u8>> = {
            let ix = self.index.read().unwrap();
            (0..ix.len() as u32).filter(|&i| ix.parent[i as usize] == NONE && !ix.is_deleted(i)).map(|i| ix.folded_name(i).to_vec()).collect()
        };
        // 索引里还没有的根目录（首次运行、设置里新加的）必须扫；其余按 rescan_on_start
        let todo: Vec<String> = roots
            .into_iter()
            .filter(|r| {
                !have.contains(&fold(r))
                    || match cfg.rescan_on_start {
                        Rescan::All => true,
                        Rescan::Ssd => is_ssd(r) != Some(false),
                        Rescan::Off => false,
                    }
            })
            .collect();
        if !todo.is_empty() {
            self.rescan_roots(todo);
        }
    }

    fn replace_index(&self, ix: Index) {
        let old = {
            let mut g = self.index.write().unwrap();
            let old = std::mem::replace(&mut *g, ix);
            self.generation.fetch_add(1, SeqCst);
            old
        };
        drop(old);
        self.ready.store(true, SeqCst);
        self.notify(Notice::Replaced);
    }

    fn restart_watchers(&self) {
        let _gate = self.watch_gate.lock().unwrap();
        let roots = self.cfg().effective_roots();
        let old = self.watchers.lock().unwrap().take();
        if let Some(old) = old {
            old.stop();
        }
        *self.watchers.lock().unwrap() = Some(Watchers::start(&roots, self.tx.clone()));
    }

    /// 手工重新加载：保持原有行为，重新监视并重扫。
    pub fn reload_config(self: &Arc<Self>) {
        self.reload_config_impl(true);
    }

    /// 设置窗口保存：普通选项立即更新，只有索引范围变化才重扫。
    pub fn apply_config(self: &Arc<Self>) {
        self.reload_config_impl(false);
    }

    fn reload_config_impl(self: &Arc<Self>, force_rescan: bool) {
        let previous = self.cfg();
        let next = Config::load();
        let reindex = force_rescan
            || previous.roots != next.roots
            || previous.ex_paths != next.ex_paths
            || previous.ex_names != next.ex_names
            || previous.item_ex_fold != next.item_ex_fold;
        *self.cfg.write().unwrap() = Arc::new(next);
        if !reindex {
            return;
        }
        // 停掉旧监视要等线程退出，放到后台，避免设置窗口卡住。
        let me = self.clone();
        std::thread::Builder::new().name("anything-reload".into()).spawn(move || me.reindex_now()).unwrap();
    }

    fn reindex_now(self: &Arc<Self>) {
        self.restart_watchers();
        if self.scanning.load(SeqCst) {
            self.scan_cancel.store(true, SeqCst);
            while self.scanning.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        self.rescan();
    }

    /// 后台重扫所有根目录；扫描期间旧索引照常可搜，每个盘扫完原子替换
    pub fn rescan(self: &Arc<Self>) {
        // 判断根目录是否存在要访问磁盘，网络盘离线、硬盘休眠时会等很久，不在调用方线程（可能是界面线程）上做
        let me = self.clone();
        std::thread::Builder::new()
            .name("anything-roots".into())
            .spawn(move || {
                let roots = me.cfg().effective_roots();
                me.rescan_roots(roots);
            })
            .unwrap();
    }

    /// 重扫指定的根目录（其余根目录保持不变）。正在扫描时排队，等这一轮结束再扫。
    pub fn rescan_roots(self: &Arc<Self>, roots: Vec<String>) {
        if roots.is_empty() {
            return;
        }
        if self.scanning.swap(true, SeqCst) {
            let mut q = self.rescan_after.lock().unwrap();
            for r in roots {
                if !q.contains(&r) {
                    q.push(r);
                }
            }
            return;
        }
        let me = self.clone();
        std::thread::Builder::new().name("anything-rescan".into()).spawn(move || me.do_rescan(roots)).unwrap();
    }

    fn do_rescan(self: &Arc<Self>, roots: Vec<String>) {
        *self.replay.lock().unwrap() = Some(Vec::new());
        let cfg = self.cfg();
        let all_roots = cfg.effective_roots();
        self.scan_progress.store(0, SeqCst);
        self.scan_cancel.store(false, SeqCst);
        *self.pending_roots.lock().unwrap() = roots.clone();
        let t = Instant::now();
        // 每个根目录独立扫描（各自的线程池），哪个先扫完就先并入索引：
        // 固态盘几十秒就能搜，不必等机械盘
        let hints = {
            let ix = self.index.read().unwrap();
            root_scan_hints(&ix, &roots)
        };
        let (tx, rx) = channel::<(String, Index)>();
        for r in &roots {
            let (me, cfg, tx, r) = (self.clone(), cfg.clone(), tx.clone(), r.clone());
            let cap_hint = hints.get(&fold(&r)).copied().unwrap_or((0, 0));
            std::thread::Builder::new()
                .name(format!("anything-rescan-{r}"))
                .spawn(move || {
                    let ix = scan_root(&r, &cfg, threads_for(&r, &cfg), &me.scan_progress, &me.scan_cancel, cap_hint);
                    let _ = tx.send((r, ix));
                })
                .unwrap();
        }
        drop(tx);
        let mut done = 0;
        while let Ok((root, part)) = rx.recv() {
            if self.scan_cancel.load(SeqCst) {
                continue;
            }
            done += 1;
            let n = part.len();
            self.publish_root(&root, part, &all_roots, done == roots.len(), &cfg);
            self.pending_roots.lock().unwrap().retain(|r| r != &root);
            self.set_status(format!("{root} 扫描完成：{} 个对象，用时 {:.1} 秒", group_digits(n as u64), t.elapsed().as_secs_f64()));
            self.spawn_rank();
        }
        self.pending_roots.lock().unwrap().clear();
        if self.scan_cancel.load(SeqCst) {
            *self.replay.lock().unwrap() = None;
            self.scanning.store(false, SeqCst);
            self.set_status("扫描已取消");
            return;
        }
        let n = self.index.read().unwrap().alive();
        self.set_status(format!("索引完成：{} 个对象，用时 {:.1} 秒", group_digits(n as u64), t.elapsed().as_secs_f64()));
        self.scanning.store(false, SeqCst);
        self.dirty.store(true, SeqCst);
        self.save();
        let again = std::mem::take(&mut *self.rescan_after.lock().unwrap());
        self.rescan_roots(again);
    }

    /// 用新扫描的一个根目录替换当前索引中的同名根目录
    fn publish_root(&self, root: &str, part: Index, roots: &[String], last: bool, cfg: &Config) {
        // 持有 replay 锁期间实时更新暂停，保证替换过程中不丢事件
        let mut replay = self.replay.lock().unwrap();
        let mut ix = {
            let cur = self.index.read().unwrap();
            let rf = fold(root);
            let wanted: Vec<Vec<u8>> = roots.iter().map(|r| fold(r)).collect();
            cur.extract_for_append(|name| {
                let f = fold(name);
                f != rf && wanted.contains(&f)
            }, &part)
        };
        ix.append(&part);
        drop(part);
        ix.rebuild_map();
        // 扫描期间这个根目录下发生的变化补上去。读盘在写锁之外，这里动的是一份还没发布的索引。
        let evs: Vec<Ev> = replay
            .as_ref()
            .map(|v| v.iter().filter(|e| e.root().eq_ignore_ascii_case(root)).cloned().collect())
            .unwrap_or_default();
        let prepared = preload(&ix, &evs, cfg);
        apply(&mut ix, &evs, cfg, prepared);
        if last {
            *replay = None;
        }
        self.replace_index(ix);
    }

    /// 还在扫描中的根目录
    pub fn pending_roots(&self) -> Vec<String> {
        self.pending_roots.lock().unwrap().clone()
    }

    fn update_loop(self: Arc<Self>, rx: Receiver<Ev>) {
        while let Ok(first) = rx.recv() {
            let mut batch = vec![first];
            let deadline = Instant::now() + Duration::from_millis(200);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(left) {
                    Ok(e) => {
                        batch.push(e);
                        if batch.len() >= 200_000 {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            self.apply_batch(batch);
        }
    }

    fn apply_batch(self: &Arc<Self>, mut evs: Vec<Ev>) {
        if self.shutting_down.load(SeqCst) { return; }
        let cfg = self.cfg();
        let mut overflow: Vec<String> = Vec::new();
        for e in &evs {
            if let Ev::Overflow { root } = e {
                if !overflow.iter().any(|r| r.as_str() == &**root) {
                    overflow.push(root.to_string());
                }
            }
        }
        evs.retain(|e| !matches!(e, Ev::Overflow { .. }));
        if !evs.is_empty() {
            // 先在读锁下决定要读哪些路径，松锁后再读盘，最后才短暂拿写锁。
            // replay 锁要在做计划之前拿：publish_root 也持有它来换索引，
            // 这样计划和应用之间索引不会被整体换掉，计划不会过时。搜索只拿读锁，不受影响。
            let mut replay = self.replay.lock().unwrap();
            let jobs = {
                let ix = self.index.read().unwrap();
                plan_io(&ix, &evs, &cfg)
            };
            let prepared = run_io(jobs, &cfg, &|| self.shutting_down.load(SeqCst));
            if self.shutting_down.load(SeqCst) { drop(replay); return; }
            {
                let mut ix = self.index.write().unwrap();
                apply(&mut ix, &evs, &cfg, prepared);
            }
            if let Some(r) = replay.as_mut() {
                r.extend(evs);
            }
            drop(replay);
            self.changes.fetch_add(1, SeqCst);
            self.dirty.store(true, SeqCst);
            self.notify(Notice::Changed);
        }
        if !overflow.is_empty() {
            // 事件缓冲区溢出丢了变化，只重扫出问题的盘
            self.rescan_roots(overflow);
        }
    }

    fn spawn_rank(self: &Arc<Self>) {
        self.rank_again.store(true, SeqCst);
        if self.ranking.swap(true, SeqCst) {
            return; // 已有排名线程在跑，由它看到 rank_again 后补跑最新快照
        }
        let me = self.clone();
        std::thread::spawn(move || {
            loop {
                while me.rank_again.swap(false, SeqCst) {
                    me.rank_now();
                    if me.rank_again.load(SeqCst) {
                        // 变更密集时给实时更新和界面读锁留出窗口，避免连续全量排名占住读锁
                        std::thread::sleep(Duration::from_millis(80));
                    }
                }
                me.ranking.store(false, SeqCst);
                // 收口竞争：running 刚置 false 前后来了新请求，重新认领继续跑；否则由新调用方认领。
                if !me.rank_again.load(SeqCst) {
                    break;
                }
                if me.ranking.compare_exchange(false, true, SeqCst, SeqCst).is_err() {
                    break;
                }
            }
        });
    }

    /// 重新计算排序名次（读锁下计算，写锁下替换；只在单飞排名循环里调用）
    fn rank_now(&self) {
        self.rank_computations.fetch_add(1, SeqCst);
        let (generation, changes, rn, rp) = {
            let ix = self.index.read().unwrap();
            let g = self.generation.load(SeqCst);
            let c = self.changes.load(SeqCst);
            let (rn, rp) = ix.compute_ranks();
            (g, c, rn, rp)
        };
        let mut ix = self.index.write().unwrap();
        if self.generation.load(SeqCst) == generation
            && self.changes.load(SeqCst) == changes
            && rn.len() <= ix.len()
        {
            ix.set_ranks(rn, rp);
        }
    }

    fn maint_loop(self: Arc<Self>) {
        let mut last_save = Instant::now();
        let mut last_rank = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(5));
            if self.scanning.load(SeqCst) {
                continue;
            }
            // 新条目或路径变化暂时走归并排序，定期/按量触发一次单飞全量排名恢复有序视图
            let (unranked, path_dirty) = {
                let ix = self.index.read().unwrap();
                (ix.unranked(), ix.path_dirty_count())
            };
            if unranked >= 50_000 || path_dirty > 0 || (unranked > 0 && last_rank.elapsed() >= Duration::from_secs(600)) {
                self.spawn_rank();
                last_rank = Instant::now();
            }
            if self.dirty.load(SeqCst) && last_save.elapsed() >= Duration::from_secs(600) {
                self.save();
                last_save = Instant::now();
            }
        }
    }

    pub fn save(&self) {
        let _g = self.save_lock.lock().unwrap();
        let _ = std::fs::create_dir_all(crate::config::data_dir());
        self.dirty.store(false, SeqCst);
        // 读锁下只在内存里编码，写盘放到锁外：写盘慢时（机械硬盘、杀毒扫描），
        // 期间来的文件变化会排队等写锁，而写者优先的读写锁会让界面线程的读锁也跟着等。
        let data = {
            let ix = self.index.read().unwrap();
            if ix.is_empty() { None } else { Some(store::encode(&ix)) }
        };
        let ok = data.is_some_and(|d| store::write_file(&index_path(), &d).is_ok());
        if !ok {
            self.dirty.store(true, SeqCst);
        }
    }

    /// 退出前调用。只通知监视线程停下，不在界面线程上等它们退出。
    pub fn shutdown(&self) {
        self.scan_cancel.store(true, SeqCst);
        self.shutting_down.store(true, SeqCst);
        if let Some(w) = self.watchers.lock().unwrap().take() {
            std::thread::Builder::new().name("anything-unwatch".into()).spawn(move || w.stop()).ok();
        }
        if self.dirty.load(SeqCst) && !self.scanning.load(SeqCst) {
            self.save();
        }
    }

    pub fn search(&self, text: &str, col: SortCol, desc: bool, cancel: &(dyn Fn() -> bool + Sync)) -> Result<Option<Hits>, String> {
        let cfg = self.cfg();
        let q = Query::parse(text, cfg.pinyin)?;
        let t = Instant::now();
        let ix = self.index.read().unwrap();
        let generation = self.generation.load(SeqCst);
        let Some(mut ids) = query::search(&ix, &q, cancel) else { return Ok(None) };
        filter_item_excludes(&cfg, &ix, &mut ids);
        if cancel() {
            return Ok(None);
        }
        query::sort(&ix, &mut ids, col, desc);
        Ok(Some(Hits { ids, generation, millis: t.elapsed().as_secs_f64() * 1000.0 }))
    }

    /// 分页专用：只保证 ids[..min(k, ids.len())] 与完整排序后的前缀逐元素相同，ids.len() 仍是精确命中总数。
    /// k == 0 时不排序（调用方不会读任何元素，只要总数）。界面列表滚动需要完整有序结果，仍用 search。
    pub fn search_top_k(&self, text: &str, col: SortCol, desc: bool, k: usize, cancel: &(dyn Fn() -> bool + Sync)) -> Result<Option<Hits>, String> {
        let cfg = self.cfg();
        let q = Query::parse(text, cfg.pinyin)?;
        let t = Instant::now();
        let ix = self.index.read().unwrap();
        let generation = self.generation.load(SeqCst);
        let Some(mut ids) = query::search(&ix, &q, cancel) else { return Ok(None) };
        filter_item_excludes(&cfg, &ix, &mut ids);
        if cancel() {
            return Ok(None);
        }
        if k > 0 {
            query::sort_top_k(&ix, &mut ids, col, desc, k);
        }
        Ok(Some(Hits { ids, generation, millis: t.elapsed().as_secs_f64() * 1000.0 }))
    }
}

/// 永久排除项在结果生成后、排序/分页截断前过滤：既保证界面立即看不到，也保证 IPC 总数与分页前缀一致。
pub(crate) fn filter_item_excludes(cfg: &Config, ix: &Index, ids: &mut Vec<u32>) {
    if cfg.item_ex_fold.is_empty() || ids.is_empty() {
        return;
    }
    let mut buf = Vec::new();
    ids.retain(|&id| {
        if id as usize >= ix.len() || ix.is_deleted(id) {
            return true;
        }
        !cfg.is_item_excluded_buf(&ix.full_path(id), &mut buf)
    });
}

/// 估算每个根目录在旧索引中的存活条目数和名字字节数，作为重扫预分配提示（不含已删除及未存活子项）。
fn root_scan_hints(ix: &Index, roots: &[String]) -> HashMap<Vec<u8>, (usize, usize)> {
    let wanted: HashMap<Vec<u8>, usize> = roots.iter().enumerate().map(|(i, r)| (fold(r), i)).collect();
    let mut id_to_pos: HashMap<u32, usize> = HashMap::new();
    for i in 0..ix.len() {
        if ix.parent[i] == NONE && !ix.is_deleted(i as u32) {
            if let Some(&pos) = wanted.get(ix.folded_name(i as u32)) {
                id_to_pos.insert(i as u32, pos);
            }
        }
    }
    if id_to_pos.is_empty() {
        return HashMap::new();
    }
    let root_ids = ix.root_ids();
    let mut hints = vec![(0usize, 0usize); roots.len()];
    for i in 0..ix.len() {
        let rid = root_ids[i];
        if rid != NONE {
            if let Some(&pos) = id_to_pos.get(&rid) {
                hints[pos].0 += 1;
                hints[pos].1 += (ix.off[i + 1] - ix.off[i]) as usize;
            }
        }
    }
    roots
        .iter()
        .zip(hints)
        .filter(|(_, h)| h.0 > 0)
        .map(|(r, h)| (fold(r), h))
        .collect()
}

fn find(ix: &Index, root: &str, rel: &str) -> Option<u32> {
    let (d, n) = split_parent(rel);
    let p = ix.resolve(root, d)?;
    ix.lookup(p, &fold(n))
}

/// 单次 apply 批内的解析缓存与复用缓冲：只在一次 apply 内有效。
/// 任何可能改变目录/条目映射的事件（Add/Del/Ren）结束后清空 dirs 缓存；Mod 不改映射可跨连续 Mod 复用。
#[derive(Default)]
struct BatchResolver {
    roots: HashMap<Arc<str>, Option<u32>>,
    dirs: HashMap<Vec<u8>, Option<u32>>, // 键：root_id LE(4字节) + fold(相对目录)
    key_buf: Vec<u8>,
    name_fold: Vec<u8>,
    ex_fold: Vec<u8>,
}

fn resolve_dir_from(ix: &Index, root_id: u32, d_folded: &[u8]) -> Option<u32> {
    let mut cur = root_id;
    for comp in d_folded.split(|&b| b == b'\\').filter(|c| !c.is_empty()) {
        let c = ix.lookup(cur, comp)?;
        if !ix.is_dir(c) {
            return None;
        }
        cur = c;
    }
    Some(cur)
}

impl BatchResolver {
    fn root_entry(&mut self, ix: &Index, root: &Arc<str>) -> Option<u32> {
        if let Some(&rid) = self.roots.get(root) {
            return rid;
        }
        let rid = ix.lookup(NONE, &fold(root.as_ref()));
        self.roots.insert(root.clone(), rid);
        rid
    }

    fn parent_id(&mut self, ix: &Index, root: &Arc<str>, d: &str) -> Option<u32> {
        let rid = self.root_entry(ix, root)?;
        if d.is_empty() {
            return Some(rid);
        }
        self.key_buf.clear();
        self.key_buf.extend_from_slice(&rid.to_le_bytes());
        fold_into(d, &mut self.key_buf);
        if let Some(&cached) = self.dirs.get(&self.key_buf[..]) {
            return cached;
        }
        let result = resolve_dir_from(ix, rid, &self.key_buf[4..]);
        self.dirs.insert(self.key_buf.clone(), result);
        result
    }

    /// 与 find 完全等价的条目查找（复用父目录缓存和文件名折叠缓冲）
    fn lookup_item(&mut self, ix: &Index, root: &Arc<str>, rel: &str) -> Option<u32> {
        let (d, n) = split_parent(rel);
        let p = self.parent_id(ix, root, d)?;
        self.name_fold.clear();
        fold_into(n, &mut self.name_fold);
        ix.lookup(p, &self.name_fold)
    }
}

fn add_path(ix: &mut Index, cfg: &Config, root: &Arc<str>, rel: &str, info: Option<Info>, pre: Option<Vec<SubEntry>>, res: &mut BatchResolver) {
    let (d, n) = split_parent(rel);
    if n.is_empty() {
        return;
    }
    let dir_full = if d.is_empty() { root.to_string() } else { join(root.as_ref(), d) };
    if cfg.is_excluded_path_buf(&dir_full, &mut res.ex_fold) {
        return;
    }
    let Some(p) = res.parent_id(ix, root, d) else { return };
    let Some(info) = info else { return };
    res.name_fold.clear();
    fold_into(n, &mut res.name_fold);
    let is_dir = info.attr & ATTR_DIR != 0;
    if let Some(e) = ix.lookup(p, &res.name_fold) {
        ix.mtime[e as usize] = info.mtime;
        if !is_dir {
            ix.size[e as usize] = info.size;
        }
        return;
    }
    // 只有目录才拼完整子路径查递归排除规则，普通文件省去这次 String 分配
    let rec = if is_dir && should_recurse(info.attr, info.tag) {
        let full = join(&dir_full, n);
        !cfg.is_excluded_dir_buf(&full, &res.name_fold, &mut res.ex_fold)
    } else {
        false
    };
    let flags = if is_dir { if rec { F_DIR } else { F_DIR | F_NOREC } } else { 0 };
    let py = if cfg.pinyin { pinyin_initials(n) } else { None };
    let id = ix.push(n, &res.name_fold, py.as_deref(), p, flags, if is_dir { 0 } else { info.size }, info.mtime);
    if rec {
        if let Some(subs) = pre {
            insert_subtree(ix, id, subs);
        }
    }
}

struct IoJob {
    key: usize,
    full: String,
    info: Option<Info>,
    /// 读到属性后，如果是普通目录就扫描子树
    tree: bool,
}

pub struct Prepared {
    info: HashMap<usize, Info>,
    subs: HashMap<usize, Vec<SubEntry>>,
}

fn plan_io(ix: &Index, evs: &[Ev], cfg: &Config) -> Vec<IoJob> {
    let mut jobs = Vec::new();
    for (k, ev) in evs.iter().enumerate() {
        match ev {
            Ev::Add { root, rel, info } => {
                let full = join(root, rel);
                if cfg.is_excluded_path(&full) {
                    continue;
                }
                match info {
                    Some(i) if i.attr & ATTR_DIR != 0 && should_recurse(i.attr, i.tag) => {
                        jobs.push(IoJob { key: k, full, info: Some(*i), tree: true });
                    }
                    Some(_) => {}
                    None => jobs.push(IoJob { key: k, full, info: None, tree: true }),
                }
            }
            Ev::Mod { root, rel, info: None } => {
                jobs.push(IoJob { key: k, full: join(root, rel), info: None, tree: false });
            }
            Ev::Ren { root, old, new, info } => {
                if find(ix, root, old).is_some() {
                    continue;
                }
                let full = join(root, new);
                if cfg.is_excluded_path(&full) {
                    continue;
                }
                jobs.push(IoJob { key: k, full, info: *info, tree: true });
            }
            _ => {}
        }
    }
    jobs
}

struct JobDone {
    key: usize,
    info: Info,
    subs: Option<Vec<SubEntry>>,
}

fn run_io(jobs: Vec<IoJob>, cfg: &Config, cancel: &(dyn Fn() -> bool + Sync)) -> Prepared {
    let run_one = move |job: IoJob| -> Option<JobDone> {
        if cancel() { return None; }
        let got = match job.info {
            Some(i) => i,
            None => match stat(&job.full).map(Info::from) {
                Some(i) => i,
                None => return None,
            },
        };
        let name = split_parent(&job.full).1;
        let rec = job.tree && got.attr & ATTR_DIR != 0 && should_recurse(got.attr, got.tag) && !cfg.is_excluded_dir(&job.full, &fold(name));
        let subs = if rec { scan_subtree_with_cancel(&job.full, cfg, cancel) } else { None };
        if cancel() || (rec && subs.is_none()) {
            return None; // 子树扫描中途被取消：丢弃整项，绝不并入不完整子树
        }
        Some(JobDone { key: job.key, info: got, subs })
    };
    // 在专用受限 I/O 池上并行多个 job，不占用搜索用的全局 rayon 池；collect 保持 jobs 原顺序
    let results: Vec<Option<JobDone>> = if jobs.len() > 1 {
        if let Some(pool) = subtree_pool() {
            pool.install(|| jobs.into_par_iter().map(run_one).collect())
        } else {
            jobs.into_iter().map(run_one).collect()
        }
    } else {
        jobs.into_iter().map(run_one).collect()
    };
    let mut info = HashMap::new();
    let mut subs = HashMap::new();
    for r in results.into_iter().flatten() {
        if let Some(s) = r.subs { subs.insert(r.key, s); }
        info.insert(r.key, r.info);
    }
    Prepared { info, subs }
}

/// 在不持有索引写锁的情况下，把事件里缺的属性和新目录的子树读好。
pub fn preload(ix: &Index, evs: &[Ev], cfg: &Config) -> Prepared {
    run_io(plan_io(ix, evs, cfg), cfg, &|| false)
}

/// 把一批文件系统事件应用到索引。读盘由 `preload` 提前完成，这里不再访问磁盘。
pub fn apply(ix: &mut Index, evs: &[Ev], cfg: &Config, mut prepared: Prepared) {
    let mut need_prop = false;
    let mut res = BatchResolver::default();
    for (k, ev) in evs.iter().enumerate() {
        // 紧邻的同路径纯 Mod（均自带属性）只写 size/mtime 无其他副作用，前一次覆盖写可跳过
        if let Ev::Mod { root: r1, rel: s1, info: Some(_) } = ev {
            if let Some(Ev::Mod { root: r2, rel: s2, info: Some(_) }) = evs.get(k + 1) {
                if r1 == r2 && s1 == s2 {
                    continue;
                }
            }
        }
        match ev {
            Ev::Add { root, rel, info } => {
                let info = info.or_else(|| prepared.info.remove(&k));
                add_path(ix, cfg, root, rel, info, prepared.subs.remove(&k), &mut res);
            }
            Ev::Del { root, rel } => {
                if let Some(e) = res.lookup_item(ix, root, rel) {
                    need_prop |= ix.is_dir(e);
                    ix.mark_deleted(e);
                }
            }
            Ev::Mod { root, rel, info } => {
                if let Some(e) = res.lookup_item(ix, root, rel) {
                    let info = info.or_else(|| prepared.info.remove(&k));
                    if let Some(i) = info {
                        ix.mtime[e as usize] = i.mtime;
                        if !ix.is_dir(e) {
                            ix.size[e as usize] = i.size;
                        }
                    }
                }
            }
            Ev::Ren { root, old, new, info } => {
                let e = res.lookup_item(ix, root, old);
                let (nd, nn) = split_parent(new);
                let nd_full = if nd.is_empty() { root.to_string() } else { join(root.as_ref(), nd) };
                let np = if nn.is_empty() || cfg.is_excluded_path_buf(&nd_full, &mut res.ex_fold) { None } else { res.parent_id(ix, root, nd) };
                // 真实文件系统不会把目录移入自身或子树；防御异常事件导致父子链成环。
                let cyclic_dir_move = match (e, np) {
                    (Some(e), Some(np)) if ix.is_dir(e) => {
                        let mut x = np;
                        let mut cyc = false;
                        for _ in 0..4096 {
                            if x == e {
                                cyc = true;
                                break;
                            }
                            let p = ix.parent[x as usize];
                            if p == NONE {
                                break;
                            }
                            x = p;
                        }
                        cyc
                    }
                    _ => false,
                };
                match (e, np) {
                    (Some(_), Some(_)) if cyclic_dir_move => {}
                    (Some(e), Some(np)) => {
                        let folded = fold(nn);
                        if let Some(x) = ix.lookup(np, &folded) {
                            if x != e {
                                need_prop |= ix.is_dir(x);
                                ix.mark_deleted(x); // 覆盖了同名项
                            }
                        }
                        let py = if cfg.pinyin { pinyin_initials(nn) } else { None };
                        let (fl, size, mtime) = (ix.flags[e as usize], ix.size[e as usize], ix.mtime[e as usize]);
                        let mtime = info.map(|i| i.mtime).unwrap_or(mtime);
                        let id = ix.push(nn, &folded, py.as_deref(), np, fl, size, mtime);
                        if fl & F_DIR != 0 {
                            ix.repoint_children(e, id);
                        }
                        ix.mark_deleted(e);
                    }
                    (Some(e), None) => {
                        need_prop |= ix.is_dir(e);
                        ix.mark_deleted(e);
                    }
                    (None, Some(_)) => {
                        let info = info.or_else(|| prepared.info.remove(&k));
                        add_path(ix, cfg, root, new, info, prepared.subs.remove(&k), &mut res);
                    }
                    (None, None) => {}
                }
            }
            Ev::Overflow { .. } => {}
        }
        if !matches!(ev, Ev::Mod { .. }) {
            res.dirs.clear();
        }
    }
    if need_prop {
        ix.propagate_deletes();
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
    use std::sync::{Arc, Barrier, TryLockError};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::config::Config;
    use crate::scan::scan_subtree;

    #[derive(Debug)]
    struct Hold {
        elapsed_us: u64,
        blocked_us: u64,
        hits: u64,
        entries: usize,
    }

    fn seed(root: &str) -> Arc<Engine> {
        let engine = Engine::new(Config::default());
        let mut ix = Index::new();
        ix.push(root, &fold(root), None, NONE, F_DIR, 0, 0);
        *engine.index.write().unwrap() = ix;
        engine
    }

    /// 观察者只在拿到读锁后让出 1ms，避免自己把写锁饿死。
    fn measure(engine: Arc<Engine>, body: impl FnOnce(&Arc<Engine>) + Send) -> Hold {
        let start = Arc::new(Barrier::new(2));
        let stop = Arc::new(AtomicBool::new(false));
        let blocked_us = Arc::new(AtomicU64::new(0));
        let hits = Arc::new(AtomicU64::new(0));
        let observer = {
            let engine = engine.clone();
            let start = start.clone();
            let stop = stop.clone();
            let blocked_us = blocked_us.clone();
            let hits = hits.clone();
            std::thread::spawn(move || {
                start.wait();
                while !stop.load(SeqCst) {
                    match engine.index.try_read() {
                        Ok(guard) => {
                            drop(guard);
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        Err(TryLockError::WouldBlock) => {
                            let t0 = Instant::now();
                            hits.fetch_add(1, SeqCst);
                            loop {
                                match engine.index.try_read() {
                                    Ok(guard) => {
                                        drop(guard);
                                        blocked_us.fetch_add(t0.elapsed().as_micros() as u64, SeqCst);
                                        break;
                                    }
                                    Err(TryLockError::WouldBlock) => std::thread::yield_now(),
                                    Err(TryLockError::Poisoned(e)) => Err(e).unwrap(),
                                }
                            }
                        }
                        Err(TryLockError::Poisoned(e)) => Err(e).unwrap(),
                    }
                }
            })
        };
        start.wait();
        let began = Instant::now();
        body(&engine);
        let elapsed_us = began.elapsed().as_micros() as u64;
        let entries = engine.index.read().unwrap().len();
        stop.store(true, SeqCst);
        observer.join().unwrap();
        Hold { elapsed_us, blocked_us: blocked_us.load(SeqCst), hits: hits.load(SeqCst), entries }
    }

    fn dir_info() -> Info {
        Info { attr: ATTR_DIR, tag: 0, size: 0, mtime: 1 }
    }

    #[test]
    fn rename_of_indexed_directory_keeps_children_without_rescan() {
        let mut ix = Index::new();
        let root = ix.push("C:\\work", &fold("C:\\work"), None, NONE, F_DIR, 0, 0);
        let dir = ix.push("old", &fold("old"), None, root, F_DIR, 0, 0);
        ix.push("a.txt", &fold("a.txt"), None, dir, 0, 1, 1);
        let evs = vec![Ev::Ren {
            root: Arc::from("C:\\work"),
            old: "old".into(),
            new: "new".into(),
            info: Some(dir_info()),
        }];
        let cfg = Config::default();
        let prepared = preload(&ix, &evs, &cfg);
        assert!(prepared.subs.is_empty(), "索引里已有的目录不应再扫子树");
        apply(&mut ix, &evs, &cfg, prepared);
        let new_id = ix.resolve("C:\\work", "new").expect("新目录");
        assert!(ix.lookup(new_id, &fold("a.txt")).is_some(), "子文件应跟着目录走");
    }

    #[test]
    fn live_renames_and_moves_sort_like_a_fresh_index() {
        let cfg = Config::default();
        let mut ix = Index::new();
        let root = ix.push("C:", b"c:", None, NONE, F_DIR, 0, 0);
        let mid = ix.push("m", b"m", None, root, F_DIR, 0, 0);
        let old = ix.push("z", b"z", None, root, F_DIR, 0, 0);
        let nested = ix.push("sub", b"sub", None, old, F_DIR, 0, 0);
        let middle = ix.push("m.txt", b"m.txt", None, mid, 0, 1, 1);
        let direct = ix.push("d.txt", b"d.txt", None, old, 0, 1, 1);
        let deep = ix.push("s.txt", b"s.txt", None, nested, 0, 1, 1);
        let (names, paths) = ix.compute_ranks();
        ix.set_ranks(names, paths);
        let rename = |ix: &mut Index, old: &str, new: &str| {
            let events = [Ev::Ren { root: Arc::from("C:"), old: old.into(), new: new.into(), info: None }];
            let prepared = preload(ix, &events, &cfg);
            apply(ix, &events, &cfg, prepared);
        };
        let check = |ix: &Index, col, expected: &[u32]| {
            let q = Query::parse("file:", false).unwrap();
            let mut ids = query::search(ix, &q, &|| false).unwrap();
            query::sort(ix, &mut ids, col, false);
            assert_eq!(ids, expected);
            query::sort(ix, &mut ids, col, true);
            assert!(ids.iter().eq(expected.iter().rev()));
        };

        rename(&mut ix, "z", "a");
        check(&ix, SortCol::Path, &[direct, deep, middle]);
        rename(&mut ix, "a", r"m\z");
        check(&ix, SortCol::Path, &[middle, direct, deep]);
        rename(&mut ix, r"m\m.txt", r"m\a.txt");
        let renamed = ix.lookup(mid, b"a.txt").unwrap();
        check(&ix, SortCol::Name, &[renamed, direct, deep]);
        check(&ix, SortCol::Path, &[renamed, direct, deep]);
    }

    #[test]
    fn rename_and_fat_add_scan_outside_write_lock() {
        let root_path = std::env::temp_dir().join(format!("anything-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root_path);
        let tree = root_path.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        for d in 0..200 {
            let dir = tree.join(format!("d{d:03}"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..4 {
                std::fs::write(dir.join(format!("f{f}.txt")), b"x").unwrap();
            }
        }
        let root = root_path.to_string_lossy().trim_end_matches('\\').to_string();
        let _ = scan_subtree(&tree.to_string_lossy(), &Config::default());

        let ren = measure(seed(&root), |engine| {
            engine.apply_batch(vec![Ev::Ren {
                root: Arc::from(root.as_str()),
                old: "missing".into(),
                new: "tree".into(),
                info: Some(dir_info()),
            }]);
        });
        let add = measure(seed(&root), |engine| {
            engine.apply_batch(vec![Ev::Add {
                root: Arc::from(root.as_str()),
                rel: "tree".into(),
                info: Some(dir_info()),
            }]);
        });
        let fat = measure(seed(&root), |engine| {
            engine.apply_batch(vec![Ev::Add { root: Arc::from(root.as_str()), rel: "tree".into(), info: None }]);
        });
        let _ = std::fs::remove_dir_all(&root_path);

        let outside = |h: &Hold, label: &str| {
            assert!(h.entries > 500, "{label} 没有扫进子树: {h:?}");
            assert!(
                h.hits == 0 || h.blocked_us * 2 < h.elapsed_us,
                "{label} 扫描占住了写锁: blocked {}us / elapsed {}us / hits {}",
                h.blocked_us,
                h.elapsed_us,
                h.hits
            );
        };
        outside(&ren, "改名");
        outside(&add, "带扩展信息的新增");
        outside(&fat, "无扩展信息的新增");
    }

    /// 另起进程调用 SHGetFileInfoW。调用进程超时仍不返回时，由父进程结束它。
    /// 会向不可达地址发一次 SMB 请求，默认测试不跑。
    #[test]
    #[ignore]
    fn dead_unc_icon_lookup_blocks_caller() {
        if std::env::var_os("ANYTHING_PROBE_SHGFI").is_some() {
            println!("PROBE_ENTER");
            let _ = std::io::stdout().flush();
            unsafe {
                use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGetFileInfoW};
                let mut sfi: SHFILEINFOW = std::mem::zeroed();
                SHGetFileInfoW(
                    crate::util::wide(r"\\192.0.2.1\share\a.txt").as_ptr(),
                    0,
                    &mut sfi,
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_SYSICONINDEX | SHGFI_SMALLICON,
                );
            }
            println!("PROBE_LEAVE");
            return;
        }

        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("dead_unc_icon_lookup_blocks_caller")
            .env("ANYTHING_PROBE_SHGFI", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            while out.read_line(&mut line).unwrap_or(0) > 0 {
                let _ = tx.send(line.clone());
                line.clear();
            }
        });
        let entered = rx.recv_timeout(Duration::from_secs(8)).is_ok();
        let began = Instant::now();
        let mut exited = false;
        while began.elapsed() < Duration::from_secs(4) {
            if child.try_wait().unwrap().is_some() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !exited {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(entered, "探针进程没有执行到 SHGetFileInfoW");
        assert!(!exited, "SHGetFileInfoW 在 4 秒内返回了，这条路径没有堵住调用线程");
    }

    #[test]
    fn root_scan_hints_counts_only_alive_roots_and_descendants() {
        let mut ix = Index::new();
        for r in ["D:", "E:", "F:"] {
            let root = ix.push(r, &fold(r), None, NONE, F_DIR, 0, 0);
            let dir = ix.push("sub", b"sub", None, root, F_DIR, 0, 0);
            ix.push("a.txt", b"a.txt", None, dir, 0, 10, 0);
            let f2 = ix.push("b.txt", b"b.txt", None, root, 0, 20, 0);
            ix.mark_deleted(f2);
            if r == "D:" {
                // 目录标记删除但尚未 propagate：其未标 F_DEL 的子项也不能计入提示
                ix.mark_deleted(dir);
            }
        }
        let roots = vec!["d:".to_string(), "E:".to_string()];
        let hints = root_scan_hints(&ix, &roots);

        let expected_for = |root_name: &str| -> (usize, usize) {
            let mut cnt = 0usize;
            let mut bytes = 0usize;
            for i in 0..ix.len() {
                let mut x = i as u32;
                let mut alive = true;
                let mut root_ok = false;
                loop {
                    if ix.flags[x as usize] & crate::index::F_DEL != 0 {
                        alive = false;
                        break;
                    }
                    let p = ix.parent[x as usize];
                    if p == NONE {
                        root_ok = ix.name(x) == root_name;
                        break;
                    }
                    x = p;
                }
                if alive && root_ok {
                    cnt += 1;
                    bytes += (ix.off[i + 1] - ix.off[i]) as usize;
                }
            }
            (cnt, bytes)
        };

        assert_eq!(hints.get(&fold("D:")).copied().unwrap_or((0, 0)), expected_for("D:"));
        assert_eq!(hints.get(&fold("E:")).copied().unwrap_or((0, 0)), expected_for("E:"));
        assert_eq!(expected_for("D:"), (1, 3)); // 只剩根目录 "D:"（名字字节 + 尾 0 = 3 字节）
        assert!(!hints.contains_key(&fold("F:")));
        assert!(!hints.contains_key(&fold("X:")));
    }

    #[test]
    fn scan_root_cap_hint_preserves_scan_results() {
        let dir = std::env::temp_dir().join(format!("anything-caphint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in 0..5 {
            let sub = dir.join(format!("d{d}"));
            std::fs::create_dir_all(&sub).unwrap();
            for f in 0..8 {
                std::fs::write(sub.join(format!("文件{f}.txt")), b"hello").unwrap();
            }
        }
        let root = dir.to_string_lossy().trim_end_matches('\\').to_string();
        let cfg = Config { pinyin: true, ..Config::default() };
        let prog = AtomicUsize::new(0);
        let cancel = AtomicBool::new(false);
        let a = scan_root(&root, &cfg, 2, &prog, &cancel, (0, 0));
        let b = scan_root(&root, &cfg, 2, &prog, &cancel, (10_000, 500_000));
        let paths = |ix: &Index| {
            let mut v: Vec<(String, u64, bool)> = (0..ix.len() as u32)
                .filter(|&i| !ix.is_deleted(i))
                .map(|i| (ix.full_path(i), ix.size[i as usize], ix.is_dir(i)))
                .collect();
            v.sort();
            v
        };
        assert_eq!(paths(&a), paths(&b));
        assert_eq!(a.py_owner.len(), b.py_owner.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn legacy_add_path(ix: &mut Index, cfg: &Config, root: &str, rel: &str, info: Option<Info>, pre: Option<Vec<SubEntry>>) {
        let (d, n) = split_parent(rel);
        if n.is_empty() { return; }
        let dir_full = if d.is_empty() { root.to_string() } else { join(root, d) };
        if cfg.is_excluded_path(&dir_full) { return; }
        let Some(p) = ix.resolve(root, d) else { return };
        let Some(info) = info else { return };
        let full = join(&dir_full, n);
        let folded = fold(n);
        let is_dir = info.attr & ATTR_DIR != 0;
        if let Some(e) = ix.lookup(p, &folded) {
            ix.mtime[e as usize] = info.mtime;
            if !is_dir { ix.size[e as usize] = info.size; }
            return;
        }
        let rec = is_dir && should_recurse(info.attr, info.tag) && !cfg.is_excluded_dir(&full, &folded);
        let flags = if is_dir { if rec { F_DIR } else { F_DIR | F_NOREC } } else { 0 };
        let py = if cfg.pinyin { pinyin_initials(n) } else { None };
        let id = ix.push(n, &folded, py.as_deref(), p, flags, if is_dir { 0 } else { info.size }, info.mtime);
        if rec {
            if let Some(subs) = pre { insert_subtree(ix, id, subs); }
        }
    }

    fn legacy_apply_batch(ix: &mut Index, evs: &[Ev], cfg: &Config, mut prepared: Prepared) {
        let mut need_prop = false;
        for (k, ev) in evs.iter().enumerate() {
            match ev {
                Ev::Add { root, rel, info } => {
                    let info = info.or_else(|| prepared.info.remove(&k));
                    legacy_add_path(ix, cfg, root, rel, info, prepared.subs.remove(&k));
                }
                Ev::Del { root, rel } => {
                    if let Some(e) = find(ix, root, rel) {
                        need_prop |= ix.is_dir(e);
                        ix.mark_deleted(e);
                    }
                }
                Ev::Mod { root, rel, info } => {
                    if let Some(e) = find(ix, root, rel) {
                        let info = info.or_else(|| prepared.info.remove(&k));
                        if let Some(i) = info {
                            ix.mtime[e as usize] = i.mtime;
                            if !ix.is_dir(e) { ix.size[e as usize] = i.size; }
                        }
                    }
                }
                Ev::Ren { root, old, new, info } => {
                    let e = find(ix, root, old);
                    let (nd, nn) = split_parent(new);
                    let nd_full = if nd.is_empty() { root.to_string() } else { join(root, nd) };
                    let np = if nn.is_empty() || cfg.is_excluded_path(&nd_full) { None } else { ix.resolve(root, nd) };
                    let cyclic_dir_move = match (e, np) {
                        (Some(e), Some(np)) if ix.is_dir(e) => {
                            let mut x = np;
                            let mut cyc = false;
                            for _ in 0..4096 {
                                if x == e { cyc = true; break; }
                                let p = ix.parent[x as usize];
                                if p == NONE { break; }
                                x = p;
                            }
                            cyc
                        }
                        _ => false,
                    };
                    match (e, np) {
                        (Some(_), Some(_)) if cyclic_dir_move => {}
                        (Some(e), Some(np)) => {
                            let folded = fold(nn);
                            if let Some(x) = ix.lookup(np, &folded) {
                                if x != e { need_prop |= ix.is_dir(x); ix.mark_deleted(x); }
                            }
                            let py = if cfg.pinyin { pinyin_initials(nn) } else { None };
                            let (fl, size, mtime) = (ix.flags[e as usize], ix.size[e as usize], ix.mtime[e as usize]);
                            let mtime = info.map(|i| i.mtime).unwrap_or(mtime);
                            let id = ix.push(nn, &folded, py.as_deref(), np, fl, size, mtime);
                            if fl & F_DIR != 0 { ix.repoint_children(e, id); }
                            ix.mark_deleted(e);
                        }
                        (Some(e), None) => { need_prop |= ix.is_dir(e); ix.mark_deleted(e); }
                        (None, Some(_)) => {
                            let info = info.or_else(|| prepared.info.remove(&k));
                            legacy_add_path(ix, cfg, root, new, info, prepared.subs.remove(&k));
                        }
                        (None, None) => {}
                    }
                }
                Ev::Overflow { .. } => {}
            }
        }
        if need_prop { ix.propagate_deletes(); }
    }

    #[test]
    fn batch_apply_matches_legacy_apply_on_identical_batches() {
        let cfg = Config::default();
        let root_str = r"Q:\anything_nonexistent_root_for_test";
        if std::path::Path::new("Q:\\").exists() { return; }
        let root: Arc<str> = Arc::from(root_str);

        let mut base = Index::new();
        let r = base.push(root_str, &fold(root_str), None, NONE, F_DIR, 0, 1);
        let mut dir_ids = vec![r];
        for d in 0..30 {
            let nm = format!("dir_{}_{}", ["A", "B", "Dir C", "中文目录"][d % 4], d);
            let parent = dir_ids[d % dir_ids.len()];
            let id = base.push(&nm, &fold(&nm), None, parent, F_DIR, 0, 1);
            dir_ids.push(id);
            for f in 0..5 {
                let fnm = format!("file_{}_{}.txt", d, f);
                base.push(&fnm, &fold(&fnm), None, id, 0, 10, 10);
            }
        }
        base.rebuild_map();

        let mut state = 0x1234_9999_0001u64;
        let mut rnd = |n: usize| { state = state.wrapping_mul(6364136223846793005).wrapping_add(1); ((state >> 33) as usize) % n };
        let info = |sz: u64, mt: u64| Some(Info { attr: 0x80, tag: 0, size: sz, mtime: mt });
        let dir_info = || Some(Info { attr: 0x10, tag: 0, size: 0, mtime: 777 });
        let rel_of = |ix: &Index, id: u32| -> String {
            let fp = ix.full_path(id);
            fp.strip_prefix(&format!("{root_str}\\")).unwrap_or(&fp).to_string()
        };
        let alive0: Vec<u32> = (0..base.len() as u32).filter(|&i| base.parent[i as usize] != NONE).collect();
        let rel_pool: Vec<String> = alive0.iter().map(|&i| rel_of(&base, i)).collect();
        let dir_pool: Vec<String> = dir_ids.iter().map(|&i| rel_of(&base, i)).collect();

        for trial in 0..100 {
            let mut evs: Vec<Ev> = Vec::new();
            for _ in 0..(20 + rnd(100)) {
                let kind = rnd(14);
                match kind {
                    0..=4 => {
                        let rel = rel_pool[rnd(rel_pool.len())].clone();
                        evs.push(Ev::Mod { root: root.clone(), rel: rel.clone(), info: info(rnd(100_000) as u64, rnd(100_000) as u64) });
                        if rnd(2) == 0 {
                            evs.push(Ev::Mod { root: root.clone(), rel, info: info(rnd(100_000) as u64, rnd(100_000) as u64) });
                        }
                    }
                    5 => {
                        let rel = rel_pool[rnd(rel_pool.len())].clone();
                        evs.push(Ev::Mod { root: root.clone(), rel, info: None });
                    }
                    6 | 7 => {
                        let d_rel = dir_pool[rnd(dir_pool.len())].trim_end_matches('\\').to_string();
                        let is_dir = kind == 7;
                        let name = format!("batch_{}_{}", trial, rnd(4000));
                        let rel = if d_rel.is_empty() { name } else { format!("{d_rel}\\{name}") };
                        evs.push(Ev::Add { root: root.clone(), rel: rel.clone(), info: if is_dir { dir_info() } else { info(123, 456) } });
                        if is_dir {
                            evs.push(Ev::Add { root: root.clone(), rel: format!("{rel}\\inner_{}.txt", rnd(8)), info: info(77, 88) });
                        }
                    }
                    8 | 9 => {
                        let rel = rel_pool[rnd(rel_pool.len())].clone();
                        evs.push(Ev::Del { root: root.clone(), rel });
                    }
                    10 | 11 => {
                        let old = rel_pool[rnd(rel_pool.len())].clone();
                        let old_is_dir = old.starts_with("dir_") || old.contains("\\dir_");
                        let mut candidates: Vec<&String> = dir_pool.iter().collect();
                        if old_is_dir {
                            // 简单过滤明显落在 old 子树内的目标（old 为目录时）
                            candidates.retain(|d| !d.starts_with(&format!("{old}\\")) && d.as_str() != old);
                        }
                        let d_rel = if candidates.is_empty() { String::new() } else { candidates[rnd(candidates.len())].trim_end_matches('\\').to_string() };
                        let new_name = format!("ren_{}_{}.{}", trial, rnd(2000), if old_is_dir { "dir" } else { "txt" });
                        let new_rel = if d_rel.is_empty() { new_name } else { format!("{d_rel}\\{new_name}") };
                        let attr_info = Some(Info { attr: if old_is_dir { 0x10 } else { 0x80 }, tag: 0, size: 555, mtime: 666 });
                        evs.push(Ev::Ren { root: root.clone(), old, new: new_rel, info: attr_info });
                    }
                    _ => {
                        evs.push(Ev::Add { root: root.clone(), rel: format!("$Recycle.Bin\\x_{}.tmp", rnd(20)), info: info(1, 1) });
                    }
                }
            }

            let mut ix_new = base.extract(|_| true);
            let mut ix_old = base.extract(|_| true);
            let pre_old = preload(&ix_old, &evs, &cfg);
            let pre_new = preload(&ix_new, &evs, &cfg);
            legacy_apply_batch(&mut ix_old, &evs, &cfg, pre_old);
            apply(&mut ix_new, &evs, &cfg, pre_new);

            if ix_new.len() != ix_old.len() {
                for m in 1..=evs.len() {
                    let mut a = base.extract(|_| true);
                    let mut b = base.extract(|_| true);
                    let sub = &evs[..m];
                    let pa = preload(&a, sub, &cfg);
                    let pb = preload(&b, sub, &cfg);
                    apply(&mut a, sub, &cfg, pa);
                    legacy_apply_batch(&mut b, sub, &cfg, pb);
                    if a.len() != b.len() || a.flags != b.flags {
                        panic!("首个分歧前缀 m={m}/{len} 新len={} 旧len={} 附近事件={:?}", a.len(), b.len(), &evs[m.saturating_sub(4)..m], len = evs.len());
                    }
                }
            }
            assert_eq!(ix_new.len(), ix_old.len(), "trial={trial} len 不等");
            assert_eq!(ix_new.parent, ix_old.parent, "trial={trial} parent 不等");
            assert_eq!(ix_new.flags, ix_old.flags, "trial={trial} flags 不等");
            assert_eq!(ix_new.size, ix_old.size, "trial={trial} size 不等");
            assert_eq!(ix_new.mtime, ix_old.mtime, "trial={trial} mtime 不等");
            assert_eq!(ix_new.off, ix_old.off, "trial={trial} off 不等");
            assert_eq!(ix_new.names, ix_old.names, "trial={trial} names 不等");
            assert_eq!(ix_new.py_owner, ix_old.py_owner, "trial={trial} py_owner 不等");
            assert_eq!(ix_new.py_buf, ix_old.py_buf, "trial={trial} py_buf 不等");
            assert_eq!(ix_new.deleted, ix_old.deleted, "trial={trial} deleted 不等");
        }
    }

    #[test]
    fn adjacent_mod_dedup_only_skips_exact_next_pure_mod() {
        let cfg = Config::default();
        let mut ix = Index::new();
        let r = ix.push("R:", b"r:", None, NONE, F_DIR, 0, 0);
        ix.push("a.txt", b"a.txt", None, r, 0, 1, 1);
        ix.rebuild_map();
        let root: Arc<str> = Arc::from("R:");
        let m = |sz, mt| Some(Info { attr: 0x80, tag: 0, size: sz, mtime: mt });
        // 前两个 Mod 相邻可合并，第三个 Mod 隔着 Del 绝不能被合并跳过
        let evs = vec![
            Ev::Mod { root: root.clone(), rel: "a.txt".into(), info: m(10, 10) },
            Ev::Mod { root: root.clone(), rel: "a.txt".into(), info: m(20, 20) },
            Ev::Del { root: root.clone(), rel: "a.txt".into() },
            Ev::Mod { root: root.clone(), rel: "a.txt".into(), info: m(30, 30) },
        ];
        let pre = preload(&ix, &evs, &cfg);
        apply(&mut ix, &evs, &cfg, pre);
        // Del 已删掉条目，后面的 Mod 找不到它
        assert!(ix.flags[r as usize] & F_DIR != 0);
        assert!(ix.is_deleted(ix.parent.len() as u32 - 1));
    }

    #[test]
    fn publish_root_replaces_target_replays_events_and_keeps_other_roots() {
        let cfg = Config::default();
        let eng = Engine::new(cfg.clone());
        {
            let mut ix = Index::new();
            let r1 = ix.push("R1:", b"r1:", None, NONE, F_DIR, 0, 1);
            let r2 = ix.push("R2:", b"r2:", None, NONE, F_DIR, 0, 1);
            ix.push("old1.txt", b"old1.txt", None, r1, 0, 10, 1);
            ix.push("keep.txt", b"keep.txt", None, r2, 0, 20, 1);
            ix.rebuild_map();
            *eng.index.write().unwrap() = ix;
        }
        *eng.replay.lock().unwrap() = Some(vec![Ev::Add {
            root: Arc::from("R1:"),
            rel: "live.txt".into(),
            info: Some(Info { attr: 0x80, tag: 0, size: 99, mtime: 55 }),
        }]);

        let mut part1 = Index::new();
        let p1r = part1.push("R1:", b"r1:", None, NONE, F_DIR, 0, 1);
        part1.push("fresh1.txt", b"fresh1.txt", None, p1r, 0, 11, 1);
        let roots = vec!["R1:".to_string(), "R2:".to_string()];
        let gen0 = eng.generation.load(SeqCst);

        eng.publish_root("R1:", part1, &roots, false, &cfg);
        assert_eq!(eng.generation.load(SeqCst), gen0 + 1);
        assert!(eng.replay.lock().unwrap().is_some(), "非最后根发布时 replay 缓冲保留");
        {
            let ix = eng.index.read().unwrap();
            assert!(find(&ix, "R1:", "fresh1.txt").is_some(), "新扫的根内容应在索引中");
            assert!(find(&ix, "R1:", "live.txt").is_some(), "扫描期间该根事件应补放到新索引");
            assert!(find(&ix, "R1:", "old1.txt").is_none(), "被替换根的旧条目不应残留");
            assert!(find(&ix, "R2:", "keep.txt").is_some(), "其他根保持不动");
        }

        *eng.replay.lock().unwrap().as_mut().unwrap() = vec![Ev::Add {
            root: Arc::from("R2:"),
            rel: "live2.txt".into(),
            info: Some(Info { attr: 0x80, tag: 0, size: 88, mtime: 66 }),
        }];
        let mut part2 = Index::new();
        let p2r = part2.push("R2:", b"r2:", None, NONE, F_DIR, 0, 1);
        part2.push("fresh2.txt", b"fresh2.txt", None, p2r, 0, 22, 1);
        eng.publish_root("R2:", part2, &roots, true, &cfg);
        assert!(eng.replay.lock().unwrap().is_none(), "最后根发布完 replay 应清空");
        let ix = eng.index.read().unwrap();
        assert_eq!(ix.deleted, 0);
        assert!(find(&ix, "R1:", "fresh1.txt").is_some());
        assert!(find(&ix, "R1:", "live.txt").is_some());
        assert!(find(&ix, "R2:", "fresh2.txt").is_some());
        assert!(find(&ix, "R2:", "live2.txt").is_some());
        assert!(find(&ix, "R2:", "keep.txt").is_none());
    }

    #[test]
    fn parallel_preload_jobs_match_legacy_sequential_and_shutdown_skips() {
        // 旧串行预读参照：jobs 逐个 stat + 串行扫子树
        fn legacy_preload_seq(ix: &Index, evs: &[Ev], cfg: &Config) -> Prepared {
            let jobs = plan_io(ix, evs, cfg);
            let mut info = HashMap::new();
            let mut subs = HashMap::new();
            for job in jobs {
                let got = match job.info {
                    Some(i) => i,
                    None => match stat(&job.full).map(Info::from) {
                        Some(i) => i,
                        None => continue,
                    },
                };
                let name = split_parent(&job.full).1;
                let rec = job.tree && got.attr & ATTR_DIR != 0 && should_recurse(got.attr, got.tag) && !cfg.is_excluded_dir(&job.full, &fold(name));
                if rec {
                    // 串行逐目录扫描（使用公开顺序结果一致的 scan_root 逻辑不便，直接用简单的栈遍历）
                    subs.insert(job.key, crate::scan::scan_subtree_seq_for_test(&job.full, cfg));
                }
                info.insert(job.key, got);
            }
            Prepared { info, subs }
        }

        let root_path = std::env::temp_dir().join(format!("anything-preload-par-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root_path);
        for d in 0..8 {
            let dir = root_path.join(format!("sub_{d}"));
            std::fs::create_dir_all(&dir).unwrap();
            for s in 0..4 {
                let deep = dir.join(format!("s{s}")).join("更深");
                std::fs::create_dir_all(&deep).unwrap();
                for f in 0..7 {
                    std::fs::write(deep.join(format!("文件_{}_{}.txt", s, f)), vec![b'a'; d + s + f + 1]).unwrap();
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        let cfg = Config::default();
        let root_str = root_path.to_string_lossy().to_string();
        let mut base = Index::new();
        base.push(&root_str, &fold(&root_str), None, NONE, F_DIR, 0, 1);
        base.rebuild_map();
        let root: Arc<str> = Arc::from(root_str.as_str());
        let evs: Vec<Ev> = (0..8).map(|d| Ev::Add { root: root.clone(), rel: format!("sub_{d}"), info: None }).collect();

        let ix_new = base.extract(|_| true);
        let mut ix_new2 = ix_new;
        let mut ix_old = base.extract(|_| true);
        let pre_new = preload(&ix_new2, &evs, &cfg);
        let pre_old = legacy_preload_seq(&ix_old, &evs, &cfg);
        apply(&mut ix_new2, &evs, &cfg, pre_new);
        apply(&mut ix_old, &evs, &cfg, pre_old);

        assert!(ix_new2.len() > 250, "测试子树应有足够规模：{}", ix_new2.len());
        assert_eq!(ix_new2.len(), ix_old.len());
        assert_eq!(ix_new2.parent, ix_old.parent);
        assert_eq!(ix_new2.flags, ix_old.flags);
        assert_eq!(ix_new2.names, ix_old.names);
        assert_eq!(ix_new2.folded, ix_old.folded);
        assert_eq!(ix_new2.size, ix_old.size);
        for i in 0..ix_new2.len() {
            if ix_new2.flags[i] & F_DIR == 0 {
                assert_eq!(ix_new2.mtime[i], ix_old.mtime[i], "文件 mtime 不一致 idx={i}");
            }
        }
        assert_eq!(ix_new2.py_owner, ix_old.py_owner);

        // 退出标志置位后 apply_batch 不再把预读结果写进索引
        let eng = seed(&root_str);
        let before_len = eng.index.read().unwrap().len();
        eng.shutting_down.store(true, SeqCst);
        eng.apply_batch(vec![Ev::Add { root: root.clone(), rel: "sub_0".into(), info: None }]);
        assert_eq!(eng.index.read().unwrap().len(), before_len, "shutting_down 时 apply_batch 必须直接跳过");

        let _ = std::fs::remove_dir_all(&root_path);
    }

    #[test]
    fn cyclic_directory_move_is_ignored_without_corrupting_tree() {
        let cfg = Config::default();
        let mut ix = Index::new();
        let root = ix.push("C:", &fold("C:"), None, NONE, F_DIR, 0, 0);
        let dir = ix.push("sub", b"sub", None, root, F_DIR, 0, 0);
        let deep = ix.push("deep", b"deep", None, dir, F_DIR, 0, 0);
        ix.push("f.txt", b"f.txt", None, deep, 0, 1, 1);
        let evs = vec![Ev::Ren {
            root: Arc::from("C:"),
            old: "sub".into(),
            new: r"sub\deep\sub".into(),
            info: Some(dir_info()),
        }];
        let prepared = preload(&ix, &evs, &cfg);
        apply(&mut ix, &evs, &cfg, prepared);
        assert!(ix.resolve("C:", r"sub\deep").is_some(), "自环移动应被忽略，原目录树保持完整");
        let mut x = dir;
        for _ in 0..16 {
            x = ix.parent[x as usize];
            if x == NONE { break; }
        }
        assert_eq!(x, NONE, "移动后不应出现父链环");
    }

    #[test]
    fn spawn_rank_singleflight_coalesces_concurrent_requests_and_installs_clean_ranks() {
        let mut ix = Index::new();
        let root = ix.push("C:", &fold("C:"), None, NONE, F_DIR, 0, 0);
        for d in 0..40 {
            let dname = format!("dir{d}");
            let dp = ix.push(&dname, &fold(&dname), None, root, F_DIR, 0, 0);
            for f in 0..200 {
                let fname = format!("file{f}_{d}.txt");
                ix.push(&fname, &fold(&fname), None, dp, 0, f as u64, d as u64);
            }
        }
        ix.rebuild_map();
        let eng = Engine::new(Config::default());
        *eng.index.write().unwrap() = ix;

        std::thread::scope(|s| {
            for _ in 0..8 {
                let e = eng.clone();
                s.spawn(move || {
                    for _ in 0..30 {
                        e.spawn_rank();
                    }
                });
            }
        });
        // 请求全部投递后再并发追加文件，期间继续触发排名请求
        for k in 0..200u32 {
            {
                let mut w = eng.index.write().unwrap();
                let nm = format!("late_{k}.txt");
                w.push(&nm, &fold(&nm), None, root, 0, k as u64, 1);
            }
            eng.spawn_rank();
        }

        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            std::thread::sleep(Duration::from_millis(30));
            if !eng.ranking.load(SeqCst) && !eng.rank_again.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(60));
                if !eng.ranking.load(SeqCst) && !eng.rank_again.load(SeqCst) {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "排名单飞线程未在超时内收敛");
        }

        let runs = eng.rank_computations.load(SeqCst);
        assert!(runs >= 1 && runs < 60, "并发请求未被有效合并，实际排名计算次数 {runs}");
        let ix = eng.index.read().unwrap();
        assert_eq!(ix.rank_name.len(), ix.len());
        assert_eq!(ix.rank_path.len(), ix.len());
        assert_eq!(ix.path_dirty_count(), 0);
        let (rn, rp) = ix.compute_ranks();
        assert_eq!(ix.rank_name, rn);
        assert_eq!(ix.rank_path, rp);
    }
}
