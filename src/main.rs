//! anything 图形界面：原生 Win32（搜索框 + 虚拟列表 + 状态栏 + 托盘 + 全局快捷键）

#![windows_subsystem = "windows"]

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use anything::config::{self, Config};
use anything::engine::{Engine, Hits, Notice};
use anything::ipc;
use anything::picture::{self, Kind, Picture};
use anything::query::{SortCol, dir_query};
use anything::util::{format_filetime, format_size_kb, group_digits, long_path, split_parent, wide};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, MoveFileExW};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Ole::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::GUID;

mod filter_dialog;
mod settings;

const CLASS: &str = "AnythingMainWindow";
const TITLE: &str = "anything";

const WM_APP_RESULT: u32 = WM_APP + 1;
const WM_APP_INDEX: u32 = WM_APP + 2;
const WM_APP_TRAY: u32 = WM_APP + 3;
const WM_APP_SHOW: u32 = WM_APP + 4;
const WM_APP_PREVIEW: u32 = WM_APP + 5;
const WM_APP_ICON: u32 = WM_APP + 6;
const WM_APP_FILEICON: u32 = WM_APP + 7;
const WM_APP_SHELLFAIL: u32 = WM_APP + 8;
const WM_APP_RENAMEFAIL: u32 = WM_APP + 9;
const WM_APP_RENAMED: u32 = WM_APP + 10;

const PV_CLASS: &str = "AnythingPreview";

const TIMER_SEARCH: usize = 1;
const TIMER_UI: usize = 2;
const TIMER_PREVIEW: usize = 3;
const TIMER_PV_LOADING: usize = 4;
const HOTKEY_ID: i32 = 1;

const IDM_RESCAN: usize = 1001;
const IDM_SETTINGS: usize = 1002;
const IDM_RELOAD: usize = 1003;
const IDM_AUTOSTART: usize = 1004;
const IDM_CTXMENU: usize = 1007;
const IDM_DATADIR: usize = 1005;
const IDM_EXIT: usize = 1006;
const IDM_HELP: usize = 1010;
const IDM_CLI: usize = 1011;
const IDM_ABOUT: usize = 1012;
const IDM_PREVIEW: usize = 1020;

const IDC_OPEN: usize = 2001;
const IDC_FOLDER: usize = 2002;
const IDC_COPYPATH: usize = 2003;
const IDC_COPYNAME: usize = 2004;
const IDC_COPYFILE: usize = 2005;
const IDC_PROPS: usize = 2006;
const IDC_RENAME: usize = 2007;
const IDC_SEARCH_HERE: usize = 2008;
const IDC_FILTER_SEARCH: usize = 2009;
const IDC_EXCLUDE_TEMP: usize = 2010;
const IDC_EXCLUDE_PERM: usize = 2011;
const CHIP_CLEAR_ID: usize = 120;
const MAX_EXCLUDE_BATCH: usize = 100;

const IDT_SHOW: usize = 3001;
const IDT_RESCAN: usize = 3002;
const IDT_EXIT: usize = 3003;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "anything";

const CTXMENU_DIR:     &str = r"Software\Classes\Directory\shell\anything";
const CTXMENU_DIR_CMD: &str = r"Software\Classes\Directory\shell\anything\command";
const CTXMENU_BG:      &str = r"Software\Classes\Directory\Background\shell\anything";
const CTXMENU_BG_CMD:  &str = r"Software\Classes\Directory\Background\shell\anything\command";
const COPYDATA_PATH: usize = 0x616E7974;

const IID_IDATAOBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);

const HELP_TEXT: &str = "搜索语法（与 Everything 接近）：

  abc def          同时包含 abc 和 def（空格 = 并且）
  a|b              包含 a 或 b
  !abc             不包含 abc
  *.psd   a?c      通配符，匹配完整文件名
  xmwj             拼音首字母，可搜到“项目文件”
  work\\  \\src\\ *.rs   含 \\ 的词在完整路径中匹配
  path:abc         在完整路径中匹配（含文件名）
  dirpath:src      只匹配目录路径部分（不含文件名，Anything 特有）
  under:D:\\Work    只搜这个目录下面（路径整体当字面量）
  regex:^a.*\\.rs$   正则表达式
  ext:png;jpg      按扩展名
  file:  folder:   只要文件 / 只要文件夹
  size:>10mb       大小（> < >= <=，或 1mb..1gb）
  dm:today         修改时间：today yesterday week month year
  dm:2026-10-01    也可写日期、年月，或 >2026-01-01、2026-01..2026-06
  \"a b\"            引号包住含空格的词

快捷键：
  全局呼出/隐藏     在“文件 → 设置”中修改（默认 Ctrl+Alt+F）
  ↓               从搜索框进入结果列表
  Enter           打开        Ctrl+Enter   打开所在文件夹
  Ctrl+C          复制完整路径  Ctrl+Shift+C 复制文件（可在资源管理器粘贴）
  Esc             清空搜索 / 隐藏窗口
  F2              重命名选中项（原地编辑，Enter 确认 / Esc 取消）
  F3              显示/隐藏右侧图片预览（可拖动分隔条调宽度，双击预览图打开）
  F5              立即重建索引
  右键结果         在此搜索(目录)/搜索所在目录(文件)、筛选搜索、临时/永久排除
  条件卡片         显示在搜索框下方，点卡片右侧 × 删除；有卡片时 Esc 先清全部卡片
  结果可以直接拖到资源管理器或其他程序中";

const CLI_TEXT: &str = "命令行工具 ae.exe（类似 Everything 的 es.exe），供脚本和第三方程序调用：

  ae [选项] 搜索词...

  -n <数量>        最多输出多少条          -o <数量>  跳过前多少条
  -s <name|path|size|date>  排序（默认 name）   -desc  倒序
  -count           只输出匹配数量
  -size -dm        附加输出大小 / 修改时间
  -csv -tsv -json  输出格式（默认每行一个完整路径）
  -0               以 \\0 分隔（配合 xargs -0）
  -out <文件>       写入文件（UTF-8）
  -ansi            按系统代码页（GBK）输出，兼容老程序
  -offline         不连接 anything，直接读索引文件
  -status          显示索引状态     -rescan  让 anything 重建索引

例：ae -n 20 -s date -desc ext:log dm:today
    ae -json -size *.psd > psd.json

anything 运行时 ae 通过命名管道查询（毫秒级、实时）；
未运行时自动读取上次保存的索引文件。";

struct Pending {
    seq: u64,
    keep: bool,
    res: Result<Hits, String>,
    /// 旧列表中需要清除选择/焦点的行，只处理这些行，不对全部结果发状态消息。
    clear_rows: Vec<usize>,
    /// 后台算好的新选择/焦点位置，避免在 UI 线程遍历全部结果。
    restore: Vec<(usize, u32)>,
    /// 旧选择太多，不逐行清除，一次清空全部选择
    clear_all: bool,
}

/// 发起搜索时保存的选择状态；新结果返回后在后台计算对应的新位置。
struct Selection {
    clear_rows: Vec<usize>,
    focus: Option<u32>,
    selected: HashSet<u32>,
    /// 选中太多，刷新后不恢复选择，一次清空
    clear_all: bool,
    /// 这些条目编号所属的索引代数；索引整体替换后编号不再对应原来的条目
    generation: u64,
}

/// 保留选择的刷新要在界面线程上逐行取出、清除、恢复选中状态，每行约 9 微秒（实测 100 万行 8 秒多）。
/// 超过这个数就不自动刷新；必须刷新时一次清空选择，只保留焦点。
const MAX_KEEP_SELECTION: usize = 5000;

fn many_selected() -> bool {
    selected_count() > MAX_KEEP_SELECTION
}

/// 预览面板正在显示的条目
#[derive(Clone, PartialEq)]
struct Target {
    path: String,
    name: String,
    dir: bool,
    size: u64,
    mtime: u64,
    image: bool,
}

/// 文件身份：路径 + 大小 + 修改时间（文件被改动后会重新解码）
type FileKey = (String, u64, u64);

struct PvReq {
    seq: u64,
    path: String,
    bw: u32,
    bh: u32,
}

struct PvDone {
    seq: u64,
    res: Result<Picture, String>,
}

struct IconReq {
    seq: u64,
    path: String,
    dir: bool,
}

struct SendIcon(HICON);
unsafe impl Send for SendIcon {}

struct IconDone {
    seq: u64,
    icon: SendIcon,
}

/// 列表里按真实路径取图标的请求（exe、快捷方式等每个文件图标不同）
struct FileIconReq {
    era: u64,
    id: u32,
    path: String,
}

struct FileIconDone {
    era: u64,
    id: u32,
    icon: i32,
}

/// 列表图标的后台查询。SHGetFileInfoW 遇到断开的网络路径会卡很久，不能放在界面线程。
struct FileIcons {
    /// 已查到的系统图标索引，-1 表示没取到、用扩展名图标
    cache: HashMap<u32, i32>,
    pending: HashSet<u32>,
    /// 缓存对应的索引代数；索引整体替换后 id 不再可靠，整份丢弃
    era: u64,
    latest: Arc<AtomicU64>,
    tx: Option<mpsc::Sender<FileIconReq>>,
    done: Arc<Mutex<Vec<FileIconDone>>>,
}

struct Preview {
    hwnd: HWND,
    on: bool,
    /// 面板宽度（96 DPI 下的逻辑像素）
    width: i32,
    dragging: bool,
    split: RECT,
    target: Option<Target>,
    /// 最近一次解码结果及其所属文件
    shown: Option<(FileKey, Result<Arc<Picture>, String>)>,
    dib: HBITMAP,
    dib_of: *const Picture,
    loading: bool,
    /// 加载超过一小会儿后不再显示上一张图
    blank_old: bool,
    req: Option<(FileKey, u32, u32)>,
    seq: u64,
    latest: Arc<AtomicU64>,
    tx: Option<mpsc::Sender<PvReq>>,
    done: Arc<Mutex<Option<PvDone>>>,
    cache: Vec<(FileKey, Arc<Picture>)>,
    icon: HICON,
    icon_seq: u64,
    icon_latest: Arc<AtomicU64>,
    icon_tx: Option<mpsc::Sender<IconReq>>,
    icon_done: Arc<Mutex<Option<IconDone>>>,
    checker: HBRUSH,
    checker_bmp: HBITMAP,
    checker_dpi: u32,
    line_h: i32,
    big_h: i32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChipKind {
    General,
    Ext,
    Size,
    Time,
    FileOnly,
    DirOnly,
    Other,
    TempExclude,
}

struct FilterChip {
    hwnd: HWND,
    label: String,
    query: String,
    palette: filter_dialog::Palette,
    kind: ChipKind,
    temp_re: Option<String>,
}

struct NewChip {
    label: String,
    query: String,
    palette: filter_dialog::Palette,
    kind: ChipKind,
    temp_re: Option<String>,
}

struct App {
    hwnd: HWND,
    edit: HWND,
    list: HWND,
    status: HWND,
    menu: HMENU,
    font: HFONT,
    font_big: HFONT,
    dpi: u32,
    icon_small: HICON,
    engine: Arc<Engine>,
    results: Vec<u32>,
    res_gen: u64,
    seq: Arc<AtomicU64>,
    pending: Arc<Mutex<Option<Pending>>>,
    sort_col: SortCol,
    sort_desc: bool,
    /// 列宽处于自动铺满模式；用户手动拖动过列宽后改为 false，本次运行不再自动重排
    cols_auto: bool,
    /// 正在由程序设置列宽（避免把程序触发的 HDN_ITEMCHANGED 当成用户手动调整）
    setting_cols: bool,
    last_changes: u64,
    last_refresh: Instant,
    refresh_wanted: bool,
    bufs: [Vec<u16>; 4],
    buf_i: usize,
    ext_icons: HashMap<Vec<u8>, i32>,
    file_icons: FileIcons,
    /// 后台打开失败的路径，交回界面线程提示
    shell_fails: Arc<Mutex<Vec<String>>>,
    /// 列表内联改名进行中；期间暂停自动刷新，避免编辑框被刷掉
    renaming: bool,
    /// 后台改名失败的错误说明，交回界面线程提示
    rename_fails: Arc<Mutex<Vec<String>>>,
    last_focus: HWND,
    count_text: String,
    state_text: String,
    taskbar_created: u32,
    quitting: bool,
    hinted: bool,
    /// 主窗口上次正常（非最大化）位置与大小；None 表示首次运行、启动时居中
    win_rect: Option<(i32, i32, i32, i32)>,
    pv: Preview,
    /// 当前生效的筛选与临时排除卡片（仅内存，不落盘）；拼在搜索框关键词后一起查询
    chips: Vec<FilterChip>,
    chip_clear_hwnd: HWND,
}

static APP: AtomicPtr<App> = AtomicPtr::new(null_mut());

#[allow(clippy::mut_from_ref)]
fn app() -> &'static mut App {
    // 只在 UI 线程使用
    unsafe { &mut *APP.load(Relaxed) }
}

fn scale(v: i32) -> i32 {
    let p = APP.load(Relaxed);
    let dpi = if p.is_null() { 96 } else { unsafe { (*p).dpi } };
    v * dpi as i32 / 96
}

fn make_int_resource(id: u16) -> *const u16 {
    id as usize as *const u16
}

unsafe fn send(h: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    unsafe { SendMessageW(h, msg, wp, lp) }
}

fn get_text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..got.max(0) as usize])
    }
}

/// 写入查询后把插入点放到末尾，便于继续输入关键词。
fn set_search_text(edit: HWND, query: &str) {
    unsafe {
        SetWindowTextW(edit, wide(query).as_ptr());
        let n = GetWindowTextLengthW(edit);
        send(edit, EM_SETSEL, n as usize, n as isize);
    }
}

fn make_font(pt: i32, dpi: u32) -> HFONT {
    let face = wide("Microsoft YaHei UI");
    unsafe {
        CreateFontW(
            -(pt * dpi as i32 / 72),
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        )
    }
}

fn message_box(text: &str, title: &str, flags: u32) -> i32 {
    let h = if APP.load(Relaxed).is_null() { null_mut() } else { app().hwnd };
    unsafe { MessageBoxW(h, wide(text).as_ptr(), wide(title).as_ptr(), flags) }
}

