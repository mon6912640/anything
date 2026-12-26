//! 原生控件回归测试；显式启用的程序测试仅扫描隔离的临时目录，不注册右键菜单。
use super::*;
use anything::index::{F_DIR, Index, NONE};
use anything::query::{self, Query};
use anything::util::fold;

unsafe extern "system" fn test_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NOTIFY {
            let hdr = &*(lp as *const NMHDR);
            if hdr.code == NM_CUSTOMDRAW {
                return list_custom_draw(&mut *(lp as *mut NMLVCUSTOMDRAW));
            }
            if hdr.code == LVN_GETDISPINFOW {
                let info = &mut *(lp as *mut NMLVDISPINFOW);
                if info.item.mask & LVIF_TEXT != 0 {
                    info.item.pszText = windows_sys::core::w!("test.txt") as *mut u16;
                }
            }
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}

struct TestWindow(HWND);
impl TestWindow {
    fn new() -> Self {
        unsafe {
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            });
            let instance = GetModuleHandleW(null());
            let class = windows_sys::core::w!("AnythingUiRegressionTests");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(test_proc),
                hInstance: instance,
                lpszClassName: class,
                ..std::mem::zeroed()
            });
            let hwnd = CreateWindowExW(0, class, class, WS_OVERLAPPEDWINDOW,
                0, 0, 640, 480, null_mut(), null_mut(), instance, null());
            assert!(!hwnd.is_null());
            Self(hwnd)
        }
    }

    fn control(&self, class: *const u16, style: u32) -> HWND {
        unsafe {
            let hwnd = CreateWindowExW(0, class, windows_sys::core::w!(""),
                WS_CHILD | WS_VISIBLE | style, 0, 0, 600, 400, self.0,
                null_mut(), GetModuleHandleW(null()), null());
            assert!(!hwnd.is_null());
            hwnd
        }
    }
}
impl Drop for TestWindow {
    fn drop(&mut self) { unsafe { DestroyWindow(self.0); } }
}

