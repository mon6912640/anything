//! 「筛选搜索」的小输入对话框：先选预设标签，再按标签说明填入内容，程序内部拼好查询条件。

use std::collections::HashSet;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};

use anything::query::{Query, dir_query};
use anything::util::{fold, wide};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_WINDOW, CreatePen, CreateSolidBrush, DEFAULT_GUI_FONT, DeleteObject, DrawTextW, FillRect, GetStockObject,
    GetSysColor, GetSysColorBrush, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, PS_SOLID, RoundRect, SelectObject,
    SetBkColor, SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_SETCUEBANNER, ODT_BUTTON, ODS_SELECTED};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "AnythingFilterDialog";
pub const FILTER_OK_ID: usize = 6021;
pub const FILTER_CANCEL_ID: usize = 6022;
const OK_ID: usize = FILTER_OK_ID;
const CANCEL_ID: usize = FILTER_CANCEL_ID;
const EDIT_ID: usize = 6023;
static WINDOW: AtomicIsize = AtomicIsize::new(0);

const CLIENT_W: i32 = 660;
const CLIENT_H: i32 = 246;
const TAG_W: i32 = 116;
const TAG_H: i32 = 26;

/// 标签/卡片的配色（Win32 COLORREF：0x00BBGGRR），弹窗预设标签与主界面筛选卡片共用同一套颜色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub bg: u32,
    pub border: u32,
    pub fg: u32,
}

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

const fn mix_channel(a: u32, b: u32, shift: u32) -> u32 {
    let ca = (a >> shift) & 0xff;
    let cb = (b >> shift) & 0xff;
    (ca * 3 + cb) / 4
}

/// 选中态底色：在标签自身色系基础上稍微加深一点，仍然保持同色系可辨识。
pub fn active_palette(base: Palette, pressed: bool) -> Palette {
    let bg = if pressed {
        rgb(mix_channel(base.bg, base.border, 0), mix_channel(base.bg, base.border, 8), mix_channel(base.bg, base.border, 16))
    } else {
        base.bg
    };
    Palette { bg, border: base.border, fg: base.fg }
}

pub fn selected_palette(base: Palette) -> Palette {
    Palette {
        bg: rgb(mix_channel(base.bg, base.border, 0), mix_channel(base.bg, base.border, 8), mix_channel(base.bg, base.border, 16)),
        border: base.fg,
        fg: base.fg,
    }
}

/// 右键「临时排除」卡片的暖红配色。
pub const TEMP_EXCLUDE_PALETTE: Palette = Palette {
    bg: rgb(253, 230, 230),
    border: rgb(232, 150, 150),
    fg: rgb(155, 40, 40),
};