// ---------------------------------------------------------------- 主程序

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let start_hidden = args.iter().any(|a| a.eq_ignore_ascii_case("/min") || a.eq_ignore_ascii_case("--min"));
    let init_path: Option<String> = args.windows(2)
        .find(|w| w[0].eq_ignore_ascii_case("--path"))
        .map(|w| w[1].clone());
    unsafe {
        let _mutex = CreateMutexW(null(), 1, wide(r"Local\anything-single-instance").as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let h = FindWindowW(wide(CLASS).as_ptr(), null());
            if !h.is_null() && !start_hidden {
                if let Some(ref path) = init_path {
                    let query = dir_query(path);
                    let mut buf: Vec<u16> = query.encode_utf16().collect();
                    let cds = COPYDATASTRUCT {
                        dwData: COPYDATA_PATH,
                        cbData: (buf.len() * 2) as u32,
                        lpData: buf.as_mut_ptr() as *mut c_void,
                    };
                    // 已运行的实例卡住时不能一直等，否则右键“在此搜索”会堆出一串挂起的进程
                    let mut res = 0usize;
                    SendMessageTimeoutW(
                        h,
                        WM_COPYDATA,
                        0,
                        &cds as *const COPYDATASTRUCT as isize,
                        SMTO_ABORTIFHUNG | SMTO_BLOCK,
                        3000,
                        &mut res,
                    );
                } else {
                    PostMessageW(h, WM_APP_SHOW, 0, 0);
                }
            }
            return;
        }
        OleInitialize(null_mut());
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_BAR_CLASSES };
        InitCommonControlsEx(&icc);
    }

    let engine = Engine::new(Config::load());
    let hinst = unsafe { GetModuleHandleW(null()) };
    let dpi = unsafe { GetDpiForSystem() };
    let (icon, icon_small) = unsafe {
        let big = LoadImageW(hinst, make_int_resource(1), IMAGE_ICON, GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON), 0) as HICON;
        let small = LoadImageW(hinst, make_int_resource(1), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), 0) as HICON;
        let fallback = LoadIconW(null_mut(), IDI_APPLICATION);
        (if big.is_null() { fallback } else { big }, if small.is_null() { fallback } else { small })
    };

    let app_box = Box::new(App {
        hwnd: null_mut(),
        edit: null_mut(),
        list: null_mut(),
        status: null_mut(),
        menu: null_mut(),
        font: make_font(9, dpi),
        font_big: make_font(11, dpi),
        dpi,
        icon_small,
        engine: engine.clone(),
        results: Vec::new(),
        res_gen: 0,
        seq: Arc::new(AtomicU64::new(0)),
        pending: Arc::new(Mutex::new(None)),
        sort_col: SortCol::Name,
        sort_desc: false,
        cols_auto: true,
        setting_cols: false,
        last_changes: 0,
        last_refresh: Instant::now(),
        refresh_wanted: false,
        bufs: Default::default(),
        buf_i: 0,
        ext_icons: HashMap::new(),
        file_icons: FileIcons {
            cache: HashMap::new(),
            pending: HashSet::new(),
            era: 0,
            latest: Arc::new(AtomicU64::new(0)),
            tx: None,
            done: Arc::new(Mutex::new(Vec::new())),
        },
        shell_fails: Arc::new(Mutex::new(Vec::new())),
        renaming: false,
        rename_fails: Arc::new(Mutex::new(Vec::new())),
        last_focus: null_mut(),
        count_text: String::new(),
        state_text: String::new(),
        taskbar_created: unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) },
        quitting: false,
        hinted: false,
        win_rect: None,
        pv: Preview {
            hwnd: null_mut(),
            on: true,
            width: 360,
            dragging: false,
            split: unsafe { std::mem::zeroed() },
            target: None,
            shown: None,
            dib: null_mut(),
            dib_of: null(),
            loading: false,
            blank_old: false,
            req: None,
            seq: 0,
            latest: Arc::new(AtomicU64::new(0)),
            tx: None,
            done: Arc::new(Mutex::new(None)),
            cache: Vec::new(),
            icon: null_mut(),
            icon_seq: 0,
            icon_latest: Arc::new(AtomicU64::new(0)),
            icon_tx: None,
            icon_done: Arc::new(Mutex::new(None)),
            checker: null_mut(),
            checker_bmp: null_mut(),
            checker_dpi: 0,
            line_h: 16,
            big_h: 20,
        },
        chips: Vec::new(),
        chip_clear_hwnd: null_mut(),
    });
    APP.store(Box::into_raw(app_box), SeqCst);
    ui_load();

    let class = wide(CLASS);
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: icon,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW + 1) as usize as HBRUSH,
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: icon_small,
        };
        RegisterClassExW(&wc);
        let pv_class = wide(PV_CLASS);
        let pwc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(pv_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: pv_class.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&pwc);
        let menu = build_menu();
        app().menu = menu;
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            wide(TITLE).as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1100 * dpi as i32 / 96,
            700 * dpi as i32 / 96,
            null_mut(),
            menu,
            hinst,
            null(),
        );
        if hwnd.is_null() {
            message_box("创建窗口失败", TITLE, MB_ICONERROR);
            return;
        }
        if let Some((x, y, w, h)) = app().win_rect.filter(|&(x, y, w, h)| win_rect_visible(x, y, w, h)) {
            SetWindowPos(hwnd, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        } else {
            center_on_work_area(hwnd);
        }
        if let Some(r) = current_normal_rect(hwnd) {
            app().win_rect = Some(r);
        }
        fit_columns(true);
        let h = hwnd as isize;
        engine.set_notify(Box::new(move |n| {
            PostMessageW(h as HWND, WM_APP_INDEX, n as usize, 0);
        }));
        engine.start();
        ipc::serve(engine.clone());
        add_tray();
        register_hotkey();
        if !start_hidden {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
            SetFocus(app().edit);
        }
        if let Some(ref path) = init_path {
            if start_hidden { show_main(); }
            // 目录限定查询需要保留末尾光标，便于紧接着输入文件名。
            set_search_text(app().edit, &dir_query(path));
            start_search(false);
        }
        SetTimer(hwnd, TIMER_UI, 500, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if settings::handle_message(&mut msg) || filter_dialog::handle_message(&mut msg) {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// 主窗口启动时居中到主显示器工作区；只在创建时调用一次，之后热键/托盘唤出不改变用户调整过的位置。
unsafe fn center_on_work_area(hwnd: HWND) {
    unsafe {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY), &mut mi) == 0 {
            return;
        }
        let mut wr: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut wr) == 0 {
            return;
        }
        let (w, h) = (wr.right - wr.left, wr.bottom - wr.top);
        let wa = mi.rcWork;
        let x = (wa.left + (wa.right - wa.left - w) / 2).clamp(wa.left, (wa.right - w).max(wa.left));
        let y = (wa.top + (wa.bottom - wa.top - h) / 2).clamp(wa.top, (wa.bottom - h).max(wa.top));
        SetWindowPos(hwnd, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

unsafe fn build_menu() -> HMENU {
    unsafe {
        let bar = CreateMenu();
        let file = CreatePopupMenu();
        let add = |m: HMENU, id: usize, s: &str| {
            AppendMenuW(m, MF_STRING, id, wide(s).as_ptr());
        };
        add(file, IDM_RESCAN, "立即重建索引(&R)\tF5");
        add(file, IDM_SETTINGS, "设置(&S)…");
        add(file, IDM_RELOAD, "重新加载设置文件并重建索引(&L)");
        add(file, IDM_AUTOSTART, "开机自动启动(&A)");
        add(file, IDM_CTXMENU, "资源管理器右键菜单(&E)");
        add(file, IDM_DATADIR, "打开数据目录(&D)");
        AppendMenuW(file, MF_SEPARATOR, 0, null());
        add(file, IDM_EXIT, "退出(&X)");
        if autostart_get() {
            CheckMenuItem(file, IDM_AUTOSTART as u32, MF_CHECKED);
        }
        if ctxmenu_get() {
            CheckMenuItem(file, IDM_CTXMENU as u32, MF_CHECKED);
        }
        let view = CreatePopupMenu();
        add(view, IDM_PREVIEW, "图片预览面板(&P)\tF3");
        if app().pv.on {
            CheckMenuItem(view, IDM_PREVIEW as u32, MF_CHECKED);
        }
        let help = CreatePopupMenu();
        add(help, IDM_HELP, "搜索语法与快捷键(&H)\tF1");
        add(help, IDM_CLI, "命令行工具 ae.exe(&C)");
        add(help, IDM_ABOUT, "关于(&A)");
        AppendMenuW(bar, MF_POPUP, file as usize, wide("文件(&F)").as_ptr());
        AppendMenuW(bar, MF_POPUP, view as usize, wide("查看(&V)").as_ptr());
        AppendMenuW(bar, MF_POPUP, help as usize, wide("帮助(&H)").as_ptr());
        bar
    }
}

// ---------------------------------------------------------------- 窗口过程

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let a = app();
        match msg {
            WM_CREATE => {
                a.hwnd = hwnd;
                a.dpi = GetDpiForWindow(hwnd);
                create_children(hwnd);
                return 0;
            }
            WM_SIZE => {
                if wp != 1 {
                    if let Some(r) = current_normal_rect(hwnd) {
                        a.win_rect = Some(r);
                    }
                }
                layout();
                return 0;
            }
            WM_EXITSIZEMOVE => {
                if let Some(r) = current_normal_rect(hwnd) {
                    a.win_rect = Some(r);
                    ui_save();
                }
                return 0;
            }
            WM_GETMINMAXINFO => {
                let mi = &mut *(lp as *mut MINMAXINFO);
                mi.ptMinTrackSize.x = scale(480);
                mi.ptMinTrackSize.y = scale(300);
                return 0;
            }
            WM_DPICHANGED => {
                let old = a.dpi;
                a.dpi = (wp & 0xffff) as u32;
                DeleteObject(a.font as HGDIOBJ);
                DeleteObject(a.font_big as HGDIOBJ);
                a.font = make_font(9, a.dpi);
                a.font_big = make_font(11, a.dpi);
                send(a.edit, WM_SETFONT, a.font_big as usize, 1);
                send(a.list, WM_SETFONT, a.font as usize, 1);
                send(a.status, WM_SETFONT, a.font as usize, 1);
                if !a.chip_clear_hwnd.is_null() {
                    send(a.chip_clear_hwnd, WM_SETFONT, a.font as usize, 1);
                }
                a.setting_cols = true;
                for c in 0..4 {
                    let w = send(a.list, LVM_GETCOLUMNWIDTH, c, 0) as i32;
                    send(a.list, LVM_SETCOLUMNWIDTH, c, (w * a.dpi as i32 / old as i32) as isize);
                }
                a.setting_cols = false;
                let r = &*(lp as *const RECT);
                SetWindowPos(hwnd, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                return 0;
            }
            WM_ACTIVATE => {
                if (wp & 0xffff) as u32 == WA_INACTIVE {
                    a.last_focus = GetFocus();
                } else {
                    let f = if a.last_focus == a.list { a.list } else { a.edit };
                    SetFocus(f);
                }
                return 0;
            }
            WM_SETFOCUS => {
                SetFocus(a.edit);
                return 0;
            }
            WM_COMMAND => {
                let id = wp & 0xffff;
                let code = (wp >> 16) & 0xffff;
                let sender = lp as HWND;
                if sender != null_mut() && code == BN_CLICKED as usize {
                    if sender == a.chip_clear_hwnd && !a.chip_clear_hwnd.is_null() {
                        clear_all_chips();
                        return 0;
                    }
                    if let Some(pos) = a.chips.iter().position(|c| c.hwnd == sender) {
                        chip_clicked(sender, pos);
                        return 0;
                    }
                }
                if lp as HWND == a.edit && code == EN_CHANGE as usize {
                    SetTimer(hwnd, TIMER_SEARCH, 80, None);
                    return 0;
                }
                on_command(id);
                return 0;
            }
            WM_TIMER => {
                match wp {
                    TIMER_SEARCH => {
                        KillTimer(hwnd, TIMER_SEARCH);
                        start_search(false);
                    }
                    TIMER_UI => on_ui_timer(),
                    TIMER_PREVIEW => {
                        KillTimer(hwnd, TIMER_PREVIEW);
                        pv_update();
                    }
                    TIMER_PV_LOADING => {
                        KillTimer(hwnd, TIMER_PV_LOADING);
                        if a.pv.loading {
                            a.pv.blank_old = true;
                            InvalidateRect(a.pv.hwnd, null(), 0);
                        }
                    }
                    _ => {}
                }
                return 0;
            }
            WM_DRAWITEM => {
                let di = &mut *(lp as *mut DRAWITEMSTRUCT);
                if di.CtlType == ODT_BUTTON && draw_chip_item(di) {
                    return 0;
                }
            }
            WM_NOTIFY => return on_notify(&*(lp as *const NMHDR), lp),
            WM_APP_RESULT => {
                on_result();
                return 0;
            }
            WM_APP_INDEX => {
                if wp == Notice::Replaced as usize {
                    if a.renaming {
                        a.refresh_wanted = true;
                    } else {
                        start_search(true);
                    }
                }
                return 0;
            }
            WM_APP_PREVIEW => {
                pv_on_done();
                return 0;
            }
            WM_APP_ICON => {
                pv_on_icon();
                return 0;
            }
            WM_APP_FILEICON => {
                on_file_icons();
                return 0;
            }
            WM_APP_SHELLFAIL => {
                let failed = std::mem::take(&mut *a.shell_fails.lock().unwrap());
                if !failed.is_empty() {
                    message_box(&format!("无法打开：\n{}", failed.join("\n")), TITLE, MB_ICONWARNING);
                }
                return 0;
            }
            WM_APP_RENAMEFAIL => {
                let failed = std::mem::take(&mut *a.rename_fails.lock().unwrap());
                if !failed.is_empty() {
                    message_box(&format!("重命名失败：\n\n{}", failed.join("\n\n")), "重命名", MB_ICONWARNING);
                }
                return 0;
            }
            WM_APP_RENAMED => {
                // 索引已应用这次改名，立即刷新（跳过实时刷新的 1.5 秒节流）。
                if a.renaming {
                    a.refresh_wanted = true;
                } else {
                    start_search(true);
                }
                return 0;
            }
            // 列表和预览面板之间的分隔条
            WM_SETCURSOR => {
                if wp as HWND == hwnd && a.pv.on {
                    let mut pt: POINT = std::mem::zeroed();
                    GetCursorPos(&mut pt);
                    ScreenToClient(hwnd, &mut pt);
                    if PtInRect(&a.pv.split, pt) != 0 {
                        SetCursor(LoadCursorW(null_mut(), IDC_SIZEWE));
                        return 1;
                    }
                }
            }
            WM_LBUTTONDOWN => {
                let pt = POINT { x: (lp & 0xffff) as i16 as i32, y: ((lp >> 16) & 0xffff) as i16 as i32 };
                if a.pv.on && PtInRect(&a.pv.split, pt) != 0 {
                    a.pv.dragging = true;
                    SetCapture(hwnd);
                }
                return 0;
            }
            WM_MOUSEMOVE => {
                if a.pv.dragging {
                    let x = (lp & 0xffff) as i16 as i32;
                    let mut rc: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut rc);
                    let pw = rc.right - x - scale(3);
                    a.pv.width = (pw * 96 / a.dpi as i32).max(160);
                    layout();
                    UpdateWindow(hwnd);
                }
                return 0;
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if a.pv.dragging {
                    a.pv.dragging = false;
                    if msg == WM_LBUTTONUP {
                        ReleaseCapture();
                    }
                    let pw = a.pv.split.right - a.pv.split.left;
                    if pw > 0 {
                        a.pv.width = (pw * 96 / a.dpi as i32).max(160);
                    }
                    ui_save();
                }
                return 0;
            }
            WM_COPYDATA => {
                let cds = &*(lp as *const COPYDATASTRUCT);
                if cds.dwData == COPYDATA_PATH && cds.cbData > 0 {
                    let len = cds.cbData as usize / 2;
                    let slice = std::slice::from_raw_parts(cds.lpData as *const u16, len);
                    let query = String::from_utf16_lossy(slice);
                    show_main();
                    // show_main 会全选旧查询；新目录查询随后写入并恢复末尾光标。
                    set_search_text(a.edit, &query);
                    start_search(false);
                }
                return 1;
            }
            WM_APP_SHOW => {
                show_main();
                return 0;
            }
            WM_APP_TRAY => {
                match (lp & 0xffff) as u32 {
                    WM_LBUTTONUP => toggle_main(),
                    WM_RBUTTONUP => tray_menu(),
                    _ => {}
                }
                return 0;
            }
            WM_HOTKEY => {
                if wp as i32 == HOTKEY_ID {
                    toggle_main();
                }
                return 0;
            }
            WM_CLOSE => {
                if a.quitting {
                    DestroyWindow(hwnd);
                } else {
                    if let Some(r) = current_normal_rect(hwnd) {
                        a.win_rect = Some(r);
                        ui_save();
                    }
                    ShowWindow(hwnd, SW_HIDE);
                    if !a.hinted {
                        a.hinted = true;
                        tray_balloon("anything 仍在后台运行", "按全局快捷键或单击托盘图标可再次打开；退出请用托盘菜单。");
                    }
                }
                return 0;
            }
            WM_QUERYENDSESSION => return 1,
            WM_ENDSESSION => {
                if wp != 0 {
                    a.engine.shutdown();
                }
                return 0;
            }
            WM_DESTROY => {
                if let Some(r) = current_normal_rect(hwnd) {
                    a.win_rect = Some(r);
                }
                ui_save();
                remove_tray();
                UnregisterHotKey(hwnd, HOTKEY_ID);
                a.engine.shutdown();
                PostQuitMessage(0);
                return 0;
            }
            _ => {
                if msg == a.taskbar_created && msg != 0 {
                    add_tray();
                    return 0;
                }
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

unsafe fn create_children(hwnd: HWND) {
    unsafe {
        let a = app();
        let hinst = GetModuleHandleW(null());
        a.edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            wide("EDIT").as_ptr(),
            null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32,
            0,
            0,
            0,
            0,
            hwnd,
            100 as HMENU,
            hinst,
            null(),
        );
        send(a.edit, WM_SETFONT, a.font_big as usize, 1);
        let cue = wide("搜索文件名：支持拼音首字母、通配符、ext: size: dm: 等（F1 查看语法）");
        send(a.edit, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
        SetWindowSubclass(a.edit, Some(edit_proc), 1, 0);

        a.list = CreateWindowExW(
            0,
            WC_LISTVIEWW,
            null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | (LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS),
            0,
            0,
            0,
            0,
            hwnd,
            101 as HMENU,
            hinst,
            null(),
        );
        SetWindowTheme(a.list, wide("Explorer").as_ptr(), null());
        let ex = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP | LVS_EX_HEADERDRAGDROP;
        send(a.list, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as isize);
        send(a.list, WM_SETFONT, a.font as usize, 1);
        let cols: [(&str, i32, i32); 4] = [("名称", 260, LVCFMT_LEFT), ("路径", 340, LVCFMT_LEFT), ("大小", 96, LVCFMT_RIGHT), ("修改时间", 126, LVCFMT_LEFT)];
        for (i, (t, w, fmt)) in cols.iter().enumerate() {
            let mut txt = wide(t);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                fmt: *fmt,
                cx: scale(*w),
                pszText: txt.as_mut_ptr(),
                cchTextMax: 0,
                iSubItem: i as i32,
                iImage: 0,
                iOrder: 0,
                cxMin: 0,
                cxDefault: 0,
                cxIdeal: 0,
            };
            send(a.list, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
        }
        // 系统图标列表（按扩展名取图标，和资源管理器一致）
        let mut sfi: SHFILEINFOW = std::mem::zeroed();
        let himl = SHGetFileInfoW(wide("C:\\").as_ptr(), 0, &mut sfi, std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_SMALLICON);
        send(a.list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, himl as isize);
        update_sort_arrows();

        a.pv.hwnd = CreateWindowExW(0, wide(PV_CLASS).as_ptr(), null(), WS_CHILD | WS_CLIPSIBLINGS, 0, 0, 0, 0, hwnd, 103 as HMENU, hinst, null());

        a.status = CreateWindowExW(0, STATUSCLASSNAMEW, null(), WS_CHILD | WS_VISIBLE | SBARS_SIZEGRIP, 0, 0, 0, 0, hwnd, 102 as HMENU, hinst, null());
        send(a.status, WM_SETFONT, a.font as usize, 1);
    }
}

unsafe fn layout() {
    unsafe {
        let a = app();
        if a.edit.is_null() {
            return;
        }
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(a.hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        send(a.status, WM_SIZE, 0, 0);
        let mut sr: RECT = std::mem::zeroed();
        GetWindowRect(a.status, &mut sr);
        let sh = sr.bottom - sr.top;
        let parts = [scale(300), -1];
        send(a.status, SB_SETPARTS, 2, parts.as_ptr() as isize);
        let m = scale(6);
        let eh = scale(30);
        MoveWindow(a.edit, m, m, w - 2 * m, eh, 1);
        let top = if a.chips.is_empty() {
            eh + 2 * m
        } else {
            let row_h = scale(26);
            let clear_w = scale(78);
            let y_chip = m + eh + scale(4);
            // 「清空全部」固定在卡片栏最左侧，所有筛选/排除卡片排在它右侧统一对齐。
            let chip_x0 = m + clear_w + scale(8);
            let avail_chips_w = (w - m - chip_x0).max(scale(60));
            let widths: Vec<i32> = a.chips.iter().map(|c| chip_natural_width(&c.label)).collect();
            let (rects, bar_h) = plan_chip_layout(&widths, chip_x0, y_chip, avail_chips_w, row_h, scale(6), scale(4));
            for (c, (x, y, cw, ch)) in a.chips.iter().zip(rects.iter()) {
                if !c.hwnd.is_null() {
                    MoveWindow(c.hwnd, *x, *y, *cw, *ch, 1);
                    ShowWindow(c.hwnd, SW_SHOWNA);
                }
            }
            if !a.chip_clear_hwnd.is_null() {
                MoveWindow(a.chip_clear_hwnd, m, y_chip, clear_w, row_h, 1);
                ShowWindow(a.chip_clear_hwnd, SW_SHOWNA);
            }
            y_chip + bar_h + m
        };
        let lh = (h - top - sh).max(0);
        if a.pv.on {
            let gap = scale(6);
            // 列表至少保住约 380 逻辑像素宽，避免预览面板把结果列挤没。
            let min_pw = scale(160);
            let min_lw = scale(380);
            let avail_w = (w - gap).max(0);
            let min_pw_eff = min_pw.min(avail_w);
            let max_pw = (avail_w - min_lw).max(min_pw_eff);
            let pw = scale(a.pv.width).clamp(min_pw_eff, max_pw).min(avail_w);
            let lw = (avail_w - pw).max(0);
            MoveWindow(a.list, 0, top, lw, lh, 1);
            MoveWindow(a.pv.hwnd, w - pw, top, pw, lh, 1);
            ShowWindow(a.pv.hwnd, SW_SHOWNA);
            a.pv.split = RECT { left: lw, top, right: w - pw, bottom: top + lh };
            pv_metrics();
            pv_schedule(150);
        } else {
            MoveWindow(a.list, 0, top, w, lh, 1);
            ShowWindow(a.pv.hwnd, SW_HIDE);
            a.pv.split = std::mem::zeroed();
        }
        if a.cols_auto {
            fit_columns(false);
        }
    }
}

/// 计算 4 列宽度，保证总宽恰好等于列表可视宽度。大小/修改时间固定，名称按内容或当前比例伸缩，路径拿剩余。
fn alloc_columns(avail: i32, cur_np: [i32; 2], measured_name: Option<i32>, size_w: i32, date_w: i32, min_name: i32, min_path: i32) -> [i32; 4] {
    let avail = avail.max(0);
    let fixed = (size_w + date_w).max(1);
    if avail < size_w + date_w + min_name + min_path {
        let s = (avail * size_w / fixed).clamp(0, avail);
        let d = (avail * date_w / fixed).clamp(0, avail - s);
        let rem = avail - s - d;
        let n = rem / 2;
        return [n, rem - n, s, d];
    }
    let rest = avail - size_w - date_w;
    let max_n = (rest - min_path).min(avail * 45 / 100).max(min_name);
    let n = match measured_name {
        Some(w) => w.clamp(min_name, max_n),
        None => {
            let cur_sum = (cur_np[0] + cur_np[1]).max(1);
            let want = cur_np[0].max(0) * rest / cur_sum;
            want.clamp(min_name, max_n)
        }
    };
    [n, rest - n, size_w, date_w]
}

fn fit_columns(fit_name: bool) {
    let a = app();
    if a.list.is_null() {
        return;
    }
    unsafe {
        let hdr = send(a.list, LVM_GETHEADER, 0, 0) as HWND;
        let mut rc: RECT = std::mem::zeroed();
        if !hdr.is_null() {
            GetClientRect(hdr, &mut rc);
        } else {
            GetClientRect(a.list, &mut rc);
        }
        let avail = rc.right - rc.left;
        if avail <= 0 {
            return;
        }
        let size_w = scale(96);
        let date_w = scale(126);
        let measured_name = if fit_name { measure_name_width() } else { None };
        let cur_np = [
            send(a.list, LVM_GETCOLUMNWIDTH, 0, 0) as i32,
            send(a.list, LVM_GETCOLUMNWIDTH, 1, 0) as i32,
        ];
        let widths = alloc_columns(avail, cur_np, measured_name, size_w, date_w, scale(100), scale(100));
        a.setting_cols = true;
        for (i, w) in widths.iter().enumerate() {
            send(a.list, LVM_SETCOLUMNWIDTH, i, *w as isize);
        }
        a.setting_cols = false;
    }
}

/// 按前若干条结果文件名的像素宽度估算名称列宽（含图标和内边距），不做全表扫描。
fn measure_name_width() -> Option<i32> {
    let a = app();
    if a.results.is_empty() || a.res_gen != a.engine.generation.load(SeqCst) {
        return None;
    }
    unsafe {
        let dc = GetDC(a.list);
        if dc.is_null() {
            return None;
        }
        let old = SelectObject(dc, a.font as HGDIOBJ);
        let ix = a.engine.index.read().unwrap();
        let mut max_w = 0;
        let n = a.results.len().min(256);
        for &id in &a.results[..n] {
            if (id as usize) >= ix.len() {
                continue;
            }
            let w = wide(ix.name(id));
            let mut sz: SIZE = std::mem::zeroed();
            if GetTextExtentPoint32W(dc, w.as_ptr(), (w.len() - 1) as i32, &mut sz) != 0 {
                max_w = max_w.max(sz.cx);
            }
        }
        drop(ix);
        SelectObject(dc, old);
        ReleaseDC(a.list, dc);
        if max_w > 0 { Some(max_w + scale(30)) } else { None }
    }
}

// ---------------------------------------------------------------- 搜索

/// 没有任何有效条件的查询在界面上直接显示空结果。
/// 只改变 UI 行为；ae 等调用方仍可用无条件查询枚举整个索引。
/// 词法判断在界面线程不编译正则。
fn is_empty_query(text: &str) -> bool {
    anything::query::Query::is_blank(text)
}

/// 新查询替换结果时先把虚拟列表清零，由控件丢弃旧选择和焦点。
/// 不要对全部新结果发送 LVM_SETITEMSTATE(-1)。
fn reset_list(list: HWND, n: usize) {
    unsafe {
        send(list, LVM_SETITEMCOUNT, 0, 0);
        send(list, LVM_SETITEMCOUNT, n, 0);
    }
}

fn clear_results() {
    let a = app();
    a.results.clear();
    a.res_gen = a.engine.generation.load(SeqCst);
    a.count_text = "输入关键词开始搜索".into();
    unsafe {
        reset_list(a.list, 0);
        InvalidateRect(a.list, null(), 0);
        let t = wide(&a.count_text);
        send(a.status, SB_SETTEXTW, 0, t.as_ptr() as isize);
    }
    pv_clear();
    unsafe { InvalidateRect(a.pv.hwnd, null(), 0) };
}

fn selection_snapshot() -> Selection {
    let a = app();
    let f = unsafe { focused_index() };
    let focus = if f >= 0 && (f as usize) < a.results.len() { Some(a.results[f as usize]) } else { None };
    if many_selected() {
        return Selection { clear_rows: Vec::new(), focus, selected: HashSet::new(), clear_all: true, generation: a.res_gen };
    }
    let rows = selected_rows(usize::MAX);
    let selected: HashSet<u32> = rows.iter().filter(|&&r| r < a.results.len()).map(|&r| a.results[r]).collect();
    let mut clear_rows = rows;
    if f >= 0 {
        clear_rows.push(f as usize);
    }
    clear_rows.sort_unstable();
    clear_rows.dedup();
    Selection { clear_rows, focus, selected, clear_all: false, generation: a.res_gen }
}

fn restore_selection(ids: &[u32], generation: u64, old: &Selection) -> Vec<(usize, u32)> {
    if generation != old.generation || (old.focus.is_none() && old.selected.is_empty()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (pos, id) in ids.iter().enumerate() {
        let mut state = 0;
        if old.selected.contains(id) {
            state |= LVIS_SELECTED;
        }
        if old.focus == Some(*id) {
            state |= LVIS_FOCUSED;
        }
        if state != 0 {
            out.push((pos, state));
        }
    }
    out
}

fn start_search(keep: bool) {
    let a = app();
    let edit_text = get_text(a.edit);
    let regular: Vec<&str> = a.chips.iter().filter(|c| c.kind != ChipKind::TempExclude).map(|c| c.query.as_str()).collect();
    let temp_res: Vec<&str> = a.chips.iter().filter_map(|c| if c.kind == ChipKind::TempExclude { c.temp_re.as_deref() } else { None }).collect();
    let text = combine_chip_query(&edit_text, &regular, &temp_res);
    // 先作废旧查询，再处理空查询，防止旧的全量结果随后返回。
    let seq = a.seq.fetch_add(1, SeqCst) + 1;
    a.last_changes = a.engine.changes.load(SeqCst);
    a.refresh_wanted = false;
    if is_empty_query(&text) {
        a.pending.lock().unwrap().take();
        clear_results();
        return;
    }
    let selection = if keep {
        selection_snapshot()
    } else {
        Selection { clear_rows: Vec::new(), focus: None, selected: HashSet::new(), clear_all: false, generation: 0 }
    };
    let engine = a.engine.clone();
    let seqa = a.seq.clone();
    let pending = a.pending.clone();
    let hwnd = a.hwnd as isize;
    let (col, desc) = (a.sort_col, a.sort_desc);
    std::thread::spawn(move || {
        let cancel = || seqa.load(SeqCst) != seq;
        let res = match engine.search(&text, col, desc, &cancel) {
            Ok(None) => return,
            Ok(Some(h)) => Ok(h),
            Err(e) => Err(e),
        };
        if cancel() {
            return;
        }
        let restore = match &res {
            Ok(h) => restore_selection(&h.ids, h.generation, &selection),
            Err(_) => Vec::new(),
        };
        *pending.lock().unwrap() = Some(Pending { seq, keep, res, clear_rows: selection.clear_rows, restore, clear_all: selection.clear_all });
        unsafe { PostMessageW(hwnd as HWND, WM_APP_RESULT, 0, 0) };
    });
}

unsafe fn focused_index() -> i32 {
    unsafe { send(app().list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize) as i32 }
}

unsafe fn set_item_state(i: i32, state: u32, mask: u32) {
    unsafe {
        let mut it: LVITEMW = std::mem::zeroed();
        it.state = state;
        it.stateMask = mask;
        send(app().list, LVM_SETITEMSTATE, i as usize, &it as *const _ as isize);
    }
}

fn on_result() {
    let a = app();
    let Some(p) = a.pending.lock().unwrap().take() else { return };
    if p.seq != a.seq.load(SeqCst) {
        return;
    }
    if a.renaming {
        a.refresh_wanted = true;
        return;
    }
    unsafe {
        match p.res {
            Err(e) => {
                a.count_text = format!("搜索语法错误：{e}");
            }
            Ok(h) => {
                a.results = h.ids;
                a.res_gen = h.generation;
                let n = a.results.len();
                if p.keep {
                    send(a.list, LVM_SETITEMCOUNT, n, (LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL) as isize);
                    // 只清理旧选择/焦点涉及的行；新位置已在搜索线程算好。选中太多时一次清空。
                    if p.clear_all {
                        set_item_state(-1, 0, LVIS_SELECTED | LVIS_FOCUSED);
                    }
                    for row in p.clear_rows {
                        if row < n {
                            set_item_state(row as i32, 0, LVIS_SELECTED | LVIS_FOCUSED);
                        }
                    }
                    for (pos, state) in p.restore {
                        if pos < n {
                            set_item_state(pos as i32, state, state);
                        }
                    }
                } else {
                    reset_list(a.list, n);
                    if n > 0 {
                        send(a.list, LVM_ENSUREVISIBLE, 0, 0);
                    }
                    if a.cols_auto {
                        fit_columns(true);
                    }
                }
                InvalidateRect(a.list, null(), 0);
                a.count_text = format!("{} 个对象    {:.1} ms", group_digits(n as u64), h.millis);
                a.last_refresh = Instant::now();
                pv_schedule(30);
            }
        }
        let t = wide(&a.count_text);
        send(a.status, SB_SETTEXTW, 0, t.as_ptr() as isize);
    }
}

fn on_ui_timer() {
    let a = app();
    let e = &a.engine;
    let state = if e.scanning.load(SeqCst) {
        let n = group_digits(e.scan_progress.load(SeqCst) as u64);
        let pending = e.pending_roots().join(" ");
        if e.ready.load(SeqCst) {
            format!("正在扫描 {pending} … 已扫描 {n} 个（不影响搜索）")
        } else {
            format!("正在建立索引 {pending} … 已扫描 {n} 个")
        }
    } else {
        e.status()
    };
    if state != a.state_text {
        a.state_text = state;
        let t = wide(&a.state_text);
        unsafe { send(a.status, SB_SETTEXTW, 1, t.as_ptr() as isize) };
    }
    // 实时更新：窗口可见时最多每 1.5 秒刷新一次结果
    let c = e.changes.load(SeqCst);
    if c != a.last_changes {
        let visible = unsafe { IsWindowVisible(a.hwnd) != 0 && IsIconic(a.hwnd) == 0 };
        // 选中了大量条目或正在内联改名时先不自动刷新（避免打扰操作或刷掉改名输入框）
        if visible && !many_selected() && !a.renaming {
            if a.last_refresh.elapsed().as_millis() >= 1500 {
                start_search(true);
            }
        } else {
            a.refresh_wanted = true;
        }
    }
}

// ---------------------------------------------------------------- 列表

fn put_text(s: &str) -> *mut u16 {
    let a = app();
    a.buf_i = (a.buf_i + 1) % a.bufs.len();
    let b = &mut a.bufs[a.buf_i];
    b.clear();
    b.extend(s.encode_utf16());
    b.push(0);
    b.as_mut_ptr()
}

fn ext_icon(name: &str, dir: bool) -> i32 {
    let a = app();
    let key: Vec<u8> = if dir {
        b"\\".to_vec()
    } else {
        match name.rfind('.') {
            Some(p) => name[p..].to_lowercase().into_bytes(),
            None => Vec::new(),
        }
    };
    if let Some(&i) = a.ext_icons.get(&key) {
        return i;
    }
    let probe = if dir { "folder".to_string() } else { format!("file{}", String::from_utf8_lossy(&key)) };
    let attr = if dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    let i = unsafe {
        let mut sfi: SHFILEINFOW = std::mem::zeroed();
        SHGetFileInfoW(wide(&probe).as_ptr(), attr, &mut sfi, std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES);
        sfi.iIcon
    };
    a.ext_icons.insert(key, i);
    i
}

fn on_dispinfo(di: &mut NMLVDISPINFOW) {
    let a = app();
    let row = di.item.iItem;
    if row < 0 || row as usize >= a.results.len() {
        return;
    }
    let ix = a.engine.index.read().unwrap();
    let stale = a.res_gen != a.engine.generation.load(SeqCst);
    let id = a.results[row as usize];
    if stale || id as usize >= ix.len() {
        drop(ix);
        if di.item.mask & LVIF_TEXT != 0 {
            di.item.pszText = put_text("");
        }
        return;
    }
    let dir = ix.is_dir(id);
    let name = ix.name(id).to_string();
    let text = if di.item.mask & LVIF_TEXT != 0 {
        Some(match di.item.iSubItem {
            0 => name.clone(),
            1 => ix.dir_display(id),
            2 => {
                if dir {
                    String::new()
                } else {
                    format_size_kb(ix.size[id as usize])
                }
            }
            3 => format_filetime(ix.mtime[id as usize]),
            _ => String::new(),
        })
    } else {
        None
    };
    let want_icon = di.item.mask & LVIF_IMAGE != 0 && di.item.iSubItem == 0;
    // exe、快捷方式等要按真实路径取图标：查过的直接用，没查过的交给后台线程，先显示扩展名图标。
    let mut ask: Option<String> = None;
    let mut own: Option<i32> = None;
    if want_icon && !dir && has_own_icon(&name) {
        let fi = &mut a.file_icons;
        if fi.era != a.res_gen {
            fi.cache.clear();
            fi.pending.clear();
            fi.era = a.res_gen;
            fi.latest.store(fi.era, SeqCst);
        }
        match fi.cache.get(&id) {
            Some(&i) => own = Some(i),
            None if !fi.pending.contains(&id) => ask = Some(ix.full_path(id)),
            None => {}
        }
    }
    drop(ix);
    if let Some(s) = text {
        di.item.pszText = put_text(&s);
    }
    if want_icon {
        di.item.iImage = match own {
            Some(i) if i >= 0 => i,
            _ => ext_icon(&name, dir),
        };
    }
    if let Some(path) = ask {
        let era = a.file_icons.era;
        a.file_icons.pending.insert(id);
        file_icon_send(FileIconReq { era, id, path });
    }
}

/// 每个文件图标都可能不同的类型
fn has_own_icon(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".exe", ".lnk", ".ico", ".url", ".cpl", ".scr", ".msc", ".appref-ms"].iter().any(|e| lower.ends_with(e))
}

fn file_icon_send(req: FileIconReq) {
    let a = app();
    let fi = &mut a.file_icons;
    if fi.tx.is_none() {
        let (tx, rx) = mpsc::channel::<FileIconReq>();
        let done = fi.done.clone();
        let latest = fi.latest.clone();
        let hwnd = a.hwnd as isize;
        let spawned = std::thread::Builder::new().name("anything-fileicon".into()).spawn(move || {
            picture::com_init();
            // 后进先出：快速滚动时先查当前屏幕上的行
            let mut stack: Vec<FileIconReq> = Vec::new();
            loop {
                if stack.is_empty() {
                    match rx.recv() {
                        Ok(r) => stack.push(r),
                        Err(_) => return,
                    }
                }
                while let Ok(r) = rx.try_recv() {
                    stack.push(r);
                }
                let Some(r) = stack.pop() else { continue };
                if latest.load(SeqCst) != r.era {
                    continue;
                }
                let icon = unsafe {
                    let mut sfi: SHFILEINFOW = std::mem::zeroed();
                    let ok = SHGetFileInfoW(wide(&r.path).as_ptr(), 0, &mut sfi, std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_SMALLICON);
                    if ok == 0 { -1 } else { sfi.iIcon }
                };
                let first = {
                    let mut d = done.lock().unwrap();
                    d.push(FileIconDone { era: r.era, id: r.id, icon });
                    d.len() == 1
                };
                // 界面线程还没处理上一条通知时不重复投递，一次取走全部结果
                if first {
                    unsafe { PostMessageW(hwnd as HWND, WM_APP_FILEICON, 0, 0) };
                }
            }
        });
        if spawned.is_err() {
            return;
        }
        fi.tx = Some(tx);
    }
    let _ = fi.tx.as_ref().unwrap().send(req);
}

fn on_file_icons() {
    let a = app();
    let got = std::mem::take(&mut *a.file_icons.done.lock().unwrap());
    let fi = &mut a.file_icons;
    let mut changed = false;
    for d in got {
        if d.era != fi.era {
            continue;
        }
        fi.pending.remove(&d.id);
        fi.cache.insert(d.id, d.icon);
        changed |= d.icon >= 0;
    }
    // 缓存只增不减，看过的文件特别多时整份重来
    if fi.cache.len() > 50_000 {
        fi.cache.clear();
    }
    if changed {
        unsafe {
            let top = send(a.list, LVM_GETTOPINDEX, 0, 0);
            let per = send(a.list, LVM_GETCOUNTPERPAGE, 0, 0);
            send(a.list, LVM_REDRAWITEMS, top as usize, top + per);
        }
    }
}

/// 选中的行号，最多取 max 个（选中很多时逐个取要发很多消息）
fn selected_rows(max: usize) -> Vec<usize> {
    let a = app();
    let mut v = Vec::new();
    let mut i: isize = -1;
    while v.len() < max {
        i = unsafe { send(a.list, LVM_GETNEXTITEM, i as usize, LVNI_SELECTED as isize) };
        if i < 0 {
            break;
        }
        v.push(i as usize);
    }
    v
}

/// 选中项的完整路径（没有选中时取焦点行或第一行）
fn selected_paths(fallback_first: bool, max: usize) -> Vec<String> {
    let a = app();
    let mut rows = selected_rows(max);
    if rows.is_empty() && fallback_first && !a.results.is_empty() {
        rows.push(0);
    }
    let ix = a.engine.index.read().unwrap();
    if a.res_gen != a.engine.generation.load(SeqCst) {
        return Vec::new();
    }
    rows.into_iter()
        .filter(|&r| r < a.results.len() && (a.results[r] as usize) < ix.len())
        .map(|r| ix.full_path(a.results[r]))
        .collect()
}

fn parent_dir(p: &str) -> String {
    match p.trim_end_matches('\\').rfind('\\') {
        Some(i) => p[..i.max(2)].to_string() + if i <= 2 { "\\" } else { "" },
        None => String::new(),
    }
}

/// 打开、打开所在文件夹一次最多处理的条目数
const MAX_OPEN: usize = 16;
/// 复制、拖放一次最多处理的条目数。每一项都要在界面线程上解析路径，再多界面会卡很久。
const MAX_TRANSFER: usize = 10_000;

fn selected_count() -> usize {
    unsafe { send(app().list, LVM_GETSELECTEDCOUNT, 0, 0) as usize }
}

/// 选中项太多时提示并返回 false
fn transfer_allowed() -> bool {
    let n = selected_count();
    if n > MAX_TRANSFER {
        message_box(
            &format!("选中了 {} 项，一次最多复制或拖动 {} 项。", group_digits(n as u64), group_digits(MAX_TRANSFER as u64)),
            TITLE,
            MB_ICONINFORMATION,
        );
        return false;
    }
    true
}

/// 在后台线程上打开一个路径，失败且外壳没有自己提示过时返回 false。
/// 线程随后就退出，所以要 SEE_MASK_NOASYNC。
unsafe fn shell_open(hwnd: HWND, file: &str, dir: Option<&str>) -> bool {
    unsafe {
        let verb = wide("open");
        let file = wide(file);
        let dir = dir.map(wide);
        let mut sei: SHELLEXECUTEINFOW = std::mem::zeroed();
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOASYNC;
        sei.hwnd = hwnd;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.lpDirectory = dir.as_ref().map_or(null(), |d| d.as_ptr());
        sei.nShow = SW_SHOWNORMAL;
        // 失效的快捷方式等情况外壳会弹自己的对话框，用户关掉后返回 ERROR_CANCELLED，不必再提示一次
        ShellExecuteExW(&mut sei) != 0 || GetLastError() == ERROR_CANCELLED
    }
}

/// 打开文件、定位文件夹都要经外壳访问文件系统，目标在断开的网络路径上（包括指向那里的快捷方式）
/// 会卡几十秒。每次操作单独起一个线程，界面线程不等，一次卡住也不影响下一次。
fn shell_run(paths: &[String], folder: bool) {
    let paths: Vec<String> = paths.iter().take(MAX_OPEN).cloned().collect();
    if paths.is_empty() {
        return;
    }
    let a = app();
    let hwnd = a.hwnd as isize;
    let fails = a.shell_fails.clone();
    let _ = std::thread::Builder::new().name("anything-shell".into()).spawn(move || {
        picture::com_init();
        let hwnd = hwnd as HWND;
        let mut failed = Vec::new();
        for p in paths {
            let dir = parent_dir(&p);
            unsafe {
                if !folder {
                    if !shell_open(hwnd, &p, Some(&dir)) {
                        failed.push(p);
                    }
                    continue;
                }
                let pidl = ILCreateFromPathW(wide(&p).as_ptr());
                if pidl.is_null() {
                    shell_open(hwnd, &dir, None);
                    continue;
                }
                SHOpenFolderAndSelectItems(pidl, 0, null(), 0);
                ILFree(pidl);
            }
        }
        if !failed.is_empty() {
            fails.lock().unwrap().extend(failed);
            unsafe { PostMessageW(hwnd, WM_APP_SHELLFAIL, 0, 0) };
        }
        unsafe { windows_sys::Win32::System::Com::CoUninitialize() };
    });
}

fn open_paths(paths: &[String]) {
    shell_run(paths, false);
}

fn open_folders(paths: &[String]) {
    shell_run(paths, true);
}

fn set_clipboard_text(s: &str) {
    let w = wide(s);
    unsafe {
        if OpenClipboard(app().hwnd) == 0 {
            return;
        }
        EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
        if !h.is_null() {
            let p = GlobalLock(h) as *mut u16;
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            GlobalUnlock(h);
            SetClipboardData(CF_UNICODETEXT as u32, h as HANDLE);
        }
        CloseClipboard();
    }
}

unsafe fn com_release(p: *mut c_void) {
    unsafe {
        if !p.is_null() {
            let vtbl = *(p as *const *const usize);
            let release: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
            release(p);
        }
    }
}

/// 用外壳 API 创建包含这些文件的数据对象（剪贴板、拖放共用）。
/// 先建 IShellItemArray，再 BindToHandler(BHID_DataObject)，文件可来自不同目录。
fn make_data_object(paths: &[String]) -> *mut c_void {
    unsafe {
        let pidls: Vec<*mut ITEMIDLIST> = paths.iter().map(|p| ILCreateFromPathW(wide(p).as_ptr())).filter(|p| !p.is_null()).collect();
        if pidls.is_empty() {
            return null_mut();
        }
        let mut arr: *mut c_void = null_mut();
        let hr = SHCreateShellItemArrayFromIDLists(pidls.len() as u32, pidls.as_ptr() as *const *const ITEMIDLIST, &mut arr);
        for p in pidls {
            ILFree(p);
        }
        if hr < 0 || arr.is_null() {
            return null_mut();
        }
        // IShellItemArray::BindToHandler 位于虚表第 3 项（前 3 项是 IUnknown）
        type BindFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, *const GUID, *mut *mut c_void) -> i32;
        let vtbl = *(arr as *const *const usize);
        let bind: BindFn = std::mem::transmute(*vtbl.add(3));
        let mut pdo: *mut c_void = null_mut();
        let hr = bind(arr, null_mut(), &BHID_DataObject, &IID_IDATAOBJECT, &mut pdo);
        com_release(arr);
        if hr < 0 { null_mut() } else { pdo }
    }
}

fn copy_files(paths: &[String]) {
    let pdo = make_data_object(paths);
    if pdo.is_null() {
        return;
    }
    unsafe {
        OleSetClipboard(pdo);
        OleFlushClipboard();
        com_release(pdo);
    }
}

fn begin_drag() {
    if !transfer_allowed() {
        return;
    }
    let paths = selected_paths(false, MAX_TRANSFER);
    let pdo = make_data_object(&paths);
    if pdo.is_null() {
        return;
    }
    unsafe {
        let mut eff = 0u32;
        SHDoDragDrop(app().hwnd, pdo, null_mut(), DROPEFFECT_COPY | DROPEFFECT_LINK, &mut eff);
        com_release(pdo);
    }
}

fn file_names(paths: &[String]) -> Vec<String> {
    paths.iter().map(|p| p.trim_end_matches('\\').rsplit('\\').next().unwrap_or(p).to_string()).collect()
}

fn ctrl_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL as i32) < 0 }
}

fn shift_down() -> bool {
    unsafe { GetKeyState(VK_SHIFT as i32) < 0 }
}

fn activate(folder: bool) {
    let paths = selected_paths(true, MAX_OPEN);
    if folder { open_folders(&paths) } else { open_paths(&paths) }
}

/// 原地改名默认选中的 UTF-16 长度：文件选中主文件名（不含最后一个扩展名），目录全选。
fn rename_sel_end(name: &str, dir: bool) -> usize {
    if !dir {
        if let Some(i) = name.rfind('.') {
            if i > 0 {
                return name[..i].encode_utf16().count();
            }
        }
    }
    name.encode_utf16().count()
}

fn rename_name_err(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("文件名不能为空。");
    }
    if name == "." || name == ".." {
        return Some("文件名不能是 . 或 ..。");
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return Some("文件名不能以空格或点号结尾。");
    }
    if name.chars().any(|c| c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')) {
        return Some("文件名不能包含 \\ / : * ? \" < > | 字符。");
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0');
    if device {
        return Some("该名称是 Windows 保留的设备名，不能用作文件名。");
    }
    None
}

fn rename_new_path(old_full: &str, new_name: &str) -> Option<String> {
    let (dir, old_name) = split_parent(old_full);
    if dir.is_empty() || old_name.is_empty() {
        return None;
    }
    Some(format!("{dir}\\{new_name}"))
}

/// 按根目录前缀在索引里定位完整路径；查找走哈希表，不扫描全表。
fn index_has_path(ix: &anything::index::Index, roots: &[String], full: &str) -> bool {
    use anything::index::NONE;
    use anything::util::fold;
    for root in roots {
        let r = root.trim_end_matches('\\');
        let (Some(prefix), Some(rest)) = (full.get(..r.len()), full.get(r.len()..)) else { continue };
        if !prefix.eq_ignore_ascii_case(r) || (!rest.is_empty() && !rest.starts_with('\\')) {
            continue;
        }
        let mut cur = match ix.lookup(NONE, &fold(root)).or_else(|| ix.lookup(NONE, &fold(r))) {
            Some(id) => id,
            None => continue,
        };
        let mut found = true;
        for comp in rest.split('\\').filter(|c| !c.is_empty()) {
            match ix.lookup(cur, &fold(comp)) {
                Some(id) => cur = id,
                None => {
                    found = false;
                    break;
                }
            }
        }
        if found {
            return true;
        }
    }
    false
}

fn start_rename() {
    let a = app();
    if a.renaming {
        return;
    }
    unsafe {
        let mut row = focused_index();
        if row < 0 || row as usize >= a.results.len() {
            row = send(a.list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) as i32;
        }
        if row < 0 || row as usize >= a.results.len() {
            return;
        }
        let (name, dir) = {
            let ix = a.engine.index.read().unwrap();
            let id = a.results[row as usize];
            if a.res_gen != a.engine.generation.load(SeqCst) || id as usize >= ix.len() {
                return;
            }
            (ix.name(id).to_string(), ix.is_dir(id))
        };
        if name.is_empty() {
            return;
        }
        SetFocus(a.list);
        let focus_it = LVITEMW { state: LVIS_FOCUSED, stateMask: LVIS_FOCUSED, ..std::mem::zeroed() };
        send(a.list, LVM_SETITEMSTATE, row as usize, &focus_it as *const _ as isize);
        // 平时不开 LVS_EDITLABELS，避免“慢双击名称”误触改名；只在内联编辑期间临时打开。
        let style = GetWindowLongW(a.list, GWL_STYLE);
        SetWindowLongW(a.list, GWL_STYLE, style | LVS_EDITLABELS as i32);
        let edit = send(a.list, LVM_EDITLABELW, row as usize, 0) as HWND;
        if edit.is_null() {
            SetWindowLongW(a.list, GWL_STYLE, style);
            return;
        }
        a.renaming = true;
        send(edit, EM_SETSEL, 0, rename_sel_end(&name, dir) as isize);
        SetFocus(edit);
    }
}

fn finish_rename(info: &NMLVDISPINFOW) {
    let a = app();
    a.renaming = false;
    unsafe {
        let style = GetWindowLongW(a.list, GWL_STYLE);
        SetWindowLongW(a.list, GWL_STYLE, style & !(LVS_EDITLABELS as i32));
    }
    if !info.item.pszText.is_null() {
        let new_name = unsafe {
            let p = info.item.pszText;
            let mut len = 0usize;
            while *p.add(len) != 0 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
        };
        let row = info.item.iItem;
        if row >= 0 && (row as usize) < a.results.len() {
            let old_full = {
                let ix = a.engine.index.read().unwrap();
                let id = a.results[row as usize];
                if a.res_gen != a.engine.generation.load(SeqCst) || id as usize >= ix.len() {
                    None
                } else {
                    Some(ix.full_path(id))
                }
            };
            if let Some(old_full) = old_full {
                if let Some(new_full) = rename_new_path(&old_full, &new_name) {
                    if split_parent(&old_full).1 != new_name {
                        if let Some(err) = rename_name_err(&new_name) {
                            message_box(err, "重命名", MB_ICONWARNING);
                        } else {
                            let fails = a.rename_fails.clone();
                            let hwnd = a.hwnd as isize;
                            let engine = a.engine.clone();
                            let roots = engine.cfg().effective_roots();
                            let old_w = long_path(&old_full);
                            let new_w = long_path(&new_full);
                            let label = format!("{old_full} → {new_full}");
                            let _ = std::thread::Builder::new().name("anything-rename".into()).spawn(move || unsafe {
                                if MoveFileExW(old_w.as_ptr(), new_w.as_ptr(), 0) != 0 {
                                    // 监视事件和引擎攒批有几百毫秒延迟，后台等到索引真正应用这次改名再通知界面刷新。
                                    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2000);
                                    loop {
                                        if index_has_path(&engine.index.read().unwrap(), &roots, &new_full) {
                                            break;
                                        }
                                        if std::time::Instant::now() >= deadline {
                                            break;
                                        }
                                        std::thread::sleep(std::time::Duration::from_millis(15));
                                    }
                                    PostMessageW(hwnd as HWND, WM_APP_RENAMED, 0, 0);
                                } else {
                                    let e = std::io::Error::from_raw_os_error(GetLastError() as i32);
                                    fails.lock().unwrap().push(format!("{label}\n{e}"));
                                    PostMessageW(hwnd as HWND, WM_APP_RENAMEFAIL, 0, 0);
                                }
                            });
                        }
                    }
                }
            }
        }
    }
    // 列表内容由监视事件驱动刷新，这里不手动改行文本；编辑期间积压的实时刷新补一次。
    if a.refresh_wanted {
        start_search(true);
    }
}

// ---------------------------------------------------------------- 条件卡片与结果右键功能

/// 把搜索框关键词与各卡片的查询条件用空格拼接成一条完整查询。
/// 拼接完整查询：普通卡片条件各自空格 AND；所有临时排除卡合并成一条正则（只跑一次正则，排除并集不变）。
fn combine_chip_query(edit: &str, chip_queries: &[&str], temp_res: &[&str]) -> String {
    let mut out = String::new();
    if !edit.trim().is_empty() {
        out.push_str(edit.trim());
    }
    for q in chip_queries {
        let q = q.trim();
        if q.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(q);
    }
    let temp_valid: Vec<&str> = temp_res.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if !temp_valid.is_empty() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&format!("\"!regex:path:(?:{})\"", temp_valid.join("|")));
    }
    out
}

