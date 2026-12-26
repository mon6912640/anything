//! 目录扫描。没有管理员权限读不了 MFT，只能逐层遍历目录：
//! 用 GetFileInformationByHandleEx(FileFullDirectoryInfo) 一次取 64KB 目录项，
//! rayon 工作窃取线程池并行遍历。

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};

use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FULL_DIR_INFO, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileFullDirectoryInfo, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
    GetFileInformationByHandleEx, OPEN_EXISTING, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
    StorageDeviceSeekPenaltyProperty,
};
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use crate::config::Config;
use crate::index::{F_DIR, F_NOREC, Index, NONE};
use crate::util::{fold, from_wide, long_path, pinyin_initials, wide};

const TAG_MOUNT_POINT: u32 = 0xA000_0003;
const TAG_SYMLINK: u32 = 0xA000_000C;
const TAG_DFS: u32 = 0x8000_000A;
const TAG_DFSR: u32 = 0x8000_0012;
const TAG_NFS: u32 = 0x8000_0014;
const TAG_LX_SYMLINK: u32 = 0xA000_001D;

/// 会把目录指到别处的重解析点。云盘占位符不在这里，那些目录要继续走进去。
fn is_link_dir(tag: u32) -> bool {
    matches!(tag, TAG_MOUNT_POINT | TAG_SYMLINK | TAG_DFS | TAG_DFSR | TAG_NFS | TAG_LX_SYMLINK)
}

pub struct Raw {
    pub name: String,
    pub attr: u32,
    pub tag: u32,
    pub size: u64,
    pub mtime: u64,
}

impl Raw {
    pub fn is_dir(&self) -> bool {
        self.attr & FILE_ATTRIBUTE_DIRECTORY != 0
    }
}

/// 目录是否应当递归进入：跳过会指向别处的重解析点（防止绕圈），
/// OneDrive 等云文件占位符仍然进入。
pub fn should_recurse(attr: u32, tag: u32) -> bool {
    attr & FILE_ATTRIBUTE_DIRECTORY != 0 && !(attr & FILE_ATTRIBUTE_REPARSE_POINT != 0 && is_link_dir(tag))
}

thread_local! {
    static BUF: RefCell<Vec<u64>> = RefCell::new(vec![0u64; 8192]); // 64KB，8 字节对齐
}

/// 列出一个目录的直接子项。打不开（无权限、已删除）返回 false。
pub fn enum_dir(path: &str, out: &mut Vec<Raw>) -> bool {
    let w = long_path(path);
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return false;
    }
    BUF.with(|b| {
        let mut b = b.borrow_mut();
        let bytes = (b.len() * 8) as u32;
        loop {
            let ok = unsafe { GetFileInformationByHandleEx(h, FileFullDirectoryInfo, b.as_mut_ptr() as *mut c_void, bytes) };
            if ok == 0 {
                break; // ERROR_NO_MORE_FILES 或出错
            }
            let base = b.as_ptr() as *const u8;
            let mut p = 0usize;
            loop {
                unsafe {
                    let info = base.add(p) as *const FILE_FULL_DIR_INFO;
                    let nlen = (*info).FileNameLength as usize / 2;
                    let np = std::ptr::addr_of!((*info).FileName) as *const u16;
                    let name16 = std::slice::from_raw_parts(np, nlen);
                    let dot = (nlen == 1 && name16[0] == 46) || (nlen == 2 && name16[0] == 46 && name16[1] == 46);
                    if !dot {
                        out.push(Raw {
                            name: String::from_utf16_lossy(name16),
                            attr: (*info).FileAttributes,
                            tag: (*info).EaSize, // 重解析点时 EaSize 字段里是重解析标记
                            size: (*info).EndOfFile as u64,
                            mtime: (*info).LastWriteTime as u64,
                        });
                    }
                    let next = (*info).NextEntryOffset;
                    if next == 0 {
                        break;
                    }
                    p += next as usize;
                }
            }
        }
    });
    unsafe { CloseHandle(h) };
    true
}

