//! 原生 Win32 设置窗口。只有用户点击“保存”才调用回调写入配置。

use std::collections::HashSet;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};

use anything::config::{Config, Rescan};
use anything::util::{fold, wide};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_WINDOW, DEFAULT_GUI_FONT, GetMonitorInfoW, GetStockObject, GetSysColor, GetSysColorBrush, HBRUSH, HDC, HFONT,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, SetBkColor, SetBkMode, TRANSPARENT, UpdateWindow,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED, EM_SETSEL};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, SetFocus, VK_BACK, VK_CONTROL, VK_DELETE, VK_F1,
    VK_F24, VK_MENU, VK_OEM_3, VK_SHIFT, VK_SPACE,
};
use windows_sys::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, DefSubclassProc, SHBrowseForFolderW, SHGetPathFromIDListW,
    SetWindowSubclass,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const ROOTS: usize = 5001;
pub const EXCLUDES: usize = 5002;
pub const HOTKEY: usize = 5003;
pub const RESCAN: usize = 5004;
pub const THREADS: usize = 5005;
pub const HDD_THREADS: usize = 5006;
pub const PINYIN: usize = 5007;
pub const AUTOSTART: usize = 5008;
pub const CONTEXT_MENU: usize = 5009;
const BROWSE_ROOTS: usize = 5010;
const BROWSE_EXCLUDES: usize = 5011;
pub const SAVE: usize = 5012;
pub const CANCEL: usize = 5013;
pub const DEFAULTS: usize = 5014;
pub const HOTKEY_CLEAR: usize = 5015;

const CLASS: &str = "AnythingSettingsWindow";
static WINDOW: AtomicIsize = AtomicIsize::new(0);

/// 设置窗口客户区尺寸（逻辑像素），外框尺寸经 AdjustWindowRectEx 换算。
pub const CLIENT_W: i32 = 600;
const GROUP1_Y: i32 = 12;
const GROUP1_H: i32 = 124;
const GROUP2_Y: i32 = GROUP1_Y + GROUP1_H + 12;
const GROUP2_H: i32 = 316;
const GROUP3_Y: i32 = GROUP2_Y + GROUP2_H + 12;
const GROUP3_H: i32 = 102;
const NOTE_Y: i32 = GROUP3_Y + GROUP3_H + 10;
const BTN_Y: i32 = NOTE_Y + 28;
pub const CLIENT_H: i32 = BTN_Y + 28 + 16;

const GROUP_X: i32 = 20;
const GROUP_W: i32 = 560;
const IX: i32 = 36;
const IR: i32 = 564;
const IW: i32 = 528;
const LABEL_W: i32 = 120;
const CTRL_X: i32 = 164;

pub struct Preferences {
    pub config: Config,
    pub autostart: bool,
    pub context_menu: bool,
}

struct SettingsWindow {
    hwnd: HWND,
    owner: HWND,
    font: HFONT,
    dpi: u32,
    roots: HWND,
    excludes: HWND,
    hotkey: HWND,
    rescan: HWND,
    threads: HWND,
    hdd_threads: HWND,
    pinyin: HWND,
    autostart: HWND,
    context_menu: HWND,
    ex_hint: HWND,
    item_excludes: Vec<String>,
    initial: Option<(Config, bool, bool)>,
    on_save: Box<dyn FnMut(Preferences) -> Result<(), String>>,
}

fn scale(dpi: u32, v: i32) -> i32 {
    v * dpi as i32 / 96
}

unsafe fn text(hwnd: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&buf[..got])
    }
}

unsafe fn set_text(hwnd: HWND, value: &str) {
    unsafe { SetWindowTextW(hwnd, wide(value).as_ptr()) };
}