/// 单个条目精确排除的正则主体（不带 `!regex:path:` 前缀）：锚定 ^ 与 ($|\) 边界，不误伤 test2 或 a.txt.bak。
fn exact_exclude_regex(full_path: &str) -> String {
    let path = full_path.trim_end_matches('\\');
    let mut esc = String::with_capacity(path.len() + 16);
    for ch in path.chars() {
        if matches!(ch, '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$') {
            esc.push('\\');
        }
        esc.push(ch);
    }
    format!("^{}($|\\\\)", esc)
}

/// 纯函数卡片排布：从左到右排，超出可用宽度换行；返回每张卡的矩形和总高度。
fn plan_chip_layout(widths: &[i32], x0: i32, y0: i32, avail_w: i32, row_h: i32, gap_x: i32, gap_y: i32) -> (Vec<(i32, i32, i32, i32)>, i32) {
    if widths.is_empty() {
        return (Vec::new(), 0);
    }
    let mut out = Vec::with_capacity(widths.len());
    let mut cur_x = x0;
    let mut cur_y = y0;
    let mut rows = 1i32;
    for &raw_w in widths {
        let w = raw_w.max(1);
        if cur_x > x0 && cur_x + w > x0 + avail_w.max(1) {
            cur_x = x0;
            cur_y += row_h + gap_y;
            rows += 1;
        }
        out.push((cur_x, cur_y, w, row_h));
        cur_x += w + gap_x;
    }
    (out, rows * row_h + (rows - 1) * gap_y)
}

