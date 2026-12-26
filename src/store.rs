//! 索引文件读写。数组原样整块写盘，读回时按列直接读进最终数组，几百万条目也在 1 秒内加载完。
//! 保存时顺带清理已删除条目（重新编号）。

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use rayon::prelude::*;

use crate::index::{F_DEL, Index, NONE};

const MAGIC: &[u8; 8] = b"ANYIDX01";
const VERSION: u32 = 1;

fn as_bytes<T: Copy>(v: &[T]) -> &[u8] {
    // 仅用于 u32/u64 等无填充的整数数组
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

pub fn save(ix: &Index, path: &Path) -> io::Result<()> {
    write_file(path, &encode(ix))
}

/// 把索引编码成文件内容。只读内存，调用方可以持读锁调用，写盘放到锁外。
pub fn encode(ix: &Index) -> Vec<u8> {
    if let Some(out) = encode_clean(ix) {
        return out;
    }
    let mut out = Vec::with_capacity(ix.mem_bytes() / 2);
    encode_to(ix, &mut out).expect("写入内存缓冲不会失败");
    out
}

/// 干净索引快速编码：无 F_DEL 且段偏移连续完整时，alive 过滤和重编号都是恒等映射，
/// 输出各列就是原列原样拼接，按精确总长一次分配整块写入即可。不满足条件返回 None 走通用路径。
fn encode_clean(ix: &Index) -> Option<Vec<u8>> {
    let n = ix.len();
    if ix.deleted != 0 || ix.flags.len() != n || ix.size.len() != n || ix.mtime.len() != n {
        return None;
    }
    if ix.off.first() != Some(&0)
        || ix.off.last().copied() != u32::try_from(ix.names.len()).ok()
        || ix.folded.len() != ix.names.len()
        || ix.py_off.first() != Some(&0)
        || ix.py_off.len() != ix.py_owner.len() + 1
        || ix.py_off.last().copied() != u32::try_from(ix.py_buf.len()).ok()
    {
        return None;
    }
    if !ix.off.par_windows(2).all(|w| w[1] > w[0]) || !ix.py_off.par_windows(2).all(|w| w[1] > w[0]) {
        return None;
    }
    if ix.flags.iter().any(|f| f & F_DEL != 0) {
        return None;
    }
    let sections = [
        as_bytes(&ix.off),
        as_bytes(&ix.parent),
        &ix.flags[..],
        as_bytes(&ix.size),
        as_bytes(&ix.mtime),
        &ix.names[..],
        &ix.folded[..],
        as_bytes(&ix.py_off),
        as_bytes(&ix.py_owner),
        &ix.py_buf[..],
    ];
    let mut total = 44usize; // 文件头 44 字节
    for s in sections {
        total = total.checked_add(s.len())?;
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    for v in [n as u64, ix.names.len() as u64, ix.py_owner.len() as u64, ix.py_buf.len() as u64] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for s in sections {
        out.extend_from_slice(s);
    }
    Some(out)
}

/// 先写临时文件再改名，写到一半断电也不会坏掉原来的索引
pub fn write_file(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(data)?;
        f.flush()?;
    }
    std::fs::rename(&tmp, path)
}

fn encode_to(ix: &Index, w: &mut impl Write) -> io::Result<()> {
    let n = ix.len();
    let alive = ix.alive_mask();
    let mut newid = vec![NONE; n];
    let mut m = 0u32;
    for i in 0..n {
        if alive[i] {
            newid[i] = m;
            m += 1;
        }
    }
    let m = m as usize;

    let mut off = Vec::with_capacity(m + 1);
    let mut parent = Vec::with_capacity(m);
    let mut flags = Vec::with_capacity(m);
    let mut size = Vec::with_capacity(m);
    let mut mtime = Vec::with_capacity(m);
    let mut o = 0u32;
    off.push(0u32);
    for i in 0..n {
        if !alive[i] {
            continue;
        }
        o += ix.off[i + 1] - ix.off[i];
        off.push(o);
        let p = ix.parent[i];
        parent.push(if p == NONE { NONE } else { newid[p as usize] });
        flags.push(ix.flags[i] & !F_DEL);
        size.push(ix.size[i]);
        mtime.push(ix.mtime[i]);
    }
    let name_bytes = o as usize;

    let mut py_owner = Vec::new();
    let mut py_off = vec![0u32];
    let mut py_len = 0u32;
    for (k, &own) in ix.py_owner.iter().enumerate() {
        if alive[own as usize] {
            py_owner.push(newid[own as usize]);
            py_len += ix.py_off[k + 1] - ix.py_off[k];
            py_off.push(py_len);
        }
    }

    {
        w.write_all(MAGIC)?;
        w.write_all(&VERSION.to_le_bytes())?;
        for v in [m as u64, name_bytes as u64, py_owner.len() as u64, py_len as u64] {
            w.write_all(&v.to_le_bytes())?;
        }
        w.write_all(as_bytes(&off))?;
        w.write_all(as_bytes(&parent))?;
        w.write_all(&flags)?;
        w.write_all(as_bytes(&size))?;
        w.write_all(as_bytes(&mtime))?;
        for buf in [&ix.names, &ix.folded] {
            for i in 0..n {
                if alive[i] {
                    w.write_all(&buf[ix.off[i] as usize..ix.off[i + 1] as usize])?;
                }
            }
        }
        w.write_all(as_bytes(&py_off))?;
        w.write_all(as_bytes(&py_owner))?;
        for (k, &own) in ix.py_owner.iter().enumerate() {
            if alive[own as usize] {
                w.write_all(&ix.py_buf[ix.py_off[k] as usize..ix.py_off[k + 1] as usize])?;
            }
        }
    }
    Ok(())
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("索引文件损坏: {msg}"))
}