/// 查询单个文件/目录的信息
pub fn stat(path: &str) -> Option<Raw> {
    let w = long_path(path);
    unsafe {
        let mut fd: WIN32_FIND_DATAW = std::mem::zeroed();
        let h = FindFirstFileExW(w.as_ptr(), FindExInfoBasic, &mut fd as *mut _ as *mut c_void, FindExSearchNameMatch, null(), 0);
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        FindClose(h);
        Some(Raw {
            name: from_wide(&fd.cFileName),
            attr: fd.dwFileAttributes,
            tag: fd.dwReserved0,
            size: ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64,
            mtime: ((fd.ftLastWriteTime.dwHighDateTime as u64) << 32) | fd.ftLastWriteTime.dwLowDateTime as u64,
        })
    }
}

pub fn join(dir: &str, name: &str) -> String {
    let mut s = String::with_capacity(dir.len() + name.len() + 1);
    s.push_str(dir);
    if !dir.ends_with('\\') {
        s.push('\\');
    }
    s.push_str(name);
    s
}

/// 在锁外准备好的条目（折叠名、拼音都提前算好，缩短持锁时间）
struct Prep {
    raw: Raw,
    folded: Vec<u8>,
    py: Option<Vec<u8>>,
    child: Option<String>,
}

fn prepare(dir_path: &str, raws: Vec<Raw>, cfg: &Config) -> Vec<Prep> {
    raws.into_iter()
        .map(|r| {
            let folded = fold(&r.name);
            let py = if cfg.pinyin { pinyin_initials(&r.name) } else { None };
            let mut child = None;
            if should_recurse(r.attr, r.tag) {
                let cp = join(dir_path, &r.name);
                if !cfg.is_excluded_dir(&cp, &folded) {
                    child = Some(cp);
                }
            }
            Prep { raw: r, folded, py, child }
        })
        .collect()
}

fn entry_flags(p: &Prep) -> u8 {
    if p.raw.is_dir() {
        if p.child.is_some() { F_DIR } else { F_DIR | F_NOREC }
    } else {
        0
    }
}

struct Ctx<'a> {
    idx: Mutex<Index>,
    cfg: &'a Config,
    progress: &'a AtomicUsize,
    cancel: &'a AtomicBool,
}

/// 判断根目录所在磁盘是否为固态硬盘（查询“寻道延迟”属性，无需管理员权限）。
/// 查询失败（网络盘、虚拟盘等）返回 None。
pub fn is_ssd(root: &str) -> Option<bool> {
    let b = root.as_bytes();
    if b.len() < 2 || b[1] != b':' {
        return None;
    }
    let dev = wide(&format!(r"\\.\{}:", b[0] as char));
    unsafe {
        let h = CreateFileW(dev.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut q: STORAGE_PROPERTY_QUERY = std::mem::zeroed();
        q.PropertyId = StorageDeviceSeekPenaltyProperty;
        q.QueryType = PropertyStandardQuery;
        let mut d: DEVICE_SEEK_PENALTY_DESCRIPTOR = std::mem::zeroed();
        let mut got = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &q as *const _ as *const c_void,
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            &mut d as *mut _ as *mut c_void,
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut got,
            null_mut(),
        );
        CloseHandle(h);
        if ok == 0 || got < std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32 {
            return None;
        }
        Some(!d.IncursSeekPenalty)
    }
}

/// 该根目录用几个扫描线程：机械硬盘少用线程，避免磁头来回跳
pub fn threads_for(root: &str, cfg: &Config) -> usize {
    match is_ssd(root) {
        Some(false) => cfg.hdd_threads,
        _ => cfg.threads,
    }
    .max(1)
}