struct Render {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}
impl Render {
    fn new(list: HWND) -> Self {
        unsafe {
            let screen = GetDC(list);
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, 600, 400);
            ReleaseDC(list, screen);
            assert!(!dc.is_null() && !bitmap.is_null());
            let previous = SelectObject(dc, bitmap);
            let result = Self { dc, bitmap, previous };
            result.paint(list);
            result
        }
    }

    fn paint(&self, list: HWND) {
        unsafe {
            send(list, WM_PRINT, self.dc as usize,
                (PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND) as isize);
        }
    }

    fn row_color(&self, list: HWND, row: usize, x: i32) -> u32 {
        unsafe {
            let mut rect = RECT { left: LVIR_BOUNDS as i32, ..std::mem::zeroed() };
            assert_ne!(send(list, LVM_GETITEMRECT, row, &mut rect as *mut _ as isize), 0);
            GetPixel(self.dc, x, (rect.top + rect.bottom) / 2)
        }
    }

    fn save(&self, name: &str) {
        unsafe {
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = 600;
            info.bmiHeader.biHeight = -400;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut pixels = vec![0u8; 600 * 400 * 4];
            // GetDIBits 要求位图未选入 DC。
            SelectObject(self.dc, self.previous);
            let rows = GetDIBits(self.dc, self.bitmap, 0, 400,
                pixels.as_mut_ptr() as *mut c_void, &mut info, DIB_RGB_COLORS);
            SelectObject(self.dc, self.bitmap);
            assert_eq!(rows, 400);
            let mut bmp = Vec::new();
            bmp.extend_from_slice(b"BM");
            bmp.extend_from_slice(&(54u32 + pixels.len() as u32).to_le_bytes());
            bmp.extend_from_slice(&[0u8; 4]);
            bmp.extend_from_slice(&54u32.to_le_bytes());
            bmp.extend_from_slice(std::slice::from_raw_parts(
                &info.bmiHeader as *const _ as *const u8, 40));
            bmp.extend_from_slice(&pixels);
            let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/ui-validation");
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join(name), bmp).unwrap();
        }
    }
}
impl Drop for Render {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

#[test]
fn native_list_stripes_selection_scroll_and_refresh() {
    let parent = TestWindow::new();
    let list = parent.control(WC_LISTVIEWW, LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS);
    unsafe {
        SetWindowTheme(list, wide("Explorer").as_ptr(), null());
        send(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0,
            (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
        for (i, width) in [250, 350].into_iter().enumerate() {
            let column = LVCOLUMNW {
                mask: LVCF_WIDTH | LVCF_TEXT,
                cx: width,
                pszText: windows_sys::core::w!("Column") as *mut u16,
                ..std::mem::zeroed()
            };
            send(list, LVM_INSERTCOLUMNW, i, &column as *const _ as isize);
        }
        send(list, LVM_SETITEMCOUNT, 100, 0);
        let render = Render::new(list);
        let check = |row| {
            let expected = if row % 2 == 0 { GetSysColor(COLOR_WINDOW) } else { 0x00F5F5F5 };
            for x in [200, 500] {
                assert_eq!(render.row_color(list, row, x), expected, "row={row}, x={x}");
            }
        };
        for row in 0..6 { check(row); }
        render.save("zebra.bmp");

        // 选中浅灰行：默认高亮应覆盖整行的条纹背景。
        let state = LVITEMW { stateMask: LVIS_SELECTED, state: LVIS_SELECTED, ..std::mem::zeroed() };
        send(list, LVM_SETITEMSTATE, 1, &state as *const _ as isize);
        render.paint(list);
        let selected = render.row_color(list, 1, 500);
        assert_ne!(selected, 0x00F5F5F5);
        assert_eq!(selected, render.row_color(list, 1, 200));
        render.save("zebra-selected.bmp");
        let state = LVITEMW { stateMask: LVIS_SELECTED, ..std::mem::zeroed() };
        send(list, LVM_SETITEMSTATE, 1, &state as *const _ as isize);

        send(list, LVM_ENSUREVISIBLE, 61, 0);
        render.paint(list);
        check(61);
        check(60);
        send(list, LVM_SETITEMCOUNT, 4, 0);
        send(list, LVM_ENSUREVISIBLE, 0, 0);
        render.paint(list);
        for row in 0..4 { check(row); }
    }
}

#[test]
fn empty_queries_never_start_a_search() {
    for text in ["", "  \t ", "\"\"", "path:", "under:", "regex:"] {
        assert!(is_empty_query(text), "应按空查询处理：{text:?}");
    }
    for text in ["needle", "file:", "folder:", "ext:rs", "under:C:\\", "regex:("] {
        assert!(!is_empty_query(text), "不是空查询：{text:?}");
    }
}

#[test]
fn rename_name_and_selection_rules() {
    for ok in ["a.txt", "中文 名.rs", ".gitignore", "COM0.log", "LPT10", "CONSOLE.txt", "a b"] {
        assert_eq!(rename_name_err(ok), None, "应允许：{ok:?}");
    }
    for bad in [
        "", ".", "..", "a/b.txt", r"a\b", "a:b", "a?b", "a\"b", "a|b", "a<b",
        "trail.", "trail ", "CON", "con.txt", "PRN", "AUX", "NUL.txt", "COM1", "lpt9.log", "a\nb",
    ] {
        assert!(rename_name_err(bad).is_some(), "应拒绝：{bad:?}");
    }
    assert_eq!(rename_sel_end("report.final.txt", false), "report.final".encode_utf16().count());
    assert_eq!(rename_sel_end("中文.资料.txt", false), "中文.资料".encode_utf16().count());
    assert_eq!(rename_sel_end(".gitignore", false), ".gitignore".encode_utf16().count());
    assert_eq!(rename_sel_end("a.b", true), 3);
    assert_eq!(rename_new_path(r"C:\foo.txt", "bar.txt").as_deref(), Some(r"C:\bar.txt"));
    assert_eq!(rename_new_path(r"D:\dir\中文.txt", "新 名.txt").as_deref(), Some(r"D:\dir\新 名.txt"));
    assert_eq!(rename_new_path(r"\\server\share\f.txt", "g.txt").as_deref(), Some(r"\\server\share\g.txt"));
    assert_eq!(rename_new_path("C:\\", "x"), None);
}

#[test]
fn index_has_path_finds_live_entries_across_roots() {
    use anything::index::NONE;
    let roots = vec!["C:".to_string(), r"D:\work".to_string()];
    let mut ix = Index::new();
    let c_root = ix.push("C:", b"c:", None, NONE, F_DIR, 0, 0);
    let dir = ix.push("dir", b"dir", None, c_root, F_DIR, 0, 0);
    ix.push("中文.txt", &fold("中文.txt"), None, dir, 0, 1, 1);
    let d_root = ix.push(r"D:\work", &fold(r"D:\work"), None, NONE, F_DIR, 0, 0);
    ix.push("a.rs", b"a.rs", None, d_root, 0, 1, 1);

    assert!(index_has_path(&ix, &roots, r"C:\dir\中文.txt"));
    assert!(index_has_path(&ix, &roots, r"c:\DIR"));
    assert!(index_has_path(&ix, &roots, r"D:\work\a.rs"));
    assert!(index_has_path(&ix, &roots, r"C:"));
    assert!(!index_has_path(&ix, &roots, r"C:\dir2\中文.txt"));
    assert!(!index_has_path(&ix, &roots, r"D:\work\missing.rs"));

    ix.mark_deleted(dir);
    assert!(!index_has_path(&ix, &roots, r"C:\dir"), "已删除条目不视为存在");
    ix.push("dir", b"dir", None, c_root, F_DIR, 0, 0);
    assert!(index_has_path(&ix, &roots, r"C:\dir"), "同名新条目应找到");
}

#[test]
fn native_virtual_list_label_edit_lifecycle() {
    let parent = TestWindow::new();
    let list = parent.control(WC_LISTVIEWW, LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS);
    unsafe {
        let column = LVCOLUMNW {
            mask: LVCF_WIDTH | LVCF_TEXT,
            cx: 250,
            pszText: windows_sys::core::w!("名称") as *mut u16,
            ..std::mem::zeroed()
        };
        send(list, LVM_INSERTCOLUMNW, 0, &column as *const _ as isize);
        send(list, LVM_SETITEMCOUNT, 3, 0);
        let focus_it = LVITEMW { state: LVIS_FOCUSED | LVIS_SELECTED, stateMask: LVIS_FOCUSED | LVIS_SELECTED, ..std::mem::zeroed() };
        send(list, LVM_SETITEMSTATE, 0, &focus_it as *const _ as isize);
        SetFocus(list);
        let base_style = GetWindowLongW(list, GWL_STYLE);
        assert_eq!(base_style & LVS_EDITLABELS as i32, 0, "平时不启用 LVS_EDITLABELS");

        SetWindowLongW(list, GWL_STYLE, base_style | LVS_EDITLABELS as i32);
        let edit = send(list, LVM_EDITLABELW, 0, 0) as HWND;
        assert!(!edit.is_null());
        assert_eq!(send(list, LVM_GETEDITCONTROL, 0, 0), edit as isize);

        let mut buf = vec![0u16; 64];
        let n = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        assert_eq!(String::from_utf16_lossy(&buf[..n as usize]), "test.txt");

        send(edit, WM_KEYDOWN, VK_ESCAPE as usize, 0);
        assert_eq!(send(list, LVM_GETEDITCONTROL, 0, 0), 0, "Esc 后应关闭内联编辑框");
        SetWindowLongW(list, GWL_STYLE, GetWindowLongW(list, GWL_STYLE) & !(LVS_EDITLABELS as i32));
        assert_eq!(GetWindowLongW(list, GWL_STYLE) & LVS_EDITLABELS as i32, 0);
    }
}

#[test]
fn selection_restore_is_computed_from_result_ids() {
    let old = Selection {
        clear_rows: vec![1, 2, 3],
        focus: Some(20),
        selected: HashSet::from([10, 20, 30]),
        clear_all: false,
        generation: 7,
    };
    // 索引整体替换后编号对应的是别的条目，不能按编号恢复
    assert!(restore_selection(&[5, 30, 20, 10], 8, &old).is_empty());
    let restored = restore_selection(&[5, 30, 20, 10], 7, &old);
    assert_eq!(restored, vec![
        (1, LVIS_SELECTED),
        (2, LVIS_SELECTED | LVIS_FOCUSED),
        (3, LVIS_SELECTED),
    ]);
}

#[test]
fn native_virtual_list_reset_clears_selection_without_all_item_state() {
    let parent = TestWindow::new();
    let list = parent.control(WC_LISTVIEWW, LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS);
    const N: usize = 1_000_000;
    unsafe {
        send(list, LVM_SETITEMCOUNT, N, 0);
        for row in [1, 999_999] {
            let item = LVITEMW { stateMask: LVIS_SELECTED, state: LVIS_SELECTED, ..std::mem::zeroed() };
            send(list, LVM_SETITEMSTATE, row, &item as *const _ as isize);
        }
        let focus = LVITEMW { stateMask: LVIS_FOCUSED, state: LVIS_FOCUSED, ..std::mem::zeroed() };
        send(list, LVM_SETITEMSTATE, 2, &focus as *const _ as isize);
        assert_eq!(send(list, LVM_GETSELECTEDCOUNT, 0, 0), 2);

        reset_list(list, N);

        assert_eq!(send(list, LVM_GETITEMCOUNT, 0, 0), N as isize);
        assert_eq!(send(list, LVM_GETSELECTEDCOUNT, 0, 0), 0);
        assert_eq!(send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize), -1);
    }
}

/// 测量：选中很多行时，一次保留选择的实时刷新在界面线程上要花多久。
/// 步骤和 selection_snapshot、on_result 一样：逐个取出选中行，再逐行清掉、逐行恢复。
#[test]
#[ignore = "测量用，手动运行：cargo test refresh_cost -- --ignored --nocapture"]
fn native_refresh_cost_with_large_selection() {
    let parent = TestWindow::new();
    let list = parent.control(WC_LISTVIEWW, LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS);
    for n in [1_000usize, 10_000, 50_000, 200_000, 1_000_000] {
        unsafe {
            reset_list(list, n);
            let all = LVITEMW { stateMask: LVIS_SELECTED, state: LVIS_SELECTED, ..std::mem::zeroed() };
            send(list, LVM_SETITEMSTATE, usize::MAX, &all as *const _ as isize);
            assert_eq!(send(list, LVM_GETSELECTEDCOUNT, 0, 0) as usize, n);

            let t = Instant::now();
            let mut rows = Vec::new();
            let mut i: isize = -1;
            loop {
                i = send(list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize);
                if i < 0 {
                    break;
                }
                rows.push(i as usize);
            }
            let snapshot = t.elapsed();

            let t = Instant::now();
            send(list, LVM_SETITEMCOUNT, n, (LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL) as isize);
            let clear = LVITEMW { stateMask: LVIS_SELECTED | LVIS_FOCUSED, ..std::mem::zeroed() };
            for &r in &rows {
                send(list, LVM_SETITEMSTATE, r, &clear as *const _ as isize);
            }
            for &r in &rows {
                send(list, LVM_SETITEMSTATE, r, &all as *const _ as isize);
            }
            let restore = t.elapsed();
            // 选中很多时的做法：一次调用清掉全部选择
            let t = Instant::now();
            send(list, LVM_SETITEMSTATE, usize::MAX, &clear as *const _ as isize);
            let clear_all = t.elapsed();
            assert_eq!(send(list, LVM_GETSELECTEDCOUNT, 0, 0), 0);
            println!(
                "选中 {:>7} 行：逐行（取出 {:>5.0} ms + 清除恢复 {:>6.0} ms）合计 {:>6.0} ms；一次清空 {:>5.1} ms",
                n,
                snapshot.as_secs_f64() * 1000.0,
                restore.as_secs_f64() * 1000.0,
                (snapshot + restore).as_secs_f64() * 1000.0,
                clear_all.as_secs_f64() * 1000.0
            );
        }
    }
}

#[test]
fn native_edit_directory_query_then_type_and_search() {
    let parent = TestWindow::new();
    let edit = parent.control(windows_sys::core::w!("EDIT"), ES_AUTOHSCROLL as u32);
    for directory in [r"C:\work\hl-dev", r"C:\My Docs", r"C:\中文 资料!", r"C:\work\hl-dev\"] {
        let query = dir_query(directory);
        set_search_text(edit, &query);
        let mut start = 0u32;
        let mut end = 0u32;
        unsafe {
            send(edit, EM_GETSEL, &mut start as *mut _ as usize, &mut end as *mut _ as isize);
            let length = query.encode_utf16().count() as u32;
            assert_eq!((start, end), (length, length));
            assert!(get_text(edit).ends_with(' '));
            send(edit, EM_REPLACESEL, 1, wide("needle").as_ptr() as isize);
        }
        assert_eq!(get_text(edit), format!("{query}needle"));
        let mut index = Index::new();
        let root_name = directory.trim_end_matches('\\');
        let root = index.push(root_name, &fold(root_name), None, NONE, F_DIR, 0, 0);
        let other = index.push("C:\\outside", b"c:\\outside", None, NONE, F_DIR, 0, 0);
        let expected = index.push("needle.txt", b"needle.txt", None, root, 0, 10, 0);
        index.push("unrelated.txt", b"unrelated.txt", None, root, 0, 10, 0);
        index.push("needle.txt", b"needle.txt", None, other, 0, 10, 0);
        index.rebuild_map();
        let parsed = Query::parse(&get_text(edit), false).unwrap();
        assert_eq!(query::search(&index, &parsed, &|| false).unwrap(), vec![expected], "{directory}");
    }
}

#[test]
fn main_window_initial_center_matches_work_area() {
    let parent = TestWindow::new();
    unsafe {
        SetWindowPos(parent.0, null_mut(), 0, 0, 1100, 700, SWP_NOZORDER);
        center_on_work_area(parent.0);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        assert_ne!(GetMonitorInfoW(MonitorFromWindow(parent.0, MONITOR_DEFAULTTOPRIMARY), &mut mi), 0);
        let mut wr: RECT = std::mem::zeroed();
        assert_ne!(GetWindowRect(parent.0, &mut wr), 0);
        let wa = mi.rcWork;
        let wcx = (wr.left + wr.right) / 2;
        let wcy = (wr.top + wr.bottom) / 2;
        let pcx = (wa.left + wa.right) / 2;
        let pcy = (wa.top + wa.bottom) / 2;
        assert!((pcx - wcx).abs() <= 2 && (pcy - wcy).abs() <= 2,
            "主窗口初始位置应居中于工作区: work=({pcx},{pcy}), win=({wcx},{wcy})");
    }
}

#[test]
fn column_auto_fit_fills_width_and_keeps_fixed_columns_visible() {
    // 默认场景：1100 窗口开 360 预览，列表约 717 宽，四列之和必须恰好等于可视宽。
    let avail = 717;
    let w = alloc_columns(avail, [260, 340], Some(210), 96, 126, 100, 100);
    assert_eq!(w.iter().sum::<i32>(), avail);
    assert_eq!(&w[2..], &[96, 126]);
    assert!(w[0] >= 100 && w[1] >= 100);
    assert_eq!(w[0] + w[1] + w[2], 591, "大小列必须在可视区内完整出现");

    for avail in [0, 50, 150, 350, 450, 717, 1100, 2400] {
        for measured in [None, Some(40), Some(900), Some(3000)] {
            let cur = [260, 340];
            let w = alloc_columns(avail, cur, measured, 96, 126, 100, 100);
            assert_eq!(w.iter().sum::<i32>(), avail, "avail={avail} widths={w:?}");
            assert!(w.iter().all(|&x| x >= 0));
        }
    }
}

#[test]
fn saved_window_rect_visibility_check() {
    unsafe {
        let mon = MonitorFromWindow(null_mut(), MONITOR_DEFAULTTOPRIMARY);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        assert_ne!(GetMonitorInfoW(mon, &mut mi), 0);
        let wa = mi.rcWork;
        assert!(win_rect_visible(wa.left + 50, wa.top + 50, 800, 600));
        assert!(!win_rect_visible(500_000, 500_000, 800, 600), "屏幕外坐标不应恢复");
        assert!(!win_rect_visible(wa.left, wa.top, 80, 40), "过小的窗口尺寸视为无效");
    }
}

static SETTINGS_UI_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn native_settings_save_cancel_and_defaults() {
    let _serial = SETTINGS_UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    use std::sync::{Arc, Mutex};

    let parent = TestWindow::new();
    let saved = Arc::new(Mutex::new(Vec::new()));
    let mut custom = Config::default();
    let tmp_root = std::env::temp_dir().to_string_lossy().to_string();
    custom.set_roots(vec![tmp_root, r"C:\".into()]);
    custom.set_excludes(vec!["Node_Modules".into(), r"D:\Temp\".into()]);
    custom.hotkey = "Ctrl+Alt+Space".into();
    custom.rescan_on_start = anything::config::Rescan::Off;
    custom.threads = 7;
    custom.hdd_threads = 3;
    custom.pinyin = false;

    let open = |config: Config, saved: &Arc<Mutex<Vec<settings::Preferences>>>| {
        let saved = Arc::clone(saved);
        settings::show(parent.0, config, true, false, null_mut(), move |prefs| {
            saved.lock().unwrap().push(prefs);
            Ok(())
        });
        let window = unsafe { FindWindowW(wide("AnythingSettingsWindow").as_ptr(), null()) };
        assert!(!window.is_null());
        assert_eq!(unsafe { IsWindowEnabled(parent.0) }, 0);
        window
    };

    unsafe {
        SetWindowPos(parent.0, null_mut(), 120, 100, 900, 700, SWP_NOZORDER);
    }
    let window = open(custom.clone(), &saved);
    unsafe {
        let mut pr: RECT = std::mem::zeroed();
        let mut wr: RECT = std::mem::zeroed();
        GetWindowRect(parent.0, &mut pr);
        GetWindowRect(window, &mut wr);
        let pcx = pr.left + (pr.right - pr.left) / 2;
        let pcy = pr.top + (pr.bottom - pr.top) / 2;
        let wcx = wr.left + (wr.right - wr.left) / 2;
        let wcy = wr.top + (wr.bottom - wr.top) / 2;
        assert!((pcx - wcx).abs() <= 2 && (pcy - wcy).abs() <= 2,
            "设置窗口应居中于主窗口: owner center=({pcx},{pcy}), settings center=({wcx},{wcy})");
        assert_eq!(get_text(GetDlgItem(window, settings::ROOTS as i32)), custom.roots.join("\r\n"));
        assert_eq!(get_text(GetDlgItem(window, settings::EXCLUDES as i32)), "Node_Modules\r\nD:\\Temp");
        SetWindowTextW(GetDlgItem(window, settings::THREADS as i32), wide("9").as_ptr());
        SendMessageW(window, WM_COMMAND, settings::SAVE, 0);
        assert!(IsWindow(window) == 0);
        assert_ne!(IsWindowEnabled(parent.0), 0);
    }
    {
        let records = saved.lock().unwrap();
        assert_eq!(records.len(), 1);
        let prefs = &records[0];
        assert_eq!(prefs.config.roots, custom.roots);
        assert_eq!(prefs.config.excludes, custom.excludes);
        assert_eq!(prefs.config.hotkey, custom.hotkey);
        assert_eq!(prefs.config.threads, 9);
        assert_eq!(prefs.config.hdd_threads, 3);
        assert!(!prefs.config.pinyin);
        assert!(prefs.autostart);
        assert!(!prefs.context_menu);
    }

    let window = open(custom, &saved);
    unsafe {
        SendMessageW(window, WM_COMMAND, settings::DEFAULTS, 0);
        assert_eq!(get_text(GetDlgItem(window, settings::THREADS as i32)), "12");
        assert_eq!(get_text(GetDlgItem(window, settings::HOTKEY as i32)), "Ctrl+Alt+F");
        assert_eq!(SendMessageW(GetDlgItem(window, settings::PINYIN as i32), BM_GETCHECK, 0, 0), BST_CHECKED as isize);
        assert_eq!(SendMessageW(GetDlgItem(window, settings::AUTOSTART as i32), BM_GETCHECK, 0, 0), BST_UNCHECKED as isize,
            "恢复默认应重置开机自动启动");
        assert_eq!(SendMessageW(GetDlgItem(window, settings::CONTEXT_MENU as i32), BM_GETCHECK, 0, 0), BST_UNCHECKED as isize,
            "恢复默认应重置右键菜单勾选");
        assert_eq!(saved.lock().unwrap().len(), 1, "恢复默认不能提前保存");
        SendMessageW(window, WM_COMMAND, settings::CANCEL, 0);
        assert!(IsWindow(window) == 0);
        assert_ne!(IsWindowEnabled(parent.0), 0);
    }
    assert_eq!(saved.lock().unwrap().len(), 1, "取消不能调用保存回调");
}

#[test]
fn settings_pure_helpers_and_hotkey_capture_rules() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_F1, VK_SPACE};

    assert_eq!(settings::hotkey_text_for_key(b'k' as u32, MOD_CONTROL | MOD_ALT), None, "虚拟键应为大写 A-Z 码");
    assert_eq!(settings::hotkey_text_for_key(b'K' as u32, MOD_CONTROL | MOD_ALT), Some("Ctrl+Alt+K".into()));
    assert_eq!(settings::hotkey_text_for_key(b'K' as u32, MOD_CONTROL | MOD_SHIFT), Some("Ctrl+Shift+K".into()));
    assert_eq!(settings::hotkey_text_for_key(b'7' as u32, MOD_WIN | MOD_ALT), Some("Alt+Win+7".into()));
    assert_eq!(settings::hotkey_text_for_key(VK_SPACE as u32, MOD_ALT), Some("Alt+Space".into()));
    assert_eq!(settings::hotkey_text_for_key(VK_F1 as u32 + 11, MOD_CONTROL), Some("Ctrl+F12".into()));
    assert_eq!(settings::hotkey_text_for_key(b'K' as u32, MOD_SHIFT), None, "单独 Shift+字母不允许录成全局热键");
    assert_eq!(settings::hotkey_text_for_key(b'K' as u32, 0), None, "裸字母不允许录成全局热键");
    assert_eq!(settings::hotkey_text_for_key(VK_SHIFT as u32, MOD_SHIFT), None, "纯修饰键不录入");

    assert_eq!(
        settings::dedup_paths(vec!["D:\\Work".into(), "d:\\work".into(), "D:\\Work2".into(), "D:\\Work".into()]),
        vec!["D:\\Work".to_string(), "D:\\Work2".to_string()]
    );
    assert!(settings::text_contains_path("D:\\Work\r\nC:\\Temp", " d:\\work\\ "));
    assert!(!settings::text_contains_path("D:\\Work\r\nC:\\Temp", "D:\\Work2"));

    let missing = settings::missing_local_roots(&[
        r"C:\".into(),
        std::env::temp_dir().to_string_lossy().to_string(),
        r"Z:\anything_definitely_missing_987654".into(),
        r"\\nonexistent-host-for-test\share".into(),
    ]);
    assert_eq!(missing, vec![r"Z:\anything_definitely_missing_987654".to_string()], "只报告本地不存在目录，不探测 UNC");

    assert!(change_hotkey("Ctrl+Alt+F", "   ").is_ok(), "留空热键应视为关闭快捷键而不是报错");
}

unsafe extern "system" fn collect_child(hwnd: HWND, lp: LPARAM) -> windows_sys::core::BOOL {
    unsafe {
        let v = &mut *(lp as *mut Vec<HWND>);
        v.push(hwnd);
        1
    }
}

#[test]
fn settings_layout_no_overlap_esc_and_error_focus() {
    let _serial = SETTINGS_UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let parent = TestWindow::new();
    unsafe {
        SetWindowPos(parent.0, null_mut(), 80, 60, 900, 700, SWP_NOZORDER);
        let open = || {
            settings::show(parent.0, Config::default(), true, true, null_mut(), |_| Ok(()));
            let w = FindWindowW(wide("AnythingSettingsWindow").as_ptr(), null());
            assert!(!w.is_null());
            w
        };

        // 1) 客户区尺寸与排版不重叠、底部按钮对齐
        let window = open();
        let dpi = GetDpiForWindow(window);
        let mut cr: RECT = std::mem::zeroed();
        GetClientRect(window, &mut cr);
        assert_eq!(cr.right - cr.left, settings::CLIENT_W * dpi as i32 / 96);
        assert_eq!(cr.bottom - cr.top, settings::CLIENT_H * dpi as i32 / 96);

        let mut children: Vec<HWND> = Vec::new();
        EnumChildWindows(window, Some(collect_child), &mut children as *mut Vec<HWND> as LPARAM);
        let mut rects: Vec<(HWND, RECT)> = children.iter().filter(|&&h| {
            let style = GetWindowLongW(h, GWL_STYLE) as u32;
            style & BS_GROUPBOX as u32 == 0 && IsWindowVisible(h) != 0
        }).map(|&h| {
            let mut r: RECT = std::mem::zeroed();
            GetWindowRect(h, &mut r);
            (h, r)
        }).collect();
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let (ha, a) = rects[i];
                let (hb, b) = rects[j];
                let overlap = a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
                assert!(!overlap, "子控件矩形不应重叠: {ha:?} ({},{})-({},{}) 与 {hb:?} ({},{})-({},{})",
                    a.left, a.top, a.right, a.bottom, b.left, b.top, b.right, b.bottom);
            }
        }
        let group = children.iter().find(|&&h| GetWindowLongW(h, GWL_STYLE) as u32 & BS_GROUPBOX as u32 != 0).copied().unwrap();
        let mut gr: RECT = std::mem::zeroed();
        GetWindowRect(group, &mut gr);
        let mut dr: RECT = std::mem::zeroed();
        let mut xr: RECT = std::mem::zeroed();
        GetWindowRect(GetDlgItem(window, settings::DEFAULTS as i32), &mut dr);
        GetWindowRect(GetDlgItem(window, settings::CANCEL as i32), &mut xr);
        assert_eq!(dr.left, gr.left, "恢复默认按钮左缘与分组框对齐");
        assert_eq!(xr.right, gr.right, "取消按钮右缘与分组框对齐");
        rects.clear();

        // 2) 恢复默认三个复选框；热键子类 Backspace 清空
        let hotkey = GetDlgItem(window, settings::HOTKEY as i32);
        SendMessageW(hotkey, WM_KEYDOWN, VK_BACK as usize, 0);
        assert_eq!(get_text(hotkey), "", "热键框内 Backspace 清空");
        SetWindowTextW(hotkey, wide("Ctrl+Alt+K").as_ptr());
        SendMessageW(hotkey, WM_KEYDOWN, VK_RIGHT as usize, 0);
        assert_eq!(get_text(hotkey), "Ctrl+Alt+K", "普通按键不被热键子类吞掉");
        SendMessageW(window, WM_COMMAND, settings::DEFAULTS, 0);
        assert_eq!(SendMessageW(GetDlgItem(window, settings::AUTOSTART as i32), BM_GETCHECK, 0, 0), 0);
        assert_eq!(SendMessageW(GetDlgItem(window, settings::CONTEXT_MENU as i32), BM_GETCHECK, 0, 0), 0);

        // 3) 线程数越界保存：弹提示后焦点与选中定位到出错输入框
        let hdd = GetDlgItem(window, settings::HDD_THREADS as i32);
        SetWindowTextW(hdd, wide("99").as_ptr());
        let closer = std::thread::spawn(|| {
            let title = wide("无法保存设置");
            let cls = wide("#32770");
            let mut seen = false;
            for _ in 0..600 {
                let dlg = FindWindowW(cls.as_ptr(), title.as_ptr());
                if dlg.is_null() {
                    if seen { break; }
                } else {
                    seen = true;
                    PostMessageW(dlg, WM_SYSCOMMAND, SC_CLOSE as usize, 0);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        SendMessageW(window, WM_COMMAND, settings::SAVE, 0);
        closer.join().unwrap();
        let mut gi: GUITHREADINFO = std::mem::zeroed();
        gi.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
        assert_ne!(GetGUIThreadInfo(GetWindowThreadProcessId(window, null_mut()), &mut gi), 0);
        assert_eq!(gi.hwndFocus, hdd, "保存报错后焦点应回到出错的机械盘线程输入框");
        assert_eq!(IsWindow(window) != 0, true, "校验失败时设置窗口保留");

        // 4) Esc 通过 handle_message 关闭设置窗口
        SendMessageW(window, WM_COMMAND, settings::CANCEL, 0);
        assert_eq!(IsWindow(window), 0);
        let window = open();
        let threads = GetDlgItem(window, settings::THREADS as i32);
        SetFocus(threads);
        let mut m: MSG = std::mem::zeroed();
        m.hwnd = threads;
        m.message = WM_KEYDOWN;
        m.wParam = VK_ESCAPE as usize;
        m.lParam = 0x0001_0001;
        let handled = settings::handle_message(&mut m);
        assert!(handled, "IsDialogMessageW 应接管 Esc");
        assert_eq!(IsWindow(window), 0, "Esc 应关闭设置窗口");
        assert_ne!(IsWindowEnabled(parent.0), 0, "关闭设置后主窗口恢复可用");
    }
}

#[test]
fn hotkey_parser_accepts_supported_combinations_and_rejects_invalid_input() {
    assert_eq!(parse_hotkey("Ctrl+Alt+F"), Some((MOD_CONTROL | MOD_ALT, 'F' as u32)));
    assert_eq!(parse_hotkey(" shift + space "), Some((MOD_SHIFT, VK_SPACE as u32)));
    assert_eq!(parse_hotkey("Win+F24"), Some((MOD_WIN, VK_F24 as u32)));
    for invalid in ["", "Ctrl+Alt", "Ctrl+Unknown", "Ctrl+F25"] {
        assert_eq!(parse_hotkey(invalid), None, "{invalid}");
    }
}

/// 运行前构建 release，并设置 ANYTHING_UI_TEST_EXE；需要没有其他 anything 实例。
#[test]
#[ignore = "explicitly launch the built application in an isolated test data directory"]
fn executable_path_cold_start_and_existing_instance() {
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    struct RunningApp(Child);
    impl Drop for RunningApp {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !condition() {
            assert!(Instant::now() < deadline, "application did not reach expected UI state");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn remote_text(edit: HWND) -> String {
        unsafe {
            let length = send(edit, WM_GETTEXTLENGTH, 0, 0).max(0) as usize;
            let mut text = vec![0u16; length + 1];
            let got = send(edit, WM_GETTEXT, text.len(), text.as_mut_ptr() as isize).max(0) as usize;
            String::from_utf16_lossy(&text[..got])
        }
    }
    fn replace_text(edit: HWND, text: &str) {
        unsafe {
            send(edit, EM_SETSEL, 0, -1);
            send(edit, EM_REPLACESEL, 1, wide(text).as_ptr() as isize);
        }
    }
    fn append_and_check(edit: HWND, list: HWND, directory: &str, initial_count: isize) {
        let query = dir_query(directory);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let text = remote_text(edit);
            let count = unsafe { send(list, LVM_GETITEMCOUNT, 0, 0) };
            if Instant::now() >= deadline {
                let window = unsafe { GetParent(edit) };
                let status = unsafe { GetDlgItem(window, 102) };
                eprintln!("status={:?}, textlength={}, err={}", remote_text(status), unsafe { GetWindowTextLengthW(edit) }, unsafe { GetLastError() });
            }
            if text == query && count == initial_count { break; }
            assert!(Instant::now() < deadline, "expected text={query:?}, count={initial_count}; actual text={text:?}, count={count}");
            std::thread::sleep(Duration::from_millis(20));
        }
        unsafe {
            let selection = send(edit, EM_GETSEL, 0, 0) as u32;
            let length = query.encode_utf16().count() as u32;
            assert_eq!((selection & 0xffff, selection >> 16), (length, length));
            assert!(remote_text(edit).ends_with(' '));
            send(edit, EM_REPLACESEL, 1, wide("needle").as_ptr() as isize);
        }
        assert_eq!(remote_text(edit), format!("{query}needle"));
        wait_until(|| unsafe { send(list, LVM_GETITEMCOUNT, 0, 0) == 1 });
    }

    unsafe {
        assert!(FindWindowW(wide(CLASS).as_ptr(), null()).is_null(),
            "close existing anything instances before this explicit test");
    }
    let executable = std::env::var_os("ANYTHING_UI_TEST_EXE")
        .expect("set ANYTHING_UI_TEST_EXE to the executable being verified");
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target").join("ui-validation").join(format!("runtime-{}", std::process::id()));
    let first = data.join("files").join("plain");
    let second = data.join("files").join("中文 My Docs!");
    for directory in [&first, &second] {
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(directory.join("needle.txt"), b"matching file").unwrap();
        std::fs::write(directory.join("unrelated.txt"), b"other file").unwrap();
    }
    std::fs::write(second.join("third.txt"), b"third file").unwrap();
    std::fs::write(data.join("settings.ini"), format!(
        "roots={}\nexcludes=\nhotkey=Ctrl+Alt+Shift+F12\nrescan_on_start=0\nthreads=2\npinyin=1\n",
        data.join("files").display())).unwrap();

    let mut running = RunningApp(Command::new(&executable)
        .args(["--path", first.to_str().unwrap()])
        .env("ANYTHING_DATA_DIR", &data).spawn().unwrap());
    let mut window = null_mut();
    wait_until(|| {
        assert!(running.0.try_wait().unwrap().is_none(), "application exited early");
        unsafe { window = FindWindowW(wide(CLASS).as_ptr(), null()); }
        !window.is_null()
    });
    unsafe {
        let mut process_id = 0;
        GetWindowThreadProcessId(window, &mut process_id);
        assert_eq!(process_id, running.0.id(), "must only address our test process");
        let mut edit = null_mut();
        let mut list = null_mut();
        wait_until(|| {
            edit = FindWindowExW(window, null_mut(), windows_sys::core::w!("Edit"), null());
            list = FindWindowExW(window, null_mut(), WC_LISTVIEWW, null());
            !edit.is_null() && !list.is_null()
        });
        append_and_check(edit, list, first.to_str().unwrap(), 2);
        println!("cold-start --path: separator, caret and search results passed");

        // 与资源管理器右键菜单使用完全相同的启动参数，走已有实例的 WM_COPYDATA 分支。
        let mut invocation = Command::new(&executable)
            .args(["--path", second.to_str().unwrap()])
            .env("ANYTHING_DATA_DIR", &data).spawn().unwrap();
        wait_until(|| invocation.try_wait().unwrap().is_some());
        assert!(invocation.wait().unwrap().success());
        assert!(running.0.try_wait().unwrap().is_none());
        assert_eq!(FindWindowW(wide(CLASS).as_ptr(), null()), window);
        append_and_check(edit, list, second.to_str().unwrap(), 3);
        println!("existing-instance --path: separator, caret and search results passed");

        // 普通隐藏再唤出：焦点回到搜索框并全选旧查询，输入一次即可完整替换。
        let previous = remote_text(edit);
        assert!(!previous.is_empty());
        PostMessageW(window, WM_CLOSE, 0, 0);
        wait_until(|| IsWindowVisible(window) == 0);
        PostMessageW(window, WM_APP_SHOW, 0, 0);
        let thread = GetWindowThreadProcessId(window, null_mut());
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut start = 0u32;
            let mut end = 0u32;
            send(edit, EM_GETSEL, &mut start as *mut _ as usize, &mut end as *mut _ as isize);
            let mut info: GUITHREADINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            let got_info = GetGUIThreadInfo(thread, &mut info) != 0;
            let ready = IsWindowVisible(window) != 0
                && got_info
                && info.hwndFocus == edit
                && start == 0
                && end as usize == previous.encode_utf16().count();
            if ready { break; }
            assert!(Instant::now() < deadline,
                "show state: visible={}, got_info={}, focus={:?}, edit={:?}, selection={}..{}, expected=0..{}, foreground={:?}",
                IsWindowVisible(window), got_info, info.hwndFocus, edit, start, end,
                previous.encode_utf16().count(), GetForegroundWindow());
            std::thread::sleep(Duration::from_millis(20));
        }
        send(edit, EM_REPLACESEL, 1, wide("needle").as_ptr() as isize);
        assert_eq!(remote_text(edit), "needle");
        wait_until(|| send(list, LVM_GETITEMCOUNT, 0, 0) == 2);
        println!("hide-and-show: search box focused, old query fully selected and replaced");

        // 搜索成功后手动清空：应立即得到空列表，进程继续响应。
        replace_text(edit, "");
        wait_until(|| send(list, LVM_GETITEMCOUNT, 0, 0) == 0);
        assert!(running.0.try_wait().unwrap().is_none());
        println!("clear-after-search: empty results without a background match-all passed");

        // F2 原地改名：默认选中不含扩展名的主文件名；确认后由实时监视更新列表；Esc 取消不落盘。
        // 注意跨进程不能发带指针的 LVM_SETITEMSTATE，这里用真实鼠标点击选中第一行。
        fn click_row0(list: HWND) {
            unsafe {
                let hdr = send(list, LVM_GETHEADER, 0, 0) as HWND;
                let mut hr: RECT = std::mem::zeroed();
                let mut lr: RECT = std::mem::zeroed();
                assert!(GetWindowRect(hdr, &mut hr) != 0);
                assert!(GetWindowRect(list, &mut lr) != 0);
                let mut pt = POINT { x: lr.left + 30, y: hr.bottom + 10 };
                assert!(ScreenToClient(list, &mut pt) != 0);
                let lp = (((pt.y as u32) & 0xffff) << 16 | ((pt.x as u32) & 0xffff)) as isize;
                PostMessageW(list, WM_LBUTTONDOWN, 1, lp);
                PostMessageW(list, WM_LBUTTONUP, 0, lp);
            }
        }
        fn row0_selected(list: HWND) -> bool {
            unsafe {
                send(list, LVM_GETSELECTEDCOUNT, 0, 0) >= 1
                    && send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) == 0
            }
        }

        let ae_cli = std::path::Path::new(&executable).parent().unwrap().join("ae.exe");
        replace_text(edit, "third");
        wait_until(|| running.0.try_wait().unwrap().is_none() && send(list, LVM_GETITEMCOUNT, 0, 0) == 1);
        click_row0(list);
        wait_until(|| row0_selected(list));
        PostMessageW(list, WM_KEYDOWN, VK_F2 as usize, 0);
        let mut label_edit = null_mut();
        wait_until(|| {
            label_edit = FindWindowExW(list, null_mut(), windows_sys::core::w!("Edit"), null());
            !label_edit.is_null()
        });
        assert_eq!(remote_text(label_edit), "third.txt");
        let mut sel_start = 0u32;
        let mut sel_end = 0u32;
        send(label_edit, EM_GETSEL, &mut sel_start as *mut _ as usize, &mut sel_end as *mut _ as isize);
        assert_eq!((sel_start, sel_end), (0, 5), "F2 默认只选中主文件名 third");
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(send(list, LVM_GETEDITCONTROL, 0, 0), label_edit as isize, "改名期间自动刷新不得关闭输入框");
        let t_ren = Instant::now();
        replace_text(label_edit, "renamed-新.txt");
        PostMessageW(label_edit, WM_KEYDOWN, VK_RETURN as usize, 0);
        wait_until(|| {
            running.0.try_wait().unwrap().is_none()
                && send(list, LVM_GETEDITCONTROL, 0, 0) == 0
                && second.join("renamed-新.txt").exists()
                && !second.join("third.txt").exists()
        });
        // 改名后由 WM_APP_RENAMED 立即刷新（跳过 1.5s 节流），且成功时不得弹出“重命名失败”对话框。
        wait_until(|| send(list, LVM_GETITEMCOUNT, 0, 0) == 0);
        assert!(t_ren.elapsed() < Duration::from_millis(1200), "改名后列表刷新过慢: {:?}", t_ren.elapsed());
        assert!(FindWindowW(wide("#32770").as_ptr(), wide("重命名").as_ptr()).is_null(), "成功改名不应弹出失败对话框");
        let found = Command::new(&ae_cli).args(["-count", "renamed-"]).env("ANYTHING_DATA_DIR", &data).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&found.stdout).trim(), "1", "ae 应搜到改名后的文件");
        println!("F2 rename: inline edit, stem selection, live index update passed");

        replace_text(edit, "unrelated");
        wait_until(|| send(list, LVM_GETITEMCOUNT, 0, 0) == 2);
        click_row0(list);
        wait_until(|| row0_selected(list));
        PostMessageW(list, WM_KEYDOWN, VK_F2 as usize, 0);
        wait_until(|| {
            label_edit = FindWindowExW(list, null_mut(), windows_sys::core::w!("Edit"), null());
            !label_edit.is_null()
        });
        replace_text(label_edit, "should-not-exist.txt");
        PostMessageW(label_edit, WM_KEYDOWN, VK_ESCAPE as usize, 0);
        wait_until(|| send(list, LVM_GETEDITCONTROL, 0, 0) == 0);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!first.join("should-not-exist.txt").exists() && !second.join("should-not-exist.txt").exists());
        assert!(first.join("unrelated.txt").exists() && second.join("unrelated.txt").exists());
        replace_text(edit, "");
        wait_until(|| send(list, LVM_GETITEMCOUNT, 0, 0) == 0);
        println!("F2 rename Esc cancel: no file touched passed");

        // 真实主菜单打开设置，只改线程数：保存到隔离目录，且不得重建索引。
        let index_before = std::fs::read(data.join("index.bin")).unwrap();
        PostMessageW(window, WM_COMMAND, IDM_SETTINGS, 0);
        let mut settings_window = null_mut();
        wait_until(|| {
            settings_window = FindWindowW(wide("AnythingSettingsWindow").as_ptr(), null());
            !settings_window.is_null()
        });
        let mut threads = null_mut();
        wait_until(|| {
            threads = GetDlgItem(settings_window, settings::THREADS as i32);
            !threads.is_null()
        });
        replace_text(threads, "3");
        assert_eq!(remote_text(threads), "3");
        SendMessageW(settings_window, WM_COMMAND, settings::SAVE, 0);
        wait_until(|| FindWindowW(wide("AnythingSettingsWindow").as_ptr(), null()).is_null());
        let saved = std::fs::read_to_string(data.join("settings.ini")).unwrap();
        assert!(saved.contains("threads=3\n"), "{saved}");
        assert!(saved.contains(&format!("roots={}\n", data.join("files").display())), "{saved}");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(std::fs::read(data.join("index.bin")).unwrap(), index_before, "普通选项保存不应重扫或改写索引");
        assert!(running.0.try_wait().unwrap().is_none());
        println!("settings-window: save applied without rescanning or rewriting the index");

        // 首次启动主窗口居中；用户移动并调整大小后退出，下次启动恢复保存的位置与尺寸。
        let (mx, my, mw, mh);
        {
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            assert_ne!(GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTOPRIMARY), &mut mi), 0);
            let wa = mi.rcWork;
            let mut wr: RECT = std::mem::zeroed();
            GetWindowRect(window, &mut wr);
            let (w, h) = (wr.right - wr.left, wr.bottom - wr.top);
            let exp_x = (wa.left + (wa.right - wa.left - w) / 2).clamp(wa.left, (wa.right - w).max(wa.left));
            let exp_y = (wa.top + (wa.bottom - wa.top - h) / 2).clamp(wa.top, (wa.bottom - h).max(wa.top));
            assert!((wr.left - exp_x).abs() <= 2 && (wr.top - exp_y).abs() <= 2,
                "首次启动主窗口应居中: actual=({},{}), expected=({},{})", wr.left, wr.top, exp_x, exp_y);

            let tx = wa.left + 80;
            let ty = wa.top + 60;
            SetWindowPos(window, null_mut(), tx, ty, 840, 560, SWP_NOZORDER);
            PostMessageW(window, WM_EXITSIZEMOVE, 0, 0);
            let mut mr: RECT = std::mem::zeroed();
            GetWindowRect(window, &mut mr);
            (mx, my, mw, mh) = (mr.left, mr.top, mr.right - mr.left, mr.bottom - mr.top);
        }

        // 正常退出以保存索引，再以空搜索框启动。索引加载完成通知不能触发全量搜索。
        PostMessageW(window, WM_COMMAND, IDM_EXIT, 0);
        wait_until(|| running.0.try_wait().unwrap().is_some());
        assert!(running.0.wait().unwrap().success());
        running.0 = Command::new(&executable).env("ANYTHING_DATA_DIR", &data).spawn().unwrap();
        window = null_mut();
        wait_until(|| {
            assert!(running.0.try_wait().unwrap().is_none(), "application exited after restart");
            window = FindWindowW(wide(CLASS).as_ptr(), null());
            !window.is_null()
        });
        let mut process_id = 0;
        GetWindowThreadProcessId(window, &mut process_id);
        assert_eq!(process_id, running.0.id());
        wait_until(|| {
            edit = FindWindowExW(window, null_mut(), windows_sys::core::w!("Edit"), null());
            list = FindWindowExW(window, null_mut(), WC_LISTVIEWW, null());
            !edit.is_null() && !list.is_null()
        });
        let ae = std::path::Path::new(&executable).parent().unwrap().join("ae.exe");
        wait_until(|| {
            let out = Command::new(&ae).arg("-status").env("ANYTHING_DATA_DIR", &data).output().unwrap();
            String::from_utf8_lossy(&out.stdout).contains("已索引 8 个对象")
        });
        assert_eq!(send(list, LVM_GETITEMCOUNT, 0, 0), 0);
        replace_text(edit, "needle");
        wait_until(|| send(list, LVM_GETITEMCOUNT, 0, 0) == 2);
        replace_text(edit, "");
        wait_until(|| send(list, LVM_GETITEMCOUNT, 0, 0) == 0);
        assert!(running.0.try_wait().unwrap().is_none());
        println!("restart-with-saved-index: no automatic empty search; search and clear still work");

        wait_until(|| {
            let mut wr: RECT = std::mem::zeroed();
            GetWindowRect(window, &mut wr);
            (wr.left - mx).abs() <= 6 && (wr.top - my).abs() <= 6
                && ((wr.right - wr.left) - mw).abs() <= 6 && ((wr.bottom - wr.top) - mh).abs() <= 6
        });
        let ui_saved = std::fs::read_to_string(data.join("ui.ini")).unwrap();
        assert!(ui_saved.contains("win_x=") && ui_saved.contains("win_w="), "ui.ini 应保存主窗口位置: {ui_saved}");
        println!("window placement: first-run centered and user position restored on restart passed");
    }
}