fn lines(value: String) -> Vec<String> {
    value.lines().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// 路径去重：忽略大小写（Windows 路径不区分大小写），保留第一次出现的顺序。
pub(crate) fn dedup_paths(items: Vec<String>) -> Vec<String> {
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    items.into_iter().filter(|s| seen.insert(fold(s))).collect()
}

/// 文本框里是否已经有同一目录（忽略首尾空格和末尾反斜杠、忽略大小写）。
pub(crate) fn text_contains_path(text: &str, path: &str) -> bool {
    let p = path.trim().trim_end_matches('\\');
    text.lines().any(|line| {
        let l = line.trim().trim_end_matches('\\');
        !l.is_empty() && l.eq_ignore_ascii_case(p)
    })
}

/// 返回本地（非 UNC 网络路径）且不存在的目录，供保存时提示；网络路径不在界面线程探测以免卡死。
pub(crate) fn missing_local_roots(roots: &[String]) -> Vec<String> {
    roots.iter().filter(|r| !r.starts_with(r"\\") && !std::path::Path::new(r.as_str()).is_dir()).cloned().collect()
}

/// 热键捕获：把虚拟键码 + 修饰键转成 parse_hotkey 能识别的规范文本。
/// 要求至少带 Ctrl、Alt、Win 之一，避免把裸字母/空格录成全局热键后劫持正常打字。
pub(crate) fn hotkey_text_for_key(vk: u32, mods: u32) -> Option<String> {
    if mods & (MOD_CONTROL | MOD_ALT | MOD_WIN) == 0 {
        return None;
    }
    let key = if (VK_F1 as u32..=VK_F24 as u32).contains(&vk) {
        format!("F{}", vk - VK_F1 as u32 + 1)
    } else if (b'A' as u32..=b'Z' as u32).contains(&vk) {
        ((vk as u8) as char).to_string()
    } else if (b'0' as u32..=b'9' as u32).contains(&vk) {
        ((vk as u8) as char).to_string()
    } else if vk == VK_SPACE as u32 {
        "Space".to_string()
    } else if vk == VK_OEM_3 as u32 {
        "`".to_string()
    } else {
        return None;
    };
    let mut out = String::new();
    for (bit, name) in [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
        if mods & bit != 0 {
            out.push_str(name);
            out.push('+');
        }
    }
    out.push_str(&key);
    Some(out)
}

fn current_mods() -> u32 {
    let mut m = 0u32;
    unsafe {
        if GetKeyState(VK_CONTROL as i32) < 0 { m |= MOD_CONTROL; }
        if GetKeyState(VK_MENU as i32) < 0 { m |= MOD_ALT; }
        if GetKeyState(VK_SHIFT as i32) < 0 { m |= MOD_SHIFT; }
        if GetKeyState(0x5b) < 0 || GetKeyState(0x5c) < 0 { m |= MOD_WIN; }
    }
    m
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0x5b | 0x5c | 0xa0..=0xa5)
}

unsafe extern "system" fn hotkey_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wp as u32;
                let mods = current_mods();
                if is_modifier_vk(vk) {
                    return DefSubclassProc(h, msg, wp, lp);
                }
                if vk == VK_BACK as u32 || vk == VK_DELETE as u32 {
                    set_text(h, "");
                    return 0;
                }
                if mods == MOD_CONTROL {
                    match vk {
                        x if x == b'A' as u32 => {
                            SendMessageW(h, EM_SETSEL as u32, 0, -1);
                            return 0;
                        }
                        x if x == b'C' as u32 || x == b'X' as u32 || x == b'V' as u32 => {
                            return DefSubclassProc(h, msg, wp, lp);
                        }
                        _ => {}
                    }
                }
                if let Some(s) = hotkey_text_for_key(vk, mods) {
                    set_text(h, &s);
                    SendMessageW(h, EM_SETSEL as u32, 0, -1);
                    return 0;
                }
                if mods & (MOD_CONTROL | MOD_ALT | MOD_WIN) != 0 {
                    return 0;
                }
                return DefSubclassProc(h, msg, wp, lp);
            }
            WM_CHAR | WM_SYSCHAR => {
                if wp < 0x20 || current_mods() & (MOD_CONTROL | MOD_ALT) != 0 {
                    return 0;
                }
            }
            WM_SETFOCUS => {
                SendMessageW(h, EM_SETSEL as u32, 0, -1);
            }
            _ => {}
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}