/// 扫描一个根目录，返回只含这个根的索引
pub fn scan_root(root: &str, cfg: &Config, threads: usize, progress: &AtomicUsize, cancel: &AtomicBool, cap_hint: (usize, usize)) -> Index {
    let ctx = Ctx { idx: Mutex::new(Index::with_capacity(cap_hint.0, cap_hint.1)), cfg, progress, cancel };
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads.max(1))
        .thread_name(|i| format!("anything-scan-{i}"))
        .start_handler(|_| unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        })
        .build()
        .expect("创建扫描线程池失败");
    let rid = ctx.idx.lock().unwrap().push_nomap(root, &fold(root), None, NONE, F_DIR, 0, 0);
    pool.scope(|s| {
        let ctx = &ctx;
        let path = root.to_string();
        s.spawn(move |s| scan_dir(s, ctx, rid, path));
    });
    let mut ix = ctx.idx.into_inner().unwrap();
    ix.shrink();
    // 扫描时不维护查找表（避免持锁扩容），扫完一次性并行重建
    ix.rebuild_map();
    ix
}

/// 并行扫描多个根目录并合并（各盘各用自己的线程池）
pub fn scan_roots(roots: &[String], cfg: &Config, progress: &AtomicUsize, cancel: &AtomicBool) -> Index {
    let parts: Vec<Index> = std::thread::scope(|sc| {
        let hs: Vec<_> = roots.iter().map(|r| sc.spawn(move || scan_root(r, cfg, threads_for(r, cfg), progress, cancel, (0, 0)))).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut it = parts.into_iter();
    let mut ix = it.next().unwrap_or_default();
    for p in it {
        ix.append(&p);
    }
    if ix.off.is_empty() {
        ix = Index::new();
    }
    ix.rebuild_map();
    ix
}

fn scan_dir<'s, 'a: 's>(s: &rayon::Scope<'s>, ctx: &'s Ctx<'a>, dir: u32, path: String) {
    if ctx.cancel.load(Ordering::Relaxed) {
        return;
    }
    let mut raws = Vec::new();
    if !enum_dir(&path, &mut raws) {
        ctx.idx.lock().unwrap().flags[dir as usize] |= F_NOREC;
        return;
    }
    let n = raws.len();
    let mut preps = prepare(&path, raws, ctx.cfg);
    let mut subs = Vec::new();
    {
        let mut ix = ctx.idx.lock().unwrap();
        for p in &mut preps {
            let fl = entry_flags(p);
            let size = if p.raw.is_dir() { 0 } else { p.raw.size };
            let id = ix.push_nomap(&p.raw.name, &p.folded, p.py.as_deref(), dir, fl, size, p.raw.mtime);
            if let Some(c) = p.child.take() {
                subs.push((id, c));
            }
        }
    }
    ctx.progress.fetch_add(n, Ordering::Relaxed);
    for (id, c) in subs {
        s.spawn(move |s| scan_dir(s, ctx, id, c));
    }
}

/// 实时更新时新出现的目录（例如拷进来的文件夹）：在锁外扫描整棵子树
pub struct SubEntry {
    /// 在本次结果中的父条目序号，NONE 表示挂在子树根下
    pub parent_local: u32,
    pub name: String,
    pub folded: Vec<u8>,
    pub py: Option<Vec<u8>>,
    pub flags: u8,
    pub size: u64,
    pub mtime: u64,
}

pub fn scan_subtree(path: &str, cfg: &Config) -> Vec<SubEntry> {
    scan_subtree_with_cancel(path, cfg, &|| false).unwrap_or_default()
}

/// 专用于子树扫描的受限 I/O 线程池（2～4 个低优先级线程）：不复用全局 rayon 池，
/// 避免阻塞型目录枚举占满全局工作线程而拖慢界面搜索。
static SUBTREE_POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();

pub(crate) fn subtree_pool() -> Option<&'static rayon::ThreadPool> {
    SUBTREE_POOL
        .get_or_init(|| {
            let n = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(4).clamp(2, 4);
            rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .thread_name(|i| format!("anything-subtree-io-{i}"))
                .start_handler(|_| unsafe {
                    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                })
                .build()
                .ok()
        })
        .as_ref()
}

