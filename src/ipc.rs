//! 命名管道 IPC：anything 主程序作为服务端，ae.exe 等第三方程序作为客户端。
//! 管道名 \\.\pipe\anything-<用户名>，只接受本机连接，不需要管理员权限。
//!
//! 请求（UTF-8，每行 "键\t值"，空行结束）：
//!   cmd    search（默认）| status | rescan
//!   q      搜索词
//!   sort   name | path | size | date | none
//!   desc   0 | 1
//!   offset 跳过前 N 条
//!   max    最多返回 N 条（0 = 只要总数）
//! 响应：
//!   OK\t<总数>\t<耗时毫秒>\n  然后每条结果一行：<标志>\t<大小>\t<修改时间FILETIME>\t<完整路径>\n
//!   标志 d = 文件夹, f = 文件
//!   出错：ERR\t<信息>\n

use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};

use crate::engine::Engine;
use crate::index::Index;
use crate::query::SortCol;
use crate::util::{group_digits, pipe_name, wide};

pub struct Pipe {
    h: HANDLE,
    server: bool,
}

unsafe impl Send for Pipe {}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0u32;
        let len = buf.len().min(1 << 20) as u32;
        if unsafe { ReadFile(self.h, buf.as_mut_ptr(), len, &mut n, null_mut()) } == 0 {
            // 对方关闭管道视为读到结尾
            return Ok(0);
        }
        Ok(n as usize)
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut n = 0u32;
        let len = buf.len().min(1 << 20) as u32;
        if unsafe { WriteFile(self.h, buf.as_ptr(), len, &mut n, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            if self.server {
                FlushFileBuffers(self.h);
                DisconnectNamedPipe(self.h);
            }
            CloseHandle(self.h);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub cmd: String,
    pub q: String,
    pub sort: SortCol,
    pub desc: bool,
    pub offset: usize,
    pub max: usize,
}

impl Default for Request {
    fn default() -> Self {
        Request { cmd: "search".into(), q: String::new(), sort: SortCol::Name, desc: false, offset: 0, max: usize::MAX }
    }
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

/// 只要总数（max == 0）时不排序也不倒序：结果行数为 0，总数仍是命中条数。
fn search_order(req: &Request) -> (SortCol, bool) {
    if req.max == 0 {
        (SortCol::None, false)
    } else {
        (req.sort, req.desc)
    }
}

impl Request {
    pub fn encode(&self) -> String {
        let sort = match self.sort {
            SortCol::Name => "name",
            SortCol::Path => "path",
            SortCol::Size => "size",
            SortCol::Date => "date",
            SortCol::None => "none",
        };
        format!(
            "cmd\t{}\nq\t{}\nsort\t{}\ndesc\t{}\noffset\t{}\nmax\t{}\n\n",
            self.cmd,
            clean(&self.q),
            sort,
            self.desc as u8,
            self.offset,
            self.max
        )
    }

    fn decode<R: BufRead>(r: &mut R) -> io::Result<Request> {
        let mut req = Request::default();
        let mut line = String::new();
        loop {
            line.clear();
            if r.read_line(&mut line)? == 0 {
                break;
            }
            let l = line.trim_end_matches(['\r', '\n']);
            if l.is_empty() {
                break;
            }
            let (k, v) = l.split_once('\t').unwrap_or((l, ""));
            match k {
                "cmd" => req.cmd = v.to_string(),
                "q" => req.q = v.to_string(),
                "sort" => req.sort = SortCol::parse(v).unwrap_or(SortCol::Name),
                "desc" => req.desc = v == "1",
                "offset" => req.offset = v.parse().unwrap_or(0),
                "max" => req.max = v.parse().unwrap_or(usize::MAX),
                _ => {}
            }
        }
        Ok(req)
    }
}

/// 把结果写成协议格式（服务端和离线模式共用）
pub fn write_records<W: Write>(w: &mut W, ix: &Index, ids: &[u32], offset: usize, max: usize) -> io::Result<()> {
    let end = offset.saturating_add(max).min(ids.len());
    if offset >= end {
        return Ok(());
    }
    for &id in &ids[offset..end] {
        let i = id as usize;
        let kind = if ix.is_dir(id) { 'd' } else { 'f' };
        writeln!(w, "{}\t{}\t{}\t{}", kind, ix.size[i], ix.mtime[i], ix.full_path(id))?;
    }
    Ok(())
}

/// 启动服务端（后台线程）
pub fn serve(engine: Arc<Engine>) {
    std::thread::Builder::new()
        .name("anything-ipc".into())
        .spawn(move || {
            let name = wide(&pipe_name());
            loop {
                let h = unsafe {
                    CreateNamedPipeW(
                        name.as_ptr(),
                        PIPE_ACCESS_DUPLEX,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                        PIPE_UNLIMITED_INSTANCES,
                        1 << 16,
                        1 << 16,
                        0,
                        null(),
                    )
                };
                if h == INVALID_HANDLE_VALUE {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    continue;
                }
                let ok = unsafe { ConnectNamedPipe(h, null_mut()) } != 0 || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
                let pipe = Pipe { h, server: true };
                if !ok {
                    continue;
                }
                let e = engine.clone();
                std::thread::spawn(move || {
                    let _ = handle_client(&e, pipe);
                });
            }
        })
        .unwrap();
}

fn handle_client(engine: &Arc<Engine>, pipe: Pipe) -> io::Result<()> {
    let mut r = BufReader::new(pipe);
    let req = Request::decode(&mut r)?;
    let mut w = BufWriter::with_capacity(1 << 16, r.into_inner());
    match req.cmd.as_str() {
        "status" => {
            let ix = engine.index.read().unwrap();
            writeln!(
                w,
                "OK\t{}\t{}\t{}\t{}",
                ix.alive(),
                engine.scanning.load(SeqCst) as u8,
                engine.scan_progress.load(SeqCst),
                clean(&engine.status())
            )?;
        }
        "rescan" => {
            engine.rescan();
            writeln!(w, "OK\t0\t0")?;
        }
        _ => match {
            let (col, desc) = search_order(&req);
            let k = if req.max == 0 { 0 } else { req.offset.saturating_add(req.max) };
            // 只排前 k 个前缀（ids.len() 仍是精确总数），下方循环只会读取 < end <= min(k, len) 的元素
            engine.search_top_k(&req.q, col, desc, k, &|| false)
        } {
            Ok(Some(h)) => {
                writeln!(w, "OK\t{}\t{:.1}", h.ids.len(), h.millis)?;
                // 分块格式化：每块只短暂持有读锁，客户端读得慢也不会挡住实时更新
                let end = req.offset.saturating_add(req.max).min(h.ids.len());
                let mut pos = req.offset.min(end);
                let mut buf = Vec::with_capacity(1 << 20);
                while pos < end {
                    let stop = (pos + 20_000).min(end);
                    buf.clear();
                    {
                        let ix = engine.index.read().unwrap();
                        if engine.generation.load(SeqCst) != h.generation {
                            break; // 索引刚被整体替换，结果编号已失效
                        }
                        write_records(&mut buf, &ix, &h.ids[pos..stop], 0, usize::MAX)?;
                    }
                    w.write_all(&buf)?;
                    pos = stop;
                }
            }
            Ok(None) => writeln!(w, "ERR\t已取消")?,
            Err(e) => writeln!(w, "ERR\t{}", clean(&e))?,
        },
    }
    w.flush()
}

/// 客户端：连接正在运行的 anything。没有运行时返回 None。
pub fn connect() -> Option<Pipe> {
    let name = wide(&pipe_name());
    for _ in 0..20 {
        let h = unsafe { CreateFileW(name.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, null(), OPEN_EXISTING, 0, null_mut()) };
        if h != INVALID_HANDLE_VALUE {
            return Some(Pipe { h, server: false });
        }
        if unsafe { GetLastError() } != ERROR_PIPE_BUSY {
            return None;
        }
        unsafe { WaitNamedPipeW(name.as_ptr(), 500) };
    }
    None
}

/// 客户端发请求，返回读取响应的流
pub fn request(req: &Request) -> Option<io::Result<BufReader<Pipe>>> {
    let mut p = connect()?;
    Some(p.write_all(req.encode().as_bytes()).map(|_| BufReader::with_capacity(1 << 16, p)))
}

pub fn describe_status(line: &str) -> String {
    let f: Vec<&str> = line.split('\t').collect();
    if f.len() >= 5 && f[0] == "OK" {
        let n: u64 = f[1].parse().unwrap_or(0);
        let mut s = format!("已索引 {} 个对象", group_digits(n));
        if f[2] == "1" {
            s.push_str(&format!("，正在重扫（已发现 {}）", group_digits(f[3].parse().unwrap_or(0))));
        }
        if !f[4].is_empty() {
            s.push_str("\n");
            s.push_str(f[4]);
        }
        s
    } else {
        line.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::engine::Engine;
    use crate::index::NONE;
    use crate::util::fold;

    #[test]
    fn count_only_search_skips_sort_and_keeps_exact_total() {
        let req = Request { max: 0, offset: 3, sort: SortCol::Date, desc: true, ..Request::default() };
        assert_eq!(search_order(&req), (SortCol::None, false));

        let req2 = Request { max: 20, offset: 1, sort: SortCol::Size, desc: true, ..Request::default() };
        assert_eq!(search_order(&req2), (SortCol::Size, true));

        let eng = Engine::new(Config::default());
        {
            let mut ix = eng.index.write().unwrap();
            let root = ix.push("C:", b"c:", None, NONE, crate::index::F_DIR, 0, 1);
            for (name, sz) in [("b.txt", 30u64), ("a.txt", 10), ("c.txt", 20)] {
                ix.push(name, &fold(name), None, root, 0, sz, sz);
            }
            let (rn, rp) = ix.compute_ranks();
            ix.set_ranks(rn, rp);
        }
        let (col, desc) = search_order(&req);
        let sorted = eng.search("txt", SortCol::Name, true, &|| false).unwrap().unwrap();
        let counted = eng.search("txt", col, desc, &|| false).unwrap().unwrap();
        assert_eq!(counted.ids.len(), 3);
        assert_eq!(counted.ids.len(), sorted.ids.len());

        let mut buf = Vec::new();
        write_records(&mut buf, &eng.index.read().unwrap(), &counted.ids, req.offset, req.max).unwrap();
        assert!(buf.is_empty(), "max=0 不应写任何结果行");
        assert_eq!(counted.ids.len(), 3, "offset/max 不能影响总数");
    }

    #[test]
    fn search_top_k_page_bytes_match_full_sorted_search() {
        use crate::query::SortCol as SC;
        let eng = Engine::new(Config::default());
        {
            let mut ix = eng.index.write().unwrap();
            let root = ix.push("C:", b"c:", None, NONE, crate::index::F_DIR, 0, 1);
            let mut dirs = vec![root];
            for d in 0..40usize {
                let name = format!("dir{d}");
                let p = dirs[d % dirs.len()];
                dirs.push(ix.push(&name, &fold(&name), None, p, crate::index::F_DIR, 0, 1));
            }
            for i in 0..4500usize {
                let name = format!("{}{}.txt", ["readme", "file", "a", "ReadMe"][i % 4], i % 97);
                let p = dirs[(i * 37) % dirs.len()];
                ix.push(&name, &fold(&name), None, p, if i % 17 == 0 { crate::index::F_DIR } else { 0 }, (i % 7) as u64 * 10, 1000 + (i % 5) as u64);
            }
            let (rn, rp) = ix.compute_ranks();
            ix.set_ranks(rn, rp);
        }
        let cols = [SC::Name, SC::Path, SC::Size, SC::Date, SC::None];
        let windows = [
            (0usize, 0usize), (3, 0), (0, 20), (1, 20), (990, 34), (1000, 24), (1000, 25),
            (37, 50), (100000, 20), (0, usize::MAX), (15, usize::MAX), (usize::MAX - 10, 50),
        ];
        for unranked in [false, true] {
            if unranked {
                let mut ix = eng.index.write().unwrap();
                let root = ix.lookup(NONE, b"c:").unwrap();
                for i in 0..300 {
                    let name = format!("readme_new_{i}.txt");
                    ix.push(&name, &fold(&name), None, root, 0, (i % 3) as u64, 100);
                }
            }
            for q in ["readme", "a", "path:dir *.txt", r"under:C:\dir0"] {
                for col in cols {
                    for desc in [false, true] {
                        let full = eng.search(q, col, desc, &|| false).unwrap().unwrap();
                        for (offset, max) in windows {
                            let k = if max == 0 { 0 } else { offset.saturating_add(max) };
                            let part = eng.search_top_k(q, col, desc, k, &|| false).unwrap().unwrap();
                            assert_eq!(part.ids.len(), full.ids.len(), "total mismatch q={q} col={col:?}");
                            let mut expected_buf = Vec::new();
                            let ix = eng.index.read().unwrap();
                            write_records(&mut expected_buf, &ix, &full.ids, offset, max).unwrap();
                            // 与 handle_client 相同的分块写循环，只读取前缀有效区间
                            let end = offset.saturating_add(max).min(part.ids.len());
                            let mut pos = offset.min(end);
                            let mut got_buf = Vec::new();
                            while pos < end {
                                let stop = (pos + 20_000).min(end);
                                write_records(&mut got_buf, &ix, &part.ids[pos..stop], 0, usize::MAX).unwrap();
                                pos = stop;
                            }
                            assert_eq!(got_buf, expected_buf, "page bytes mismatch q={q} col={col:?} desc={desc} offset={offset} max={max} unranked={unranked}");
                        }
                    }
                }
            }
        }
    }
}