unsafe fn focus_control(hwnd: HWND) {
    unsafe {
        SetFocus(hwnd);
        SendMessageW(hwnd, EM_SETSEL as u32, 0, -1);
    }
}

impl SettingsWindow {
    unsafe fn control(&self, class: &str, value: &str, style: u32, ex: u32, id: usize, x: i32, y: i32, w: i32, h: i32) -> HWND {
        unsafe {
            let hwnd = CreateWindowExW(
                ex,
                wide(class).as_ptr(),
                wide(value).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                scale(self.dpi, x),
                scale(self.dpi, y),
                scale(self.dpi, w),
                scale(self.dpi, h),
                self.hwnd,
                id as HMENU,
                GetModuleHandleW(null()),
                null(),
            );
            SendMessageW(hwnd, WM_SETFONT, self.font as usize, 1);
            hwnd
        }
    }

    unsafe fn label(&self, value: &str, x: i32, y: i32, w: i32) {
        unsafe { self.control("STATIC", value, 0, 0, 0, x, y, w, 20) };
    }

    unsafe fn edit(&self, value: &str, id: usize, x: i32, y: i32, w: i32, h: i32, multiline: bool) -> HWND {
        let style = WS_TABSTOP | WS_VSCROLL
            | if multiline { ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | ES_WANTRETURN as u32 } else { ES_AUTOHSCROLL as u32 };
        unsafe { self.control("EDIT", value, style, WS_EX_CLIENTEDGE, id, x, y, w, h) }
    }

    unsafe fn number_edit(&self, value: &str, id: usize, x: i32, y: i32) -> HWND {
        let style = WS_TABSTOP | ES_AUTOHSCROLL as u32 | ES_NUMBER as u32;
        unsafe { self.control("EDIT", value, style, WS_EX_CLIENTEDGE, id, x, y, 60, 26) }
    }

    unsafe fn button(&self, value: &str, id: usize, x: i32, y: i32, w: i32, h: i32, style: i32) -> HWND {
        unsafe { self.control("BUTTON", value, WS_TABSTOP | style as u32, 0, id, x, y, w, h) }
    }