/// 8 个预设标签各自不同的主题色。
pub fn preset_palette(p: Preset) -> Palette {
    match p {
        Preset::General => Palette { bg: rgb(232, 241, 253), border: rgb(140, 185, 235), fg: rgb(25, 70, 140) },
        Preset::Ext => Palette { bg: rgb(230, 246, 236), border: rgb(140, 205, 165), fg: rgb(25, 105, 60) },
        Preset::Size => Palette { bg: rgb(240, 234, 252), border: rgb(185, 160, 230), fg: rgb(90, 55, 150) },
        Preset::Time => Palette { bg: rgb(227, 246, 248), border: rgb(135, 200, 208), fg: rgb(15, 100, 110) },
        Preset::ExcludeWord => Palette { bg: rgb(253, 240, 228), border: rgb(235, 180, 125), fg: rgb(150, 80, 20) },
        Preset::UnderDir => Palette { bg: rgb(244, 236, 228), border: rgb(195, 165, 135), fg: rgb(105, 70, 40) },
        Preset::PathInclude => Palette { bg: rgb(251, 230, 243), border: rgb(226, 155, 195), fg: rgb(150, 40, 95) },
        Preset::PathExclude => Palette { bg: rgb(252, 232, 224), border: rgb(228, 152, 126), fg: rgb(158, 58, 30) },
        Preset::FileOnly => Palette { bg: rgb(232, 235, 240), border: rgb(160, 170, 185), fg: rgb(60, 75, 95) },
        Preset::DirOnly => Palette { bg: rgb(253, 246, 214), border: rgb(226, 200, 105), fg: rgb(125, 95, 10) },
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Preset {
    General,
    Ext,
    Size,
    Time,
    ExcludeWord,
    UnderDir,
    PathInclude,
    PathExclude,
    FileOnly,
    DirOnly,
}

const TAGS: [Preset; 10] = [
    Preset::General,
    Preset::Ext,
    Preset::Size,
    Preset::Time,
    Preset::UnderDir,
    Preset::PathInclude,
    Preset::PathExclude,
    Preset::ExcludeWord,
    Preset::FileOnly,
    Preset::DirOnly,
];

pub fn preset_title(p: Preset) -> &'static str {
    match p {
        Preset::General => "通用",
        Preset::Ext => "扩展名",
        Preset::Size => "文件大小",
        Preset::Time => "修改时间",
        Preset::ExcludeWord => "排除词",
        Preset::UnderDir => "限定目录",
        Preset::PathInclude => "路径包含",
        Preset::PathExclude => "路径排除",
        Preset::FileOnly => "只看文件",
        Preset::DirOnly => "只看文件夹",
    }
}

/// (标签说明, 举例用法, 输入框占位提示)
pub fn preset_help(p: Preset) -> (&'static str, &'static str, &'static str) {
    match p {
        Preset::General => (
            "说明：直接输入搜索语法（进阶用法），输入内容原样作为筛选条件。",
            r"举例：ext:png;pdf、size:>10mb、*.rs、!草稿、regex:^a.*\.rs$",
            "输入查询语法，回车或点确定",
        ),
        Preset::Ext => (
            "说明：按扩展名筛选，只填扩展名本身即可，不需要写 ext:。",
            "举例：输入 png 或 .png；多个扩展名用逗号或分号分隔，如 png, jpg",
            "输入扩展名，如 png",
        ),
        Preset::Size => (
            "说明：只填数值和单位（如 10mb）默认表示大于该值；也可写比较符或范围。",
            "举例：10mb（大于 10MB）、>=2gb、500kb..5mb",
            "如 10mb、>1gb、1mb..100mb",
        ),
        Preset::Time => (
            "说明：按最后修改时间筛选，支持相对时间、具体日期或日期区间。",
            "举例：today、week、month、2026-01-01、>2026-06-01",
            "如 today、week、2026-06",
        ),
        Preset::PathInclude => (
            "说明：只在目录路径部分匹配（不算文件名），不用写 dirpath:；目录自身也能被匹配。",
            r"举例：输入 src 或 \src\（带斜杠只匹配整级目录名）；文件名里含 src 不算。",
            r"输入目录部分文字，如 node_modules 或 \src",
        ),
        Preset::PathExclude => (
            "说明：排除目录路径含该片段的项（目录及子项一起排除，不误伤文件名含该词的文件）。",
            r"举例：输入 node_modules，排除它整个目录；名叫 node_modules指南.txt 的文件不受影响。",
            r"输入要排除的目录片段，如 node_modules",
        ),
        Preset::ExcludeWord => (
            "说明：排除文件名中包含该词的结果，只填要排除的词本身。",
            "举例：输入 tmp 排除名字含 tmp 的项；含空格的词组会自动加引号。",
            "输入要排除的关键词",
        ),
        Preset::UnderDir => (
            r"说明：只在指定目录下面筛选（路径整体当字面量，支持空格与中文）。",
            r"举例：D:\Work、C:\Users\me\My Documents",
            r"输入目录路径，如 D:\Work",
        ),
        Preset::FileOnly => (
            "说明：只看文件、不显示文件夹；无需输入，直接点击“确定”即可。",
            "举例：适合文件太多时快速过滤掉子文件夹。",
            "",
        ),
        Preset::DirOnly => (
            "说明：只看文件夹、不显示文件；无需输入，直接点击“确定”即可。",
            "举例：适合查找同名项目目录、排查重复文件夹。",
            "",
        ),
    }
}

/// 按“所选预设标签 + 用户输入内容”生成 (卡片标签, 内部查询条件) 并做语法校验。
/// 返回 Ok(None) 表示输入为空、不生成卡片；返回 Err 为需要提示给用户的不合法内容。
pub fn preset_spec(preset: Preset, input: &str) -> Result<Option<(String, String)>, String> {
    let t = input.trim();
    let (label, cond) = match preset {
        Preset::FileOnly => ("只看文件".to_string(), "file:".to_string()),
        Preset::DirOnly => ("只看文件夹".to_string(), "folder:".to_string()),
        _ if t.is_empty() => return Ok(None),
        Preset::General => (format!("筛选：{t}"), t.to_string()),
        Preset::Ext => {
            let mut seen: HashSet<Vec<u8>> = HashSet::new();
            let mut exts: Vec<String> = Vec::new();
            for part in t.split([';', ',', ' ', '\t']) {
                let e = part.trim().trim_start_matches('.');
                if e.is_empty() {
                    continue;
                }
                if seen.insert(fold(e)) {
                    exts.push(e.to_string());
                }
            }
            if exts.is_empty() {
                return Err("请输入有效的扩展名（如 png 或 png, jpg）。".into());
            }
            (format!("扩展名：{t}"), format!("ext:{}", exts.join(";")))
        }
        Preset::Size => {
            let lower = t.to_ascii_lowercase();
            let cond = if lower.starts_with("size:") {
                t.to_string()
            } else if t.starts_with('>') || t.starts_with('<') || t.starts_with('=') || t.contains("..") {
                format!("size:{t}")
            } else {
                format!("size:>{t}")
            };
            (format!("文件大小：{t}"), cond)
        }
        Preset::Time => {
            let cond = if t.to_ascii_lowercase().starts_with("dm:") { t.to_string() } else { format!("dm:{t}") };
            (format!("修改时间：{t}"), cond)
        }
        Preset::ExcludeWord => {
            let body = t.trim_start_matches('!').trim();
            if body.is_empty() {
                return Err("请输入要排除的词。".into());
            }
            let cond = if body.chars().any(char::is_whitespace) { format!("\"!{body}\"") } else { format!("!{body}") };
            (format!("排除词：{t}"), cond)
        }
        Preset::UnderDir => {
            let cond = if t.to_ascii_lowercase().starts_with("under:") { t.to_string() } else { dir_query(t).trim().to_string() };
            (format!("限定目录：{t}"), cond)
        }
        Preset::PathInclude | Preset::PathExclude => {
            let is_inc = preset == Preset::PathInclude;
            let raw = t.trim_start_matches('!').trim();
            let raw2 = strip_ci_prefix(raw, "dirpath:").unwrap_or(raw);
            let body = match strip_ci_prefix(raw2, "path:") {
                Some(rest) => rest.trim(),
                None => raw2.trim(),
            };
            if body.is_empty() {
                return Err(if is_inc { "请输入目录路径片段。".into() } else { "请输入要排除的目录路径片段。".into() });
            }
            let inner = format!("dirpath:{body}");
            let signed = if is_inc { inner } else { format!("!{inner}") };
            let cond = if signed.chars().any(char::is_whitespace) { format!("\"{signed}\"") } else { signed };
            let label = format!("{}：{t}", preset_title(preset));
            (label, cond)
        }
    };
    Query::parse(&cond, false).map_err(|e| format!("条件无效：{e}"))?;
    Ok(Some((label, cond)))
}

struct DialogState {
    hwnd: HWND,
    owner: HWND,
    font: HFONT,
    dpi: u32,
    edit: HWND,
    desc: HWND,
    eg: HWND,
    status: HWND,
    tag_hwnds: Vec<HWND>,
    preset: Preset,
    on_ok: Option<Box<dyn FnMut(String, String, Preset)>>,
}

fn scale(dpi: u32, v: i32) -> i32 {
    v * dpi as i32 / 96
}

unsafe fn make_control(st: &DialogState, class: &str, value: &str, style: u32, ex: u32, id: usize, x: i32, y: i32, w: i32, h: i32) -> HWND {
    unsafe {
        let hwnd = CreateWindowExW(
            ex,
            wide(class).as_ptr(),
            wide(value).as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            scale(st.dpi, x),
            scale(st.dpi, y),
            scale(st.dpi, w),
            scale(st.dpi, h),
            st.hwnd,
            id as HMENU,
            GetModuleHandleW(null()),
            null(),
        );
        SendMessageW(hwnd, WM_SETFONT, st.font as usize, 1);
        hwnd
    }
}

fn strip_ci_prefix<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    if s.len() >= p.len() && s.is_char_boundary(p.len()) && s[..p.len()].eq_ignore_ascii_case(p) {
        Some(&s[p.len()..])
    } else {
        None
    }
}