fn checked_len(n: u64, nb: u64, pm: u64, pb: u64) -> Option<u64> {
    let parts = [
        n.checked_add(1)?.checked_mul(4)?,
        n.checked_mul(4)?,
        n,
        n.checked_mul(8)?,
        n.checked_mul(8)?,
        nb,
        nb,
        pm.checked_add(1)?.checked_mul(4)?,
        pm.checked_mul(4)?,
        pb,
    ];
    let mut total = 44u64; // MAGIC(8) + VERSION(4) + 4 个 u64(32)
    for p in parts {
        total = total.checked_add(p)?;
    }
    Some(total)
}

fn read_u8_vec<R: Read + ?Sized>(f: &mut R, len: usize) -> io::Result<Vec<u8>> {
    let mut v = vec![0u8; len];
    f.read_exact(&mut v)?;
    Ok(v)
}

fn read_u32_vec<R: Read + ?Sized>(f: &mut R, count: usize) -> io::Result<Vec<u32>> {
    let mut v = vec![0u32; count];
    let nbytes = count.checked_mul(4).ok_or_else(|| bad("长度溢出"))?;
    // 只读入最终整数数组本身，不再先建整块文件缓冲再复制
    let bytes = unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, nbytes) };
    f.read_exact(bytes)?;
    if cfg!(target_endian = "big") {
        for x in &mut v {
            *x = u32::from_le(*x);
        }
    }
    Ok(v)
}

fn read_u64_vec<R: Read + ?Sized>(f: &mut R, count: usize) -> io::Result<Vec<u64>> {
    let mut v = vec![0u64; count];
    let nbytes = count.checked_mul(8).ok_or_else(|| bad("长度溢出"))?;
    let bytes = unsafe { std::slice::from_raw_parts_mut(v.as_mut_ptr() as *mut u8, nbytes) };
    f.read_exact(bytes)?;
    if cfg!(target_endian = "big") {
        for x in &mut v {
            *x = u64::from_le(*x);
        }
    }
    Ok(v)
}

