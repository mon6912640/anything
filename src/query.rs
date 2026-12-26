//! 搜索语法解析与执行。
//!
//! 语法（与 Everything 接近）：
//!   abc def        同时包含 abc 和 def（空格 = 并且）
//!   a|b            包含 a 或 b
//!   !abc           不包含 abc
//!   *.psd  a?c     通配符，匹配完整文件名
//!   含 \ 的词       在完整路径中匹配，如 work\ 或 \src\*.rs
//!   path:abc       在完整路径中匹配
//!   dirpath:abc    只在目录路径部分匹配（文件取所在目录、目录取自身完整路径，均不含文件名；Anything 特有）
//!   under:C:\dir   只搜该目录之下（整个路径当字面量，不解释通配符和 |）
//!   regex:^a.*\.rs$  正则（匹配文件名；regex:path:... 匹配完整路径）
//!   ext:png;jpg    扩展名
//!   file: folder:  只要文件 / 只要文件夹
//!   size:>10mb  size:1mb..1gb
//!   dm:today  dm:yesterday  dm:week  dm:month  dm:year  dm:2026-10-01  dm:>2026-01-01  dm:2026-01..2026-06
//!   "a b"          引号包住含空格的词
//! 汉字文件名可用拼音首字母搜索：xmwj -> 项目文件

use memchr::memmem::Finder;
use rayon::prelude::*;
use regex::bytes::{Regex, RegexBuilder};

use crate::index::{F_DEL, F_DIR, Index, NONE};
use crate::util::{FT_DAY, fold, local_to_filetime, today_start};

