//! 实时监视：每个根目录一个线程，ReadDirectoryChangesExW（递归、扩展信息）。
//! 扩展信息里直接带有属性、大小、修改时间，不需要再去查询文件。
//! 不支持扩展信息的文件系统（FAT32 等）自动退回 ReadDirectoryChangesW。

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NOTIFY_ENUM_DIR, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_NOTIFY_EXTENDED_INFORMATION, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING, ReadDirectoryChangesExW, ReadDirectoryChangesW, ReadDirectoryNotifyExtendedInformation,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects};

use crate::scan::Raw;
use crate::util::long_path;

#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub attr: u32,
    pub tag: u32,
    pub size: u64,
    pub mtime: u64,
}

impl From<Raw> for Info {
    fn from(r: Raw) -> Info {
        Info { attr: r.attr, tag: r.tag, size: r.size, mtime: r.mtime }
    }
}

/// 文件系统事件。rel 为相对根目录的路径。
#[derive(Clone, Debug)]
pub enum Ev {
    Add { root: Arc<str>, rel: String, info: Option<Info> },
    Del { root: Arc<str>, rel: String },
    Mod { root: Arc<str>, rel: String, info: Option<Info> },
    Ren { root: Arc<str>, old: String, new: String, info: Option<Info> },
    /// 缓冲区溢出，丢了事件，需要重扫
    Overflow { root: Arc<str> },
}

impl Ev {
    pub fn root(&self) -> &str {
        match self {
            Ev::Add { root, .. } | Ev::Del { root, .. } | Ev::Mod { root, .. } | Ev::Ren { root, .. } | Ev::Overflow { root } => root,
        }
    }
}

#[derive(Clone, Copy)]
struct SendHandle(isize);
unsafe impl Send for SendHandle {}

pub struct Watchers {
    stop: SendHandle,
    threads: Vec<JoinHandle<()>>,
}

impl Watchers {
    pub fn start(roots: &[String], tx: Sender<Ev>) -> Watchers {
        let stop = unsafe { CreateEventW(null(), 1, 0, null()) };
        let stop = SendHandle(stop as isize);
        let threads = roots
            .iter()
            .map(|r| {
                let root: Arc<str> = Arc::from(r.as_str());
                let tx = tx.clone();
                std::thread::Builder::new()
                    .name(format!("anything-watch-{r}"))
                    .spawn(move || watch_root(root, tx, stop))
                    .expect("创建监视线程失败")
            })
            .collect();
        Watchers { stop, threads }
    }

    pub fn stop(self) {
        unsafe { SetEvent(self.stop.0 as HANDLE) };
        for t in self.threads {
            let _ = t.join();
        }
        unsafe { CloseHandle(self.stop.0 as HANDLE) };
    }
}

fn name_from(ptr: *const u16, bytes: u32) -> String {
    let s = unsafe { std::slice::from_raw_parts(ptr, bytes as usize / 2) };
    String::from_utf16_lossy(s)
}

/// 改名配对状态：OLD_NAME 可能因移出监视目录而没有 NEW_NAME，跨缓冲区仍要保留。
#[derive(Default)]
struct PairState {
    pending_old: Option<String>,
}

impl PairState {
    fn clear(&mut self) {
        self.pending_old = None;
    }

    fn handle(&mut self, root: &Arc<str>, action: u32, name: String, info: Option<Info>) -> Option<Ev> {
        match action {
            FILE_ACTION_ADDED => Some(Ev::Add { root: root.clone(), rel: name, info }),
            FILE_ACTION_REMOVED => Some(Ev::Del { root: root.clone(), rel: name }),
            FILE_ACTION_MODIFIED => Some(Ev::Mod { root: root.clone(), rel: name, info }),
            FILE_ACTION_RENAMED_OLD_NAME => {
                // 前一个 OLD_NAME 一直没有配对 NEW（例如移出了监视范围），按删除补发，避免旧路径永久残留。
                self.pending_old.replace(name).map(|prev| Ev::Del { root: root.clone(), rel: prev })
            }
            FILE_ACTION_RENAMED_NEW_NAME => match self.pending_old.take() {
                Some(old) => Some(Ev::Ren { root: root.clone(), old, new: name, info }),
                None => Some(Ev::Add { root: root.clone(), rel: name, info }),
            },
            _ => None,
        }
    }
}