    unsafe fn create_controls(&mut self, config: &Config, autostart: bool, context_menu: bool) {
        unsafe {
            self.control("BUTTON", "常规", BS_GROUPBOX as u32, 0, 0, GROUP_X, GROUP1_Y, GROUP_W, GROUP1_H);
            self.label("全局呼出快捷键：", IX, GROUP1_Y + 28, LABEL_W);
            self.hotkey = self.edit(&config.hotkey, HOTKEY, CTRL_X, GROUP1_Y + 24, 210, 26, false);
            SetWindowSubclass(self.hotkey, Some(hotkey_proc), 1, 0);
            self.button("清除", HOTKEY_CLEAR, CTRL_X + 220, GROUP1_Y + 24, 64, 26, BS_PUSHBUTTON);
            self.label("点入后直接按 Ctrl/Alt/Win 组合键；留空则不启用全局热键", CTRL_X, GROUP1_Y + 56, IW - (CTRL_X - IX));
            self.pinyin = self.button("拼音首字母搜索", PINYIN, IX, GROUP1_Y + 86, 152, 24, BS_AUTOCHECKBOX);
            self.autostart = self.button("开机自动启动", AUTOSTART, IX + 178, GROUP1_Y + 86, 140, 24, BS_AUTOCHECKBOX);
            self.context_menu = self.button("资源管理器右键菜单", CONTEXT_MENU, IX + 340, GROUP1_Y + 86, 180, 24, BS_AUTOCHECKBOX);

            self.control("BUTTON", "索引", BS_GROUPBOX as u32, 0, 0, GROUP_X, GROUP2_Y, GROUP_W, GROUP2_H);
            self.label("索引目录（留空 = 所有本地固定磁盘）：", IX, GROUP2_Y + 28, 380);
            self.button("添加目录…", BROWSE_ROOTS, IR - 100, GROUP2_Y + 24, 100, 26, BS_PUSHBUTTON);
            self.roots = self.edit(&config.roots.join("\r\n"), ROOTS, IX, GROUP2_Y + 56, IW, 96, true);
            self.label("排除规则（目录名或完整路径）：", IX, GROUP2_Y + 166, 380);
            self.button("添加排除目录…", BROWSE_EXCLUDES, IR - 124, GROUP2_Y + 162, 124, 26, BS_PUSHBUTTON);
            self.excludes = self.edit(&config.excludes.join("\r\n"), EXCLUDES, IX, GROUP2_Y + 194, IW, 84, true);
            self.ex_hint = self.control("STATIC", "写目录名(如 node_modules)排除所有同名目录；写完整路径只排除该目录", 0, 0, 0, IX, GROUP2_Y + 284, IW, 20);

            self.control("BUTTON", "性能", BS_GROUPBOX as u32, 0, 0, GROUP_X, GROUP3_Y, GROUP_W, GROUP3_H);
            self.label("启动时重扫：", IX, GROUP3_Y + 28, LABEL_W);
            self.rescan = self.control("COMBOBOX", "", CBS_DROPDOWNLIST as u32 | WS_TABSTOP | WS_VSCROLL, 0, RESCAN, CTRL_X, GROUP3_Y + 24, 170, 200);
            for item in ["不重扫", "仅固态硬盘", "所有目录"] {
                SendMessageW(self.rescan, CB_ADDSTRING, 0, wide(item).as_ptr() as isize);
            }
            self.label("后台核对离线期间变化", CTRL_X + 182, GROUP3_Y + 28, 214);
            self.label("固态盘线程：", IX, GROUP3_Y + 64, LABEL_W);
            self.threads = self.number_edit(&config.threads.to_string(), THREADS, CTRL_X, GROUP3_Y + 60);
            self.label("机械盘线程：", 304, GROUP3_Y + 64, LABEL_W);
            self.hdd_threads = self.number_edit(&config.hdd_threads.to_string(), HDD_THREADS, 432, GROUP3_Y + 60);

            self.label("点“保存”后所有选项立即生效；索引范围变化时在后台重建索引（不影响当前搜索）", GROUP_X, NOTE_Y, GROUP_W);
            self.button("恢复默认", DEFAULTS, GROUP_X, BTN_Y, 100, 28, BS_PUSHBUTTON);
            self.button("取消", CANCEL, GROUP_X + GROUP_W - 90, BTN_Y, 90, 28, BS_PUSHBUTTON);
            self.button("保存", SAVE, GROUP_X + GROUP_W - 90 - 12 - 90, BTN_Y, 90, 28, BS_DEFPUSHBUTTON);
            self.set_config(config, autostart, context_menu);
        }
    }

    unsafe fn set_config(&mut self, config: &Config, autostart: bool, context_menu: bool) {
        self.item_excludes = config.item_excludes.clone();
        if !self.ex_hint.is_null() {
            let tip = if self.item_excludes.is_empty() {
                "写目录名(如 node_modules)排除所有同名目录；写完整路径只排除该目录".to_string()
            } else {
                format!("写目录名排除所有同名目录；另有 {} 项右键永久排除项（settings.ini 的 item_excludes 管理）", self.item_excludes.len())
            };
            unsafe { set_text(self.ex_hint, &tip); }
        }
        unsafe {
            set_text(self.roots, &config.roots.join("\r\n"));
            set_text(self.excludes, &config.excludes.join("\r\n"));
            set_text(self.hotkey, &config.hotkey);
            set_text(self.threads, &config.threads.to_string());
            set_text(self.hdd_threads, &config.hdd_threads.to_string());
            SendMessageW(self.rescan, CB_SETCURSEL, match config.rescan_on_start { Rescan::Off => 0, Rescan::Ssd => 1, Rescan::All => 2 }, 0);
            SendMessageW(self.pinyin, BM_SETCHECK, if config.pinyin { BST_CHECKED } else { BST_UNCHECKED } as usize, 0);
            SendMessageW(self.autostart, BM_SETCHECK, if autostart { BST_CHECKED } else { BST_UNCHECKED } as usize, 0);
            SendMessageW(self.context_menu, BM_SETCHECK, if context_menu { BST_CHECKED } else { BST_UNCHECKED } as usize, 0);
        }
    }