/// 检查偏移表：从 0 开始、严格递增、以总长结束，且每段都以 0 结尾（每个窗口自做边界判断，防并行短路时越界）
fn check_segments(off: &[u32], buf: &[u8]) -> io::Result<()> {
    if off.first() != Some(&0) || off.last().copied() != u32::try_from(buf.len()).ok() {
        return Err(bad("偏移表"));
    }
    let blen = buf.len();
    let ok = off.par_windows(2).all(|w| {
        let end = w[1] as usize;
        w[1] > w[0] && end <= blen && end > 0 && buf[end - 1] == 0
    });
    if !ok {
        return Err(bad("偏移表"));
    }
    Ok(())
}

pub fn load(path: &Path) -> io::Result<Index> {
    let mut f = File::open(path)?;
    let file_len = f.metadata()?.len();
    load_from(&mut f, file_len)
}

fn load_from<R: Read + ?Sized>(f: &mut R, file_len: u64) -> io::Result<Index> {
    let mut hdr = [0u8; 44];
    f.read_exact(&mut hdr).map_err(|_| bad("文件头被截断"))?;
    if &hdr[0..8] != MAGIC || u32::from_le_bytes(hdr[8..12].try_into().unwrap()) != VERSION {
        return Err(bad("版本不符"));
    }
    let n64 = u64::from_le_bytes(hdr[12..20].try_into().unwrap());
    let nb64 = u64::from_le_bytes(hdr[20..28].try_into().unwrap());
    let pm64 = u64::from_le_bytes(hdr[28..36].try_into().unwrap());
    let pb64 = u64::from_le_bytes(hdr[36..44].try_into().unwrap());
    if n64 >= u32::MAX as u64 || nb64 >= u32::MAX as u64 || pm64 >= u32::MAX as u64 || pb64 >= u32::MAX as u64 {
        return Err(bad("数量"));
    }
    // 先核对文件总长与头部声明完全一致再分配：损坏的大 n 不会触发巨额内存分配
    if checked_len(n64, nb64, pm64, pb64) != Some(file_len) {
        return Err(bad("文件长度与头部声明不符"));
    }
    let n = usize::try_from(n64).map_err(|_| bad("数量"))?;
    let nb = usize::try_from(nb64).map_err(|_| bad("数量"))?;
    let pm = usize::try_from(pm64).map_err(|_| bad("数量"))?;
    let pb = usize::try_from(pb64).map_err(|_| bad("数量"))?;

    let mut ix = Index::default();
    ix.off = read_u32_vec(f, n.checked_add(1).ok_or_else(|| bad("数量"))?)?;
    ix.parent = read_u32_vec(f, n)?;
    ix.flags = read_u8_vec(f, n)?;
    ix.size = read_u64_vec(f, n)?;
    ix.mtime = read_u64_vec(f, n)?;
    ix.names = read_u8_vec(f, nb)?;
    ix.folded = read_u8_vec(f, nb)?;
    ix.py_off = read_u32_vec(f, pm.checked_add(1).ok_or_else(|| bad("数量"))?)?;
    ix.py_owner = read_u32_vec(f, pm)?;
    ix.py_buf = read_u8_vec(f, pb)?;

    // 校验，保证后续按偏移切片取字符串是安全的
    check_segments(&ix.off, &ix.names)?;
    check_segments(&ix.off, &ix.folded)?;
    check_segments(&ix.py_off, &ix.py_buf)?;
    if std::str::from_utf8(&ix.names).is_err() || std::str::from_utf8(&ix.folded).is_err() || std::str::from_utf8(&ix.py_buf).is_err() {
        return Err(bad("文件名编码"));
    }
    if !ix.parent.par_iter().all(|&p| p == NONE || (p as usize) < n) {
        return Err(bad("父目录"));
    }
    if !ix.py_owner.windows(2).all(|w| w[0] < w[1]) || ix.py_owner.last().is_some_and(|&x| x as usize >= n) {
        return Err(bad("拼音表"));
    }
    ix.rebuild_map();
    Ok(ix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{fold, pinyin_initials};

    fn sample_index() -> Index {
        let mut ix = Index::new();
        let r1 = ix.push("C:", b"c:", None, NONE, crate::index::F_DIR, 0, 100);
        let r2 = ix.push("D:", b"d:", None, NONE, crate::index::F_DIR, 0, 101);
        let d1 = ix.push("我的 目录", &fold("我的 目录"), pinyin_initials("我的 目录").as_deref(), r1, crate::index::F_DIR, 0, 102);
        let d2 = ix.push("node_modules", b"node_modules", None, d1, crate::index::F_DIR | crate::index::F_NOREC, 0, 103);
        for i in 0..120u32 {
            let name = format!("报告_{i}_{}.txt", i % 7);
            let py = pinyin_initials(&name);
            ix.push_nomap(&name, &fold(&name), py.as_deref(), if i % 3 == 0 { d2 } else { r2 }, if i % 5 == 0 { crate::index::F_DIR } else { 0 }, i as u64 * 999_999_999, 1_000_000 + i as u64);
        }
        ix.rebuild_map();
        ix.mark_deleted(d1);
        ix.mark_deleted(ix.lookup(r2, &fold("报告_4_4.txt")).unwrap());
        ix
    }

    /// 修改前基于整块内存切片的加载器，用作逐列等价对照
    fn legacy_load_bytes(data: &[u8]) -> io::Result<Index> {
        struct R<'a> { d: &'a [u8], p: usize }
        impl<'a> R<'a> {
            fn bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
                let end = self.p.checked_add(n).ok_or_else(|| bad("长度溢出"))?;
                if end > self.d.len() { return Err(bad("截断")); }
                let s = &self.d[self.p..end];
                self.p = end;
                Ok(s)
            }
            fn u32(&mut self) -> io::Result<u32> { Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap())) }
            fn u64(&mut self) -> io::Result<u64> { Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap())) }
            fn vu32(&mut self, n: usize) -> io::Result<Vec<u32>> {
                let b = self.bytes(n * 4)?;
                Ok(b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect())
            }
            fn vu64(&mut self, n: usize) -> io::Result<Vec<u64>> {
                let b = self.bytes(n * 8)?;
                Ok(b.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect())
            }
        }
        let mut r = R { d: data, p: 0 };
        if r.bytes(8)? != MAGIC || r.u32()? != VERSION { return Err(bad("版本")); }
        let n = r.u64()? as usize;
        let nb = r.u64()? as usize;
        let pm = r.u64()? as usize;
        let pb = r.u64()? as usize;
        let mut ix = Index::default();
        ix.off = r.vu32(n + 1)?;
        ix.parent = r.vu32(n)?;
        ix.flags = r.bytes(n)?.to_vec();
        ix.size = r.vu64(n)?;
        ix.mtime = r.vu64(n)?;
        ix.names = r.bytes(nb)?.to_vec();
        ix.folded = r.bytes(nb)?.to_vec();
        ix.py_off = r.vu32(pm + 1)?;
        ix.py_owner = r.vu32(pm)?;
        ix.py_buf = r.bytes(pb)?.to_vec();
        Ok(ix)
    }

    fn assert_same_columns(a: &Index, b: &Index) {
        assert_eq!(a.off, b.off);
        assert_eq!(a.parent, b.parent);
        assert_eq!(a.flags, b.flags);
        assert_eq!(a.size, b.size);
        assert_eq!(a.mtime, b.mtime);
        assert_eq!(a.names, b.names);
        assert_eq!(a.folded, b.folded);
        assert_eq!(a.py_off, b.py_off);
        assert_eq!(a.py_owner, b.py_owner);
        assert_eq!(a.py_buf, b.py_buf);
    }

    fn assert_invariants(ix: &Index) {
        assert_eq!(ix.off.len(), ix.parent.len() + 1);
        assert_eq!(ix.flags.len(), ix.parent.len());
        assert_eq!(ix.size.len(), ix.parent.len());
        assert_eq!(ix.mtime.len(), ix.parent.len());
        assert_eq!(ix.py_off.len(), ix.py_owner.len() + 1);
        assert_eq!(ix.off.first(), Some(&0));
        assert_eq!(ix.off.last(), Some(&(ix.names.len() as u32)));
        assert_eq!(ix.folded.len(), ix.names.len());
        for i in 0..ix.len() as u32 {
            let _ = ix.name(i);
            let _ = ix.folded_name(i);
            if let Some(py) = ix.pinyin_of(i) {
                assert!(py.len() <= ix.names.len());
            }
        }
    }

    #[test]
    fn file_roundtrip_matches_legacy_loader_and_public_columns() {
        let dir = std::env::temp_dir().join(format!("anything-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for ix in [sample_index(), {
            let mut one = Index::new();
            one.push("C:", b"c:", None, NONE, crate::index::F_DIR, 0, 1);
            one
        }] {
            let path = dir.join("index.bin");
            save(&ix, &path).unwrap();
            let data = std::fs::read(&path).unwrap();
            let loaded = load(&path).unwrap();
            let legacy = legacy_load_bytes(&data).unwrap();
            assert_same_columns(&loaded, &legacy);
            assert_invariants(&loaded);
            assert_eq!(loaded.alive(), legacy.alive());
            assert_eq!(loaded.alive(), legacy.parent.len(), "encode 已清理全部无效条目");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 原逐条压缩编码实现（oracle），用于证明两种路径输出字节完全不变
    fn legacy_encode_bytes(ix: &Index) -> Vec<u8> {
        let n = ix.len();
        let alive = ix.alive_mask();
        let mut newid = vec![NONE; n];
        let mut m = 0u32;
        for i in 0..n {
            if alive[i] { newid[i] = m; m += 1; }
        }
        let m = m as usize;
        let mut off = Vec::with_capacity(m + 1);
        let mut parent = Vec::with_capacity(m);
        let mut flags = Vec::with_capacity(m);
        let mut size = Vec::with_capacity(m);
        let mut mtime = Vec::with_capacity(m);
        let mut o = 0u32;
        off.push(0u32);
        for i in 0..n {
            if !alive[i] { continue; }
            o += ix.off[i + 1] - ix.off[i];
            off.push(o);
            let p = ix.parent[i];
            parent.push(if p == NONE { NONE } else { newid[p as usize] });
            flags.push(ix.flags[i] & !F_DEL);
            size.push(ix.size[i]);
            mtime.push(ix.mtime[i]);
        }
        let name_bytes = o as usize;
        let mut py_owner = Vec::new();
        let mut py_off = vec![0u32];
        let mut py_len = 0u32;
        for (k, &own) in ix.py_owner.iter().enumerate() {
            if alive[own as usize] {
                py_owner.push(newid[own as usize]);
                py_len += ix.py_off[k + 1] - ix.py_off[k];
                py_off.push(py_len);
            }
        }
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        for v in [m as u64, name_bytes as u64, py_owner.len() as u64, py_len as u64] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(as_bytes(&off));
        out.extend_from_slice(as_bytes(&parent));
        out.extend_from_slice(&flags);
        out.extend_from_slice(as_bytes(&size));
        out.extend_from_slice(as_bytes(&mtime));
        for buf in [&ix.names, &ix.folded] {
            for i in 0..n {
                if alive[i] { out.extend_from_slice(&buf[ix.off[i] as usize..ix.off[i + 1] as usize]); }
            }
        }
        out.extend_from_slice(as_bytes(&py_off));
        out.extend_from_slice(as_bytes(&py_owner));
        for (k, &own) in ix.py_owner.iter().enumerate() {
            if alive[own as usize] {
                out.extend_from_slice(&ix.py_buf[ix.py_off[k] as usize..ix.py_off[k + 1] as usize]);
            }
        }
        out
    }

    #[test]
    fn encode_fast_and_fallback_paths_byte_identical_to_legacy() {
        let dirty = sample_index();
        assert!(encode_clean(&dirty).is_none(), "含删除条目的索引不应走干净快速路径");
        let want_dirty = legacy_encode_bytes(&dirty);
        assert_eq!(encode(&dirty), want_dirty, "通用压缩路径输出字节变化");

        let clean = dirty.extract(|_| true);
        assert_eq!(clean.deleted, 0);
        assert!(encode_clean(&clean).is_some(), "干净索引应命中快速路径");
        let want_clean = legacy_encode_bytes(&clean);
        assert_eq!(encode(&clean), want_clean, "干净快速路径输出字节与旧编码不一致");

        // 单行/无拼音/空拼音表边界
        let mut tiny = Index::new();
        tiny.push("C:", b"c:", None, NONE, crate::index::F_DIR, 0, 1);
        assert_eq!(encode_clean(&tiny).unwrap(), legacy_encode_bytes(&tiny));
        assert_eq!(encode(&tiny), legacy_encode_bytes(&tiny));

        // 防御：即使 deleted 计数被人为改错，只要还有 F_DEL 标志也必须回退且输出正确
        let mut lied = clean.extract(|_| true);
        let some_file = (0..lied.len()).find(|&i| !lied.is_dir(i as u32)).unwrap();
        lied.flags[some_file] |= F_DEL;
        lied.deleted = 0;
        assert!(encode_clean(&lied).is_none(), "flags 含 F_DEL 时必须拒绝快速路径");
        assert_eq!(encode(&lied), legacy_encode_bytes(&lied));

        // 快速编码结果能正常读回且列一致
        let enc = encode(&clean);
        let mut cursor = &enc[..];
        let flen = enc.len() as u64;
        let loaded = load_from(&mut cursor, flen).unwrap();
        assert_eq!(loaded.names, clean.names);
        assert_eq!(loaded.parent, clean.parent);
        assert_eq!(loaded.py_owner, clean.py_owner);
    }

    #[test]
    fn every_truncation_and_corrupt_mutation_never_panics() {
        let ix = sample_index();
        let valid = encode(&ix);

        for cut in 0..valid.len() {
            let mut slice = &valid[..cut];
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let len = slice.len() as u64;
                load_from(&mut slice, len)
            }));
            assert!(r.is_ok(), "截断到 {cut} 时 load_from panic");
            assert!(r.unwrap().is_err(), "截断到 {cut}（完整长度 {}）不应成功", valid.len());
        }

        let mut checked_ok = 0usize;
        for pos in 0..valid.len() {
            for mask in [0x01u8, 0x80, 0xff] {
                let mut buf = valid.clone();
                buf[pos] ^= mask;
                let mut slice = &buf[..];
                let flen = buf.len() as u64;
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load_from(&mut slice, flen)));
                assert!(r.is_ok(), "位翻转转 panic: pos={pos} mask={mask:#x}");
                if let Ok(Ok(loaded)) = r {
                    checked_ok += 1;
                    assert_invariants(&loaded);
                }
            }
        }
        // 纯名字缓冲区内部 bit 翻转若仍是合法 UTF-8 可能合法加载，确认确实有合法样本被走到
        assert!(checked_ok > 0, "应当有若干位翻转后仍是合法索引的样本");

        // 头部声明超大数量但文件很小：必须在分配前拒绝
        let mut huge = valid.clone();
        huge[12..20].copy_from_slice(&4_000_000_000u64.to_le_bytes());
        huge[20..28].copy_from_slice(&(u32::MAX as u64).to_le_bytes());
        let mut slice = &huge[..];
        assert!(load_from(&mut slice, huge.len() as u64).is_err());

        // py_off / off 非单调或越界的专项用例
        let mut bad_off = valid.clone();
        bad_off[44] = 1; // off[0] 改成非 0
        let mut s1 = &bad_off[..];
        assert!(load_from(&mut s1, bad_off.len() as u64).is_err());
    }
}