fn set_win_text(h: HWND, s: &str) {
    unsafe { SetWindowTextW(h, wide(s).as_ptr()) };
}

unsafe fn apply_preset_ui(st: &mut DialogState, p: Preset, clear_input: bool) {
    unsafe {
        st.preset = p;
        let (desc, eg, cue) = preset_help(p);
        set_win_text(st.desc, desc);
        set_win_text(st.eg, eg);
        set_win_text(st.status, "");
        if p == Preset::FileOnly || p == Preset::DirOnly {
            set_win_text(st.edit, "（无需输入，直接点击“确定”即可）");
            EnableWindow(st.edit, 0);
        } else {
            EnableWindow(st.edit, 1);
            if clear_input {
                set_win_text(st.edit, "");
            }
            let cue_w = wide(cue);
            SendMessageW(st.edit, EM_SETCUEBANNER, 1, cue_w.as_ptr() as isize);
            SetFocus(st.edit);
        }
        for &h in &st.tag_hwnds {
            InvalidateRect(h, null(), 0);
        }
    }
}

fn draw_tag_button(st: &DialogState, di: &DRAWITEMSTRUCT, preset: Preset, selected: bool) {
    unsafe {
        let dc = di.hDC;
        FillRect(dc, &di.rcItem, GetSysColorBrush(COLOR_WINDOW));
        let mut r = di.rcItem;
        r.left += scale(st.dpi, 1);
        r.right -= scale(st.dpi, 1);
        r.top += scale(st.dpi, 1);
        r.bottom -= scale(st.dpi, 1);
        let base = preset_palette(preset);
        let pressed = di.itemState & ODS_SELECTED != 0;
        let pal = if selected {
            if pressed { active_palette(selected_palette(base), true) } else { selected_palette(base) }
        } else if pressed {
            active_palette(base, true)
        } else {
            base
        };
        let (bg, border, fg) = (pal.bg, pal.border, pal.fg);
        let br = CreateSolidBrush(bg);
        let pen = CreatePen(PS_SOLID, 1, border);
        let old_b = SelectObject(dc, br as HGDIOBJ);
        let old_p = SelectObject(dc, pen as HGDIOBJ);
        RoundRect(dc, r.left, r.top, r.right, r.bottom, scale(st.dpi, 10), scale(st.dpi, 10));
        SelectObject(dc, old_b);
        SelectObject(dc, old_p);
        DeleteObject(br as HGDIOBJ);
        DeleteObject(pen as HGDIOBJ);
        let old_font = SelectObject(dc, st.font as HGDIOBJ);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, fg);
        let mut rc = di.rcItem;
        let mut tw = wide(preset_title(preset));
        DrawTextW(dc, tw.as_mut_ptr(), -1, &mut rc, DT_CENTER | DT_SINGLELINE | DT_VCENTER);
        SelectObject(dc, old_font);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
        match msg {
            WM_CREATE => {
                let cs = &*(lp as *const CREATESTRUCTW);
                let state = cs.lpCreateParams as *mut DialogState;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
                (*state).hwnd = hwnd;
                (*state).dpi = GetDpiForWindow(hwnd);
                let st = &mut *state;
                for (i, p) in TAGS.iter().enumerate() {
                    let col = i % 5;
                    let row = i / 5;
                    let x = 20 + col as i32 * (TAG_W + 10);
                    let y = 18 + row as i32 * (TAG_H + 8);
                    let title = wide(preset_title(*p));
                    let hb = CreateWindowExW(
                        0,
                        wide("BUTTON").as_ptr(),
                        title.as_ptr(),
                        WS_CHILD | WS_VISIBLE | BS_OWNERDRAW as u32,
                        scale(st.dpi, x),
                        scale(st.dpi, y),
                        scale(st.dpi, TAG_W),
                        scale(st.dpi, TAG_H),
                        hwnd,
                        (6030 + i) as HMENU,
                        GetModuleHandleW(null()),
                        null(),
                    );
                    SendMessageW(hb, WM_SETFONT, st.font as usize, 1);
                    st.tag_hwnds.push(hb);
                }
                st.desc = make_control(st, "STATIC", "", 0, 0, 0, 20, 90, 620, 20);
                st.eg = make_control(st, "STATIC", "", 0, 0, 0, 20, 113, 620, 20);
                st.edit = make_control(st, "EDIT", "", WS_TABSTOP | ES_AUTOHSCROLL as u32, WS_EX_CLIENTEDGE, EDIT_ID, 20, 140, 620, 26);
                st.status = make_control(st, "STATIC", "", 0, 0, 0, 20, 172, 620, 20);
                make_control(st, "BUTTON", "确定", WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 0, OK_ID, 454, 200, 88, 28);
                make_control(st, "BUTTON", "取消", WS_TABSTOP | BS_PUSHBUTTON as u32, 0, CANCEL_ID, 552, 200, 88, 28);
                apply_preset_ui(st, Preset::General, true);
                WINDOW.store(hwnd as isize, Ordering::Release);
                return 0;
            }
            WM_DRAWITEM => {
                let di = &*(lp as *const DRAWITEMSTRUCT);
                if di.CtlType == ODT_BUTTON && !state.is_null() {
                    if let Some(pos) = (*state).tag_hwnds.iter().position(|&h| h == di.hwndItem) {
                        draw_tag_button(&*state, di, TAGS[pos], TAGS[pos] == (*state).preset);
                        return 0;
                    }
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_CTLCOLORSTATIC => {
                let dc = wp as HDC;
                SetBkMode(dc, TRANSPARENT as i32);
                SetBkColor(dc, GetSysColor(COLOR_WINDOW));
                let txt_color = if !state.is_null() && lp as HWND == (*state).status {
                    let rgb = 192u32;
                    rgb
                } else {
                    0u32
                };
                SetTextColor(dc, txt_color);
                GetSysColorBrush(COLOR_WINDOW) as LRESULT
            }
            WM_COMMAND => {
                let code = (wp >> 16) & 0xffff;
                if code == BN_CLICKED as usize || code == 0 {
                    let sender = lp as HWND;
                    if !state.is_null() && !sender.is_null() {
                        if let Some(pos) = (*state).tag_hwnds.iter().position(|&h| h == sender) {
                            apply_preset_ui(&mut *state, TAGS[pos], true);
                            return 0;
                        }
                    }
                }
                if state.is_null() {
                    return 0;
                }
                let id = wp & 0xffff;
                if id == IDCANCEL as usize || id == CANCEL_ID {
                    DestroyWindow(hwnd);
                    return 0;
                }
                if id == OK_ID || id == IDOK as usize {
                    let mut text = {
                        let n = GetWindowTextLengthW((*state).edit).max(0) as usize;
                        let mut buf = vec![0u16; n + 1];
                        let got = GetWindowTextW((*state).edit, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
                        String::from_utf16_lossy(&buf[..got])
                    };
                    if (*state).preset == Preset::FileOnly || (*state).preset == Preset::DirOnly {
                        text.clear();
                    }
                    match preset_spec((*state).preset, &text) {
                        Ok(Some((label, cond))) => {
                            let preset = (*state).preset;
                            let cb = (*state).on_ok.take();
                            DestroyWindow(hwnd);
                            if let Some(mut cb) = cb {
                                cb(label, cond, preset);
                            }
                        }
                        Ok(None) => {
                            DestroyWindow(hwnd);
                        }
                        Err(e) => {
                            set_win_text((*state).status, &format!("提示：{e}"));
                            InvalidateRect((*state).status, null(), 1);
                            SetFocus((*state).edit);
                        }
                    }
                    return 0;
                }
                return 0;
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                return 0;
            }
            WM_SETFOCUS => {
                if !state.is_null() && IsWindowEnabled((*state).edit) != 0 {
                    SetFocus((*state).edit);
                }
                return 0;
            }
            WM_NCDESTROY => {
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

pub fn show(owner: HWND, font: HFONT, on_ok: impl FnMut(String, String, Preset) + 'static) {
    unsafe {
        let existing = WINDOW.load(Ordering::Acquire) as HWND;
        if !existing.is_null() && IsWindow(existing) != 0 {
            SetForegroundWindow(existing);
            return;
        }
        let instance = GetModuleHandleW(null());
        let class = wide(CLASS);
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW + 1) as HBRUSH,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        });
        let font = if font.is_null() { GetStockObject(DEFAULT_GUI_FONT) as HFONT } else { font };
        let dpi = GetDpiForWindow(owner).max(96);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_DLGMODALFRAME;
        let mut rc = RECT { left: 0, top: 0, right: scale(dpi, CLIENT_W), bottom: scale(dpi, CLIENT_H) };
        AdjustWindowRectEx(&mut rc, style, 0, ex_style);
        let raw = Box::into_raw(Box::new(DialogState {
            hwnd: null_mut(),
            owner,
            font,
            dpi,
            edit: null_mut(),
            desc: null_mut(),
            eg: null_mut(),
            status: null_mut(),
            tag_hwnds: Vec::new(),
            preset: Preset::General,
            on_ok: Some(Box::new(on_ok)),
        }));
        let hwnd = CreateWindowExW(
            ex_style,
            class.as_ptr(),
            wide("筛选搜索").as_ptr(),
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
            return;
        }
        crate::settings::center_on_owner(hwnd, owner);
        EnableWindow(owner, 0);
        ShowWindow(hwnd, SW_SHOW);
        SetFocus((*raw).edit);
        UpdateWindow(hwnd);
    }
}

pub fn handle_message(msg: &mut MSG) -> bool {
    unsafe {
        let hwnd = WINDOW.load(Ordering::Acquire) as HWND;
        !hwnd.is_null() && IsDialogMessageW(hwnd, msg) != 0
    }
}