struct SubTreeNode {
    direct: Vec<SubEntry>,
    child_pos: Vec<usize>, // 子目录在 direct 中的下标（按 prepare 顺序）
    children: Vec<SubTreeNode>, // 与 child_pos 一一对应
}

fn empty_subtree_node() -> SubTreeNode {
    SubTreeNode { direct: Vec::new(), child_pos: Vec::new(), children: Vec::new() }
}

fn build_subtree_node(path: &str, cfg: &Config, depth: usize, cancel: &(dyn Fn() -> bool + Sync)) -> SubTreeNode {
    if cancel() {
        return empty_subtree_node();
    }
    let mut raws = Vec::new();
    if !enum_dir(path, &mut raws) {
        return empty_subtree_node();
    }
    let mut direct = Vec::new();
    let mut child_pos = Vec::new();
    let mut child_paths = Vec::new();
    for mut pr in prepare(path, raws, cfg) {
        let di = direct.len();
        let flags = entry_flags(&pr);
        if let Some(c) = pr.child.take() {
            child_pos.push(di);
            child_paths.push(c);
        }
        direct.push(SubEntry {
            parent_local: NONE,
            size: if pr.raw.is_dir() { 0 } else { pr.raw.size },
            mtime: pr.raw.mtime,
            name: pr.raw.name,
            folded: pr.folded,
            py: pr.py,
            flags,
        });
    }
    if child_paths.is_empty() {
        return SubTreeNode { direct, child_pos: Vec::new(), children: Vec::new() };
    }
    let parallel = subtree_pool().is_some() && depth < 3 && child_paths.len() > 1;
    let children: Vec<SubTreeNode> = if parallel {
        child_paths
            .into_par_iter()
            .map(|cp| build_subtree_node(&cp, cfg, depth + 1, cancel))
            .collect()
    } else {
        child_paths.iter().map(|cp| build_subtree_node(cp, cfg, depth + 1, cancel)).collect()
    };
    SubTreeNode { direct, child_pos, children }
}

fn flatten_subtree_node(node: SubTreeNode, parent_local: u32, out: &mut Vec<SubEntry>, cancel: &(dyn Fn() -> bool + Sync)) {
    if cancel() {
        return;
    }
    let base = out.len() as u32;
    let mut child_out = Vec::with_capacity(node.child_pos.len());
    let mut ci = 0usize;
    for (di, mut e) in node.direct.into_iter().enumerate() {
        if ci < node.child_pos.len() && node.child_pos[ci] == di {
            child_out.push(base + di as u32);
            ci += 1;
        }
        e.parent_local = parent_local;
        out.push(e);
    }
    // 原 LIFO 栈先弹最后压入的子目录：逆序展开子树与原顺序逐字节一致
    let mut kids: Vec<(u32, SubTreeNode)> = child_out.into_iter().zip(node.children).collect();
    while let Some((pl, child)) = kids.pop() {
        flatten_subtree_node(child, pl, out, cancel);
    }
}

/// 并行扫描子树；一旦被取消返回 None（绝不返回可被误合并的半成品）
pub fn scan_subtree_with_cancel(path: &str, cfg: &Config, cancel: &(dyn Fn() -> bool + Sync)) -> Option<Vec<SubEntry>> {
    if cancel() {
        return None;
    }
    let root = if let Some(pool) = subtree_pool() {
        pool.install(|| build_subtree_node(path, cfg, 0, cancel))
    } else {
        build_subtree_node(path, cfg, 0, cancel)
    };
    if cancel() {
        return None;
    }
    let mut out = Vec::new();
    flatten_subtree_node(root, NONE, &mut out, cancel);
    if cancel() { None } else { Some(out) }
}