fn chip_natural_width(label: &str) -> i32 {
    let a = app();
    unsafe {
        let dc = GetDC(a.list);
        if dc.is_null() {
            return scale(140);
        }
        let old = SelectObject(dc, a.font as HGDIOBJ);
        let w = wide(label);
        let mut sz: SIZE = std::mem::zeroed();
        GetTextExtentPoint32W(dc, w.as_ptr(), (w.len() - 1) as i32, &mut sz);
        SelectObject(dc, old);
        ReleaseDC(a.list, dc);
        (sz.cx + scale(36)).clamp(scale(80), scale(230))
    }
}

fn destroy_chip_windows() {
    let a = app();
    unsafe {
        for c in &mut a.chips {
            if !c.hwnd.is_null() {
                DestroyWindow(c.hwnd);
                c.hwnd = null_mut();
            }
        }
        if !a.chip_clear_hwnd.is_null() {
            DestroyWindow(a.chip_clear_hwnd);
            a.chip_clear_hwnd = null_mut();
        }
    }
}

fn create_chip_windows() {
    let a = app();
    if a.chips.is_empty() {
        unsafe { layout(); }
        return;
    }
    unsafe {
        let hinst = GetModuleHandleW(null());
        for i in 0..a.chips.len() {
            let label = wide(&a.chips[i].label);
            let hwnd = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                label.as_ptr(),
                WS_CHILD | BS_OWNERDRAW as u32,
                0,
                0,
                0,
                0,
                a.hwnd,
                (CHIP_CLEAR_ID + 100 + i) as HMENU,
                hinst,
                null(),
            );
            a.chips[i].hwnd = hwnd;
        }
        let clear_txt = wide("清空全部");
        a.chip_clear_hwnd = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            clear_txt.as_ptr(),
            WS_CHILD | BS_PUSHBUTTON as u32,
            0,
            0,
            0,
            0,
            a.hwnd,
            CHIP_CLEAR_ID as HMENU,
            hinst,
            null(),
        );
        if !a.chip_clear_hwnd.is_null() {
            send(a.chip_clear_hwnd, WM_SETFONT, a.font as usize, 1);
        }
        layout();
    }
}