fn watch_root(root: Arc<str>, tx: Sender<Ev>, stop: SendHandle) {
    let w = long_path(&root);
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return;
    }
    let ev = unsafe { CreateEventW(null(), 1, 0, null()) };
    let mut buf = vec![0u64; 512 * 1024 / 8];
    let buf_bytes = (buf.len() * 8) as u32;
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
    let mut extended = true;
    let mut pairer = PairState::default();
    'watch: loop {
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = ev;
        unsafe { ResetEvent(ev) };
        let ok = unsafe {
            if extended {
                ReadDirectoryChangesExW(h, buf.as_mut_ptr() as *mut c_void, buf_bytes, 1, filter, null_mut(), &mut ov, None, ReadDirectoryNotifyExtendedInformation)
            } else {
                ReadDirectoryChangesW(h, buf.as_mut_ptr() as *mut c_void, buf_bytes, 1, filter, null_mut(), &mut ov, None)
            }
        };
        if ok == 0 {
            if extended {
                extended = false;
                continue;
            }
            break;
        }
        let handles = [ev, stop.0 as HANDLE];
        let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
        if r != WAIT_OBJECT_0 {
            unsafe {
                CancelIoEx(h, &ov);
                let mut b = 0u32;
                GetOverlappedResult(h, &ov, &mut b, 1);
            }
            break;
        }
        let mut bytes = 0u32;
        if unsafe { GetOverlappedResult(h, &ov, &mut bytes, 0) } == 0 {
            if unsafe { GetLastError() } == ERROR_NOTIFY_ENUM_DIR {
                pairer.clear();
                let _ = tx.send(Ev::Overflow { root: root.clone() });
                continue;
            }
            break; // 根目录不可用了（如移动硬盘拔出）
        }
        if bytes == 0 {
            pairer.clear();
            let _ = tx.send(Ev::Overflow { root: root.clone() });
            continue;
        }
        let base = buf.as_ptr() as *const u8;
        let mut p = 0usize;
        loop {
            if p >= bytes as usize {
                break;
            }
            let (next, action, name, info) = unsafe {
                if extended {
                    // NextEntryOffset 不保证 8 字节对齐，按结构体对齐要求直接解引用会在调试构建里把进程打崩。
                    let fi = std::ptr::read_unaligned(base.add(p) as *const FILE_NOTIFY_EXTENDED_INFORMATION);
                    let name_at = p + std::mem::offset_of!(FILE_NOTIFY_EXTENDED_INFORMATION, FileName);
                    let name = name_from(base.add(name_at) as *const u16, fi.FileNameLength);
                    let info = Info {
                        attr: fi.FileAttributes,
                        tag: fi.Anonymous.ReparsePointTag,
                        size: fi.FileSize as u64,
                        mtime: fi.LastModificationTime as u64,
                    };
                    (fi.NextEntryOffset, fi.Action, name, Some(info))
                } else {
                    let fi = std::ptr::read_unaligned(base.add(p) as *const FILE_NOTIFY_INFORMATION);
                    let name_at = p + std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
                    let name = name_from(base.add(name_at) as *const u16, fi.FileNameLength);
                    (fi.NextEntryOffset, fi.Action, name, None)
                }
            };
            if let Some(e) = pairer.handle(&root, action, name, info) {
                if tx.send(e).is_err() {
                    break 'watch;
                }
            }
            if next == 0 {
                break;
            }
            p += next as usize;
        }
    }
    unsafe {
        CloseHandle(ev);
        CloseHandle(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> Option<Info> {
        Some(Info { attr: 0x80, tag: 0, size: 1, mtime: 2 })
    }

    #[test]
    fn rename_pairs_and_unpaired_moves() {
        let root: Arc<str> = Arc::from("C:");
        let mut p = PairState::default();

        assert!(p.handle(&root, FILE_ACTION_RENAMED_OLD_NAME, "a.txt".into(), None).is_none());
        match p.handle(&root, FILE_ACTION_RENAMED_NEW_NAME, "b.txt".into(), info()) {
            Some(Ev::Ren { old, new, .. }) => { assert_eq!(old, "a.txt"); assert_eq!(new, "b.txt"); }
            other => panic!("期望改名事件，实际 {other:?}"),
        }

        // 没有前置 OLD 的 NEW_NAME（从外部移入）按新增处理
        match p.handle(&root, FILE_ACTION_RENAMED_NEW_NAME, "in.txt".into(), info()) {
            Some(Ev::Add { rel, .. }) => assert_eq!(rel, "in.txt"),
            other => panic!("期望新增事件，实际 {other:?}"),
        }

        // 前一个 OLD 未配对又被新 OLD 顶掉（前一个移出了监视目录）：补发前一个的删除，并继续跟踪新改名
        assert!(p.handle(&root, FILE_ACTION_RENAMED_OLD_NAME, "out1.txt".into(), None).is_none());
        match p.handle(&root, FILE_ACTION_RENAMED_OLD_NAME, "move_old.txt".into(), None) {
            Some(Ev::Del { rel, .. }) => assert_eq!(rel, "out1.txt"),
            other => panic!("被顶掉的旧路径应补删除，实际 {other:?}"),
        }
        match p.handle(&root, FILE_ACTION_RENAMED_NEW_NAME, "move_new.txt".into(), info()) {
            Some(Ev::Ren { old, new, .. }) => { assert_eq!(old, "move_old.txt"); assert_eq!(new, "move_new.txt"); }
            other => panic!("期望改名事件，实际 {other:?}"),
        }
    }

    #[test]
    fn overflow_clears_pending_old_and_interleaved_event_keeps_pair() {
        let root: Arc<str> = Arc::from("C:");
        let mut p = PairState::default();

        assert!(p.handle(&root, FILE_ACTION_RENAMED_OLD_NAME, "stale.txt".into(), None).is_none());
        p.clear(); // 溢出后补扫，残留旧配对必须作废
        match p.handle(&root, FILE_ACTION_RENAMED_NEW_NAME, "after_overflow.txt".into(), info()) {
            Some(Ev::Add { rel, .. }) => assert_eq!(rel, "after_overflow.txt"),
            other => panic!("溢出后旧配对不应再拼成改名，实际 {other:?}"),
        }

        assert!(p.handle(&root, FILE_ACTION_RENAMED_OLD_NAME, "x.txt".into(), None).is_none());
        assert!(matches!(p.handle(&root, FILE_ACTION_MODIFIED, "other.log".into(), info()), Some(Ev::Mod { .. })));
        match p.handle(&root, FILE_ACTION_RENAMED_NEW_NAME, "y.txt".into(), info()) {
            Some(Ev::Ren { old, new, .. }) => { assert_eq!(old, "x.txt"); assert_eq!(new, "y.txt"); }
            other => panic!("跨普通事件的改名对仍应配对，实际 {other:?}"),
        }
    }
}