/// 显式运行的大索引主进程压测；索引和设置均放在隔离目录，不访问真实文件。
#[test]
#[ignore = "explicit stress test with a synthetic one-million-entry saved index"]
fn executable_large_index_search_clear_stress() {
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};

    struct RunningApp(Child);
    impl Drop for RunningApp {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !condition() {
            assert!(Instant::now() < deadline, "large-index UI test timed out");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn controls(window: HWND) -> (HWND, HWND) {
        let mut edit = null_mut();
        let mut list = null_mut();
        wait_until(|| unsafe {
            edit = FindWindowExW(window, null_mut(), windows_sys::core::w!("Edit"), null());
            list = FindWindowExW(window, null_mut(), WC_LISTVIEWW, null());
            !edit.is_null() && !list.is_null()
        });
        (edit, list)
    }
    fn replace_text(edit: HWND, text: &str) {
        unsafe {
            send(edit, EM_SETSEL, 0, -1);
            send(edit, EM_REPLACESEL, 1, wide(text).as_ptr() as isize);
        }
    }
    fn wait_count(app: &mut Child, list: HWND, expected: usize) -> u128 {
        let start = Instant::now();
        wait_until(|| unsafe {
            assert!(app.try_wait().unwrap().is_none(), "application exited during stress test");
            send(list, LVM_GETITEMCOUNT, 0, 0) == expected as isize
        });
        start.elapsed().as_millis()
    }

    unsafe {
        assert!(FindWindowW(wide(CLASS).as_ptr(), null()).is_null(), "close existing anything instances before stress test");
    }
    let files: usize = std::env::var("ANYTHING_UI_STRESS_ITEMS").ok().and_then(|s| s.parse().ok()).unwrap_or(1_000_000);
    assert!(files >= 10_000);
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("ui-validation")
        .join(format!("stress-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let root_path = data.join("watched");
    std::fs::create_dir_all(&root_path).unwrap();
    std::fs::write(data.join("settings.ini"), format!("roots={}\nexcludes=\nhotkey=Ctrl+Alt+Shift+F11\nrescan_on_start=0\nthreads=2\npinyin=0\n", root_path.display())).unwrap();

    const DIRS: usize = 244;
    let started = Instant::now();
    let mut ix = Index::with_capacity(files + DIRS + 5, files * 24);
    let root_name = root_path.to_string_lossy();
    let root = ix.push_nomap(&root_name, &anything::util::fold(&root_name), None, NONE, F_DIR, 0, 0);
    let mut dirs = Vec::new();
    for d in 0..DIRS {
        let name = format!("dir{d:04}");
        dirs.push(ix.push_nomap(&name, name.as_bytes(), None, root, F_DIR, 0, 0));
    }
    for name in ["m-order-dir", "z-order-dir"] {
        let dir_path = root_path.join(name);
        std::fs::create_dir(&dir_path).unwrap();
        let dir = ix.push_nomap(name, &anything::util::fold(name), None, root, F_DIR, 0, 0);
        let file = "order-probe.txt";
        std::fs::write(dir_path.join(file), b"x").unwrap();
        ix.push_nomap(file, &anything::util::fold(file), None, dir, 0, 1, 1);
    }
    for i in 0..files {
        let stem = if i % 10 == 0 { "document" } else { "file" };
        let name = format!("{stem}{:07}.txt", (i * 7919) % files);
        ix.push_nomap(&name, name.as_bytes(), None, dirs[i % DIRS], 0, 0, 0);
    }
    anything::store::save(&ix, &data.join("index.bin")).unwrap();
    let total = ix.len();
    drop(ix);
    println!("stress setup: {total} entries saved in {} ms", started.elapsed().as_millis());

    let executable = std::env::var_os("ANYTHING_UI_TEST_EXE").expect("set ANYTHING_UI_TEST_EXE to the executable being verified");
    let mut running = RunningApp(Command::new(&executable).env("ANYTHING_DATA_DIR", &data).spawn().unwrap());
    let mut window = null_mut();
    wait_until(|| unsafe {
        window = FindWindowW(wide(CLASS).as_ptr(), null());
        !window.is_null()
    });
    let (mut edit, mut list) = controls(window);
    let ae = std::path::Path::new(&executable).parent().unwrap().join("ae.exe");
    let cli = |args: &[&str]| {
        let output = Command::new(&ae).args(args).env("ANYTHING_DATA_DIR", &data).output().unwrap();
        assert!(output.status.success(), "ae failed: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    let status = format!("已索引 {} 个对象", anything::util::group_digits(total as u64));
    wait_until(|| {
        let out = Command::new(&ae).arg("-status").env("ANYTHING_DATA_DIR", &data).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&status)
    });
    let status_after_live = format!("已索引 {} 个对象", anything::util::group_digits(total as u64 + 1));
    // 等待初始排序名次建立，之后测试实时目录移动对路径顺序的影响。
    std::thread::sleep(Duration::from_millis(500));

    let initial_path = cli(&["-s", "path", "-n", "1", "order-probe"]);
    assert!(initial_path.trim_end().ends_with("m-order-dir\\order-probe.txt"), "initial path order: {initial_path:?}");
    std::fs::rename(root_path.join("z-order-dir"), root_path.join("a-order-dir")).unwrap();
    wait_until(|| cli(&["-s", "path", "-n", "1", "order-probe"]).trim_end().ends_with("a-order-dir\\order-probe.txt"));

    std::fs::write(root_path.join("a-live.txt"), b"x").unwrap();
    wait_until(|| cli(&["-name", "-sort", "name", "-n", "1", "txt"]).trim() == "a-live.txt");

    for (query, expected) in [("file", files * 9 / 10), ("document", files / 10), ("file", files * 9 / 10)] {
        let search_ms = {
            replace_text(edit, query);
            wait_count(&mut running.0, list, expected)
        };
        let clear_ms = {
            replace_text(edit, "");
            wait_count(&mut running.0, list, 0)
        };
        assert!(clear_ms < 5_000, "clearing {expected} results took {clear_ms} ms");
        println!("stress UI: {query:?} -> {expected} results in {search_ms} ms; clear in {clear_ms} ms");
    }

    // 旧搜索尚未完成时清空，取消后旧结果不得重新填回列表。
    replace_text(edit, "file");
    std::thread::sleep(Duration::from_millis(100));
    replace_text(edit, "document");
    replace_text(edit, "");
    wait_count(&mut running.0, list, 0);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(unsafe { send(list, LVM_GETITEMCOUNT, 0, 0) }, 0, "cancelled search repopulated an empty query");
    assert!(running.0.try_wait().unwrap().is_none());
    println!("stress UI: rapid query replacement and cancellation passed");

    // 带保存索引重启后重复大结果搜索和清空。
    unsafe { PostMessageW(window, WM_COMMAND, IDM_EXIT, 0); }
    wait_until(|| running.0.try_wait().unwrap().is_some());
    assert!(running.0.wait().unwrap().success());
    running.0 = Command::new(&executable).env("ANYTHING_DATA_DIR", &data).spawn().unwrap();
    window = null_mut();
    wait_until(|| unsafe {
        window = FindWindowW(wide(CLASS).as_ptr(), null());
        !window.is_null()
    });
    (edit, list) = controls(window);
    wait_until(|| {
        let out = Command::new(&ae).arg("-status").env("ANYTHING_DATA_DIR", &data).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&status_after_live)
    });
    std::thread::sleep(Duration::from_millis(500));
    replace_text(edit, "file");
    let restart_search_ms = wait_count(&mut running.0, list, files * 9 / 10);
    replace_text(edit, "");
    let restart_clear_ms = wait_count(&mut running.0, list, 0);
    assert!(restart_clear_ms < 5_000);
    println!("stress restart: search in {restart_search_ms} ms; clear in {restart_clear_ms} ms");

    unsafe { PostMessageW(window, WM_COMMAND, IDM_EXIT, 0); }
    wait_until(|| running.0.try_wait().unwrap().is_some());
    assert!(running.0.wait().unwrap().success());
    std::fs::remove_dir_all(&data).unwrap();
}