/// 搜索框里哪些条件前缀会被某类槽位卡覆盖（与 Query::parse 的覆盖字段一致）。
fn prefixes_for_chip_kind(kind: ChipKind) -> &'static [&'static str] {
    match kind {
        ChipKind::Ext => &["ext:"],
        ChipKind::Size => &["size:"],
        ChipKind::Time => &["dm:", "datemodified:"],
        ChipKind::FileOnly | ChipKind::DirOnly => &["file:", "files:", "folder:", "dir:", "folders:"],
        _ => &[],
    }
}

/// 按查询分词规则（引号内空白不切分、原 token 保留引号）移除搜索框里会被覆盖的条件词，返回 (新文本, 被移除的原词列表)。
fn flush_query_token(text: &str, start: &mut Option<usize>, end: usize, prefixes: &[&str], kept: &mut Vec<String>, removed: &mut Vec<String>) {
    if let Some(s) = start.take() {
        if end <= s {
            return;
        }
        let raw = &text[s..end];
        let unq: String = raw.chars().filter(|&c| c != '"').collect();
        let body = unq.strip_prefix('!').filter(|r| !r.is_empty()).unwrap_or(&unq);
        let lower = body.to_ascii_lowercase();
        if prefixes.iter().any(|p| lower.starts_with(p)) {
            removed.push(raw.to_string());
        } else {
            kept.push(raw.to_string());
        }
    }
}

fn strip_matching_tokens(text: &str, prefixes: &[&str]) -> (String, Vec<String>) {
    if prefixes.is_empty() {
        return (text.trim().to_string(), Vec::new());
    }
    let mut kept: Vec<String> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    let mut start: Option<usize> = None;
    let mut in_q = false;
    for (i, ch) in text.char_indices() {
        if ch == '"' {
            in_q = !in_q;
        }
        if !in_q && ch.is_whitespace() {
            flush_query_token(text, &mut start, i, prefixes, &mut kept, &mut removed);
        } else if start.is_none() {
            start = Some(i);
        }
    }
    flush_query_token(text, &mut start, text.len(), prefixes, &mut kept, &mut removed);
    (kept.join(" "), removed)
}