#[cfg(test)]
pub(crate) fn scan_subtree_seq_for_test(path: &str, cfg: &Config) -> Vec<SubEntry> {
    let mut out: Vec<SubEntry> = Vec::new();
    let mut stack: Vec<(u32, String)> = vec![(NONE, path.to_string())];
    while let Some((pl, p)) = stack.pop() {
        let mut raws = Vec::new();
        if !enum_dir(&p, &mut raws) { continue; }
        for mut pr in prepare(&p, raws, cfg) {
            let id = out.len() as u32;
            let flags = entry_flags(&pr);
            if let Some(c) = pr.child.take() { stack.push((id, c)); }
            out.push(SubEntry {
                parent_local: pl,
                size: if pr.raw.is_dir() { 0 } else { pr.raw.size },
                mtime: pr.raw.mtime,
                name: pr.raw.name,
                folded: pr.folded,
                py: pr.py,
                flags,
            });
        }
    }
    out
}

/// 把 scan_subtree 的结果挂到 root_id 下（已存在的条目只更新属性）
pub fn insert_subtree(ix: &mut Index, root_id: u32, subs: Vec<SubEntry>) {
    let mut ids: Vec<u32> = Vec::with_capacity(subs.len());
    for e in subs {
        let parent = if e.parent_local == NONE { root_id } else { ids[e.parent_local as usize] };
        let id = match ix.lookup(parent, &e.folded) {
            Some(x) => {
                ix.size[x as usize] = e.size;
                ix.mtime[x as usize] = e.mtime;
                x
            }
            None => ix.push(&e.name, &e.folded, e.py.as_deref(), parent, e.flags, e.size, e.mtime),
        };
        ids.push(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_reparse_points_are_not_entered_cloud_placeholders_are() {
        let dir = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
        assert!(!should_recurse(dir, 0xA000_0003), "挂载点 / 目录联接");
        assert!(!should_recurse(dir, 0xA000_000C), "NTFS 符号链接");
        assert!(!should_recurse(dir, 0x8000_000A), "DFS");
        assert!(!should_recurse(dir, 0x8000_0012), "DFSR");
        assert!(!should_recurse(dir, 0x8000_0014), "NFS");
        assert!(!should_recurse(dir, 0xA000_001D), "WSL 符号链接");
        assert!(should_recurse(dir, 0x9000_001A), "云盘占位符");
        assert!(should_recurse(dir, 0x8000_0021), "OneDrive");
        assert!(should_recurse(FILE_ATTRIBUTE_DIRECTORY, 0), "普通目录");
    }

    fn legacy_scan_subtree_seq(path: &str, cfg: &Config) -> Vec<SubEntry> {
        let mut out: Vec<SubEntry> = Vec::new();
        let mut stack: Vec<(u32, String)> = vec![(NONE, path.to_string())];
        while let Some((pl, p)) = stack.pop() {
            let mut raws = Vec::new();
            if !enum_dir(&p, &mut raws) { continue; }
            for mut pr in prepare(&p, raws, cfg) {
                let id = out.len() as u32;
                let flags = entry_flags(&pr);
                if let Some(c) = pr.child.take() { stack.push((id, c)); }
                out.push(SubEntry {
                    parent_local: pl,
                    size: if pr.raw.is_dir() { 0 } else { pr.raw.size },
                    mtime: pr.raw.mtime,
                    name: pr.raw.name,
                    folded: pr.folded,
                    py: pr.py,
                    flags,
                });
            }
        }
        out
    }

    fn assert_same_structure_across_scans(a: &[SubEntry], b: &[SubEntry]) {
        assert_eq!(a.len(), b.len(), "子树条目数不一致");
        for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
            assert_eq!(x.parent_local, y.parent_local, "第 {i} 项 parent_local 不一致");
            assert_eq!(x.name, y.name, "第 {i} 项 name 不一致");
            assert_eq!(x.folded, y.folded, "第 {i} 项 folded 不一致");
            assert_eq!(x.py, y.py, "第 {i} 项 py 不一致");
            assert_eq!(x.flags, y.flags, "第 {i} 项 flags 不一致");
            assert_eq!(x.size, y.size, "第 {i} 项 size 不一致");
            if x.flags & F_DIR == 0 {
                // 文件 mtime 关闭后不变；目录 mtime 可能被 NTFS 惰性回写，不跨两次真实读盘比较
                assert_eq!(x.mtime, y.mtime, "第 {i} 项文件 mtime 不一致");
            }
        }
    }

    #[test]
    fn parallel_subtree_matches_sequential_order_and_indices_exactly() {
        let dir = std::env::temp_dir().join(format!("anything-subtree-par-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for top in 0..8 {
            let mut p = dir.join(format!("top{top} 子目录"));
            std::fs::create_dir_all(&p).unwrap();
            for depth in 0..7 {
                p = p.join(format!("层{depth}_{}", (top + depth) % 3));
                std::fs::create_dir_all(&p).unwrap();
                for f in 0..5 {
                    std::fs::write(p.join(format!("f{f}_{top}_{depth}.txt")), vec![b'x'; (top * 7 + f + 1) as usize]).unwrap();
                }
                if depth == 2 {
                    std::fs::create_dir_all(p.join("$Recycle.Bin")).unwrap();
                    std::fs::write(p.join("$Recycle.Bin\\excluded.txt"), b"e").unwrap();
                }
            }
        }
        std::fs::create_dir_all(dir.join("空目录")).unwrap();
        let cfg = Config::default();
        let root = dir.to_string_lossy().to_string();
        let want = legacy_scan_subtree_seq(&root, &cfg);
        let got = scan_subtree(&root, &cfg);
        assert_same_structure_across_scans(&got, &want);
        assert!(want.len() > 300, "测试树应有足够规模，实际 {}", want.len());
        assert!(want.iter().any(|e| e.name == "$Recycle.Bin" && (e.flags & F_NOREC) != 0), "排除目录本身应列出但标 F_NOREC");
        assert!(want.iter().all(|e| e.name != "excluded.txt"), "排除目录内部不应被递归进入");

        // 立刻取消返回 None
        assert!(scan_subtree_with_cancel(&root, &cfg, &|| true).is_none());
        // 扫描到第 8 个目录时取消：也必须返回 None 而不是半成品
        let cnt = std::sync::atomic::AtomicUsize::new(0);
        let r = scan_subtree_with_cancel(&root, &cfg, &|| cnt.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 8);
        assert!(r.is_none(), "中途取消必须返回 None");

        // insert_subtree 映射检查：先在内存里按 parent_local 链独立推导期望路径，再核对挂载结果
        let mut expected: Vec<(String, u64, u8)> = Vec::with_capacity(got.len());
        for i in 0..got.len() as u32 {
            let mut idx = i;
            let mut parts = Vec::new();
            loop {
                let e = &got[idx as usize];
                parts.push(e.name.clone());
                if e.parent_local == NONE { break; }
                idx = e.parent_local;
            }
            expected.push((parts.iter().rev().cloned().collect::<Vec<_>>().join("\\"), got[i as usize].size, got[i as usize].flags));
        }
        expected.sort();
        let mut ix_a = Index::new();
        let ra = ix_a.push("R:", b"r:", None, NONE, F_DIR, 0, 1);
        ix_a.rebuild_map();
        insert_subtree(&mut ix_a, ra, got);
        assert_eq!(ix_a.len(), 1 + expected.len(), "挂载后条目总数不符");
        let mut actual: Vec<(String, u64, u8)> = Vec::new();
        for id in 0..ix_a.len() as u32 {
            if id == ra { continue; }
            // full_path 形如 R:\a\b -> 去掉 R:\ 前缀
            let fp = ix_a.full_path(id);
            let rel = fp.strip_prefix("R:\\").unwrap().to_string();
            actual.push((rel, ix_a.size[id as usize], ix_a.flags[id as usize]));
        }
        actual.sort();
        assert_eq!(actual, expected, "insert_subtree 后路径/属性多重集合与 parent_local 推导不符");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