pub enum Pat {
    Sub(Finder<'static>),
    Glob(Vec<u8>),
    Re(Regex),
}

impl Pat {
    #[inline]
    fn is_match(&self, s: &[u8]) -> bool {
        match self {
            Pat::Sub(f) => f.find(s).is_some(),
            Pat::Glob(p) => glob_match(p, s),
            Pat::Re(r) => r.is_match(s),
        }
    }
    fn is_ascii(&self) -> bool {
        match self {
            Pat::Sub(f) => f.needle().is_ascii(),
            Pat::Glob(p) => p.is_ascii(),
            Pat::Re(_) => false,
        }
    }
}

pub struct Term {
    pub neg: bool,
    /// 匹配完整路径而不是文件名
    pub path: bool,
    /// 仅匹配目录路径部分（path 同时为 true；目标串以 '\' 结尾且不含文件名）
    pub dir_path: bool,
    /// 多个候选之间是“或”
    pub alts: Vec<Pat>,
    /// 可尝试拼音首字母匹配
    pub py: bool,
}

#[derive(Default)]
pub struct Query {
    pub terms: Vec<Term>,
    pub exts: Option<Vec<Vec<u8>>>,
    pub files_only: bool,
    pub dirs_only: bool,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub min_time: Option<u64>,
    pub max_time: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortCol {
    Name,
    Path,
    Size,
    Date,
    /// 不排序（索引顺序，最快）
    None,
}

impl SortCol {
    pub fn parse(s: &str) -> Option<SortCol> {
        Some(match s.to_ascii_lowercase().as_str() {
            "name" | "n" => SortCol::Name,
            "path" | "p" => SortCol::Path,
            "size" | "s" => SortCol::Size,
            "date" | "dm" | "d" | "date-modified" => SortCol::Date,
            "none" => SortCol::None,
            _ => return None,
        })
    }
}

fn tokenize(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    for ch in s.chars() {
        if ch == '"' {
            in_q = !in_q;
            continue;
        }
        if !in_q && ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn strip_prefix_ci<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    if s.len() >= p.len() && s.is_char_boundary(p.len()) && s[..p.len()].eq_ignore_ascii_case(p) {
        Some(&s[p.len()..])
    } else {
        None
    }
}

fn parse_size(v: &str) -> Result<u64, String> {
    let t = v.trim().to_ascii_lowercase();
    let t = t.strip_suffix('b').unwrap_or(&t).to_string();
    let (num, mul) = if let Some(x) = t.strip_suffix('k') {
        (x.to_string(), 1u64 << 10)
    } else if let Some(x) = t.strip_suffix('m') {
        (x.to_string(), 1 << 20)
    } else if let Some(x) = t.strip_suffix('g') {
        (x.to_string(), 1 << 30)
    } else if let Some(x) = t.strip_suffix('t') {
        (x.to_string(), 1 << 40)
    } else {
        (t.clone(), 1)
    };
    let n: f64 = num.trim().parse().map_err(|_| format!("无法识别的大小: {v}"))?;
    Ok((n * mul as f64) as u64)
}

/// 返回该日期描述覆盖的 [起, 止) 区间
fn parse_date(v: &str) -> Result<(u64, u64), String> {
    let v = v.trim().to_ascii_lowercase();
    let today = today_start();
    let now_end = today + FT_DAY;
    let r = match v.as_str() {
        "today" | "今天" => (today, now_end),
        "yesterday" | "昨天" => (today - FT_DAY, today),
        "week" | "thisweek" | "lastweek" | "7d" => (today - 6 * FT_DAY, now_end),
        "month" | "thismonth" | "30d" => (today - 29 * FT_DAY, now_end),
        "year" | "thisyear" | "365d" => (today - 364 * FT_DAY, now_end),
        _ => {
            let parts: Vec<u16> = v
                .split(['-', '/', '.'])
                .filter(|s| !s.is_empty())
                .map(|s| s.parse::<u16>().map_err(|_| format!("无法识别的日期: {v}")))
                .collect::<Result<_, _>>()?;
            let bad = || format!("无法识别的日期: {v}");
            match parts.as_slice() {
                [y] => (local_to_filetime(*y, 1, 1, 0, 0).ok_or_else(bad)?, local_to_filetime(*y + 1, 1, 1, 0, 0).ok_or_else(bad)?),
                [y, m] => {
                    let (ny, nm) = if *m >= 12 { (*y + 1, 1) } else { (*y, *m + 1) };
                    (local_to_filetime(*y, *m, 1, 0, 0).ok_or_else(bad)?, local_to_filetime(ny, nm, 1, 0, 0).ok_or_else(bad)?)
                }
                [y, m, d] => {
                    let s = local_to_filetime(*y, *m, *d, 0, 0).ok_or_else(bad)?;
                    (s, s + FT_DAY)
                }
                _ => return Err(bad()),
            }
        }
    };
    Ok(r)
}

/// 解析 ">x" "<x" ">=x" "<=x" "a..b" "x" 形式的区间
fn parse_range<T: Copy>(v: &str, one: impl Fn(&str) -> Result<(T, T), String>) -> Result<(Option<T>, Option<T>), String> {
    if let Some((a, b)) = v.split_once("..") {
        let lo = if a.is_empty() { None } else { Some(one(a)?.0) };
        let hi = if b.is_empty() { None } else { Some(one(b)?.1) };
        return Ok((lo, hi));
    }
    if let Some(x) = v.strip_prefix(">=") {
        return Ok((Some(one(x)?.0), None));
    }
    if let Some(x) = v.strip_prefix("<=") {
        return Ok((None, Some(one(x)?.1)));
    }
    if let Some(x) = v.strip_prefix('>') {
        return Ok((Some(one(x)?.1), None));
    }
    if let Some(x) = v.strip_prefix('<') {
        return Ok((None, Some(one(x)?.0)));
    }
    let (a, b) = one(v.strip_prefix('=').unwrap_or(v))?;
    Ok((Some(a), Some(b)))
}

fn make_pat(body: &str, regex: bool) -> Result<Pat, String> {
    if regex {
        let r = RegexBuilder::new(body)
            .case_insensitive(true)
            .unicode(true)
            .size_limit(1 << 24)
            .build()
            .map_err(|e| format!("正则错误: {e}"))?;
        return Ok(Pat::Re(r));
    }
    let f = fold(body);
    if f.contains(&b'*') || f.contains(&b'?') {
        Ok(Pat::Glob(f))
    } else {
        Ok(Pat::Sub(Finder::new(&f).into_owned()))
    }
}

impl Query {
    pub fn parse(text: &str, pinyin: bool) -> Result<Query, String> {
        let mut q = Query::default();
        for tok in tokenize(text) {
            let (neg, tok) = match tok.strip_prefix('!') {
                Some(rest) if !rest.is_empty() => (true, rest.to_string()),
                _ => (false, tok),
            };
            let t = tok.as_str();
            let lower = t.to_ascii_lowercase();
            if lower == "file:" || lower == "files:" {
                q.files_only = true;
                continue;
            }
            if lower == "folder:" || lower == "dir:" || lower == "folders:" {
                q.dirs_only = true;
                continue;
            }
            if let Some(v) = strip_prefix_ci(t, "under:") {
                // 目录前缀：路径整体当字面量，含 | * ? 也不当成搜索语法
                let dir = v.trim_end_matches(['\\', '/']);
                if !dir.is_empty() {
                    let mut f = fold(dir);
                    f.push(b'\\');
                    q.terms.push(Term { neg, path: true, dir_path: false, alts: vec![Pat::Sub(Finder::new(&f).into_owned())], py: false });
                }
                continue;
            }
            if let Some(v) = strip_prefix_ci(t, "ext:") {
                let list: Vec<Vec<u8>> = v.split([';', ',', '|']).map(|e| fold(e.trim().trim_start_matches('.'))).filter(|e| !e.is_empty()).collect();
                q.exts = Some(list);
                continue;
            }
            if let Some(v) = strip_prefix_ci(t, "size:") {
                // 区间统一按 [起, 止) 表示，止 = 值 + 1
                let (lo, hi) = parse_range(v, |s| parse_size(s).map(|x| (x, x.saturating_add(1))))?;
                q.min_size = lo;
                q.max_size = hi.map(|h| h.saturating_sub(1));
                continue;
            }
            if let Some(v) = strip_prefix_ci(t, "dm:").or_else(|| strip_prefix_ci(t, "datemodified:")) {
                let (lo, hi) = parse_range(v, parse_date)?;
                q.min_time = lo;
                q.max_time = hi.map(|h| h.saturating_sub(1));
                continue;
            }
            let (mut body, mut regex, mut path, mut dir_path) = (t, false, false, false);
            loop {
                if let Some(v) = strip_prefix_ci(body, "regex:") {
                    body = v;
                    regex = true;
                } else if let Some(v) = strip_prefix_ci(body, "path:") {
                    body = v;
                    path = true;
                } else if let Some(v) = strip_prefix_ci(body, "dirpath:") {
                    body = v;
                    path = true;
                    dir_path = true;
                } else {
                    break;
                }
            }
            if body.is_empty() {
                continue;
            }
            let alts_src: Vec<&str> = if regex { vec![body] } else { body.split('|').filter(|s| !s.is_empty()).collect() };
            if !regex && body.contains('\\') {
                path = true;
            }
            let alts = alts_src.into_iter().map(|a| make_pat(a, regex)).collect::<Result<Vec<_>, _>>()?;
            if alts.is_empty() {
                continue;
            }
            let py = pinyin && !path && alts.iter().all(|p| p.is_ascii());
            q.terms.push(Term { neg, path, dir_path, alts, py });
        }
        // 文件名条件先算，路径条件（需要拼路径）放后面
        q.terms.sort_by_key(|t| t.path);
        Ok(q)
    }
}

/// 把目录路径拼成搜索框里的查询词：`under:<目录>`。
/// 目录名含空白时用引号包住，保证整个路径是一个词；末尾留一个空格，
/// 插入搜索框后继续输入的关键词不会和它粘成一个词。
pub fn dir_query(dir: &str) -> String {
    let dir = dir.trim_end_matches(['\\', '/']);
    if dir.chars().any(char::is_whitespace) {
        format!("\"under:{dir}\" ")
    } else {
        format!("under:{dir} ")
    }
}

impl Query {
    /// 轻量判断查询是否不会产生任何条件（界面空查询直接显示空结果用）。
    /// 与 `Query::parse(text, pinyin).is_ok_and(|q| q.is_match_all())` 结果一致，但不编译正则、不分配折叠缓冲；
    /// 精确跟踪同名 `size:`/`dm:` 键的覆盖与 `".."` 清空语义，非法值直接返回 false 交由完整 parse 报错。
    pub fn is_blank(text: &str) -> bool {
        let mut has_size = false;
        let mut has_time = false;
        for tok in tokenize(text) {
            let t = tok.strip_prefix('!').filter(|rest| !rest.is_empty()).unwrap_or(tok.as_str());
            let lower = t.to_ascii_lowercase();
            if lower == "file:" || lower == "files:" || lower == "folder:" || lower == "dir:" || lower == "folders:" {
                return false;
            }
            if let Some(v) = strip_prefix_ci(t, "under:") {
                if !v.trim_end_matches(['\\', '/']).is_empty() {
                    return false;
                }
                continue;
            }
            if let Some(v) = strip_prefix_ci(t, "size:") {
                // 与 parse 一致：后一个同名键覆盖前一个；非法值会提前返回 Err。
                if parse_range(v, |s| parse_size(s).map(|x| (x, x.saturating_add(1)))).is_err() {
                    return false;
                }
                has_size = !(v == "..");
                continue;
            }
            if let Some(v) = strip_prefix_ci(t, "dm:").or_else(|| strip_prefix_ci(t, "datemodified:")) {
                if parse_range(v, parse_date).is_err() {
                    return false;
                }
                has_time = !(v == "..");
                continue;
            }
            if strip_prefix_ci(t, "ext:").is_some() {
                return false;
            }
            let mut body = t;
            loop {
                if let Some(v) = strip_prefix_ci(body, "regex:").or_else(|| strip_prefix_ci(body, "path:")).or_else(|| strip_prefix_ci(body, "dirpath:")) {
                    body = v;
                } else {
                    break;
                }
            }
            if !body.is_empty() {
                return false;
            }
        }
        !has_size && !has_time
    }

    pub fn is_match_all(&self) -> bool {
        self.terms.is_empty()
            && self.exts.is_none()
            && !self.files_only
            && !self.dirs_only
            && self.min_size.is_none()
            && self.max_size.is_none()
            && self.min_time.is_none()
            && self.max_time.is_none()
    }
}

#[inline]
fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

/// 通配符匹配（* 任意串，? 任意一个字符），整串匹配
pub fn glob_match(p: &[u8], s: &[u8]) -> bool {
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star_p, mut star_s) = (usize::MAX, 0usize);
    while si < s.len() {
        if pi < p.len() && p[pi] == b'?' {
            pi += 1;
            si += utf8_len(s[si]);
        } else if pi < p.len() && p[pi] == b'*' {
            star_p = pi;
            pi += 1;
            star_s = si;
        } else if pi < p.len() && p[pi] == s[si] {
            pi += 1;
            si += 1;
        } else if star_p != usize::MAX {
            pi = star_p + 1;
            star_s += utf8_len(s[star_s]);
            si = star_s;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// 单次搜索内每个工作线程独享的惰性目录路径缓存：只给实际访问到的父项拼一次折叠路径并记忆化，
/// 避免每次路径查询都为全表几十万目录预建路径表。生命周期仅限一次 search 调用，查完即弃，不跨查询缓存。
/// new() 零堆分配；没有路径词命中时不会触发 keys/arena 分配。
struct PathCache {
    keys: Vec<u32>,  // 开放寻址表键（目录/父项 ID），u32::MAX 表示空槽
    vals: Vec<u64>,  // 对应 arena 区间：(start << 32) | len
    used: usize,
    arena: Vec<u8>,
    chain: Vec<u32>,
    buf: Vec<u8>,
}

impl PathCache {
    fn new() -> PathCache {
        PathCache { keys: Vec::new(), vals: Vec::new(), used: 0, arena: Vec::new(), chain: Vec::new(), buf: Vec::new() }
    }

    #[inline]
    fn hash_slot(k: u32, mask: usize) -> usize {
        (k.wrapping_mul(0x9E37_79B1) & mask as u32) as usize
    }

    fn grow(&mut self) {
        let cap = self.keys.len().max(512) * 2;
        let mask = cap - 1;
        let mut nk = vec![u32::MAX; cap];
        let mut nv = vec![0u64; cap];
        for i in 0..self.keys.len() {
            let k = self.keys[i];
            if k != u32::MAX {
                let mut h = Self::hash_slot(k, mask);
                while nk[h] != u32::MAX {
                    h = (h + 1) & mask;
                }
                nk[h] = k;
                nv[h] = self.vals[i];
            }
        }
        self.keys = nk;
        self.vals = nv;
    }

    #[cold]
    #[inline(never)]
    fn build_parent_span(&mut self, ix: &Index, p: u32, slot: usize) -> (usize, usize) {
        self.chain.clear();
        let mut x = p;
        while x != NONE && self.chain.len() < 4096 {
            self.chain.push(x);
            x = ix.parent[x as usize];
        }
        let start = self.arena.len();
        for i in (0..self.chain.len()).rev() {
            if self.arena.len() > start {
                self.arena.push(b'\\');
            }
            self.arena.extend_from_slice(ix.folded_name(self.chain[i]));
        }
        let len = self.arena.len() - start;
        self.keys[slot] = p;
        self.vals[slot] = ((start as u64) << 32) | len as u64;
        self.used += 1;
        (start, len)
    }

    fn parent_span(&mut self, ix: &Index, p: u32) -> (usize, usize) {
        loop {
            if self.keys.is_empty() {
                self.grow();
            }
            let cap = self.keys.len();
            let mask = cap - 1;
            if (self.used + 1) * 10 >= cap * 7 {
                self.grow();
                continue;
            }
            let mut h = Self::hash_slot(p, mask);
            loop {
                let k = self.keys[h];
                if k == u32::MAX {
                    return self.build_parent_span(ix, p, h);
                }
                if k == p {
                    let v = self.vals[h];
                    return ((v >> 32) as usize, (v & 0xFFFF_FFFF) as usize);
                }
                h = (h + 1) & mask;
            }
        }
    }

    /// 折叠完整路径：根项（parent == NONE）为 name + '\'，其余为父项折叠路径 + '\' + name（含非目录父项）。
    fn full(&mut self, ix: &Index, id: u32) -> &[u8] {
        let p = ix.parent[id as usize];
        self.buf.clear();
        if p == NONE {
            self.buf.extend_from_slice(ix.folded_name(id));
            self.buf.push(b'\\');
        } else {
            let (s, l) = self.parent_span(ix, p);
            self.buf.extend_from_slice(&self.arena[s..s + l]);
            self.buf.push(b'\\');
            self.buf.extend_from_slice(ix.folded_name(id));
        }
        &self.buf
    }

    /// dirpath: 的目录路径目标串（统一以 '\' 结尾）：
    /// 文件取所在目录路径（剥掉文件名）；目录取自身完整路径（目录名属于路径）；根项为 name + '\'。
    fn dir_full(&mut self, ix: &Index, id: u32) -> &[u8] {
        let p = ix.parent[id as usize];
        self.buf.clear();
        if p == NONE {
            self.buf.extend_from_slice(ix.folded_name(id));
            self.buf.push(b'\\');
        } else {
            let (s, l) = self.parent_span(ix, p);
            self.buf.extend_from_slice(&self.arena[s..s + l]);
            self.buf.push(b'\\');
            if ix.is_dir(id) {
                self.buf.extend_from_slice(ix.folded_name(id));
                self.buf.push(b'\\');
            }
        }
        &self.buf
    }
}

#[inline]
fn term_match(ix: &Index, t: &Term, id: u32, pc: &mut PathCache) -> bool {
    if t.dir_path {
        let dirp = pc.dir_full(ix, id);
        return t.alts.iter().any(|p| p.is_match(dirp));
    }
    if t.path {
        let full = pc.full(ix, id);
        return t.alts.iter().any(|p| p.is_match(full));
    }
    let name = ix.folded_name(id);
    if t.alts.iter().any(|p| p.is_match(name)) {
        return true;
    }
    if t.py {
        if let Some(py) = ix.pinyin_of(id) {
            return t.alts.iter().any(|p| p.is_match(py));
        }
    }
    false
}

#[inline]
fn test(ix: &Index, q: &Query, id: u32, skip: usize, pc: &mut PathCache) -> bool {
    let i = id as usize;
    let f = ix.flags[i];
    if f & F_DEL != 0 {
        return false;
    }
    let dir = f & F_DIR != 0;
    if (q.files_only && dir) || (q.dirs_only && !dir) {
        return false;
    }
    if let Some(exts) = &q.exts {
        if dir {
            return false;
        }
        let n = ix.folded_name(id);
        match memchr::memrchr(b'.', n) {
            Some(p) if exts.iter().any(|e| &n[p + 1..] == e.as_slice()) => {}
            _ => return false,
        }
    }
    if q.min_size.is_some() || q.max_size.is_some() {
        if dir {
            return false;
        }
        let s = ix.size[i];
        if q.min_size.is_some_and(|m| s < m) || q.max_size.is_some_and(|m| s > m) {
            return false;
        }
    }
    let t = ix.mtime[i];
    if q.min_time.is_some_and(|m| t < m) || q.max_time.is_some_and(|m| t > m) {
        return false;
    }
    for (k, term) in q.terms.iter().enumerate() {
        if k != skip && term_match(ix, term, id, pc) == term.neg {
            return false;
        }
    }
    true
}

/// 驱动词筛出的随机候选过滤：无 dm 条件时不碰 mtime 列，避免每个候选多拉一条随机缓存行。
/// 全表顺序扫描仍用上面的 test（顺序预取便宜，且保持原循环布局）。
#[inline]
fn test_cand(ix: &Index, q: &Query, id: u32, skip: usize, pc: &mut PathCache) -> bool {
    let i = id as usize;
    let f = ix.flags[i];
    if f & F_DEL != 0 {
        return false;
    }
    let dir = f & F_DIR != 0;
    if (q.files_only && dir) || (q.dirs_only && !dir) {
        return false;
    }
    if let Some(exts) = &q.exts {
        if dir {
            return false;
        }
        let n = ix.folded_name(id);
        match memchr::memrchr(b'.', n) {
            Some(p) if exts.iter().any(|e| &n[p + 1..] == e.as_slice()) => {}
            _ => return false,
        }
    }
    if q.min_size.is_some() || q.max_size.is_some() {
        if dir {
            return false;
        }
        let s = ix.size[i];
        if q.min_size.is_some_and(|m| s < m) || q.max_size.is_some_and(|m| s > m) {
            return false;
        }
    }
    if q.min_time.is_some() || q.max_time.is_some() {
        let t = ix.mtime[i];
        if q.min_time.is_some_and(|m| t < m) || q.max_time.is_some_and(|m| t > m) {
            return false;
        }
    }
    for (k, term) in q.terms.iter().enumerate() {
        if k != skip && term_match(ix, term, id, pc) == term.neg {
            return false;
        }
    }
    true
}

/// 在 0 分隔的大缓冲区里找所有包含 needle 的段，返回段号（递增）
fn find_segments(hay: &[u8], off: &[u32], finder: &Finder, cancel: &(dyn Fn() -> bool + Sync)) -> Option<Vec<u32>> {
    let n = off.len().saturating_sub(1);
    if n == 0 {
        return Some(Vec::new());
    }
    const CH: usize = 1 << 15;
    let chunks = n.div_ceil(CH);
    let parts: Vec<Vec<u32>> = (0..chunks)
        .into_par_iter()
        .map(|c| {
            let mut out = Vec::new();
            if cancel() {
                return out;
            }
            let a = c * CH;
            let b = (a + CH).min(n);
            let end = off[b] as usize;
            let mut pos = off[a] as usize;
            let mut e = a;
            while pos < end {
                let Some(k) = finder.find(&hay[pos..end]) else { break };
                let abs = pos + k;
                e += off[e + 1..=b].partition_point(|&o| (o as usize) <= abs);
                out.push(e as u32);
                e += 1;
                pos = off[e] as usize;
            }
            out
        })
        .collect();
    if cancel() {
        return None;
    }
    let total = parts.iter().map(Vec::len).sum();
    let mut v = Vec::with_capacity(total);
    for p in parts {
        v.extend(p);
    }
    Some(v)
}

fn merge_sorted(a: Vec<u32>, b: Vec<u32>) -> Vec<u32> {
    if b.is_empty() {
        return a;
    }
    if a.is_empty() {
        return b;
    }
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(b[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

/// 通配符里最长的连续非 * / ? 片段：任何能匹配该通配符的串都必须包含这段连续字节。
fn longest_literal(pat: &[u8]) -> &[u8] {
    let mut best: &[u8] = &[];
    let mut start: Option<usize> = None;
    for i in 0..=pat.len() {
        let is_lit = i < pat.len() && pat[i] != b'*' && pat[i] != b'?';
        if is_lit {
            if start.is_none() {
                start = Some(i);
            }
        } else if let Some(s) = start.take() {
            if i - s > best.len() {
                best = &pat[s..i];
            }
        }
    }
    best
}

enum DriverPlan<'a> {
    /// 单子串精确候选集，可用 skip=k 跳过驱动词本身的重复验证
    SubExact(&'a Finder<'static>),
    /// 通配符必需片段或多个子串 OR 的候选并集，候选需完整验证所有查询条件
    Filtered(Vec<Vec<u8>>),
}

/// 选驱动词（非取反、非路径条件）：分值越高越有选择性；同分优先单子串精确驱动，同类型取后面的项与原 max_by_key 一致。
fn pick_driver(q: &Query) -> Option<(usize, DriverPlan<'_>)> {
    let mut best: Option<(usize, u8, usize, DriverPlan<'_>)> = None;
    for (k, t) in q.terms.iter().enumerate() {
        if t.neg || t.path {
            continue;
        }
        let cand = if t.alts.len() == 1 {
            match &t.alts[0] {
                Pat::Sub(f) => Some((f.needle().len(), 2u8, DriverPlan::SubExact(f))),
                Pat::Glob(p) => {
                    let frag = longest_literal(p);
                    (frag.len() >= 2).then(|| (frag.len(), 1u8, DriverPlan::Filtered(vec![frag.to_vec()])))
                }
                Pat::Re(_) => None,
            }
        } else if t.alts.iter().all(|p| matches!(p, Pat::Sub(_))) {
            let mut needles = Vec::with_capacity(t.alts.len());
            let mut min_len = usize::MAX;
            for p in &t.alts {
                if let Pat::Sub(f) = p {
                    min_len = min_len.min(f.needle().len());
                    needles.push(f.needle().to_vec());
                }
            }
            (min_len > 0).then(|| (min_len, 0u8, DriverPlan::Filtered(needles)))
        } else {
            None
        };
        if let Some((score, prio, plan)) = cand {
            let better = match &best {
                None => true,
                Some((bs, bp, _, _)) => (score, prio) >= (*bs, *bp),
            };
            if better {
                best = Some((score, prio, k, plan));
            }
        }
    }
    best.map(|(_, _, k, plan)| (k, plan))
}

/// 执行搜索，返回匹配条目（索引顺序）。被取消时返回 None。
pub fn search(ix: &Index, q: &Query, cancel: &(dyn Fn() -> bool + Sync)) -> Option<Vec<u32>> {
    let n = ix.len();
    if q.is_match_all() {
        let v: Vec<u32> = (0..n as u32).into_par_iter().filter(|&i| ix.flags[i as usize] & F_DEL == 0).collect();
        return if cancel() { None } else { Some(v) };
    }

    let driver = pick_driver(q);
    if cancel() {
        return None;
    }

    const FCH: usize = 1 << 14;
    let filtered: Vec<u32> = match driver {
        Some((k, DriverPlan::SubExact(finder))) => {
            let t = &q.terms[k];
            let mut cands = find_segments(&ix.folded, &ix.off, finder, cancel)?;
            if t.py && !ix.py_owner.is_empty() {
                let segs = find_segments(&ix.py_buf, &ix.py_off, finder, cancel)?;
                let owners: Vec<u32> = segs.into_iter().map(|s| ix.py_owner[s as usize]).collect();
                cands = merge_sorted(cands, owners);
            }
            cands
                .par_chunks(FCH)
                .map_init(PathCache::new, |pc, chunk| {
                    if cancel() {
                        return Vec::new();
                    }
                    chunk.iter().copied().filter(|&id| test_cand(ix, q, id, k, pc)).collect::<Vec<u32>>()
                })
                .flatten_iter()
                .collect()
        }
        Some((k, DriverPlan::Filtered(needles))) => {
            let t = &q.terms[k];
            let finders: Vec<Finder<'static>> = needles.iter().map(|nd| Finder::new(nd).into_owned()).collect();
            let mut cands = Vec::new();
            for f in &finders {
                let part = find_segments(&ix.folded, &ix.off, f, cancel)?;
                cands = merge_sorted(cands, part);
            }
            if t.py && !ix.py_owner.is_empty() {
                let mut py_cands = Vec::new();
                for f in &finders {
                    let segs = find_segments(&ix.py_buf, &ix.py_off, f, cancel)?;
                    let owners: Vec<u32> = segs.into_iter().map(|s| ix.py_owner[s as usize]).collect();
                    py_cands = merge_sorted(py_cands, owners);
                }
                cands = merge_sorted(cands, py_cands);
            }
            if cancel() {
                return None;
            }
            // 片段命中只保证候选可能匹配（不能 skip 掉驱动词本身），统一完整过滤
            cands
                .par_chunks(FCH)
                .map_init(PathCache::new, |pc, chunk| {
                    if cancel() {
                        return Vec::new();
                    }
                    chunk.iter().copied().filter(|&id| test_cand(ix, q, id, usize::MAX, pc)).collect::<Vec<u32>>()
                })
                .flatten_iter()
                .collect()
        }
        None => {
            // 没有可用的驱动词：全表过滤。路径条件由每线程惰性 PathCache 按需拼接并缓存目录路径
            let has_path = q.terms.iter().any(|t| t.path);
            let ch = if has_path { (n / rayon::current_num_threads().max(1)).max(FCH) } else { FCH * 4 };
            (0..n.div_ceil(ch.max(1)))
                .into_par_iter()
                .map_init(PathCache::new, |pc, c| {
                    if cancel() {
                        return Vec::new();
                    }
                    let a = c * ch;
                    let b = (a + ch).min(n);
                    (a as u32..b as u32).filter(|&id| test(ix, q, id, usize::MAX, pc)).collect::<Vec<u32>>()
                })
                .flatten_iter()
                .collect()
        }
    };
    if cancel() { None } else { Some(filtered) }
}

/// 大结果集沿有序视图扫描比给每个命中项建立排序键再排序更便宜。
fn prefer_ordered_view(n: usize, matches: usize) -> bool {
    matches > 1 && matches.saturating_mul(matches.ilog2() as usize + 1) >= n
}

/// 位图标记命中项，再按预计算顺序并行收集；结果为 O(n + m)，无需比较排序。
fn collect_ordered(ids: &mut Vec<u32>, order: &[u32]) {
    let mut marks = vec![0u64; order.len().div_ceil(64)];
    for &id in ids.iter() {
        let i = id as usize;
        marks[i / 64] |= 1u64 << (i % 64);
    }
    const CH: usize = 1 << 15;
    *ids = order
        .par_chunks(CH)
        .map(|chunk| {
            chunk
                .iter()
                .copied()
                .filter(|&id| {
                    let i = id as usize;
                    marks[i / 64] & (1u64 << (i % 64)) != 0
                })
                .collect::<Vec<u32>>()
        })
        .flatten_iter()
        .collect();
}

/// 结果排序：与 compute_ranks 的 rank_path 完全一致，按 (所在目录完整路径, 文件名, ID)。
fn parent_chain(ix: &Index, id: u32, out: &mut Vec<u32>) {
    out.clear();
    let mut p = ix.parent[id as usize];
    while p != NONE && out.len() < 4096 {
        out.push(p);
        p = ix.parent[p as usize];
    }
    out.reverse(); // 根目录在前
}

/// 把父目录路径看作以 '\\' 分隔的字节流游标，比较时按整段 memcmp，不拼接字符串。
struct PathByteCursor<'a> {
    ix: &'a Index,
    chain: &'a [u32],
    seg: usize,
    off: usize,
}

impl<'a> PathByteCursor<'a> {
    #[inline]
    fn total_segs(&self) -> usize {
        if self.chain.is_empty() { 0 } else { self.chain.len() * 2 - 1 }
    }

    #[inline]
    fn at_end(&self) -> bool {
        self.seg >= self.total_segs()
    }

    #[inline]
    fn cur_full(&self) -> &[u8] {
        if self.at_end() {
            &[]
        } else if self.seg % 2 == 1 {
            b"\\"
        } else {
            self.ix.folded_name(self.chain[self.seg / 2])
        }
    }

    #[inline]
    fn cur(&self) -> &[u8] {
        let s = self.cur_full();
        &s[self.off.min(s.len())..]
    }

    fn advance(&mut self, mut n: usize) {
        while n > 0 {
            let rem = self.cur().len();
            if n < rem {
                self.off += n;
                return;
            }
            n -= rem;
            self.seg += 1;
            self.off = 0;
        }
        while !self.at_end() && self.cur_full().is_empty() {
            self.seg += 1;
        }
    }
}

fn compare_paths(ix: &Index, a: u32, b: u32, chains: &mut (Vec<u32>, Vec<u32>)) -> std::cmp::Ordering {
    parent_chain(ix, a, &mut chains.0);
    parent_chain(ix, b, &mut chains.1);
    let mut ca = PathByteCursor { ix, chain: &chains.0, seg: 0, off: 0 };
    let mut cb = PathByteCursor { ix, chain: &chains.1, seg: 0, off: 0 };
    loop {
        let (ra, rb) = (ca.cur(), cb.cur());
        let n = ra.len().min(rb.len());
        let ord = ra[..n].cmp(&rb[..n]);
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
        ca.advance(n);
        cb.advance(n);
        match (ca.at_end(), cb.at_end()) {
            (true, true) => break,
            (true, false) => return std::cmp::Ordering::Less,
            (false, true) => return std::cmp::Ordering::Greater,
            (false, false) => {}
        }
    }
    ix.folded_name(a).cmp(ix.folded_name(b)).then(a.cmp(&b))
}

thread_local! {
    static PATH_CHAINS: std::cell::RefCell<(Vec<u32>, Vec<u32>)> = const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
}

fn compare_paths_tl(ix: &Index, a: u32, b: u32) -> std::cmp::Ordering {
    PATH_CHAINS.with(|c| compare_paths(ix, a, b, &mut c.borrow_mut()))
}

fn sort_partial(ix: &Index, ids: &mut Vec<u32>, col: SortCol, desc: bool, rank: &[u32]) {
    let ranked = rank.len();
    let mut clean = Vec::with_capacity(ids.len());
    let mut changed = Vec::new();
    for &id in ids.iter() {
        if (id as usize) < ranked && !(col == SortCol::Path && ix.is_path_dirty(id)) {
            clean.push(id);
        } else {
            changed.push(id);
        }
    }

    // clean 全是老路径未变条目，其相对顺序与当前完整名次一致，直接沿旧有序视图收集。
    if clean.len() > 1 {
        let ord = if col == SortCol::Name { ix.ranked_name_order() } else { ix.ranked_path_order() };
        if let Some(ord) = ord.filter(|o| o.len() == ranked) {
            collect_ordered(&mut clean, ord);
        } else {
            let mut keyed: Vec<u64> = clean.par_iter().map(|&i| ((rank[i as usize] as u64) << 32) | i as u64).collect();
            keyed.par_sort_unstable();
            clean.clear();
            clean.extend(keyed.into_iter().map(|k| k as u32));
        }
    }

    if changed.len() > 1 {
        if col == SortCol::Name {
            changed.par_sort_unstable_by(|&a, &b| ix.folded_name(a).cmp(ix.folded_name(b)).then(a.cmp(&b)));
        } else if changed.len() >= 2048 {
            changed.par_sort_unstable_by(|&a, &b| compare_paths_tl(ix, a, b));
        } else {
            let mut ch = (Vec::new(), Vec::new());
            changed.sort_unstable_by(|&a, &b| compare_paths(ix, a, b, &mut ch));
        }
    }

    // 两个序列都已按同一比较器排序，线性归并。
    ids.clear();
    let mut ch = (Vec::new(), Vec::new());
    let (mut i, mut j) = (0, 0);
    while i < clean.len() && j < changed.len() {
        let ord = match col {
            SortCol::Name => ix.folded_name(clean[i]).cmp(ix.folded_name(changed[j])).then(clean[i].cmp(&changed[j])),
            SortCol::Path => compare_paths(ix, clean[i], changed[j], &mut ch),
            _ => unreachable!(),
        };
        if ord != std::cmp::Ordering::Greater {
            ids.push(clean[i]);
            i += 1;
        } else {
            ids.push(changed[j]);
            j += 1;
        }
    }
    ids.extend_from_slice(&clean[i..]);
    ids.extend_from_slice(&changed[j..]);
    if desc {
        ids.reverse();
    }
}

pub fn sort(ix: &Index, ids: &mut Vec<u32>, col: SortCol, desc: bool) {
    if matches!(col, SortCol::Name | SortCol::Path) && ids.len() > 1 {
        let rank = if col == SortCol::Name { &ix.rank_name } else { &ix.rank_path };
        let ranked = rank.len();
        let has_unranked = ranked < ix.len() && ids.iter().any(|&id| (id as usize) >= ranked);
        let has_dirty = col == SortCol::Path && ix.path_dirty_count() > 0 && ids.iter().any(|&id| ix.is_path_dirty(id));
        if has_unranked || has_dirty {
            sort_partial(ix, ids, col, desc, rank);
            return;
        }
        // 所有命中项都有有效且未失效的名次
        let order = if col == SortCol::Name { ix.name_order() } else { ix.path_order() };
        if let Some(order) = order.filter(|o| prefer_ordered_view(o.len(), ids.len())) {
            collect_ordered(ids, order);
        } else {
            let mut keyed: Vec<u64> = ids.par_iter().map(|&i| ((rank[i as usize] as u64) << 32) | i as u64).collect();
            keyed.par_sort_unstable();
            for (d, k) in ids.iter_mut().zip(keyed.iter()) {
                *d = *k as u32;
            }
        }
        if desc {
            ids.reverse();
        }
        return;
    }
    if ids.len() > 1 {
        if matches!(col, SortCol::Size | SortCol::Date) {
            let src = if col == SortCol::Size { &ix.size } else { &ix.mtime };
            let mut keyed: Vec<(u64, u32)> = ids.par_iter().map(|&i| (src[i as usize], i)).collect();
            keyed.par_sort_unstable();
            for (d, k) in ids.iter_mut().zip(keyed.iter()) {
                *d = k.1;
            }
        }
    }
    if desc {
        ids.reverse();
    }
}

#[inline]
fn sift_down_u64(h: &mut [u64], mut i: usize) {
    let n = h.len();
    loop {
        let l = i * 2 + 1;
        if l >= n {
            break;
        }
        let r = l + 1;
        let mut c = l;
        if r < n && h[r] > h[l] {
            c = r;
        }
        if h[i] >= h[c] {
            break;
        }
        h.swap(i, c);
        i = c;
    }
}

fn chunk_topk_u64<F: Fn(u32) -> u64>(ids: &[u32], k: usize, key: &F) -> Vec<u64> {
    if ids.len() <= k {
        return ids.iter().map(|&id| key(id)).collect();
    }
    let mut h: Vec<u64> = Vec::with_capacity(k);
    for &id in ids {
        let v = key(id);
        if h.len() < k {
            h.push(v);
            if h.len() == k {
                for i in (0..k / 2).rev() {
                    sift_down_u64(&mut h, i);
                }
            }
        } else if v < h[0] {
            h[0] = v;
            sift_down_u64(&mut h, 0);
        }
    }
    h
}

fn par_topk_u64<F, B>(ids: &mut [u32], m: usize, key: F, back: B)
where
    F: Fn(u32) -> u64 + Sync,
    B: Fn(u64) -> u32,
{
    let chunk_sz = (1usize << 16).max(m.saturating_mul(64));
    let mut all: Vec<u64> = ids.par_chunks(chunk_sz).map(|ch| chunk_topk_u64(ch, m, &key)).flatten_iter().collect();
    if all.len() > m {
        all.select_nth_unstable(m);
        all.truncate(m);
    }
    all.sort_unstable();
    for (dst, v) in ids[..m].iter_mut().zip(all.iter()) {
        *dst = back(*v);
    }
}

#[inline]
fn sift_down_cmp<C: Fn(u32, u32) -> std::cmp::Ordering>(h: &mut [u32], mut i: usize, cmp: &C) {
    let n = h.len();
    loop {
        let l = i * 2 + 1;
        if l >= n {
            break;
        }
        let r = l + 1;
        let mut c = l;
        if r < n && cmp(h[r], h[l]) == std::cmp::Ordering::Greater {
            c = r;
        }
        if cmp(h[i], h[c]) != std::cmp::Ordering::Less {
            break;
        }
        h.swap(i, c);
        i = c;
    }
}

fn chunk_topk_cmp<C: Fn(u32, u32) -> std::cmp::Ordering>(ids: &[u32], k: usize, cmp: &C) -> Vec<u32> {
    if ids.len() <= k {
        return ids.to_vec();
    }
    let mut h: Vec<u32> = Vec::with_capacity(k);
    for &id in ids {
        if h.len() < k {
            h.push(id);
            if h.len() == k {
                for i in (0..k / 2).rev() {
                    sift_down_cmp(&mut h, i, cmp);
                }
            }
        } else if cmp(id, h[0]) == std::cmp::Ordering::Less {
            h[0] = id;
            sift_down_cmp(&mut h, 0, cmp);
        }
    }
    h
}

fn par_topk_cmp<C: Fn(u32, u32) -> std::cmp::Ordering + Sync>(ids: &mut [u32], m: usize, cmp: C) {
    let chunk_sz = (1usize << 16).max(m.saturating_mul(64));
    let mut all: Vec<u32> = ids.par_chunks(chunk_sz).map(|ch| chunk_topk_cmp(ch, m, &cmp)).flatten_iter().collect();
    if all.len() > m {
        all.select_nth_unstable_by(m, |a, b| cmp(*a, *b));
        all.truncate(m);
    }
    all.sort_unstable_by(|a, b| cmp(*a, *b));
    ids[..m].copy_from_slice(&all[..m]);
}

/// 只排前 k 个前缀的部分排序：ids.len() 保持不变（精确总数），ids[..min(k, len)] 与 sort 结果逐元素相同。
/// 小窗口阈值内直接部分选择（走到 match 时必有 m == k < ids.len()）；超过阈值或 Path 有未排名/脏位项时回退完整 sort。
pub fn sort_top_k(ix: &Index, ids: &mut Vec<u32>, col: SortCol, desc: bool, k: usize) {
    if k == 0 {
        return;
    }
    let m = k.min(ids.len());
    const TOP_K_MAX: usize = 1024;
    if k > m || k > TOP_K_MAX || k.saturating_mul(32) > ids.len() || col == SortCol::None {
        sort(ix, ids, col, desc);
        return;
    }

    match col {
        SortCol::Name => {
            let rank = &ix.rank_name;
            let ranked = rank.len();
            let has_unranked = ranked < ix.len() && ids.iter().any(|&id| (id as usize) >= ranked);
            if !has_unranked {
                if !desc {
                    par_topk_u64(ids, m, |id| ((rank[id as usize] as u64) << 32) | id as u64, |x| x as u32);
                } else {
                    par_topk_u64(ids, m, |id| !(((rank[id as usize] as u64) << 32) | id as u64), |x| (!x) as u32);
                }
            } else {
                // sort_partial 的名称序严格为 (folded_name, id)；desc 的整体 reverse 等价于反向严格全序排序
                if !desc {
                    par_topk_cmp(ids, m, |a: u32, b: u32| ix.folded_name(a).cmp(ix.folded_name(b)).then(a.cmp(&b)));
                } else {
                    par_topk_cmp(ids, m, |a: u32, b: u32| ix.folded_name(b).cmp(ix.folded_name(a)).then(b.cmp(&a)));
                }
            }
        }
        SortCol::Path => {
            let rank = &ix.rank_path;
            let ranked = rank.len();
            let has_unranked = ranked < ix.len() && ids.iter().any(|&id| (id as usize) >= ranked);
            let has_dirty = ix.path_dirty_count() > 0 && ids.iter().any(|&id| ix.is_path_dirty(id));
            if has_unranked || has_dirty {
                sort(ix, ids, col, desc);
                return;
            }
            if !desc {
                par_topk_u64(ids, m, |id| ((rank[id as usize] as u64) << 32) | id as u64, |x| x as u32);
            } else {
                par_topk_u64(ids, m, |id| !(((rank[id as usize] as u64) << 32) | id as u64), |x| (!x) as u32);
            }
        }
        SortCol::Size | SortCol::Date => {
            let src = if col == SortCol::Size { &ix.size } else { &ix.mtime };
            if !desc {
                let cmp = |&a: &u32, &b: &u32| src[a as usize].cmp(&src[b as usize]).then(a.cmp(&b));
                ids.select_nth_unstable_by(m, cmp);
                ids[..m].sort_unstable_by(cmp);
            } else {
                let cmp = |&a: &u32, &b: &u32| src[b as usize].cmp(&src[a as usize]).then(b.cmp(&a));
                ids.select_nth_unstable_by(m, cmp);
                ids[..m].sort_unstable_by(cmp);
            }
        }
        SortCol::None => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob() {
        assert!(glob_match(b"*.psd", b"a.psd"));
        assert!(glob_match(b"a?c", b"abc"));
        assert!(!glob_match(b"a?c", b"abbc"));
        assert!(glob_match("*文件?.txt".as_bytes(), "我的文件1.txt".as_bytes()));
        assert!(glob_match("项?".as_bytes(), "项目".as_bytes()));
        assert!(glob_match(b"*", b""));
        assert!(!glob_match(b"*.rs", b"main.rsx"));
    }

    fn legacy_rank_sort(ix: &Index, ids: &mut Vec<u32>, col: SortCol, desc: bool) {
        let rank = if col == SortCol::Name { &ix.rank_name } else { &ix.rank_path };
        let rl = rank.len() as u32;
        let mut keyed: Vec<u64> = ids
            .iter()
            .map(|&i| {
                let r = if i < rl { rank[i as usize] } else { u32::MAX };
                ((r as u64) << 32) | i as u64
            })
            .collect();
        keyed.sort_unstable();
        let tail = keyed.partition_point(|&k| (k >> 32) as u32 != u32::MAX);
        for (d, k) in ids.iter_mut().zip(keyed.iter()) {
            *d = *k as u32;
        }
        ids[tail..].sort_unstable_by(|&a, &b| ix.folded_name(a).cmp(ix.folded_name(b)));
        if desc {
            ids.reverse();
        }
    }

    fn populated_index() -> Index {
        let mut ix = Index::new();
        let root = ix.push("C:", b"c:", None, NONE, F_DIR, 0, 0);
        let mut dirs = vec![root];
        for i in 0..16 {
            let name = format!("dir{i:02}");
            let parent = dirs[(i * 5 + 1) % dirs.len()];
            let id = ix.push(&name, &fold(&name), None, parent, F_DIR, 0, 0);
            dirs.push(id);
        }
        for i in 0..1024 {
            let name = format!("file{:04}-{}.txt", (i * 37) % 1024, i % 11);
            let parent = dirs[(i * 7 + 3) % dirs.len()];
            ix.push(&name, &fold(&name), None, parent, 0, i as u64, i as u64);
        }
        let (rn, rp) = ix.compute_ranks();
        ix.set_ranks(rn, rp);
        ix
    }

    #[test]
    fn ordered_view_matches_legacy_name_and_path_sort() {
        let ix = populated_index();
        assert!(ix.name_order().is_some());
        assert!(ix.path_order().is_some());
        let ids: Vec<u32> = (0..ix.len() as u32).filter(|i| i % 3 != 0).collect();
        assert!(prefer_ordered_view(ix.len(), ids.len()));
        for col in [SortCol::Name, SortCol::Path] {
            for desc in [false, true] {
                let mut expected = ids.clone();
                legacy_rank_sort(&ix, &mut expected, col, desc);
                let mut actual = ids.clone();
                sort(&ix, &mut actual, col, desc);
                assert_eq!(actual, expected, "有序视图结果不一致：{col:?} desc={desc}");
            }
        }
    }

    #[test]
    fn live_additions_match_rebuilt_ranks() {
        let mut ix = populated_index();
        let existing = ix.len() as u32;
        let mut added = Vec::new();
        for (parent, name) in [(0, "aaa-new.txt"), (2, "File0123-1.txt"), (1, "ZZZ"), (3, "file0123-1.txt")] {
            added.push(ix.push(name, &fold(name), None, parent, 0, 0, 0));
        }
        assert!(ix.name_order().is_none());
        assert!(ix.path_order().is_none());
        let (names, paths) = ix.compute_ranks();
        let existing_only: Vec<_> = (0..existing).rev().collect();
        let all: Vec<_> = (0..ix.len() as u32).rev().collect();
        let subset = vec![added[0], 19, added[1], 2, 0, added[2]];
        for ids in [existing_only, all, subset, added] {
            for (col, rank) in [(SortCol::Name, &names), (SortCol::Path, &paths)] {
                let mut expected = ids.clone();
                expected.sort_unstable_by_key(|&id| rank[id as usize]);
                for desc in [false, true] {
                    let mut actual = ids.clone();
                    sort(&ix, &mut actual, col, desc);
                    assert_eq!(actual, expected, "{col:?} desc={desc}");
                    expected.reverse();
                }
            }
        }
    }

    #[test]
    fn dirpath_matches_directory_part_without_filename() {
        let mut ix = Index::new();
        let root = ix.push("D:", b"d:", None, NONE, F_DIR, 0, 0);
        let work = ix.push("work", b"work", None, root, F_DIR, 0, 0);
        let src = ix.push("src", b"src", None, work, F_DIR, 0, 0);
        let f1 = ix.push("main.rs", b"main.rs", None, src, 0, 1, 1);
        let nm = ix.push("node_modules", b"node_modules", None, work, F_DIR, 0, 0);
        let f2 = ix.push("index.js", b"index.js", None, nm, 0, 1, 1);
        let keep_file = ix.push("node_modules使用指南.txt", &fold("node_modules使用指南.txt"), None, work, 0, 1, 1);
        let src_named_file = ix.push("src_backup.zip", b"src_backup.zip", None, work, 0, 1, 1);
        let sub = ix.push("sub", b"sub", None, src, F_DIR, 0, 0);
        let f3 = ix.push("deep.txt", b"deep.txt", None, sub, 0, 1, 1);

        let run = |text: &str| -> Vec<u32> {
            let q = Query::parse(text, false).unwrap();
            let mut out = search(&ix, &q, &|| false).unwrap();
            out.sort_unstable();
            out
        };
        let sorted = |mut v: Vec<u32>| { v.sort_unstable(); v };

        assert_eq!(run("dirpath:src"), sorted(vec![src, f1, sub, f3]),
            "dirpath 对目录自身和子文件都按目录路径匹配，但不含文件名");
        assert!(!run("dirpath:src").contains(&src_named_file), "文件名含 src 的 zip 不应被 dirpath 命中");

        assert_eq!(run("dirpath:\\src\\"), sorted(vec![src, f1, sub, f3]),
            "带反斜杠的目录段只匹配完整一级目录名 src");
        assert!(!run("dirpath:node_modules").contains(&keep_file), "文件名含排除词但所在目录不含时不得误伤");

        assert_eq!(run("!dirpath:node_modules"), sorted(vec![root, work, src, f1, keep_file, src_named_file, sub, f3]),
            "!dirpath 应同时排除目录自身及其所有子文件，保留文件名含该词的正常文件");
        assert_eq!(run("dirpath:node_modules"), sorted(vec![nm, f2]), "目录自身和子文件都匹配");

        assert!(Query::is_blank("dirpath:"), "空参数应视为空查询");
        assert!(Query::is_blank("dirpath:   "), "空白参数应视为空查询");
        assert!(!Query::is_blank("dirpath:src"));
        assert!(!Query::is_blank("!dirpath:src"));

        let q = Query::parse("dirpath:src", false).unwrap();
        assert!(q.terms[0].path && q.terms[0].dir_path && !q.terms[0].py && !q.terms[0].neg);
    }

    #[test]
    fn path_sort_before_ranking_uses_parent_then_name() {
        let mut ix = Index::new();
        let root = ix.push("C:", b"c:", None, NONE, F_DIR, 0, 0);
        let dir = ix.push("dir", b"dir", None, root, F_DIR, 0, 0);
        let first = ix.push("z", b"z", None, root, 0, 0, 0);
        let last = ix.push("a", b"a", None, dir, 0, 0, 0);
        let mut ids = vec![last, first, dir, root];
        sort(&ix, &mut ids, SortCol::Path, false);
        assert_eq!(ids, [root, dir, first, last]);
    }

    #[test]
    fn ordered_view_is_reserved_for_large_result_sets() {
        assert!(!prefer_ordered_view(1_000_000, 1_000));
        assert!(prefer_ordered_view(1_000_000, 100_000));
        assert!(!prefer_ordered_view(1_000_000, 1));
    }

    #[test]
    fn test_and_test_cand_have_identical_filter_semantics() {
        let ix = populated_index();
        let texts = [
            "file:", "folder:", "file: size:>10", "ext:txt;rs", "ext:png;jpg", "dm:today", "dm:>2020-01-01",
            "dm:<2020-01-01 dm:week", "a b", "!a", "!tmp a", "dir00\\ file", "path:dir", "*.txt", "a?c", "xmwj",
            "size:1..50 dm:today", "file: folder:", "regex:^file", "!a|b",
            "dirpath:dir", "dirpath:\\dir0", "!dirpath:dir00", "dirpath:dir*0", "regex:dirpath:^c:", "file dirpath:dir",
        ];
        for text in texts {
            for pinyin in [false, true] {
                let q = Query::parse(text, pinyin).unwrap();
                let mut pc1 = PathCache::new();
                let mut pc2 = PathCache::new();
                for id in 0..ix.len() as u32 {
                    for skip in std::iter::once(usize::MAX).chain((0..q.terms.len()).map(|k| k as usize)) {
                        assert_eq!(
                            test(&ix, &q, id, skip, &mut pc1),
                            test_cand(&ix, &q, id, skip, &mut pc2),
                            "test 与 test_cand 不一致: q={text:?} id={id} skip={skip}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn glob_and_or_drivers_match_scalar_reference() {
        assert_eq!(longest_literal(b"*.rs"), b".rs");
        assert_eq!(longest_literal(b"*report*"), b"report");
        assert_eq!(longest_literal(b"report*2024"), b"report");
        assert_eq!(longest_literal(b"a*b?cdef"), b"cdef");
        assert_eq!(longest_literal(b"*?*"), b"");

        // 固定种子丰富语料：中文名、拼音、近似后缀、目录与墓碑
        let mut ix = Index::new();
        let r = ix.push("R:", b"r:", None, NONE, F_DIR, 0, 1);
        let d1 = ix.push("Work Dir", b"work dir", None, r, F_DIR, 0, 1);
        let d2 = ix.push("中文目录", "中文目录".as_bytes(), Some(b"zwm l".as_slice()), r, F_DIR, 0, 1);
        let pools = [
            ("report_2024.txt", b"report_2024.txt" as &[u8], None),
            ("report_final_2024", b"report_final_2024", None),
            ("xreport_2024", b"xreport_2024", None),
            ("report_2024.txt.bak", b"report_2024.txt.bak", None),
            ("abc", b"abc", None),
            ("a1c", b"a1c", None),
            ("a中c", "a中c".as_bytes(), Some("azc".as_bytes())),
            ("项目文件A.txt", "项目文件A.txt".as_bytes(), Some(b"xmwja.txt")),
            ("项目文档.rs", "项目文档.rs".as_bytes(), Some(b"xmw d.rs")),
            ("README.md", b"readme.md", None),
            ("Cargo.toml", b"cargo.toml", None),
            ("a*b", b"a*b", None),
        ];
        let mut seed = 42u64;
        let mut rnd = |n: usize| { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1); ((seed >> 33) as usize) % n };
        for i in 0..600 {
            let (nm, _fb, py) = pools[rnd(pools.len())];
            let p = if rnd(2) == 0 { d1 } else { d2 };
            let name = format!("{}_{}", nm, i);
            let f = fold(&name);
            let py_s = py.map(|b| b.to_vec());
            ix.push_nomap(&name, &f, py_s.as_deref(), p, if i % 7 == 0 { F_DIR } else { 0 }, (i * 37) as u64, 1000 + (i % 9) as u64);
        }
        // 精确的 3 字符整串样本（测 a?c 整串语义）和非整串干扰样本
        ix.push_nomap("abc", b"abc", None, r, 0, 1, 1);
        ix.push_nomap("a中c", "a中c".as_bytes(), Some(b"azc"), r, 0, 1, 1);
        ix.push_nomap("a中cc", "a中cc".as_bytes(), Some(b"azcc"), r, 0, 1, 1);
        let del_id = ix.push_nomap("deleted_report_2024.rs", b"deleted_report_2024.rs", None, r, 0, 1, 1);
        ix.mark_deleted(del_id);

        let scalar_ref = |q: &Query| -> Vec<u32> {
            let mut pc = PathCache::new();
            (0..ix.len() as u32).filter(|&id| test(&ix, q, id, usize::MAX, &mut pc)).collect()
        };

        let curated = [
            "*.rs", "*.txt", "*.psd", "*report*", "report*2024", "report*.txt", "a?c", "a?*c", "*中?", "*中文*",
            "?", "*", "**", "a*b?c", "readme|report", "*.rs|*.txt", "report|*.psd", "a|*.rs", "!*.rs", "!readme|report",
            "readme|report config", "*.rs config", "*_2024.txt", "report*2024 file:", "folder: *.rs", "xmwj|abc",
            "work\\ *.rs", "under:R:\\Work *.rs", "path:work *.rs", "!x *.rs", "dm:>2020-01-01 *.txt", "size:>10 *.rs",
        ];
        for text in curated {
            for py in [false, true] {
                let q = Query::parse(text, py).unwrap();
                let got = search(&ix, &q, &|| false).unwrap();
                let want = scalar_ref(&q);
                assert_eq!(got, want, "curated 驱动不匹配 text={text:?} py={py}");
                assert!(got.windows(2).all(|w| w[0] < w[1]), "结果必须严格递增无重复");
                assert_eq!(search(&ix, &q, &|| true), None, "取消应立即返回 None");
            }
        }

        // 随机通配符/或组合模糊测试
        let pieces = ["a", "b", "c", "report", "2024", "rs", "中", "文", "xmw", ".txt", "*", "?", "|", "!", "readme"];
        let mut rng_s = 987_654u64;
        let mut rn = |n: usize| { rng_s = rng_s.wrapping_mul(6364136223846793005).wrapping_add(1); ((rng_s >> 33) as usize) % n };
        for _ in 0..800 {
            let mut text = String::new();
            if rn(4) == 0 { text.push_str("!"); }
            let terms = 1 + rn(3);
            for t in 0..terms {
                if t > 0 { text.push(' '); }
                let parts = 1 + rn(4);
                for p in 0..parts {
                    if p > 0 && rn(3) == 0 { text.push_str(&["*", "?"][rn(2)]); }
                    text.push_str(pieces[rn(pieces.len())]);
                }
            }
            for py in [false, true] {
                let Ok(q) = Query::parse(&text, py) else { continue };
                let got = search(&ix, &q, &|| false).unwrap();
                let want = scalar_ref(&q);
                assert_eq!(got, want, "随机驱动不匹配 text={text:?} py={py}");
            }
        }
    }

    #[test]
    fn path_cache_full_matches_legacy_string_builder_for_every_entry() {
        fn legacy_dir_path(ix: &Index, d: u32, dirs: &mut std::collections::HashMap<u32, Vec<u8>>) -> Vec<u8> {
            if !dirs.contains_key(&d) {
                let mut chain = Vec::new();
                let mut x = d;
                while x != NONE && !dirs.contains_key(&x) && chain.len() < 4096 {
                    chain.push(x);
                    x = ix.parent[x as usize];
                }
                let mut base: Vec<u8> = if x == NONE { Vec::new() } else { dirs.get(&x).cloned().unwrap_or_default() };
                for &c in chain.iter().rev() {
                    if !base.is_empty() {
                        base.push(b'\\');
                    }
                    base.extend_from_slice(ix.folded_name(c));
                    dirs.insert(c, base.clone());
                }
            }
            dirs.get(&d).cloned().unwrap_or_default()
        }
        fn legacy_full(ix: &Index, id: u32, dirs: &mut std::collections::HashMap<u32, Vec<u8>>) -> Vec<u8> {
            let p = ix.parent[id as usize];
            if p == NONE {
                let mut v = ix.folded_name(id).to_vec();
                v.push(b'\\');
                v
            } else {
                let mut v = legacy_dir_path(ix, p, dirs);
                v.push(b'\\');
                v.extend_from_slice(ix.folded_name(id));
                v
            }
        }

        let mut ix = Index::new();
        let r1 = ix.push("C:", b"c:", None, NONE, F_DIR, 0, 0);
        let r2 = ix.push("D:\\Work", b"d:\\work", None, NONE, F_DIR, 0, 0);
        let empty_root = ix.push("", b"", None, NONE, F_DIR, 0, 0);
        let d1 = ix.push("My Docs", b"my docs", None, r1, F_DIR, 0, 0);
        let d2 = ix.push("中文 目录!", "中文 目录!".as_bytes(), None, d1, F_DIR, 0, 0);
        let not_dir_parent = ix.push("plain.txt", b"plain.txt", None, d1, 0, 5, 5);
        ix.push("a.txt", b"a.txt", None, d1, 0, 1, 1);
        ix.push("子 项.rs", "子 项.rs".as_bytes(), None, d2, 0, 2, 2);
        ix.push("under-non-dir.bin", b"under-non-dir.bin", None, not_dir_parent, 0, 3, 3);
        ix.push("in-r2.log", b"in-r2.log", None, r2, 0, 4, 4);
        let e1 = ix.push("e1", b"e1", None, empty_root, F_DIR, 0, 0);
        ix.push("e2", b"e2", None, e1, 0, 6, 6);
        ix.mark_deleted(d1);

        let mut pc = PathCache::new();
        let mut dirs = std::collections::HashMap::new();
        for id in 0..ix.len() as u32 {
            assert_eq!(pc.full(&ix, id).to_vec(), legacy_full(&ix, id, &mut dirs), "full 字节不等 id={id}");
        }
        for id in 0..ix.len() as u32 {
            let mut pc_cold = PathCache::new();
            assert_eq!(pc_cold.full(&ix, id).to_vec(), legacy_full(&ix, id, &mut dirs), "冷缓存 full 字节不等 id={id}");
        }
    }

    #[test]
    fn path_cache_grows_rehashes_and_handles_deep_or_nondir_parents() {
        fn ref_parent(ix: &Index, p: u32) -> Vec<u8> {
            let mut chain = Vec::new();
            let mut x = p;
            while x != NONE && chain.len() < 4096 {
                chain.push(x);
                x = ix.parent[x as usize];
            }
            let mut out = Vec::new();
            for &node in chain.iter().rev() {
                if !out.is_empty() {
                    out.push(b'\\');
                }
                out.extend_from_slice(ix.folded_name(node));
            }
            out
        }
        fn ref_full(ix: &Index, id: u32) -> Vec<u8> {
            let p = ix.parent[id as usize];
            if p == NONE {
                let mut v = ix.folded_name(id).to_vec();
                v.push(b'\\');
                return v;
            }
            let mut v = ref_parent(ix, p);
            v.push(b'\\');
            v.extend_from_slice(ix.folded_name(id));
            v
        }

        let mut ix = Index::new();
        let r = ix.push("C:", b"c:", None, NONE, F_DIR, 0, 0);
        let mut parent_pool = vec![r];
        let mut sample_children = Vec::new();
        for d in 0..20_000u32 {
            let name = format!("目录{d}");
            let p = parent_pool[(d as usize * 7919) % parent_pool.len()];
            let is_dir = d % 5 != 4; // 故意混入非目录父项，覆盖统一 parent_span 分支
            let fl = if is_dir { F_DIR } else { 0 };
            let pd = ix.push_nomap(&name, &fold(&name), None, p, fl, 0, 0);
            parent_pool.push(pd);
            for c in 0..3 {
                let cn = format!("f{d}_{c}.txt");
                let cid = ix.push_nomap(&cn, &fold(&cn), None, pd, 0, 1, 1);
                if c == 0 {
                    sample_children.push(cid);
                }
            }
        }
        // 超深链（> 4096 层）验证与预建表一致的截断行为
        let mut cur = r;
        let mut deep = Vec::new();
        for d in 0..4200u32 {
            let name = format!("d{d}");
            cur = ix.push_nomap(&name, &fold(&name), None, cur, F_DIR, 0, 0);
            if d % 25 == 0 || d > 4180 {
                deep.push(cur);
            }
        }
        let top_root = ix.push_nomap("rootless.txt", b"rootless.txt", None, NONE, 0, 1, 1);
        sample_children.push(top_root);
        for d in deep {
            let cn = format!("leaf{d}.rs");
            sample_children.push(ix.push_nomap(&cn, &fold(&cn), None, d, 0, 1, 1));
        }

        // 伪随机顺序访问所有子项，迫使哈希表多次 grow 并重哈希早期条目，同时验证早期槽位重哈希后仍命中正确区间
        let mut order = sample_children.clone();
        let mut seed = 12345u64;
        for i in (1..order.len()).rev() {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let j = (seed >> 33) as usize % (i + 1);
            order.swap(i, j);
        }
        let mut pc = PathCache::new();
        for &id in &order {
            assert_eq!(pc.full(&ix, id), ref_full(&ix, id).as_slice(), "路径缓存字节不等 id={id}");
        }
        // 二次遍历全部走缓存命中分支
        for &id in &sample_children {
            assert_eq!(pc.full(&ix, id), ref_full(&ix, id).as_slice(), "二次命中字节不等 id={id}");
        }
    }

    #[test]
    fn sort_top_k_matches_full_sort_across_states_columns_and_windows() {
        let mut ix = Index::new();
        let root = ix.push("C:", b"c:", None, NONE, F_DIR, 0, 0);
        let mut dirs = Vec::new();
        for d in 0..300u32 {
            let name = format!("dir{d}");
            dirs.push(ix.push_nomap(&name, &fold(&name), None, root, F_DIR, 0, 0));
        }
        let pool = ["alpha", "Alpha", "ALPHA", "a-b", "a.b", "readme", "README", "项目", "项目文件", "0", "zzz", "a"];
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut rnd = |n: usize| -> usize {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as usize) % n
        };
        for i in 0..36_000u32 {
            let base = pool[rnd(pool.len())];
            let name = if i % 3 == 0 { base.to_string() } else { format!("{base}{}", i % 29) };
            let f = fold(&name);
            let p = dirs[rnd(dirs.len())];
            let fl = if i % 9 == 0 { F_DIR } else { 0 };
            let sz = [0u64, 0, 0, 1, 5, 5, 20][rnd(7)];
            let mt = [100u64, 100, 200][rnd(3)];
            ix.push_nomap(&name, &f, None, p, fl, sz, mt);
        }
        let (rn, rp) = ix.compute_ranks();
        ix.set_ranks(rn, rp);

        let ks = [0usize, 1, 2, 20, 150, 200, 1023, 1024, 1025, 4096, usize::MAX];
        let cols = [SortCol::Name, SortCol::Path, SortCol::Size, SortCol::Date, SortCol::None];
        let mut seed2 = 999u64;
        let mut next_rnd = |n: usize| -> usize {
            seed2 = seed2.wrapping_mul(6364136223846793005).wrapping_add(11);
            ((seed2 >> 33) as usize) % n
        };

        let mut check = |ix: &Index, state: &str| {
            let alive_ids: Vec<u32> = (0..ix.len() as u32).filter(|&i| !ix.is_deleted(i)).collect();
            let mut shuffled = alive_ids.clone();
            for i in (1..shuffled.len()).rev() {
                let j = next_rnd(i + 1);
                shuffled.swap(i, j);
            }
            let sub5000: Vec<u32> = shuffled.iter().copied().take(5000).collect();
            let q_alpha = Query::parse("alpha", false).unwrap();
            let q_readme = Query::parse("readme", false).unwrap();
            let q_path = Query::parse("path:a", false).unwrap();
            let tiny17 = shuffled.iter().copied().take(17).collect();
            let variants = vec![
                ("rev", alive_ids.iter().rev().copied().collect::<Vec<_>>()),
                ("shuffled", shuffled),
                ("sub5000", sub5000),
                ("search_alpha", search(ix, &q_alpha, &|| false).unwrap()),
                ("search_readme", search(ix, &q_readme, &|| false).unwrap()),
                ("search_path", search(ix, &q_path, &|| false).unwrap()),
                ("tiny17", tiny17),
                ("empty", Vec::new()),
            ];
            for (vname, v) in variants {
                for col in cols {
                    for desc in [false, true] {
                        let mut expected = v.clone();
                        sort(ix, &mut expected, col, desc);
                        for &k in &ks {
                            let mut got = v.clone();
                            sort_top_k(ix, &mut got, col, desc, k);
                            assert_eq!(got.len(), expected.len(), "len 改变 {state} {vname} {col:?} desc={desc} k={k}");
                            let m = k.min(got.len());
                            assert_eq!(&got[..m], &expected[..m], "前缀不等 {state} {vname} {col:?} desc={desc} k={k}");
                        }
                    }
                }
            }
        };

        check(&ix, "clean");

        // 未排名新增项：高 ID 超出 rank_name 长度，含与查询匹配的同名前缀
        for i in 0..3_000u32 {
            let name = if i % 2 == 0 { format!("alpha_{i}") } else { format!("readme_{i}") };
            let p = dirs[(i as usize) % dirs.len()];
            ix.push(&name, &fold(&name), None, p, 0, (i % 5) as u64, 100 + (i % 2) as u64);
        }
        assert!(ix.rank_name.len() < ix.len());
        check(&ix, "unranked");

        // 目录改名移动产生 path_dirty：覆盖 Path 脏位回退分支
        let new_dir = ix.push("moved_target", b"moved_target", None, root, F_DIR, 0, 0);
        ix.repoint_children(dirs[0], new_dir);
        assert!(ix.path_dirty_count() > 0);
        check(&ix, "path_dirty");
    }

    #[test]
    fn partial_sort_matches_fresh_ranks_under_random_live_mutations() {
        use crate::engine::{apply, preload};
        use crate::util::fold;
        use crate::watch::{Ev, Info};
        use std::collections::HashSet;
        use std::sync::Arc;

        let names = [
            "a", "A", "a-b", "a b", "a.b", "My", "My Docs", "my docs!", "0", "00", "d1", "d10", "d2",
            "z", "中", "中文目录", "中文 空格", "!x", "readme", "file",
        ];
        let mut seed = 0x8877_6655_4433_2211u64;
        let mut rnd = |n: usize| -> usize {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as usize) % n
        };

        for trial in 0..4 {
            let cfg = crate::config::Config::default();
            let mut ix = Index::new();
            let roots = ["R:", "S:"];
            let mut root_ids = Vec::new();
            for r in roots {
                root_ids.push(ix.push(r, &fold(r), None, NONE, F_DIR, 0, 0));
            }
            // 建初始树：同级折叠名唯一（贴近真实 NTFS），名字覆盖易引发路径序分歧的前缀组合
            let mut used: HashSet<(u32, Vec<u8>)> = HashSet::new();
            for r in root_ids.iter() {
                used.insert((NONE, fold(&ix.name(*r))));
            }
            let mut dirs = root_ids.clone();
            for _ in 0..80 {
                let p = dirs[rnd(dirs.len())];
                let base = names[rnd(names.len())];
                let mut name = base.to_string();
                let mut k = 1usize;
                while used.contains(&(p, fold(&name))) {
                    name = format!("{base}_{k}");
                    k += 1;
                }
                let f = fold(&name);
                used.insert((p, f.clone()));
                let id = ix.push(&name, &f, None, p, F_DIR, 0, 0);
                dirs.push(id);
            }
            let mut all_dirs = dirs.clone();
            for _ in 0..500 {
                let p = all_dirs[rnd(all_dirs.len())];
                let base = names[rnd(names.len())];
                let mut name = base.to_string();
                let mut k = 1usize;
                while used.contains(&(p, fold(&name))) {
                    name = format!("{base}{k}.txt");
                    k += 1;
                }
                let f = fold(&name);
                used.insert((p, f.clone()));
                ix.push(&name, &f, None, p, 0, (rnd(50) as u64) * 100, 1000 + rnd(10) as u64);
            }
            let (rn, rp) = ix.compute_ranks();
            ix.set_ranks(rn, rp);

            let rel_of = |ix: &Index, id: u32, root_str: &str| -> String {
                let fp = ix.full_path(id);
                fp.strip_prefix(&format!("{root_str}\\")).unwrap_or(&fp).to_string()
            };
            let root_str_of = |ix: &Index, id: u32| -> &'static str {
                let mut x = id;
                loop {
                    let p = ix.parent[x as usize];
                    if p == NONE {
                        return if x == root_ids[0] { "R:" } else { "S:" };
                    }
                    x = p;
                }
            };
            let info_for = |is_dir: bool, sz: u64| -> Option<Info> {
                Some(Info { attr: if is_dir { 0x10 } else { 0x80 }, tag: 0, size: sz, mtime: 5000 })
            };

            for step in 0..10 {
                let mut evs: Vec<Ev> = Vec::new();
                for _ in 0..(1 + rnd(5)) {
                    let kind = rnd(6);
                    match kind {
                        0 | 1 => {
                            // 新增文件或目录到随机存在的目录下
                            let p = all_dirs[rnd(all_dirs.len())];
                            if ix.is_deleted(p) { continue; }
                            let rs = root_str_of(&ix, p);
                            let dir_rel = rel_of(&ix, p, rs);
                            let dir_rel = dir_rel.trim_end_matches('\\').to_string();
                            let is_dir = kind == 1;
                            let mut name = format!("live_{}_{}", rnd(1_000_000), rnd(1000));
                            let mut k = 0usize;
                            let pf = fold(&name);
                            while ix.lookup(p, &pf).is_some() {
                                k += 1;
                                name = format!("live_{k}_{}.txt", rnd(100_000));
                            }
                            let rel = if dir_rel.is_empty() { name.clone() } else { format!("{dir_rel}\\{name}") };
                            evs.push(Ev::Add { root: Arc::from(rs), rel, info: info_for(is_dir, (rnd(100) as u64) * 512) });
                        }
                        2 => {
                            // 删除随机非根条目（含目录子树级联）
                            let cand: Vec<u32> = (0..ix.len() as u32).filter(|&i| ix.parent[i as usize] != NONE && !ix.is_deleted(i)).collect();
                            if cand.is_empty() { continue; }
                            let id = cand[rnd(cand.len())];
                            let rs = root_str_of(&ix, id);
                            evs.push(Ev::Del { root: Arc::from(rs), rel: rel_of(&ix, id, rs) });
                        }
                        3 | 4 => {
                            // 改名或移动到同根另一目录（含覆盖同名目标与跨前缀移动）
                            let cand: Vec<u32> = (0..ix.len() as u32).filter(|&i| ix.parent[i as usize] != NONE && !ix.is_deleted(i)).collect();
                            if cand.is_empty() { continue; }
                            let id = cand[rnd(cand.len())];
                            let is_dir = ix.is_dir(id);
                            let rs = root_str_of(&ix, id);
                            let old_rel = rel_of(&ix, id, rs);
                            // NTFS 禁止把目录移入自身或自身子树，候选父目录必须排除这些位置
                            let in_moved_subtree = |ix: &Index, mut d: u32, moving: u32| -> bool {
                                loop {
                                    if d == moving {
                                        return true;
                                    }
                                    let p = ix.parent[d as usize];
                                    if p == NONE {
                                        return false;
                                    }
                                    d = p;
                                }
                            };
                            let alive_dirs: Vec<u32> = all_dirs.iter().copied()
                                .filter(|&d| !ix.is_deleted(d) && root_str_of(&ix, d) == rs && !(is_dir && in_moved_subtree(&ix, d, id)))
                                .collect();
                            let np_id = if alive_dirs.is_empty() { ix.lookup(NONE, &fold(rs)).unwrap() } else { alive_dirs[rnd(alive_dirs.len())] };
                            let np_rel_full = ix.full_path(np_id);
                            let np_rel = np_rel_full.strip_prefix(&format!("{rs}\\")).unwrap_or("").to_string();
                            let np_rel = np_rel.trim_end_matches('\\').to_string();
                            let new_name = format!("mv_{}_{}.{}", step, rnd(1_000_000), if is_dir { "dir" } else { "txt" });
                            let new_rel = if np_rel.is_empty() { new_name } else { format!("{np_rel}\\{new_name}") };
                            if new_rel == old_rel { continue; }
                            evs.push(Ev::Ren { root: Arc::from(rs), old: old_rel, new: new_rel, info: info_for(is_dir, 777) });
                        }
                        _ => {
                            // 修改属性（不改路径）
                            let cand: Vec<u32> = (0..ix.len() as u32).filter(|&i| ix.parent[i as usize] != NONE && !ix.is_deleted(i)).collect();
                            if cand.is_empty() { continue; }
                            let id = cand[rnd(cand.len())];
                            let rs = root_str_of(&ix, id);
                            evs.push(Ev::Mod { root: Arc::from(rs), rel: rel_of(&ix, id, rs), info: info_for(ix.is_dir(id), rnd(100_000) as u64) });
                        }
                    }
                }
                let prepared = preload(&ix, &evs, &cfg);
                apply(&mut ix, &evs, &cfg, prepared);

                // 新加入的目录也可能后续被选中移动：把当前仍存活的目录补进候选目录池并去重
                for i in 0..ix.len() as u32 {
                    if ix.is_dir(i as u32) && !ix.is_deleted(i as u32) && !all_dirs.contains(&(i as u32)) {
                        all_dirs.push(i as u32);
                    }
                }

                // 真值：当前索引全新 compute_ranks 的名次
                let (grn, grp) = ix.compute_ranks();
                let alive_ids: Vec<u32> = (0..ix.len() as u32).filter(|&i| !ix.is_deleted(i)).collect();
                let mut subsets: Vec<Vec<u32>> = vec![alive_ids.clone(), Vec::new(), vec![alive_ids[0]]];
                subsets.push(search(&ix, &Query::parse("txt", false).unwrap(), &|| false).unwrap());
                subsets.push(search(&ix, &Query::parse("file", false).unwrap(), &|| false).unwrap());
                subsets.push((0..alive_ids.len()).step_by(3).map(|i| alive_ids[i]).collect());
                subsets.push((0..alive_ids.len()).step_by(7).map(|i| alive_ids[i]).collect());

                for (col, keys) in [(SortCol::Name, &grn), (SortCol::Path, &grp)] {
                    for sub in &subsets {
                        for desc in [false, true] {
                            let mut expected = sub.clone();
                            expected.sort_unstable_by_key(|&i| keys[i as usize]);
                            if col == SortCol::Path {
                                let mut ch = (Vec::new(), Vec::new());
                                for w in expected.windows(2) {
                                    if compare_paths(&ix, w[0], w[1], &mut ch) == std::cmp::Ordering::Greater {
                                        let tail = |p: String| -> String {
                                            p.chars().rev().take(90).collect::<String>().chars().rev().collect()
                                        };
                                        panic!("compare_paths 与 rank_path 不一致: a={} (..{}) b={} (..{})",
                                            w[0], tail(ix.full_path(w[0])), w[1], tail(ix.full_path(w[1])));
                                    }
                                }
                            }
                            if desc { expected.reverse(); }
                            let mut actual = sub.clone();
                            sort(&ix, &mut actual, col, desc);
                            assert_eq!(actual, expected, "trial={trial} step={step} {col:?} desc={desc} n={} dirty={} unranked={}", sub.len(), ix.path_dirty_count(), ix.unranked());
                        }
                    }
                }
            }

            // 安装一次全新名次后，脏位必须清零且走有序视图路径仍一致
            let (rn, rp) = ix.compute_ranks();
            ix.set_ranks(rn, rp);
            assert_eq!(ix.path_dirty_count(), 0);
            let mut ids: Vec<u32> = (0..ix.len() as u32).filter(|&i| !ix.is_deleted(i)).collect();
            let expected = ids.clone();
            sort(&ix, &mut ids, SortCol::Path, false);
            let mut by_rank = expected.clone();
            by_rank.sort_unstable_by_key(|&i| ix.rank_path[i as usize]);
            assert_eq!(ids, by_rank);
        }
    }
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn size_ranges() {
        let q = Query::parse("size:>10kb", false).unwrap();
        assert_eq!((q.min_size, q.max_size), (Some(10 * 1024 + 1), None));
        let q = Query::parse("size:<=1mb", false).unwrap();
        assert_eq!((q.min_size, q.max_size), (None, Some(1 << 20)));
        let q = Query::parse("size:1kb..2kb", false).unwrap();
        assert_eq!((q.min_size, q.max_size), (Some(1024), Some(2048)));
        let q = Query::parse("size:100", false).unwrap();
        assert_eq!((q.min_size, q.max_size), (Some(100), Some(100)));
        assert!(Query::parse("size:>abc", false).is_err());
    }

    #[test]
    fn terms() {
        let q = Query::parse(r#"abc "x y" !tmp a|b work\ ext:png;JPG file:"#, true).unwrap();
        assert!(q.files_only);
        assert_eq!(q.exts.as_ref().unwrap(), &vec![b"png".to_vec(), b"jpg".to_vec()]);
        assert_eq!(q.terms.len(), 5);
        assert!(q.terms.last().unwrap().path, "路径条件排在最后");
        assert!(q.terms.iter().any(|t| t.neg));
        assert!(q.terms.iter().any(|t| t.alts.len() == 2));
        assert!(Query::parse("dm:today dm:2026-01..2026-06", false).is_ok());
        assert!(Query::parse("regex:(", false).is_err());
    }

    #[test]
    fn under_prefix() {
        // 路径里的 | * ? 空格都当字面量
        let q = Query::parse(r#"under:C:\a|b* "under:C:\My Docs" !under:D:\skip"#, true).unwrap();
        assert_eq!(q.terms.len(), 3);
        let needle = |t: &Term| match &t.alts[0] {
            Pat::Sub(f) => f.needle().to_vec(),
            _ => panic!("under: 应该解析成普通子串匹配"),
        };
        assert_eq!(needle(&q.terms[0]), b"c:\\a|b*\\".to_vec());
        assert_eq!(needle(&q.terms[1]), b"c:\\my docs\\".to_vec());
        assert_eq!(needle(&q.terms[2]), b"d:\\skip\\".to_vec());
        assert!(q.terms[2].neg);
        assert!(q.terms.iter().all(|t| t.path && t.alts.len() == 1));
        // 尾部反斜杠可有可无，盘符根也行
        let q = Query::parse(r"under:D:\", false).unwrap();
        assert_eq!(needle(&q.terms[0]), b"d:\\".to_vec());
    }

    #[test]
    fn under_filters() {
        use crate::index::{F_DIR, Index, NONE};
        let mut ix = Index::new();
        let root = ix.push("C:", b"c:", None, NONE, F_DIR, 0, 0);
        let a = ix.push("Alpha", b"alpha", None, root, F_DIR, 0, 0);
        let b = ix.push("Beta", b"beta", None, root, F_DIR, 0, 0);
        ix.push("a.txt", b"a.txt", None, a, 0, 10, 0);
        ix.push("b.txt", b"b.txt", None, b, 0, 20, 0);
        ix.rebuild_map();
        let q = Query::parse(r"under:C:\Alpha", false).unwrap();
        let ids = search(&ix, &q, &|| false).unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(ix.name(ids[0]), "a.txt");
        // 通配符不参与解释：C:\Al* 不是前缀匹配
        let q = Query::parse(r"under:C:\Al*", false).unwrap();
        assert!(search(&ix, &q, &|| false).unwrap().is_empty());
    }

    #[test]
    fn dir_query_for_search_box() {
        // 不带空格：不加引号，末尾留一个空格
        assert_eq!(dir_query(r"D:\Work\"), "under:D:\\Work ");
        // 含空格：整体加引号，仍是一个词
        assert_eq!(dir_query(r"C:\My Docs"), "\"under:C:\\My Docs\" ");
        // 末尾的空格让后续输入的关键词是独立的词
        let q = Query::parse(&format!("{}png", dir_query(r"C:\My Docs")), false).unwrap();
        assert_eq!(q.terms.len(), 2);
        match &q.terms.iter().find(|t| t.path).unwrap().alts[0] {
            Pat::Sub(f) => assert_eq!(f.needle(), b"c:\\my docs\\"),
            _ => panic!("under: 应该解析成普通子串匹配"),
        }
        // 少了这个空格就会粘成一个词（之前搜不出来的原因）
        let q = Query::parse("\"under:C:\\My Docs\"png", false).unwrap();
        assert_eq!(q.terms.len(), 1);
        assert!(q.terms[0].path);
    }

    #[test]
    fn is_blank_matches_parse_match_all_differential() {
        let curated = [
            "", "  \t ", "\"\"", "path:", "PATH:", "regex:", "regex:path:", "path:regex:", "regex:regex:",
            "under:", "under:\\\\", "under://", "!under:", "size:..", "dm:..", "datemodified:..", "!size:..", "!dm:..",
            "file:", "files:", "folder:", "dir:", "folders:", "ext:", "ext:;", "ext:png",
            "size:1kb", "size:>abc", "dm:today", "dm:bad", "datemodified:2026-01", "regex:(", "regex:a",
            "under:C:\\", "path:abc", "*", "!", "!!", "\"path:\"", "\"under: \"", "size:.. file:", "size:.. path:",
            "dm:today dm:..", "size:10mb size:..", "size:10mb size:abc", "dm:today dm:bad", "size:.. size:5", "dm:.. dm:week",
        ];
        for text in curated {
            for py in [false, true] {
                let expected = Query::parse(text, py).is_ok_and(|q| q.is_match_all());
                assert_eq!(Query::is_blank(text), expected, "curated 不一致 text={text:?} py={py}");
            }
        }

        let pool = [
            "", " ", "path:", "regex:", "regex:path:", "under:", "under:\\", "size:..", "dm:..", "datemodified:..",
            "file:", "folder:", "ext:", "ext:;", "ext:rs", "size:1", "dm:today", "regex:(", "regex:a", "abc",
            "!", "!path:", "!size:..", "!under:", "\"path:\"", "\"under: \"", "*", "a|b", "a\\b",
        ];
        let seps = [" ", "  ", "\t", "\" \""];
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as usize
        };
        for _ in 0..20_000 {
            let n = next() % 5;
            let mut s = String::new();
            for i in 0..n {
                if i > 0 {
                    s.push_str(seps[next() % seps.len()]);
                }
                s.push_str(pool[next() % pool.len()]);
            }
            for py in [false, true] {
                let expected = Query::parse(&s, py).is_ok_and(|q| q.is_match_all());
                assert_eq!(Query::is_blank(&s), expected, "随机不一致 s={s:?} py={py}");
            }
        }
    }
}