fn ext_list_from_query(q: &str) -> Vec<String> {
    q.strip_prefix("ext:").unwrap_or(q).split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// 纯数据层槽位规则（不碰窗口句柄）：
/// 扩展名合并成一张（OR）；大小、时间同类替换；只看文件/只看文件夹互斥替换；其余卡片按条件去重叠加。
fn apply_chip_slots(chips: &mut Vec<FilterChip>, incoming: Vec<FilterChip>) -> bool {
    let before: Vec<(String, String, ChipKind)> = chips.iter().map(|c| (c.label.clone(), c.query.clone(), c.kind)).collect();
    for inc in incoming {
        match inc.kind {
            ChipKind::Ext => {
                let mut exts = Vec::new();
                for c in chips.iter().filter(|c| c.kind == ChipKind::Ext) {
                    for e in ext_list_from_query(&c.query) {
                        if !exts.iter().any(|x: &String| x.eq_ignore_ascii_case(&e)) {
                            exts.push(e);
                        }
                    }
                }
                for e in ext_list_from_query(&inc.query) {
                    if !exts.iter().any(|x: &String| x.eq_ignore_ascii_case(&e)) {
                        exts.push(e);
                    }
                }
                chips.retain(|c| c.kind != ChipKind::Ext);
                if !exts.is_empty() {
                    chips.push(FilterChip {
                        hwnd: null_mut(),
                        label: format!("扩展名：{}", exts.join(", ")),
                        query: format!("ext:{}", exts.join(";")),
                        palette: inc.palette,
                        kind: ChipKind::Ext,
                        temp_re: None,
                    });
                }
            }
            ChipKind::Size | ChipKind::Time => {
                chips.retain(|c| c.kind != inc.kind);
                chips.push(inc);
            }
            ChipKind::FileOnly | ChipKind::DirOnly => {
                chips.retain(|c| c.kind != ChipKind::FileOnly && c.kind != ChipKind::DirOnly);
                chips.push(inc);
            }
            _ => {
                if !chips.iter().any(|c| c.query == inc.query) {
                    chips.push(inc);
                }
            }
        }
    }
    let after: Vec<(String, String, ChipKind)> = chips.iter().map(|c| (c.label.clone(), c.query.clone(), c.kind)).collect();
    before != after
}

fn add_chips(items: Vec<NewChip>) {
    if items.is_empty() {
        return;
    }
    let a = app();
    destroy_chip_windows();
    let incoming: Vec<FilterChip> = items.into_iter().map(|n| FilterChip {
        hwnd: null_mut(),
        label: n.label,
        query: n.query.trim().to_string(),
        palette: n.palette,
        kind: n.kind,
        temp_re: n.temp_re,
    }).collect();
    let changed = apply_chip_slots(&mut a.chips, incoming);
    create_chip_windows();
    if changed {
        start_search(true);
    }
}

fn remove_chip_at(pos: usize) {
    let a = app();
    if pos >= a.chips.len() {
        return;
    }
    destroy_chip_windows();
    a.chips.remove(pos);
    create_chip_windows();
    start_search(true);
}

fn clear_all_chips() {
    let a = app();
    if a.chips.is_empty() {
        return;
    }
    destroy_chip_windows();
    a.chips.clear();
    create_chip_windows();
    start_search(true);
}

/// Esc 递进逻辑：有卡片先清全部卡片（保留搜索框关键词）→ 无卡片清空搜索框 → 再按隐藏窗口。
fn esc_pressed() {
    let a = app();
    if !a.chips.is_empty() {
        unsafe { KillTimer(a.hwnd, TIMER_SEARCH); }
        clear_all_chips();
    } else if unsafe { GetWindowTextLengthW(a.edit) } > 0 {
        unsafe { SetWindowTextW(a.edit, wide("").as_ptr()); }
    } else {
        unsafe { ShowWindow(a.hwnd, SW_HIDE); }
    }
}

fn chip_clicked(hwnd: HWND, pos: usize) {
    unsafe {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let mut pt: POINT = std::mem::zeroed();
        GetCursorPos(&mut pt);
        ScreenToClient(hwnd, &mut pt);
        if pt.x >= rc.right - scale(24) {
            remove_chip_at(pos);
        }
    }
}

fn draw_chip_item(di: &mut DRAWITEMSTRUCT) -> bool {
    let a = app();
    let Some(chip) = a.chips.iter().find(|c| c.hwnd == di.hwndItem) else { return false };
    unsafe {
        let dc = di.hDC;
        FillRect(dc, &di.rcItem, GetSysColorBrush(COLOR_WINDOW));
        let mut r = di.rcItem;
        r.left += scale(1);
        r.right -= scale(1);
        r.top += scale(1);
        r.bottom -= scale(1);
        let pressed = di.itemState & ODS_SELECTED != 0;
        let pal = filter_dialog::active_palette(chip.palette, pressed);
        let (bg, border, fg) = (pal.bg, pal.border, pal.fg);
        let br = CreateSolidBrush(bg);
        let pen = CreatePen(PS_SOLID, 1, border);
        let old_b = SelectObject(dc, br as HGDIOBJ);
        let old_p = SelectObject(dc, pen as HGDIOBJ);
        RoundRect(dc, r.left, r.top, r.right, r.bottom, scale(14), scale(14));
        SelectObject(dc, old_b);
        SelectObject(dc, old_p);
        DeleteObject(br as HGDIOBJ);
        DeleteObject(pen as HGDIOBJ);

        let old_font = SelectObject(dc, a.font as HGDIOBJ);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, fg);
        let mut tr = RECT { left: r.left + scale(9), top: r.top, right: r.right - scale(22), bottom: r.bottom };
        let mut tw = wide(&chip.label);
        DrawTextW(dc, tw.as_mut_ptr(), -1, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        SetTextColor(dc, 0x006E6E6E);
        let mut cr = RECT { left: r.right - scale(21), top: r.top, right: r.right - scale(3), bottom: r.bottom };
        let mut xx = wide("×");
        DrawTextW(dc, xx.as_mut_ptr(), -1, &mut cr, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        SelectObject(dc, old_font);
    }
    true
}

fn context_target_row() -> Option<usize> {
    let a = app();
    unsafe {
        if selected_count() == 0 {
            return None;
        }
        let f = focused_index();
        if f >= 0 && (f as usize) < a.results.len()
            && send(a.list, LVM_GETITEMSTATE, f as usize, LVIS_SELECTED as isize) & LVIS_SELECTED as isize != 0
        {
            return Some(f as usize);
        }
        selected_rows(1).into_iter().next()
    }
}

/// 返回 (完整路径, 名称, 是否目录)；索引代数不一致时返回 None。
fn row_item_info(row: usize) -> Option<(String, String, bool)> {
    let a = app();
    if row >= a.results.len() {
        return None;
    }
    let ix = a.engine.index.read().unwrap();
    if a.res_gen != a.engine.generation.load(SeqCst) {
        return None;
    }
    let id = a.results[row];
    if id as usize >= ix.len() || ix.is_deleted(id) {
        return None;
    }
    Some((ix.full_path(id), ix.name(id).to_string(), ix.is_dir(id)))
}

fn action_search_here() {
    let Some(row) = context_target_row() else { return };
    let Some((full, _, is_dir)) = row_item_info(row) else { return };
    let dir = if is_dir {
        full
    } else {
        let (d, _) = split_parent(&full);
        if d.is_empty() { full } else { d.to_string() }
    };
    let a = app();
    unsafe {
        set_search_text(a.edit, &dir_query(&dir));
        KillTimer(a.hwnd, TIMER_SEARCH);
    }
    start_search(false);
}

fn action_filter_search() {
    filter_dialog::show(app().hwnd, app().font, |label, cond, preset| {
        let a = app();
        let kind = match preset {
            filter_dialog::Preset::Ext => ChipKind::Ext,
            filter_dialog::Preset::Size => ChipKind::Size,
            filter_dialog::Preset::Time => ChipKind::Time,
            filter_dialog::Preset::FileOnly => ChipKind::FileOnly,
            filter_dialog::Preset::DirOnly => ChipKind::DirOnly,
            filter_dialog::Preset::General => ChipKind::General,
            _ => ChipKind::Other,
        };
        // 搜索框里已有会被本卡覆盖的条件时，先列出具体条件让用户确认是否替换。
        let prefixes = prefixes_for_chip_kind(kind);
        if !prefixes.is_empty() {
            let edit_text = get_text(a.edit);
            let (cleaned, removed) = strip_matching_tokens(&edit_text, prefixes);
            if !removed.is_empty() {
                let prompt = format!(
                    "搜索框中已有以下同名条件：\n\n{}\n\n添加这张筛选卡片会替换它们。是否继续？",
                    removed.join("  ")
                );
                if unsafe { MessageBoxW(a.hwnd, wide(&prompt).as_ptr(), wide("替换搜索条件").as_ptr(), MB_YESNO | MB_ICONQUESTION) } != IDYES {
                    unsafe { SetFocus(a.edit); }
                    return;
                }
                unsafe {
                    set_search_text(a.edit, &cleaned);
                    KillTimer(a.hwnd, TIMER_SEARCH);
                }
            }
        }
        add_chips(vec![NewChip {
            label,
            query: cond,
            palette: filter_dialog::preset_palette(preset),
            kind,
            temp_re: None,
        }]);
        unsafe { SetFocus(a.edit); }
    });
}

fn action_exclude(permanent: bool) {
    let a = app();
    let n = selected_count();
    if n == 0 {
        return;
    }
    if n > MAX_EXCLUDE_BATCH {
        message_box(
            &format!("一次最多排除 {} 项（当前选中了 {} 项）。", MAX_EXCLUDE_BATCH, group_digits(n as u64)),
            TITLE,
            MB_ICONINFORMATION,
        );
        return;
    }
    let rows = selected_rows(n);
    let mut targets = Vec::with_capacity(rows.len());
    {
        let ix = a.engine.index.read().unwrap();
        if a.res_gen != a.engine.generation.load(SeqCst) {
            return;
        }
        for r in rows {
            if r >= a.results.len() {
                continue;
            }
            let id = a.results[r];
            if id as usize >= ix.len() || ix.is_deleted(id) {
                continue;
            }
            targets.push((ix.full_path(id), ix.name(id).to_string()));
        }
    }
    if targets.is_empty() {
        return;
    }
    if !permanent {
        let items = targets.into_iter().map(|(p, name)| NewChip {
            label: format!("排除：{name}"),
            query: format!("\"!regex:path:{}\"", exact_exclude_regex(&p)),
            palette: filter_dialog::TEMP_EXCLUDE_PALETTE,
            kind: ChipKind::TempExclude,
            temp_re: Some(exact_exclude_regex(&p)),
        }).collect();
        add_chips(items);
        return;
    }
    let mut cfg = (*a.engine.cfg()).clone();
    let mut list = cfg.item_excludes.clone();
    for (p, _) in &targets {
        list.push(p.clone());
    }
    cfg.set_item_excludes(list);
    if let Err(e) = cfg.save() {
        message_box(&format!("保存永久排除规则失败：{e}"), TITLE, MB_ICONWARNING);
        return;
    }
    a.engine.apply_config();
    start_search(true);
}

fn context_menu() {
    // 路径等选定命令后再取，并且按命令决定取多少：弹菜单前不必为大量选中项拼路径
    if selected_count() == 0 {
        return;
    }
    let here_label = match context_target_row().and_then(row_item_info) {
        Some((_, _, true)) => "在此搜索(&S)",
        _ => "搜索所在目录(&S)",
    };
    unsafe {
        let m = CreatePopupMenu();
        let add = |id: usize, s: &str| {
            AppendMenuW(m, MF_STRING, id, wide(s).as_ptr());
        };
        add(IDC_OPEN, "打开(&O)\tEnter");
        add(IDC_FOLDER, "打开所在文件夹(&F)\tCtrl+Enter");
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        add(IDC_SEARCH_HERE, here_label);
        add(IDC_FILTER_SEARCH, "筛选搜索(&I)…");
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        add(IDC_COPYPATH, "复制完整路径(&C)\tCtrl+C");
        add(IDC_COPYNAME, "复制文件名(&N)");
        add(IDC_COPYFILE, "复制文件(&Y)\tCtrl+Shift+C");
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        add(IDC_EXCLUDE_TEMP, "排除该项（临时）(&E)");
        add(IDC_EXCLUDE_PERM, "排除该项（永久）(&P)");
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        add(IDC_RENAME, "重命名(&M)\tF2");
        add(IDC_PROPS, "属性(&R)");
        SetMenuDefaultItem(m, IDC_OPEN as u32, 0);
        let mut pt: POINT = std::mem::zeroed();
        GetCursorPos(&mut pt);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, app().hwnd, null());
        DestroyMenu(m);
        let cmd = cmd as usize;
        let max = match cmd {
            IDC_OPEN | IDC_FOLDER => MAX_OPEN,
            IDC_PROPS => 1,
            IDC_RENAME | IDC_SEARCH_HERE | IDC_FILTER_SEARCH | IDC_EXCLUDE_TEMP | IDC_EXCLUDE_PERM => {
                on_command(cmd);
                return;
            }
            IDC_COPYPATH | IDC_COPYNAME | IDC_COPYFILE if transfer_allowed() => MAX_TRANSFER,
            _ => return,
        };
        // 菜单打开期间结果可能刷新过（例如索引整体替换），取不到就什么也不做，免得清空剪贴板
        let paths = selected_paths(false, max);
        if paths.is_empty() {
            return;
        }
        match cmd {
            IDC_OPEN => open_paths(&paths),
            IDC_FOLDER => open_folders(&paths),
            IDC_COPYPATH => set_clipboard_text(&paths.join("\r\n")),
            IDC_COPYNAME => set_clipboard_text(&file_names(&paths).join("\r\n")),
            IDC_COPYFILE => copy_files(&paths),
            IDC_PROPS => {
                SHObjectProperties(app().hwnd, SHOP_FILEPATH as u32, wide(&paths[0]).as_ptr(), null());
            }
            _ => {}
        }
    }
}

fn update_sort_arrows() {
    let a = app();
    unsafe {
        let hdr = send(a.list, LVM_GETHEADER, 0, 0) as HWND;
        let col = match a.sort_col {
            SortCol::Name => 0,
            SortCol::Path => 1,
            SortCol::Size => 2,
            SortCol::Date => 3,
            SortCol::None => -1,
        };
        for i in 0..4 {
            let mut it: HDITEMW = std::mem::zeroed();
            it.mask = HDI_FORMAT;
            send(hdr, HDM_GETITEMW, i, &mut it as *mut _ as isize);
            it.fmt &= !(HDF_SORTUP | HDF_SORTDOWN);
            if i as i32 == col {
                it.fmt |= if a.sort_desc { HDF_SORTDOWN } else { HDF_SORTUP };
            }
            send(hdr, HDM_SETITEMW, i, &it as *const _ as isize);
        }
    }
}

fn list_custom_draw(draw: &mut NMLVCUSTOMDRAW) -> LRESULT {
    match draw.nmcd.dwDrawStage {
        CDDS_PREPAINT => return CDRF_NOTIFYITEMDRAW as LRESULT,
        CDDS_ITEMPREPAINT => {
            // 按显示行号交替背景；选中高亮、焦点框仍由系统绘制。
            draw.clrTextBk = if draw.nmcd.dwItemSpec % 2 == 0 {
                unsafe { GetSysColor(COLOR_WINDOW) }
            } else {
                0x00F5F5F5
            };
        }
        _ => {}
    }
    CDRF_DODEFAULT as LRESULT
}

fn on_notify(h: &NMHDR, lp: LPARAM) -> LRESULT {
    let a = app();
    if h.hwndFrom != a.list {
        if h.code == HDN_ITEMCHANGEDW && !a.setting_cols {
            let hdr = unsafe { send(a.list, LVM_GETHEADER, 0, 0) as HWND };
            if h.hwndFrom == hdr {
                unsafe {
                    let nm = &*(lp as *const NMHEADERW);
                    if !nm.pitem.is_null() && (*nm.pitem).mask & HDI_WIDTH != 0 {
                        a.cols_auto = false;
                    }
                }
            }
        }
        return 0;
    }
    unsafe {
        match h.code {
            NM_CUSTOMDRAW => {
                return list_custom_draw(&mut *(lp as *mut NMLVCUSTOMDRAW));
            }
            LVN_GETDISPINFOW => on_dispinfo(&mut *(lp as *mut NMLVDISPINFOW)),
            NM_DBLCLK => activate(ctrl_down()),
            NM_RETURN => activate(ctrl_down()),
            NM_RCLICK => context_menu(),
            LVN_BEGINDRAG => begin_drag(),
            LVN_ITEMCHANGED | LVN_ODSTATECHANGED => pv_schedule(30),
            LVN_BEGINLABELEDITW => {
                a.renaming = true;
            }
            LVN_ENDLABELEDITW => finish_rename(&*(lp as *const NMLVDISPINFOW)),
            LVN_COLUMNCLICK => {
                let nm = &*(lp as *const NMLISTVIEW);
                let col = match nm.iSubItem {
                    0 => SortCol::Name,
                    1 => SortCol::Path,
                    2 => SortCol::Size,
                    _ => SortCol::Date,
                };
                if col == a.sort_col {
                    a.sort_desc = !a.sort_desc;
                } else {
                    a.sort_col = col;
                    a.sort_desc = matches!(col, SortCol::Size | SortCol::Date);
                }
                update_sort_arrows();
                start_search(false);
            }
            LVN_KEYDOWN => {
                let k = (*(lp as *const NMLVKEYDOWN)).wVKey;
                match k {
                    VK_C if ctrl_down() && shift_down() => {
                        if transfer_allowed() {
                            copy_files(&selected_paths(false, MAX_TRANSFER));
                        }
                    }
                    VK_C if ctrl_down() => {
                        if transfer_allowed() {
                            set_clipboard_text(&selected_paths(false, MAX_TRANSFER).join("\r\n"));
                        }
                    }
                    VK_A if ctrl_down() => set_item_state(-1, LVIS_SELECTED, LVIS_SELECTED),
                    VK_ESCAPE => esc_pressed(),
                    VK_BACK => {
                        SetFocus(a.edit);
                    }
                    VK_UP if focused_index() <= 0 => {
                        SetFocus(a.edit);
                    }
                    VK_F1 => on_command(IDM_HELP),
                    VK_F2 => start_rename(),
                    VK_F3 => on_command(IDM_PREVIEW),
                    VK_F5 => on_command(IDM_RESCAN),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    0
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod ui_tests;

// ---------------------------------------------------------------- 搜索框

unsafe extern "system" fn edit_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        let a = app();
        match msg {
            WM_KEYDOWN => match wp as u16 {
                VK_DOWN | VK_NEXT => {
                    if !a.results.is_empty() {
                        SetFocus(a.list);
                        if send(a.list, LVM_GETSELECTEDCOUNT, 0, 0) == 0 {
                            set_item_state(0, LVIS_SELECTED | LVIS_FOCUSED, LVIS_SELECTED | LVIS_FOCUSED);
                            send(a.list, LVM_ENSUREVISIBLE, 0, 0);
                        }
                    }
                    return 0;
                }
                VK_RETURN => {
                    // 输入后马上回车：先完成搜索
                    if KillTimer(a.hwnd, TIMER_SEARCH) != 0 {
                        start_search(false);
                        return 0;
                    }
                    activate(ctrl_down());
                    return 0;
                }
                VK_ESCAPE => {
                    esc_pressed();
                    return 0;
                }
                VK_A if ctrl_down() => {
                    send(h, EM_SETSEL, 0, -1);
                    return 0;
                }
                VK_F1 => {
                    on_command(IDM_HELP);
                    return 0;
                }
                VK_F3 => {
                    on_command(IDM_PREVIEW);
                    return 0;
                }
                VK_F5 => {
                    on_command(IDM_RESCAN);
                    return 0;
                }
                _ => {}
            },
            // 回车、Esc、Ctrl+A 不要发出提示音；Ctrl+Backspace 删除前一个词
            WM_CHAR => match wp {
                0x0d | 0x1b | 0x01 => return 0,
                0x7f => {
                    let mut start = 0u32;
                    send(h, EM_GETSEL, &mut start as *mut u32 as usize, 0);
                    let text: Vec<u16> = get_text(h).encode_utf16().collect();
                    let mut i = (start as usize).min(text.len());
                    while i > 0 && text[i - 1] == b' ' as u16 {
                        i -= 1;
                    }
                    while i > 0 && text[i - 1] != b' ' as u16 {
                        i -= 1;
                    }
                    send(h, EM_SETSEL, i, start as isize);
                    send(h, EM_REPLACESEL, 1, wide("").as_ptr() as isize);
                    return 0;
                }
                _ => {}
            },
            _ => {}
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}

// ---------------------------------------------------------------- 图片预览面板

fn ui_path() -> std::path::PathBuf {
    config::data_dir().join("ui.ini")
}

/// 界面状态（预览面板开关和宽度），和用户手写的 settings.ini 分开保存
fn ui_load() {
    let a = app();
    let Ok(text) = std::fs::read_to_string(ui_path()) else { return };
    let (mut wx, mut wy, mut ww, mut wh) = (None, None, None, None);
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let val = v.trim();
        match k.trim() {
            "preview" => a.pv.on = val != "0",
            "preview_width" => {
                if let Ok(w) = val.parse::<i32>() {
                    a.pv.width = w.clamp(160, 4000);
                }
            }
            "win_x" => wx = val.parse().ok(),
            "win_y" => wy = val.parse().ok(),
            "win_w" => ww = val.parse().ok(),
            "win_h" => wh = val.parse().ok(),
            _ => {}
        }
    }
    if let (Some(x), Some(y), Some(w), Some(h)) = (wx, wy, ww, wh) {
        a.win_rect = Some((x, y, w, h));
    }
}

fn ui_save() {
    let a = app();
    let mut s = format!("preview={}\npreview_width={}\n", a.pv.on as u8, a.pv.width);
    if let Some((x, y, w, h)) = a.win_rect {
        s.push_str(&format!("win_x={x}\nwin_y={y}\nwin_w={w}\nwin_h={h}\n"));
    }
    let _ = std::fs::write(ui_path(), s);
}

fn current_normal_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(hwnd, &mut wp) == 0 {
            return None;
        }
        let r = wp.rcNormalPosition;
        if r.right <= r.left || r.bottom <= r.top {
            return None;
        }
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }
}

/// 保存的位置必须在某个当前显示器工作区内露出足够的可拖动区域，避免拔屏后窗口丢到屏幕外。
fn win_rect_visible(x: i32, y: i32, w: i32, h: i32) -> bool {
    if w < 200 || h < 150 {
        return false;
    }
    unsafe {
        let rc = RECT { left: x, top: y, right: x + w, bottom: y + h };
        let mon = MonitorFromRect(&rc, MONITOR_DEFAULTTONULL);
        if mon.is_null() {
            return false;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return false;
        }
        let wa = mi.rcWork;
        let overlap_w = (rc.right.min(wa.right) - rc.left.max(wa.left)).max(0);
        let top_overlap_h = ((y + 40).min(wa.bottom) - y.max(wa.top)).max(0);
        overlap_w >= 100 && top_overlap_h >= 20
    }
}

fn pv_toggle() {
    let a = app();
    a.pv.on = !a.pv.on;
    unsafe {
        CheckMenuItem(GetSubMenu(a.menu, 1), IDM_PREVIEW as u32, if a.pv.on { MF_CHECKED } else { MF_UNCHECKED });
    }
    if !a.pv.on {
        pv_clear();
        a.pv.cache.clear();
    }
    unsafe { layout() };
    pv_schedule(0);
    ui_save();
}

fn pv_clear() {
    let a = app();
    a.pv.target = None;
    a.pv.shown = None;
    a.pv.loading = false;
    a.pv.req = None;
    unsafe {
        if !a.pv.dib.is_null() {
            DeleteObject(a.pv.dib as HGDIOBJ);
            a.pv.dib = null_mut();
        }
        a.pv.dib_of = null();
        if !a.pv.icon.is_null() {
            DestroyIcon(a.pv.icon);
            a.pv.icon = null_mut();
        }
    }
    a.pv.icon_seq += 1;
    a.pv.icon_latest.store(a.pv.icon_seq, SeqCst);
}

fn pv_schedule(ms: u32) {
    let a = app();
    if a.pv.on && !a.hwnd.is_null() {
        unsafe { SetTimer(a.hwnd, TIMER_PREVIEW, ms.max(1), None) };
    }
}

fn font_height(font: HFONT) -> i32 {
    unsafe {
        let dc = GetDC(null_mut());
        let old = SelectObject(dc, font as HGDIOBJ);
        let mut tm: TEXTMETRICW = std::mem::zeroed();
        GetTextMetricsW(dc, &mut tm);
        SelectObject(dc, old);
        ReleaseDC(null_mut(), dc);
        tm.tmHeight + tm.tmExternalLeading
    }
}

fn pv_metrics() {
    let a = app();
    a.pv.line_h = font_height(a.font);
    a.pv.big_h = font_height(a.font_big);
}

/// 面板内的 (图片区, 信息区)
fn pv_rects() -> (RECT, RECT) {
    let a = app();
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetClientRect(a.pv.hwnd, &mut rc) };
    let pad = scale(10);
    let info_h = a.pv.big_h + a.pv.line_h * 6 + scale(14);
    let info = RECT { left: pad, top: (rc.bottom - info_h - pad / 2).max(pad), right: rc.right - pad, bottom: rc.bottom - pad / 2 };
    let img = RECT { left: pad, top: pad, right: rc.right - pad, bottom: (info.top - pad).max(pad) };
    (img, info)
}

fn pv_box() -> (u32, u32) {
    let (img, _) = pv_rects();
    ((img.right - img.left).max(0) as u32, (img.bottom - img.top).max(0) as u32)
}

/// 选中的条目：优先焦点行（且被选中），否则第一个选中行
fn current_target() -> Option<Target> {
    let a = app();
    let f = unsafe { focused_index() };
    let focus_sel = f >= 0 && unsafe { send(a.list, LVM_GETITEMSTATE, f as usize, LVIS_SELECTED as isize) } as u32 & LVIS_SELECTED != 0;
    let row = if focus_sel { f as isize } else { unsafe { send(a.list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) } };
    if row < 0 || row as usize >= a.results.len() {
        return None;
    }
    let ix = a.engine.index.read().unwrap();
    let id = a.results[row as usize];
    if a.res_gen != a.engine.generation.load(SeqCst) || id as usize >= ix.len() {
        return None;
    }
    let dir = ix.is_dir(id);
    let name = ix.name(id).to_string();
    Some(Target {
        path: ix.full_path(id),
        image: !dir && picture::is_image(&name),
        name,
        dir,
        size: ix.size[id as usize],
        mtime: ix.mtime[id as usize],
    })
}

fn file_key(t: &Target) -> FileKey {
    (t.path.clone(), t.size, t.mtime)
}

/// 已解码的图是否适合当前的框（大图缩小过的，框变了要按新尺寸重新解码）
fn pic_fits(p: &Picture, bw: u32, bh: u32) -> bool {
    let close = |a: (u32, u32), b: (u32, u32)| a.0.abs_diff(b.0) <= 1 && a.1.abs_diff(b.1) <= 1;
    match p.kind {
        Kind::Raster => close(picture::fit(p.src_w, p.src_h, bw, bh, false), (p.w, p.h)),
        Kind::Vector => {
            let want = picture::fit(p.src_w, p.src_h, bw, bh, true);
            want.0.abs_diff(p.w) * 50 <= p.w.max(1) && want.1.abs_diff(p.h) * 50 <= p.h.max(1)
        }
        Kind::Thumb => p.w <= bw && p.h <= bh && bw.abs_diff(p.box_w) * 10 <= p.box_w && bh.abs_diff(p.box_h) * 10 <= p.box_h,
    }
}

fn pv_update() {
    let a = app();
    if !a.pv.on {
        return;
    }
    let t = current_target();
    if t != a.pv.target {
        a.pv.target = t.clone();
        unsafe {
            if !a.pv.icon.is_null() {
                DestroyIcon(a.pv.icon);
                a.pv.icon = null_mut();
            }
        }
        if let Some(t) = t.as_ref().filter(|t| !t.image) {
            a.pv.icon_seq += 1;
            let seq = a.pv.icon_seq;
            a.pv.icon_latest.store(seq, SeqCst);
            icon_send(IconReq { seq, path: t.path.clone(), dir: t.dir });
        }
        unsafe { InvalidateRect(a.pv.hwnd, null(), 0) };
    }
    let Some(t) = t.filter(|t| t.image) else {
        a.pv.loading = false;
        a.pv.req = None;
        return;
    };
    let (bw, bh) = pv_box();
    if bw < 8 || bh < 8 {
        return;
    }
    let key = file_key(&t);
    let ok = match &a.pv.shown {
        Some((k, Ok(p))) => *k == key && pic_fits(p, bw, bh),
        Some((k, Err(_))) => *k == key,
        None => false,
    };
    if ok {
        a.pv.loading = false;
        a.pv.req = None;
        return;
    }
    if let Some(p) = a.pv.cache.iter().find(|(k, p)| *k == key && pic_fits(p, bw, bh)).map(|(_, p)| p.clone()) {
        a.pv.loading = false;
        a.pv.req = None;
        a.pv.shown = Some((key, Ok(p)));
        unsafe { InvalidateRect(a.pv.hwnd, null(), 0) };
        return;
    }
    if a.pv.loading && a.pv.req.as_ref() == Some(&(key.clone(), bw, bh)) {
        return;
    }
    // 交给后台线程解码；只有和当前显示的是同一个文件（只是尺寸变了）时才继续显示旧图
    a.pv.seq += 1;
    a.pv.latest.store(a.pv.seq, SeqCst);
    a.pv.req = Some((key.clone(), bw, bh));
    a.pv.loading = true;
    a.pv.blank_old = false;
    pv_send(PvReq { seq: a.pv.seq, path: t.path.clone(), bw, bh });
    unsafe {
        SetTimer(a.hwnd, TIMER_PV_LOADING, 150, None);
        InvalidateRect(a.pv.hwnd, null(), 0);
    }
}

fn pv_send(req: PvReq) {
    let a = app();
    if a.pv.tx.is_none() {
        let (tx, rx) = mpsc::channel::<PvReq>();
        let done = a.pv.done.clone();
        let latest = a.pv.latest.clone();
        let hwnd = a.hwnd as isize;
        let spawned = std::thread::Builder::new().name("anything-preview".into()).spawn(move || {
            picture::com_init();
            while let Ok(mut r) = rx.recv() {
                // 快速翻动时只解最后一张
                while let Ok(n) = rx.try_recv() {
                    r = n;
                }
                if latest.load(SeqCst) != r.seq {
                    continue;
                }
                let res = picture::load(&r.path, r.bw, r.bh);
                *done.lock().unwrap() = Some(PvDone { seq: r.seq, res });
                unsafe { PostMessageW(hwnd as HWND, WM_APP_PREVIEW, 0, 0) };
            }
        });
        if spawned.is_err() {
            return;
        }
        a.pv.tx = Some(tx);
    }
    let _ = a.pv.tx.as_ref().unwrap().send(req);
}

fn icon_send(req: IconReq) {
    let a = app();
    if a.pv.icon_tx.is_none() {
        let (tx, rx) = mpsc::channel::<IconReq>();
        let done = a.pv.icon_done.clone();
        let latest = a.pv.icon_latest.clone();
        let hwnd = a.hwnd as isize;
        let spawned = std::thread::Builder::new().name("anything-icon".into()).spawn(move || {
            picture::com_init();
            while let Ok(mut r) = rx.recv() {
                while let Ok(n) = rx.try_recv() {
                    r = n;
                }
                if latest.load(SeqCst) != r.seq {
                    continue;
                }
                let icon = big_icon(&r.path, r.dir);
                if latest.load(SeqCst) != r.seq {
                    if !icon.is_null() {
                        unsafe { DestroyIcon(icon) };
                    }
                    continue;
                }
                // 界面线程还没取走的旧图标要销毁，否则直接覆盖会泄漏句柄
                let old = done.lock().unwrap().replace(IconDone { seq: r.seq, icon: SendIcon(icon) });
                if let Some(old) = old
                    && !old.icon.0.is_null()
                {
                    unsafe { DestroyIcon(old.icon.0) };
                }
                unsafe { PostMessageW(hwnd as HWND, WM_APP_ICON, 0, 0) };
            }
        });
        if spawned.is_err() {
            return;
        }
        a.pv.icon_tx = Some(tx);
    }
    let _ = a.pv.icon_tx.as_ref().unwrap().send(req);
}

fn pv_on_icon() {
    let a = app();
    let Some(d) = a.pv.icon_done.lock().unwrap().take() else { return };
    if d.seq != a.pv.icon_seq || !a.pv.on {
        if !d.icon.0.is_null() {
            unsafe { DestroyIcon(d.icon.0) };
        }
        return;
    }
    unsafe {
        if !a.pv.icon.is_null() {
            DestroyIcon(a.pv.icon);
        }
        a.pv.icon = d.icon.0;
        InvalidateRect(a.pv.hwnd, null(), 0);
    }
}

fn pv_on_done() {
    let a = app();
    let Some(d) = a.pv.done.lock().unwrap().take() else { return };
    if d.seq != a.pv.seq || !a.pv.on {
        return;
    }
    let Some((key, _, _)) = a.pv.req.take() else { return };
    a.pv.loading = false;
    unsafe { KillTimer(a.hwnd, TIMER_PV_LOADING) };
    let res = d.res.map(Arc::new);
    if let Ok(p) = &res {
        // 缓存最近解码的图，在同名文件之间来回切换时立即显示（总量约 64MB 以内）
        a.pv.cache.retain(|(k, _)| *k != key);
        a.pv.cache.push((key.clone(), p.clone()));
        let mut total: usize = a.pv.cache.iter().map(|(_, p)| p.bgra.len()).sum();
        while total > 64 << 20 && a.pv.cache.len() > 1 {
            total -= a.pv.cache.remove(0).1.bgra.len();
        }
    }
    a.pv.shown = Some((key, res));
    unsafe { InvalidateRect(a.pv.hwnd, null(), 0) };
}

/// 非图片文件显示大图标（48px 系统图标）
fn big_icon(path: &str, dir: bool) -> HICON {
    const IID_IIMAGELIST: GUID = GUID::from_u128(0x46eb5926_582e_4017_9fdf_e8998daa0950);
    unsafe {
        let mut sfi: SHFILEINFOW = std::mem::zeroed();
        let attr = if dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
        let mut r = SHGetFileInfoW(wide(path).as_ptr(), 0, &mut sfi, std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX);
        if r == 0 {
            r = SHGetFileInfoW(wide(path).as_ptr(), attr, &mut sfi, std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES);
        }
        if r == 0 {
            return null_mut();
        }
        let mut iml: *mut c_void = null_mut();
        if SHGetImageList(SHIL_EXTRALARGE as i32, &IID_IIMAGELIST, &mut iml) < 0 || iml.is_null() {
            return null_mut();
        }
        // IImageList 指针可以直接当 HIMAGELIST 用
        ImageList_GetIcon(iml as HIMAGELIST, sfi.iIcon, ILD_TRANSPARENT)
    }
}

unsafe fn make_dib(p: &Picture) -> HBITMAP {
    unsafe {
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = p.w as i32;
        bi.bmiHeader.biHeight = -(p.h as i32);
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        let mut bits: *mut c_void = null_mut();
        let hb = CreateDIBSection(null_mut(), &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if !hb.is_null() && !bits.is_null() {
            std::ptr::copy_nonoverlapping(p.bgra.as_ptr(), bits as *mut u8, p.bgra.len());
        }
        hb
    }
}

/// 透明背景用的灰白棋盘格
unsafe fn ensure_checker() {
    let a = app();
    if !a.pv.checker.is_null() && a.pv.checker_dpi == a.dpi {
        return;
    }
    unsafe {
        if !a.pv.checker.is_null() {
            DeleteObject(a.pv.checker as HGDIOBJ);
            DeleteObject(a.pv.checker_bmp as HGDIOBJ);
        }
        let c = scale(8).max(4);
        let sdc = GetDC(null_mut());
        let mdc = CreateCompatibleDC(sdc);
        let bm = CreateCompatibleBitmap(sdc, c * 2, c * 2);
        ReleaseDC(null_mut(), sdc);
        let old = SelectObject(mdc, bm as HGDIOBJ);
        let white = CreateSolidBrush(0xFFFFFF);
        let gray = CreateSolidBrush(0xE3E3E3);
        FillRect(mdc, &RECT { left: 0, top: 0, right: c * 2, bottom: c * 2 }, white);
        FillRect(mdc, &RECT { left: c, top: 0, right: c * 2, bottom: c }, gray);
        FillRect(mdc, &RECT { left: 0, top: c, right: c, bottom: c * 2 }, gray);
        SelectObject(mdc, old);
        DeleteDC(mdc);
        DeleteObject(white as HGDIOBJ);
        DeleteObject(gray as HGDIOBJ);
        a.pv.checker_bmp = bm;
        a.pv.checker = CreatePatternBrush(bm);
        a.pv.checker_dpi = a.dpi;
    }
}

unsafe fn draw_text(dc: HDC, s: &str, rc: &RECT, flags: u32, color: u32, font: HFONT) {
    unsafe {
        let w: Vec<u16> = s.encode_utf16().collect();
        let mut r = *rc;
        SelectObject(dc, font as HGDIOBJ);
        SetTextColor(dc, color);
        DrawTextW(dc, w.as_ptr(), w.len() as i32, &mut r, flags | DT_NOPREFIX);
    }
}

fn ext_upper(name: &str) -> String {
    match name.rfind('.') {
        Some(p) if p > 0 => name[p + 1..].to_uppercase(),
        _ => String::new(),
    }
}

unsafe fn pv_paint(h: HWND) {
    unsafe {
        let a = app();
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(h, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(h, &mut rc);
        let (w, hh) = (rc.right.max(1), rc.bottom.max(1));
        let mdc = CreateCompatibleDC(hdc);
        let mbm = CreateCompatibleBitmap(hdc, w, hh);
        let old_bm = SelectObject(mdc, mbm as HGDIOBJ);
        let old_font = SelectObject(mdc, a.font as HGDIOBJ);
        FillRect(mdc, &rc, GetSysColorBrush(COLOR_WINDOW));
        let line = CreateSolidBrush(0xDADADA);
        FillRect(mdc, &RECT { left: 0, top: 0, right: 1, bottom: hh }, line);
        DeleteObject(line as HGDIOBJ);
        SetBkMode(mdc, TRANSPARENT as i32);

        let text = GetSysColor(COLOR_WINDOWTEXT);
        let gray = GetSysColor(COLOR_GRAYTEXT);
        let (img, info) = pv_rects();
        let middle = |s: &str| {
            let mut r = img;
            let ws: Vec<u16> = s.encode_utf16().collect();
            SelectObject(mdc, a.font as HGDIOBJ);
            DrawTextW(mdc, ws.as_ptr(), ws.len() as i32, &mut r, DT_CALCRECT | DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
            let th = r.bottom - r.top;
            let top = img.top + ((img.bottom - img.top - th) / 2).max(0);
            draw_text(mdc, s, &RECT { left: img.left, top, right: img.right, bottom: img.bottom }, DT_CENTER | DT_WORDBREAK, gray, a.font);
        };

        // 当前要显示的位图：属于当前条目；或者还在加载中、暂时保留同一个文件或上一张的图
        let mut line2 = String::new();
        let mut line3 = String::new();
        match &a.pv.target {
            None => middle("选中图片后在这里预览\n\nF3 显示 / 隐藏预览面板\n拖动左侧分隔条调整宽度"),
            Some(t) if t.image => {
                let key = file_key(t);
                let mine = a.pv.shown.as_ref().filter(|(k, _)| *k == key);
                let pic = match (mine, &a.pv.shown) {
                    (Some((_, Ok(p))), _) => Some(p.clone()),
                    (None, Some((_, Ok(p)))) if a.pv.loading && !a.pv.blank_old => Some(p.clone()),
                    _ => None,
                };
                match mine {
                    Some((_, Ok(p))) => {
                        if p.kind == Kind::Thumb {
                            line2 = format!("{} · {}", p.format, p.detail);
                        } else {
                            let mut v = vec![format!("{} × {}", p.src_w, p.src_h), p.format.clone()];
                            if !p.detail.is_empty() {
                                v.push(p.detail.clone());
                            }
                            line2 = v.join(" · ");
                        }
                        let (img_w, img_h) = ((img.right - img.left) as u32, (img.bottom - img.top) as u32);
                        let (dw, _) = if p.w <= img_w && p.h <= img_h { (p.w, p.h) } else { picture::fit(p.w, p.h, img_w, img_h, false) };
                        let scale_txt = match p.kind {
                            Kind::Thumb => String::new(),
                            Kind::Vector => format!("按面板大小渲染（{}%）", (dw as f64 * 100.0 / p.src_w.max(1) as f64).round()),
                            Kind::Raster if dw == p.src_w => "原始大小（1:1）".to_string(),
                            Kind::Raster => format!("缩小显示 {}%", ((dw as f64 * 100.0 / p.src_w.max(1) as f64).round() as u32).max(1)),
                        };
                        let alpha = if p.alpha { "含透明" } else { "不透明" };
                        line3 = if scale_txt.is_empty() { alpha.to_string() } else { format!("{alpha} · {scale_txt}") };
                    }
                    Some((_, Err(e))) => {
                        line2 = "无法预览".into();
                        middle(&format!("无法预览\n{e}"));
                    }
                    None => {
                        line2 = "正在加载…".into();
                        if pic.is_none() {
                            middle("正在加载…");
                        }
                    }
                }
                if let Some(p) = pic {
                    if a.pv.dib_of != Arc::as_ptr(&p) {
                        if !a.pv.dib.is_null() {
                            DeleteObject(a.pv.dib as HGDIOBJ);
                        }
                        a.pv.dib = make_dib(&p);
                        a.pv.dib_of = Arc::as_ptr(&p);
                    }
                    let (iw, ih) = ((img.right - img.left).max(1) as u32, (img.bottom - img.top).max(1) as u32);
                    // 小图按原尺寸（1 个图片像素 = 1 个屏幕像素）；大图已按框解码，框变小时临时拉伸
                    let (dw, dh) = if p.w <= iw && p.h <= ih { (p.w, p.h) } else { picture::fit(p.w, p.h, iw, ih, false) };
                    let x = img.left + (iw as i32 - dw as i32) / 2;
                    let y = img.top + (ih as i32 - dh as i32) / 2;
                    let dst = RECT { left: x, top: y, right: x + dw as i32, bottom: y + dh as i32 };
                    ensure_checker();
                    SetBrushOrgEx(mdc, x, y, null_mut());
                    FillRect(mdc, &dst, a.pv.checker);
                    let frame = CreateSolidBrush(0xC8C8C8);
                    FrameRect(mdc, &RECT { left: dst.left - 1, top: dst.top - 1, right: dst.right + 1, bottom: dst.bottom + 1 }, frame);
                    DeleteObject(frame as HGDIOBJ);
                    if !a.pv.dib.is_null() {
                        let sdc = CreateCompatibleDC(mdc);
                        let old = SelectObject(sdc, a.pv.dib as HGDIOBJ);
                        let bf = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
                        GdiAlphaBlend(mdc, x, y, dw as i32, dh as i32, sdc, 0, 0, p.w as i32, p.h as i32, bf);
                        SelectObject(sdc, old);
                        DeleteDC(sdc);
                    }
                }
            }
            Some(t) => {
                if !a.pv.icon.is_null() {
                    let s = scale(48);
                    let x = img.left + (img.right - img.left - s) / 2;
                    let y = img.top + (img.bottom - img.top - s) / 2;
                    DrawIconEx(mdc, x, y, a.pv.icon, s, s, 0, null_mut(), DI_NORMAL);
                }
                line2 = if t.dir {
                    "文件夹".into()
                } else {
                    match ext_upper(&t.name) {
                        e if e.is_empty() => "文件".into(),
                        e => format!("{e} 文件"),
                    }
                };
            }
        }

        // 信息区：名称 / 尺寸格式 / 透明与缩放 / 大小时间 / 所在目录
        if let Some(t) = &a.pv.target {
            let one = DT_SINGLELINE | DT_END_ELLIPSIS;
            let lh = a.pv.line_h;
            let mut y = info.top;
            let row = |y: i32, hgt: i32| RECT { left: info.left, top: y, right: info.right, bottom: y + hgt };
            draw_text(mdc, &t.name, &row(y, a.pv.big_h), one, text, a.font_big);
            y += a.pv.big_h + scale(4);
            draw_text(mdc, &line2, &row(y, lh), one, text, a.font);
            y += lh;
            if !line3.is_empty() {
                draw_text(mdc, &line3, &row(y, lh), one, gray, a.font);
                y += lh;
            }
            let mut v = Vec::new();
            if !t.dir {
                v.push(format_size_kb(t.size));
            }
            v.push(format_filetime(t.mtime));
            draw_text(mdc, &v.join(" · "), &row(y, lh), one, gray, a.font);
            y += lh + scale(4);
            draw_text(mdc, &parent_dir(&t.path), &RECT { left: info.left, top: y, right: info.right, bottom: info.bottom }, DT_WORDBREAK | DT_EDITCONTROL, gray, a.font);
        }

        BitBlt(hdc, 0, 0, w, hh, mdc, 0, 0, SRCCOPY);
        SelectObject(mdc, old_font);
        SelectObject(mdc, old_bm);
        DeleteObject(mbm as HGDIOBJ);
        DeleteDC(mdc);
        EndPaint(h, &ps);
    }
}

unsafe extern "system" fn pv_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                pv_paint(h);
                return 0;
            }
            WM_ERASEBKGND => return 1,
            WM_SIZE => {
                InvalidateRect(h, null(), 0);
            }
            WM_LBUTTONDBLCLK => {
                if let Some(t) = app().pv.target.clone() {
                    open_paths(&[t.path]);
                }
                return 0;
            }
            WM_RBUTTONUP => {
                context_menu();
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}

// ---------------------------------------------------------------- 菜单命令

fn apply_preferences(prefs: settings::Preferences) -> Result<(), String> {
    let a = app();
    let previous = a.engine.cfg();
    let hotkey_changed = previous.hotkey != prefs.config.hotkey;
    if hotkey_changed {
        change_hotkey(&previous.hotkey, &prefs.config.hotkey)?;
    }
    if let Err(e) = prefs.config.save() {
        if hotkey_changed {
            let _ = change_hotkey(&prefs.config.hotkey, &previous.hotkey);
        }
        return Err(format!("设置文件写入失败：{e}"));
    }
    if prefs.autostart != autostart_get() {
        autostart_set(prefs.autostart);
    }
    if prefs.context_menu != ctxmenu_get() {
        ctxmenu_set(prefs.context_menu);
    }
    unsafe {
        let file = GetSubMenu(a.menu, 0);
        CheckMenuItem(file, IDM_AUTOSTART as u32, if prefs.autostart { MF_CHECKED } else { MF_UNCHECKED });
        CheckMenuItem(file, IDM_CTXMENU as u32, if prefs.context_menu { MF_CHECKED } else { MF_UNCHECKED });
    }
    let pinyin_changed = previous.pinyin != prefs.config.pinyin;
    a.engine.apply_config();
    if pinyin_changed {
        start_search(true);
    }
    Ok(())
}

fn on_command(id: usize) {
    let a = app();
    match id {
        IDC_SEARCH_HERE => action_search_here(),
        IDC_FILTER_SEARCH => action_filter_search(),
        IDC_EXCLUDE_TEMP => action_exclude(false),
        IDC_EXCLUDE_PERM => action_exclude(true),
        IDM_RESCAN | IDT_RESCAN => {
            if a.engine.scanning.load(SeqCst) {
                message_box("正在建立索引，请稍候。", TITLE, MB_ICONINFORMATION);
            } else {
                a.engine.rescan();
            }
        }
        IDM_SETTINGS => {
            let cfg = a.engine.cfg();
            settings::show(a.hwnd, (*cfg).clone(), autostart_get(), ctxmenu_get(), a.font, apply_preferences);
        },
        IDM_RELOAD => {
            a.engine.reload_config();
            register_hotkey();
        }
        IDM_AUTOSTART => {
            let on = !autostart_get();
            autostart_set(on);
            unsafe {
                let file = GetSubMenu(a.menu, 0);
                CheckMenuItem(file, IDM_AUTOSTART as u32, if autostart_get() { MF_CHECKED } else { MF_UNCHECKED });
            }
        }
        IDM_CTXMENU => {
            let on = !ctxmenu_get();
            ctxmenu_set(on);
            unsafe {
                let file = GetSubMenu(a.menu, 0);
                CheckMenuItem(file, IDM_CTXMENU as u32, if ctxmenu_get() { MF_CHECKED } else { MF_UNCHECKED });
            }
        }
        IDM_DATADIR => unsafe {
            ShellExecuteW(a.hwnd, wide("open").as_ptr(), wide(&config::data_dir().display().to_string()).as_ptr(), null(), null(), SW_SHOWNORMAL);
        },
        IDM_EXIT | IDT_EXIT => {
            a.quitting = true;
            unsafe { DestroyWindow(a.hwnd) };
        }
        IDM_HELP => {
            message_box(HELP_TEXT, "anything 帮助", MB_ICONINFORMATION);
        }
        IDM_CLI => {
            message_box(CLI_TEXT, "命令行工具 ae.exe", MB_ICONINFORMATION);
        }
        IDM_ABOUT => {
            let ix = a.engine.index.read().unwrap();
            let s = format!(
                "anything {}\n无需管理员权限的本地文件名搜索\n\n项目地址：https://github.com/mon6912640/anything\n已索引 {} 个对象\n索引内存约 {:.0} MB\n数据目录：{}",
                env!("CARGO_PKG_VERSION"),
                group_digits(ix.alive() as u64),
                ix.mem_bytes() as f64 / 1048576.0,
                config::data_dir().display()
            );
            drop(ix);
            message_box(&s, "关于 anything", MB_ICONINFORMATION);
        }
        IDM_PREVIEW => pv_toggle(),
        IDT_SHOW => show_main(),
        _ => {}
    }
}

fn show_main() {
    let a = app();
    unsafe {
        ShowWindow(a.hwnd, if IsIconic(a.hwnd) != 0 { SW_RESTORE } else { SW_SHOW });
        SetForegroundWindow(a.hwnd);
        SetFocus(a.edit);
        // 普通重新唤出通常意味着开始下一次搜索；全选旧词，直接输入即可替换。
        send(a.edit, EM_SETSEL, 0, -1);
    }
    // 选中太多时继续推迟（选中变少后定时器会补上），除非索引已整体替换、旧结果已显示不出来
    let stale = a.res_gen != a.engine.generation.load(SeqCst);
    if a.refresh_wanted && (stale || !many_selected()) {
        start_search(true);
    }
}

fn toggle_main() {
    let a = app();
    let shown = unsafe { IsWindowVisible(a.hwnd) != 0 && IsIconic(a.hwnd) == 0 && GetForegroundWindow() == a.hwnd };
    if shown {
        unsafe { ShowWindow(a.hwnd, SW_HIDE) };
    } else {
        show_main();
    }
}

// ---------------------------------------------------------------- 托盘、快捷键、自启动

fn tray_data() -> NOTIFYICONDATAW {
    let a = app();
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = a.hwnd;
    nid.uID = 1;
    nid
}

fn add_tray() {
    let a = app();
    let mut nid = tray_data();
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_APP_TRAY;
    nid.hIcon = a.icon_small;
    let tip: Vec<u16> = "anything 文件搜索".encode_utf16().collect();
    nid.szTip[..tip.len()].copy_from_slice(&tip);
    unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
}

fn tray_balloon(title: &str, text: &str) {
    let mut nid = tray_data();
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    let t: Vec<u16> = title.encode_utf16().take(63).collect();
    let m: Vec<u16> = text.encode_utf16().take(255).collect();
    nid.szInfoTitle[..t.len()].copy_from_slice(&t);
    nid.szInfo[..m.len()].copy_from_slice(&m);
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}

fn remove_tray() {
    let nid = tray_data();
    unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
}

fn tray_menu() {
    let a = app();
    unsafe {
        let m = CreatePopupMenu();
        AppendMenuW(m, MF_STRING, IDT_SHOW, wide("显示 anything(&S)").as_ptr());
        AppendMenuW(m, MF_STRING, IDT_RESCAN, wide("重建索引(&R)").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        AppendMenuW(m, MF_STRING, IDT_EXIT, wide("退出(&X)").as_ptr());
        SetMenuDefaultItem(m, IDT_SHOW as u32, 0);
        let mut pt: POINT = std::mem::zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(a.hwnd);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, a.hwnd, null());
        PostMessageW(a.hwnd, WM_NULL, 0, 0);
        DestroyMenu(m);
        if cmd != 0 {
            on_command(cmd as usize);
        }
    }
}

fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let mut mods = 0u32;
    let mut vk = 0u32;
    for part in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" => mods |= MOD_WIN,
            "space" => vk = VK_SPACE as u32,
            "`" | "~" | "oem3" => vk = VK_OEM_3 as u32,
            "tab" => vk = VK_TAB as u32,
            "enter" => vk = VK_RETURN as u32,
            k if k.len() >= 2 && k.starts_with('f') && k[1..].parse::<u32>().is_ok() => {
                let n: u32 = k[1..].parse().ok()?;
                if !(1..=24).contains(&n) {
                    return None;
                }
                vk = VK_F1 as u32 + n - 1;
            }
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => vk = k.as_bytes()[0].to_ascii_uppercase() as u32,
            _ => return None,
        }
    }
    if vk == 0 { None } else { Some((mods, vk)) }
}

/// 设置窗口保存前尝试切换；失败时恢复原快捷键，配置不会写入。
fn change_hotkey(old: &str, new: &str) -> Result<(), String> {
    let new = new.trim();
    if old.trim() == new {
        return Ok(());
    }
    if new.is_empty() {
        let p = APP.load(Relaxed);
        if !p.is_null() {
            unsafe { UnregisterHotKey((*p).hwnd, HOTKEY_ID) };
        }
        return Ok(());
    }
    let Some((mods, vk)) = parse_hotkey(new) else {
        return Err(format!("无法识别的快捷键：{new}\n支持 Ctrl、Alt、Shift、Win 与 F1～F24、字母、数字、Space 等组合。"));
    };
    let a = app();
    unsafe {
        UnregisterHotKey(a.hwnd, HOTKEY_ID);
        if RegisterHotKey(a.hwnd, HOTKEY_ID, mods | MOD_NOREPEAT, vk) != 0 {
            return Ok(());
        }
        if let Some((mods, vk)) = parse_hotkey(old) {
            RegisterHotKey(a.hwnd, HOTKEY_ID, mods | MOD_NOREPEAT, vk);
        }
    }
    Err(format!("全局快捷键 {new} 已被其他程序占用，已保留原快捷键。"))
}

fn register_hotkey() {
    let a = app();
    let hk = a.engine.cfg().hotkey.clone();
    unsafe {
        UnregisterHotKey(a.hwnd, HOTKEY_ID);
        match parse_hotkey(&hk) {
            Some((mods, vk)) => {
                if RegisterHotKey(a.hwnd, HOTKEY_ID, mods | MOD_NOREPEAT, vk) == 0 {
                    message_box(&format!("全局快捷键 {hk} 已被其他程序占用。\n可在“文件 → 设置”中修改快捷键。"), TITLE, MB_ICONWARNING);
                }
            }
            None if hk.trim().is_empty() => {}
            None => {
                message_box(&format!("无法识别的快捷键：{hk}"), TITLE, MB_ICONWARNING);
            }
        }
    }
}

fn autostart_get() -> bool {
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(RUN_VALUE).as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == ERROR_SUCCESS
    }
}