    unsafe fn read(&self) -> Result<Preferences, (String, HWND)> {
        unsafe {
            let mut config = Config::default();
            config.set_item_excludes(self.item_excludes.clone());
            config.set_roots(lines(text(self.roots)));
            config.roots = dedup_paths(config.roots.clone());
            config.set_excludes(lines(text(self.excludes)));
            config.set_excludes(dedup_paths(config.excludes.clone()));
            config.hotkey = text(self.hotkey).trim().to_string();
            config.rescan_on_start = match SendMessageW(self.rescan, CB_GETCURSEL, 0, 0) {
                0 => Rescan::Off,
                2 => Rescan::All,
                _ => Rescan::Ssd,
            };
            config.threads = text(self.threads).trim().parse::<usize>().ok().filter(|n| (1..=64).contains(n))
                .ok_or_else(|| ("固态盘线程数必须是 1～64 的整数".to_string(), self.threads))?;
            config.hdd_threads = text(self.hdd_threads).trim().parse::<usize>().ok().filter(|n| (1..=64).contains(n))
                .ok_or_else(|| ("机械盘线程数必须是 1～64 的整数".to_string(), self.hdd_threads))?;
            config.pinyin = SendMessageW(self.pinyin, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
            Ok(Preferences {
                config,
                autostart: SendMessageW(self.autostart, BM_GETCHECK, 0, 0) == BST_CHECKED as isize,
                context_menu: SendMessageW(self.context_menu, BM_GETCHECK, 0, 0) == BST_CHECKED as isize,
            })
        }
    }

    unsafe fn browse(&self, title: &str, target: HWND) {
        unsafe {
            let path = match self.pick_folder_modern(title) {
                Some(p) => p,
                None => self.browse_legacy(title),
            };
            let Some(path) = path else { return };
            let old = text(target);
            if text_contains_path(&old, &path) {
                SetFocus(target);
                return;
            }
            let value = if old.trim().is_empty() { path } else { format!("{}\r\n{}", old.trim_end(), path) };
            set_text(target, &value);
            SetFocus(target);
            SendMessageW(target, EM_SETSEL as u32, GetWindowTextLengthW(target) as usize, GetWindowTextLengthW(target) as isize);
        }
    }

    /// 现代文件夹选择对话框（支持粘贴路径、搜索、调整窗口大小）；返回 Some(内部结果) 表示对话框已成功展示。
    unsafe fn pick_folder_modern(&self, title: &str) -> Option<Option<String>> {
        use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree as CoTaskFree, CLSCTX_INPROC_SERVER};
        use windows::Win32::UI::Shell::{
            FILEOPENDIALOGOPTIONS, FOS_FILEMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
        };
        let dlg: IFileOpenDialog = unsafe {
            CoCreateInstance(&FileOpenDialog, None::<&windows::core::IUnknown>, CLSCTX_INPROC_SERVER)
        }.ok()?;
        let picked = (|| unsafe {
            let opts = dlg.GetOptions().unwrap_or_default();
            let want = FILEOPENDIALOGOPTIONS(opts.0 | FOS_PICKFOLDERS.0 | FOS_FILEMUSTEXIST.0);
            if dlg.SetOptions(want).is_err() {
                return None;
            }
            let tw: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = dlg.SetTitle(windows::core::PCWSTR(tw.as_ptr()));
            if dlg.Show(Some(windows::Win32::Foundation::HWND(self.hwnd as *mut core::ffi::c_void))).is_err() {
                return None;
            }
            let item = dlg.GetResult().ok()?;
            let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = pw.to_string().unwrap_or_default();
            CoTaskFree(Some(pw.0 as *const core::ffi::c_void));
            if path.is_empty() { None } else { Some(path) }
        })();
        Some(picked)
    }