fn autostart_set(on: bool) {
    unsafe {
        if on {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            let v = wide(&format!("\"{exe}\" /min"));
            RegSetKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(RUN_VALUE).as_ptr(), REG_SZ, v.as_ptr() as *const c_void, (v.len() * 2) as u32);
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(RUN_VALUE).as_ptr());
        }
    }
}

fn ctxmenu_get() -> bool {
    unsafe {
        let mut size = 0u32;
        let key = wide(CTXMENU_DIR_CMD);
        let val = wide("");
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), &mut size) == ERROR_SUCCESS
    }
}

fn ctxmenu_set(on: bool) {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    unsafe {
        if on {
            let label      = wide("在 anything 中搜索(&A)");
            let icon_name  = wide("Icon");
            let icon_val   = wide(&format!("\"{exe}\",0"));
            let v_empty    = wide("");
            let k1         = wide(CTXMENU_DIR);
            RegSetKeyValueW(HKEY_CURRENT_USER, k1.as_ptr(), v_empty.as_ptr(),    REG_SZ, label.as_ptr()    as *const c_void, (label.len()    * 2) as u32);
            RegSetKeyValueW(HKEY_CURRENT_USER, k1.as_ptr(), icon_name.as_ptr(),  REG_SZ, icon_val.as_ptr() as *const c_void, (icon_val.len() * 2) as u32);
            let k2  = wide(CTXMENU_DIR_CMD);
            let v2  = wide("");
            let cmd = wide(&format!("\"{exe}\" --path \"%1\""));
            RegSetKeyValueW(HKEY_CURRENT_USER, k2.as_ptr(), v2.as_ptr(), REG_SZ, cmd.as_ptr() as *const c_void, (cmd.len() * 2) as u32);
            let k3         = wide(CTXMENU_BG);
            let v3         = wide("");
            let label3     = wide("在 anything 中搜索(&A)");
            let icon_name3 = wide("Icon");
            let icon_val3  = wide(&format!("\"{exe}\",0"));
            RegSetKeyValueW(HKEY_CURRENT_USER, k3.as_ptr(), v3.as_ptr(),         REG_SZ, label3.as_ptr()     as *const c_void, (label3.len()     * 2) as u32);
            RegSetKeyValueW(HKEY_CURRENT_USER, k3.as_ptr(), icon_name3.as_ptr(), REG_SZ, icon_val3.as_ptr()  as *const c_void, (icon_val3.len()  * 2) as u32);
            let k4     = wide(CTXMENU_BG_CMD);
            let v4     = wide("");
            let bg_cmd = wide(&format!("\"{exe}\" --path \"%V\""));
            RegSetKeyValueW(HKEY_CURRENT_USER, k4.as_ptr(), v4.as_ptr(), REG_SZ, bg_cmd.as_ptr() as *const c_void, (bg_cmd.len() * 2) as u32);
        } else {
            let k1 = wide(CTXMENU_DIR_CMD);
            let k2 = wide(CTXMENU_DIR);
            let k3 = wide(CTXMENU_BG_CMD);
            let k4 = wide(CTXMENU_BG);
            RegDeleteKeyW(HKEY_CURRENT_USER, k1.as_ptr());
            RegDeleteKeyW(HKEY_CURRENT_USER, k2.as_ptr());
            RegDeleteKeyW(HKEY_CURRENT_USER, k3.as_ptr());
            RegDeleteKeyW(HKEY_CURRENT_USER, k4.as_ptr());
        }
    }
}