    unsafe fn browse_legacy(&self, title: &str) -> Option<String> {
        unsafe {
            let title = wide(title);
            let mut bi: BROWSEINFOW = std::mem::zeroed();
            bi.hwndOwner = self.hwnd;
            bi.lpszTitle = title.as_ptr();
            bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
            let pidl = SHBrowseForFolderW(&bi);
            if pidl.is_null() {
                return None;
            }
            let mut path = vec![0u16; 32768];
            let ok = SHGetPathFromIDListW(pidl, path.as_mut_ptr());
            CoTaskMemFree(pidl.cast());
            if ok == 0 {
                return None;
            }
            let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
            Some(String::from_utf16_lossy(&path[..len]))
        }
    }

    fn show_error(&self, msg: &str, focus: HWND) {
        unsafe {
            MessageBoxW(self.hwnd, wide(msg).as_ptr(), wide("无法保存设置").as_ptr(), MB_OK | MB_ICONWARNING);
            if focus == self.hwnd {
                SetFocus(GetDlgItem(self.hwnd, SAVE as i32));
            } else {
                focus_control(focus);
            }
        }
    }

    unsafe fn command(&mut self, id: usize) {
        unsafe {
            match id {
                SAVE => {
                    let prefs = match self.read() {
                        Ok(p) => p,
                        Err((msg, focus)) => {
                            self.show_error(&msg, focus);
                            return;
                        }
                    };
                    let missing = missing_local_roots(&prefs.config.roots);
                    if !missing.is_empty() {
                        let mut list = missing.iter().take(8).cloned().collect::<Vec<_>>().join("\n");
                        if missing.len() > 8 {
                            list.push_str(&format!("\n… 共 {} 个", missing.len()));
                        }
                        let prompt = format!("以下索引目录不存在（可能暂时断开或路径写错）：\n\n{list}\n\n选“是”仍然保存，选“否”返回修改路径。");
                        if MessageBoxW(self.hwnd, wide(&prompt).as_ptr(), wide("索引目录不存在").as_ptr(), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
                            focus_control(self.roots);
                            return;
                        }
                    }
                    match (self.on_save)(prefs) {
                        Ok(()) => {
                            DestroyWindow(self.hwnd);
                        }
                        Err(e) => {
                            let focus = if e.contains("快捷键") { self.hotkey } else { self.hwnd };
                            self.show_error(&e, focus);
                        }
                    }
                }
                CANCEL => {
                    DestroyWindow(self.hwnd);
                }
                DEFAULTS => {
                    self.set_config(&Config::default(), false, false);
                }
                HOTKEY_CLEAR => {
                    set_text(self.hotkey, "");
                    focus_control(self.hotkey);
                }
                BROWSE_ROOTS => self.browse("选择要添加的索引目录", self.roots),
                BROWSE_EXCLUDES => self.browse("选择要排除的目录", self.excludes),
                _ => {}
            }
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                let cs = &*(lp as *const CREATESTRUCTW);
                let state = cs.lpCreateParams as *mut SettingsWindow;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
                (*state).hwnd = hwnd;
                (*state).dpi = GetDpiForWindow(hwnd);
                let (config, autostart, context_menu) = (*state).initial.take().unwrap();
                (*state).create_controls(&config, autostart, context_menu);
                WINDOW.store(hwnd as isize, Ordering::Release);
                return 0;
            }
            WM_CTLCOLORSTATIC => {
                let dc = wp as HDC;
                SetBkMode(dc, TRANSPARENT as i32);
                SetBkColor(dc, GetSysColor(COLOR_WINDOW));
                return GetSysColorBrush(COLOR_WINDOW) as LRESULT;
            }
            WM_COMMAND => {
                let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWindow;
                if !state.is_null() {
                    let id = wp & 0xffff;
                    if id == IDCANCEL as usize {
                        (*state).command(CANCEL);
                    } else {
                        (*state).command(id);
                    }
                }
                return 0;
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                return 0;
            }
            WM_NCDESTROY => {
                let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWindow;
                if !state.is_null() {
                    let state = Box::from_raw(state);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    EnableWindow(state.owner, 1);
                    SetForegroundWindow(state.owner);
                }
                WINDOW.store(0, Ordering::Release);
                return 0;
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// 居中在属主窗口上（属主最小化时居中在当前显示器），并限制在显示器工作区内。
pub(crate) unsafe fn center_on_owner(hwnd: HWND, owner: HWND) {
    unsafe {
        let mut wr: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut wr) == 0 {
            return;
        }
        let (w, h) = (wr.right - wr.left, wr.bottom - wr.top);
        let mut ar: RECT = std::mem::zeroed();
        let has_owner = !owner.is_null() && IsIconic(owner) == 0 && GetWindowRect(owner, &mut ar) != 0;

        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let anchor = if has_owner { owner } else { hwnd };
        let work = if GetMonitorInfoW(MonitorFromWindow(anchor, MONITOR_DEFAULTTONEAREST), &mut mi) != 0 {
            mi.rcWork
        } else {
            ar
        };
        if !has_owner {
            ar = work;
        }
        let x = (ar.left + (ar.right - ar.left - w) / 2).clamp(work.left, (work.right - w).max(work.left));
        let y = (ar.top + (ar.bottom - ar.top - h) / 2).clamp(work.top, (work.bottom - h).max(work.top));
        SetWindowPos(hwnd, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// 打开唯一的设置窗口。保存回调返回错误时窗口保留并显示原因。
pub fn show(
    owner: HWND,
    config: Config,
    autostart: bool,
    context_menu: bool,
    font: HFONT,
    on_save: impl FnMut(Preferences) -> Result<(), String> + 'static,
) {
    unsafe {
        let existing = WINDOW.load(Ordering::Acquire) as HWND;
        if !existing.is_null() && IsWindow(existing) != 0 {
            SetForegroundWindow(existing);
            return;
        }
        let instance = GetModuleHandleW(null());
        let class = wide(CLASS);
        let atom = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW + 1) as HBRUSH,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        });
        if atom == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            MessageBoxW(owner, wide("无法注册设置窗口").as_ptr(), wide("anything").as_ptr(), MB_OK | MB_ICONERROR);
            return;
        }
        let font = if font.is_null() { GetStockObject(DEFAULT_GUI_FONT) as HFONT } else { font };
        let dpi = GetDpiForWindow(owner).max(96);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_DLGMODALFRAME;
        let mut rc = RECT { left: 0, top: 0, right: scale(dpi, CLIENT_W), bottom: scale(dpi, CLIENT_H) };
        AdjustWindowRectEx(&mut rc, style, 0, ex_style);
        let state = Box::new(SettingsWindow {
            hwnd: null_mut(),
            owner,
            font,
            dpi,
            roots: null_mut(),
            excludes: null_mut(),
            hotkey: null_mut(),
            rescan: null_mut(),
            threads: null_mut(),
            hdd_threads: null_mut(),
            pinyin: null_mut(),
            autostart: null_mut(),
            context_menu: null_mut(),
            ex_hint: null_mut(),
            item_excludes: config.item_excludes.clone(),
            initial: Some((config, autostart, context_menu)),
            on_save: Box::new(on_save),
        });
        let raw = Box::into_raw(state);
        let hwnd = CreateWindowExW(
            ex_style,
            class.as_ptr(),
            wide("anything 设置").as_ptr(),
            style,
            0,
            0,
            rc.right - rc.left,
            rc.bottom - rc.top,
            owner,
            null_mut(),
            instance,
            raw.cast(),
        );
        if hwnd.is_null() {
            drop(Box::from_raw(raw));
            MessageBoxW(owner, wide("无法创建设置窗口").as_ptr(), wide("anything").as_ptr(), MB_OK | MB_ICONERROR);
            return;
        }
        center_on_owner(hwnd, owner);
        EnableWindow(owner, 0);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
    }
}

/// 让设置窗口支持 Tab、Enter、Esc 等标准对话框键盘导航。
pub fn handle_message(msg: &mut MSG) -> bool {
    unsafe {
        let hwnd = WINDOW.load(Ordering::Acquire) as HWND;
        !hwnd.is_null() && IsDialogMessageW(hwnd, msg) != 0
    }
}
