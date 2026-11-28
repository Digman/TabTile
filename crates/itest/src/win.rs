//! Windows 集成测试：用本程序的 `host` 子命令开出测试窗口，验证窗口读写、DPI、最大化起始、最小尺寸与不可缩放。

use std::collections::HashSet;
use std::process::{Child, Command, ExitCode};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tabtile_core::action::{Action, Command as Cmd};
use tabtile_core::custom::CustomSize;
use tabtile_core::geometry::display_for;
use tabtile_core::layout::{LayoutInput, LayoutSettings, Outcome, RepeatMode, compute};
use tabtile_platform::{Rect, Window};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MINMAXINFO, MSG,
    RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_SYSKEYDOWN, WNDCLASSW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_OVERLAPPEDWINDOW,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

use crate::{Cases, diff, out};

/// 宿主窗口的最小尺寸（`--min-size`）。
static MIN_SIZE: OnceLock<(i32, i32)> = OnceLock::new();
/// 其他线程发来的 `WM_GETMINMAXINFO` 处理得很慢（`--slow-minmax`）：模拟忙碌但未被判为无响应的窗口。
static SLOW_MINMAX: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 按键记录文件（`--log-keys`）。
static KEY_LOG: OnceLock<String> = OnceLock::new();
/// 滚轮记录文件（`--log-wheel`）。
static WHEEL_LOG: OnceLock<String> = OnceLock::new();
/// 左键按下记录文件（`--log-mouse`）。
static MOUSE_LOG: OnceLock<String> = OnceLock::new();
/// 客户区填充色（`--fill RRGGBB`，存为 COLORREF 0x00BBGGRR）。
static FILL: OnceLock<u32> = OnceLock::new();

/// 取 `--flag <值>` 的值。
fn value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// 记录一次按键（`--log-keys`）。
fn log_key(vk: usize) {
    let Some(path) = KEY_LOG.get() else { return };
    // SAFETY: 只读查询当前线程的修饰键状态。
    let down = |k: u16| unsafe { GetKeyState(i32::from(k)) } < 0;
    let b = |on: bool| u8::from(on);
    let line = format!(
        "keydown vk={vk} ctrl={} alt={} shift={} cmd={}\n",
        b(down(VK_CONTROL.0)),
        b(down(VK_MENU.0)),
        b(down(VK_SHIFT.0)),
        b(down(VK_LWIN.0) || down(VK_RWIN.0))
    );
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write as _;
        let _ = f.write_all(line.as_bytes());
    }
}

/// 宿主自建的顶层窗口数：最后一个销毁时退出消息循环（Q 的判定需要进程真正退出）。
static OPEN_WINDOWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// 第一个窗口的标题（新开窗口的标题前缀）。
static FIRST_TITLE: OnceLock<String> = OnceLock::new();
/// `--toggle-on-f11`：按 F11 切换无边框全屏。
static TOGGLE_F11: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 无边框全屏之前的窗口位置（进入全屏时记下）。
static SAVED_RECT: std::sync::Mutex<Option<(i32, i32, i32, i32)>> = std::sync::Mutex::new(None);
/// 宿主收到它时再开一个窗口（会话期间按键被捕获，测试改用消息驱动宿主）。
pub(crate) const WM_HOST_NEW_WINDOW: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

/// 在宿主进程里创建一个测试窗口；`owner` 不为空时为被拥有的窗口。
fn create_host_window(
    title: &str,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    rect: (i32, i32, i32, i32),
    owner: Option<HWND>,
) -> Option<HWND> {
    // SAFETY: 窗口类已在 host() 中注册；参数为有效值。
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(
            ex,
            w!("TabTileITestHost"),
            &HSTRING::from(title),
            style,
            rect.0,
            rect.1,
            rect.2,
            rect.3,
            owner,
            None,
            Some(module.into()),
            None,
        )
        .ok()?;
        OPEN_WINDOWS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(hwnd)
    }
}

/// 在无边框全屏与普通窗口之间切换（`--toggle-on-f11`）。
fn toggle_borderless(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowRect, SWP_FRAMECHANGED, SWP_NOZORDER, SetWindowLongW, SetWindowPos,
    };
    let mut saved = SAVED_RECT.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: 修改本进程窗口的样式与位置。
    unsafe {
        if let Some((x, y, w, h)) = saved.take() {
            SetWindowLongW(hwnd, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as i32);
            let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_FRAMECHANGED);
        } else {
            let mut r = windows::Win32::Foundation::RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            *saved = Some((r.left, r.top, r.right - r.left, r.bottom - r.top));
            let f = tabtile_platform::displays()
                .into_iter()
                .find(|d| d.frame.x == 0 && d.frame.y == 0)
                .map(|d| d.frame);
            if let Some(f) = f {
                SetWindowLongW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as i32);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    f.x,
                    f.y,
                    f.w,
                    f.h,
                    SWP_NOZORDER | SWP_FRAMECHANGED,
                );
            }
        }
    }
}

unsafe extern "system" fn host_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_F11;
    use windows::Win32::UI::WindowsAndMessaging::{PostQuitMessage, WM_DESTROY};
    match msg {
        WM_GETMINMAXINFO => {
            // SAFETY: 只查询当前消息是否由其他线程发来。
            if SLOW_MINMAX.load(std::sync::atomic::Ordering::SeqCst)
                && unsafe { windows::Win32::UI::WindowsAndMessaging::InSendMessage() }.as_bool()
            {
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
            if let Some(&(w, h)) = MIN_SIZE.get() {
                // SAFETY: WM_GETMINMAXINFO 的 lparam 指向系统提供的 MINMAXINFO。
                let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                info.ptMinTrackSize.x = w;
                info.ptMinTrackSize.y = h;
                return LRESULT(0);
            }
        }
        windows::Win32::UI::WindowsAndMessaging::WM_PAINT if FILL.get().is_some() => {
            use windows::Win32::Foundation::COLORREF;
            use windows::Win32::Graphics::Gdi::{
                BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT,
            };
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: 标准 WM_PAINT 处理：在 BeginPaint/EndPaint 之间用纯色画刷填充需重画的区域，用完删除画刷。
            unsafe {
                let dc = BeginPaint(hwnd, &mut ps);
                let brush = CreateSolidBrush(COLORREF(*FILL.get().expect("已判断")));
                FillRect(dc, &ps.rcPaint, brush);
                let _ = DeleteObject(brush.into());
                let _ = EndPaint(hwnd, &ps);
            }
            return LRESULT(0);
        }
        windows::Win32::UI::WindowsAndMessaging::WM_ERASEBKGND if FILL.get().is_some() => {
            return LRESULT(1);
        }
        windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN
        | windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP => {
            // 记录收到的左键按下与松开（鼠标拖动用例据此判断按下、松开是被拦下还是传到了窗口）。
            if let Some(path) = MOUSE_LOG.get()
                && let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
            {
                use std::io::Write as _;
                let down = msg == windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN;
                let _ = writeln!(f, "{}", if down { "mousedown" } else { "mouseup" });
            }
        }
        windows::Win32::UI::WindowsAndMessaging::WM_MOUSEWHEEL => {
            // 记录收到的真实滚轮消息：增量为 wparam 高 16 位。
            if let Some(path) = WHEEL_LOG.get()
                && let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
            {
                use std::io::Write as _;
                let _ = writeln!(f, "wheel delta={}", (wparam.0 >> 16) as u16 as i16);
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            log_key(wparam.0);
            if wparam.0 == usize::from(VK_F11.0)
                && TOGGLE_F11.load(std::sync::atomic::Ordering::SeqCst)
            {
                toggle_borderless(hwnd);
                return LRESULT(0);
            }
        }
        WM_HOST_NEW_WINDOW => {
            let n = OPEN_WINDOWS.load(std::sync::atomic::Ordering::SeqCst);
            let title = format!(
                "{}-{}",
                FIRST_TITLE.get().map_or("tabtile-itest", String::as_str),
                n + 1
            );
            let off = 40 * n as i32;
            create_host_window(
                &title,
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                WINDOW_EX_STYLE(0),
                (200 + off, 200 + off, 640, 420),
                None,
            );
            return LRESULT(0);
        }
        WM_DESTROY if OPEN_WINDOWS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 => {
            // SAFETY: 最后一个自建窗口销毁：结束本线程的消息循环。
            unsafe { PostQuitMessage(0) };
        }
        _ => {}
    }
    // SAFETY: 其余消息交给默认处理。
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// `host [--title <t>]... [--min-size WxH] [--slow-minmax] [--fixed] [--dpi-unaware] [--log-keys <文件>] [--log-wheel <文件>] [--log-mouse <文件>] [--fill RRGGBB] [--hang] [--borderless-fullscreen]
/// [--tool] [--owned] [--minimized] [--toggle-on-f11] [--hidden-window]`：创建测试窗口并运行，最后一个自建窗口销毁时退出。
/// - `--hang`：正常处理 0.5 秒消息后让 UI 线程停住 20 秒，模拟无响应的程序；
/// - `--slow-minmax`：其他线程发来的 `WM_GETMINMAXINFO` 要 3 秒才处理完，其余消息照常（系统不会判为无响应）；
/// - `--menu`：第一个窗口带一个传统菜单栏；
/// - `--tool`：第一个窗口为工具窗口；`--owned`：另建一个由第一个窗口拥有的 `<标题>-dlg`；
/// - `--minimized`：创建后最小化；`--toggle-on-f11`：按 F11 切换无边框全屏；`--hidden-window`：另建一个不可见的顶层窗口；
/// - 收到 `WM_HOST_NEW_WINDOW` 时再开一个窗口。
pub fn host(args: &[String]) -> ExitCode {
    use windows::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, ShowWindow, WS_EX_TOOLWINDOW};
    if !args.iter().any(|a| a == "--dpi-unaware") {
        tabtile_platform::init_process();
    }
    if let Some((w, h)) = value(args, "--min-size").and_then(|s| s.split_once('x'))
        && let (Ok(w), Ok(h)) = (w.parse(), h.parse())
    {
        let _ = MIN_SIZE.set((w, h));
    }
    if let Some(p) = value(args, "--log-keys") {
        let _ = std::fs::write(p, "");
        let _ = KEY_LOG.set(p.to_owned());
    }
    if let Some(rgb) = value(args, "--fill").and_then(|h| u32::from_str_radix(h, 16).ok()) {
        let (r, g, b) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
        let _ = FILL.set(r | (g << 8) | (b << 16));
    }
    if let Some(p) = value(args, "--log-wheel") {
        let _ = std::fs::write(p, "");
        let _ = WHEEL_LOG.set(p.to_owned());
    }
    if let Some(p) = value(args, "--log-mouse") {
        let _ = std::fs::write(p, "");
        let _ = MOUSE_LOG.set(p.to_owned());
    }
    let has = |flag: &str| args.iter().any(|a| a == flag);
    TOGGLE_F11.store(has("--toggle-on-f11"), std::sync::atomic::Ordering::SeqCst);
    SLOW_MINMAX.store(has("--slow-minmax"), std::sync::atomic::Ordering::SeqCst);
    let mut titles: Vec<&str> = args
        .windows(2)
        .filter(|p| p[0] == "--title")
        .map(|p| p[1].as_str())
        .collect();
    if titles.is_empty() {
        titles.push("tabtile-itest-A");
    }
    let _ = FIRST_TITLE.set(titles[0].to_owned());
    let borderless = has("--borderless-fullscreen");
    let style = if borderless {
        WS_POPUP | WS_VISIBLE
    } else if has("--fixed") {
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE
    } else {
        WS_OVERLAPPEDWINDOW | WS_VISIBLE
    };
    // SAFETY: 在主线程注册窗口类、创建窗口并运行消息循环。
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return ExitCode::from(1);
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_proc),
            hInstance: module.into(),
            lpszClassName: w!("TabTileITestHost"),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let primary = tabtile_platform::displays()
            .into_iter()
            .find(|d| d.frame.x == 0 && d.frame.y == 0)
            .map(|d| d.frame);
        let mut first = None;
        for (i, title) in titles.iter().enumerate() {
            let offset = 60 * i as i32;
            let rect = match (borderless, primary) {
                (true, Some(f)) => (f.x, f.y, f.w, f.h),
                _ => (150 + offset, 150 + offset, 640, 420),
            };
            let ex = if i == 0 && has("--tool") {
                WS_EX_TOOLWINDOW
            } else {
                WINDOW_EX_STYLE(0)
            };
            let hwnd = create_host_window(title, style, ex, rect, None);
            if i == 0 {
                first = hwnd;
            }
            // 最小化之前记下实际外框，供尺寸用例作独立期望值：DWM 可见外框与含透明边框的窗口矩形。
            if let (Some(h), Some(path)) = (hwnd, value(args, "--frame-log")) {
                use std::io::Write as _;
                use windows::Win32::Foundation::RECT;
                use windows::Win32::Graphics::Dwm::{
                    DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
                };
                let mut d = RECT::default();
                let _ = DwmGetWindowAttribute(
                    h,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&raw mut d).cast(),
                    size_of::<RECT>() as u32,
                );
                let dwm = (d.right - d.left, d.bottom - d.top);
                let mut r = RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(h, &mut r);
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                {
                    let _ = writeln!(
                        f,
                        "{title} {} {} {} {}",
                        dwm.0,
                        dwm.1,
                        r.right - r.left,
                        r.bottom - r.top
                    );
                }
            }
            if let Some(h) = hwnd
                && has("--minimized")
            {
                let _ = ShowWindow(h, SW_MINIMIZE);
            }
        }
        // 传统菜单栏（鼠标拖动用例：松开 Alt 后不能进入菜单模式）。
        if has("--menu")
            && let Some(h) = first
            && let Ok(menu) = windows::Win32::UI::WindowsAndMessaging::CreateMenu()
        {
            use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, MF_STRING, SetMenu};
            let _ = AppendMenuW(menu, MF_STRING, 1, w!("文件"));
            let _ = SetMenu(h, Some(menu));
        }
        if has("--owned")
            && let Some(owner) = first
        {
            create_host_window(
                &format!("{}-dlg", titles[0]),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                WINDOW_EX_STYLE(0),
                (260, 260, 400, 300),
                Some(owner),
            );
        }
        if has("--hidden-window") {
            create_host_window(
                &format!("{}-hidden", titles[0]),
                WS_OVERLAPPEDWINDOW,
                WINDOW_EX_STYLE(0),
                (0, 0, 300, 200),
                None,
            );
        }
        let mut msg = MSG::default();
        if has("--hang") {
            use windows::Win32::UI::WindowsAndMessaging::{PM_REMOVE, PeekMessageW};
            let end = Instant::now() + Duration::from_millis(500);
            while Instant::now() < end {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(Duration::from_secs(20));
        }
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    ExitCode::SUCCESS
}

/// 启动一个宿主子进程。
pub(crate) fn spawn_host(args: &[&str]) -> Option<Child> {
    let exe = std::env::current_exe().ok()?;
    Command::new(exe).arg("host").args(args).spawn().ok()
}

/// 等待指定标题的窗口出现，最多 8 秒。
pub(crate) fn wait_window(title: &str) -> Option<Window> {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if let Some(w) = tabtile_platform::find_window(title) {
            return Some(w);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

/// 用 tabtile_core 计算命令在窗口当前所在显示器上的目标矩形。
fn target_for(cmd: Cmd, w: &Window, custom: &[CustomSize]) -> Option<Rect> {
    let info = tabtile_platform::window_info(w).ok()?;
    let displays = tabtile_platform::displays();
    let current = display_for(&info.frame, &displays)?;
    let settings = LayoutSettings {
        gap: 0.0,
        gap_outer: true,
        repeat_mode: RepeatMode::CycleSize,
    };
    match compute(&LayoutInput {
        command: cmd,
        step: 0,
        window: info.frame,
        displays: &displays,
        current,
        settings: &settings,
        custom,
    }) {
        Outcome::Move { rect, .. } => Some(rect),
        _ => None,
    }
}

/// 对一个窗口执行 4 个定位用例。
fn position_cases(c: &mut Cases, label: &str, w: &Window) {
    let custom = [CustomSize {
        width: Some(800.0),
        height: Some(600.0),
        ..Default::default()
    }];
    for (name, cmd) in [
        ("left_half", Cmd::Action(Action::LeftHalf)),
        ("right_half", Cmd::Action(Action::RightHalf)),
        ("top_left", Cmd::Action(Action::TopLeft)),
        ("center_800x600", Cmd::Custom(0)),
    ] {
        let name = format!("{label}/{name}");
        let Some(expected) = target_for(cmd, w, &custom) else {
            c.check(&name, false, "无法计算目标");
            continue;
        };
        match tabtile_platform::set_frame(w, expected) {
            Ok(actual) => {
                let d = diff(expected, actual);
                c.check(
                    &name,
                    d == 0,
                    format!("expected={expected:?} actual={actual:?} diff={d}"),
                );
            }
            Err(e) => c.check(&name, false, format!("set_frame 失败：{e}")),
        }
    }
}

/// `frames` 子命令。
pub fn frames() -> bool {
    let mut c = Cases::new();
    tabtile_platform::init_process();
    out!("diag: displays={:?}", tabtile_platform::displays());
    let mut children: Vec<Child> = [
        &["--title", "tabtile-itest-A"][..],
        &["--title", "tabtile-itest-U", "--dpi-unaware"],
        &["--title", "tabtile-itest-min", "--min-size", "900x700"],
        &["--title", "tabtile-itest-fixed", "--fixed"],
    ]
    .iter()
    .filter_map(|a| spawn_host(a))
    .collect();

    for (label, title) in [("aware", "tabtile-itest-A"), ("unaware", "tabtile-itest-U")] {
        match wait_window(title) {
            Some(w) => position_cases(&mut c, label, &w),
            None => c.check(label, false, format!("等不到 {title}")),
        }
    }

    match wait_window("tabtile-itest-A") {
        Some(w) => {
            let _ = tabtile_platform::set_maximized(&w, true);
            std::thread::sleep(Duration::from_millis(400));
            let was_max = tabtile_platform::window_info(&w).is_ok_and(|i| i.maximized);
            let _ = tabtile_platform::set_maximized(&w, false);
            std::thread::sleep(Duration::from_millis(400));
            let result = target_for(Cmd::Action(Action::LeftHalf), &w, &[])
                .map(|t| (t, tabtile_platform::set_frame(&w, t)));
            match result {
                Some((t, Ok(a))) => c.check(
                    "from_maximized",
                    was_max && diff(t, a) == 0,
                    format!("was_max={was_max} expected={t:?} actual={a:?}"),
                ),
                other => c.check("from_maximized", false, format!("{other:?}")),
            }
            let displays = tabtile_platform::displays();
            let info = tabtile_platform::window_info(&w);
            let idx = info
                .as_ref()
                .ok()
                .and_then(|i| display_for(&i.frame, &displays));
            // SAFETY: 只读查询窗口 DPI；句柄来自本测试刚找到的窗口。
            let dpi = unsafe { GetDpiForWindow(HWND(tabtile_platform::raw_handle(&w) as *mut _)) };
            match idx {
                Some(i) => {
                    let expected = (displays[i].scale * 96.0).round() as u32;
                    c.check(
                        "dpi_matches_window",
                        expected == dpi,
                        format!("scale={} GetDpiForWindow={dpi}", displays[i].scale),
                    );
                }
                None => c.check("dpi_matches_window", false, "找不到窗口所在显示器"),
            }
        }
        None => c.check("from_maximized", false, "等不到 tabtile-itest-A"),
    }

    match wait_window("tabtile-itest-min") {
        Some(w) => match target_for(Cmd::Action(Action::FirstThird), &w, &[])
            .map(|t| (t, tabtile_platform::set_frame(&w, t)))
        {
            Some((t, Ok(a))) => {
                c.check("min_size", a.w > t.w, format!("target={t:?} actual={a:?}"))
            }
            other => c.check("min_size", false, format!("{other:?}")),
        },
        None => c.check("min_size", false, "等不到 tabtile-itest-min"),
    }

    match wait_window("tabtile-itest-fixed").map(|w| tabtile_platform::window_info(&w)) {
        Some(Ok(info)) => c.check(
            "fixed_not_resizable",
            !info.resizable,
            format!("resizable={}", info.resizable),
        ),
        other => c.check("fixed_not_resizable", false, format!("{other:?}")),
    }

    for child in &mut children {
        let _ = child.kill();
    }
    c.passed()
}

/// 按下（`up` 为 false）或抬起一个键。
fn press(vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY, up: bool) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    };
    let flags = if up {
        KEYEVENTF_KEYUP
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: 有效的 INPUT 数组。
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
}

/// 发送一次 F11（按下与抬起），返回成功注入的事件数。
fn send_f11() -> u32 {
    send_vk(windows::Win32::UI::Input::KeyboardAndMouse::VK_F11)
}

/// 发送一个键的按下与抬起，返回成功注入的事件数。
fn send_vk(vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY) -> u32 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    };
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // SAFETY: 有效的 INPUT 数组。
    unsafe {
        SendInput(
            &[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)],
            size_of::<windows::Win32::UI::Input::KeyboardAndMouse::INPUT>() as i32,
        )
    }
}

/// 窗口当前的 (样式, 可见外框, 所在显示器 frame, 所在显示器 work, 是否最大化)。
fn facts(w: &Window) -> Option<(u32, Rect, Rect, Rect, bool)> {
    let info = tabtile_platform::window_info(w).ok()?;
    let displays = tabtile_platform::displays();
    let d = &displays[display_for(&info.frame, &displays)?];
    Some((
        tabtile_platform::window_style(w),
        info.frame,
        d.frame,
        d.work,
        info.maximized,
    ))
}

/// 是否处于无边框全屏候选状态。
fn in_fullscreen(w: &Window) -> bool {
    facts(w).is_some_and(|(style, frame, mon, _, zoomed)| {
        tabtile_platform::is_borderless_fullscreen(style, frame, mon, zoomed)
    })
}

/// 等待条件成立，最多 `ms` 毫秒。
fn wait_until(ms: u64, f: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    f()
}

/// 用 F11 让窗口进入全屏：先切到前台，按一次 Esc 关掉可能存在的提示气泡，再发 F11。
fn enter_with_f11(w: &Window) -> bool {
    let hwnd = HWND(tabtile_platform::raw_handle(w) as *mut _);
    // 切不到前台时不发键：按键会落到用户正在操作的窗口
    if !tabtile_platform::bring_to_front(hwnd) {
        return false;
    }
    send_vk(windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE);
    std::thread::sleep(Duration::from_millis(300));
    if !tabtile_platform::bring_to_front(hwnd) {
        return false;
    }
    send_f11();
    wait_until(3000, || in_fullscreen(w))
}

/// 本次测试的标识：测试打开的 Edge 页面标题、Terminal 窗口标题都带上它，用来确认窗口归属。
fn token() -> String {
    format!("tabtile-itest-{}", std::process::id())
}

/// 测试用 Edge 页面：标题为本次测试标识的空白页（百分号编码，避免经 cmd 传递时被当作重定向）。
fn edge_url() -> String {
    format!("data:text/html,%3Ctitle%3E{}%3C/title%3E", token())
}

/// 关闭窗口（发送 WM_CLOSE）。
pub(crate) fn close(w: &Window) {
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    // SAFETY: 向测试目标窗口投递关闭消息。
    let _ = unsafe {
        PostMessageW(
            Some(HWND(tabtile_platform::raw_handle(w) as *mut _)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        )
    };
}

/// 一个实验目标：如何启动、如何找到窗口、是否有可用 F11 切换的全屏模式。
struct Target {
    name: &'static str,
    launch: fn() -> Option<Child>,
    /// 参数为启动前已存在的顶层窗口，只在新出现的窗口中查找。
    find: fn(&HashSet<usize>) -> Option<Window>,
    f11_mode: bool,
}

/// 后台启动一个命令（不弹控制台窗口）。
fn start_detached(cmdline: &[&str]) -> Option<Child> {
    use std::os::windows::process::CommandExt as _;
    Command::new("cmd")
        .arg("/c")
        .arg("start")
        .arg("")
        .args(cmdline)
        .creation_flags(0x0800_0000)
        .spawn()
        .ok()
}

/// 当前全部顶层窗口的句柄，用于区分测试启动前已存在的窗口。
fn top_handles() -> HashSet<usize> {
    tabtile_platform::list_top_windows()
        .into_iter()
        .map(|(w, ..)| tabtile_platform::raw_handle(&w) as usize)
        .collect()
}

/// 在启动前不存在、标题含本次测试标识（`token`）的窗口中，按可执行文件名与窗口类查找唯一一个够大的可见窗口
/// （排除 Edge 的提示气泡等小窗口）。只操作测试自己打开的窗口：找不到或不唯一时返回 `None`，绝不选用用户原有的窗口。
fn find_new_by_exe_class(exe: &str, class: &str, before: &HashSet<usize>) -> Option<Window> {
    let mut found: Vec<Window> = tabtile_platform::list_top_windows()
        .into_iter()
        .filter(|(w, title, c, e)| {
            e == exe
                && c == class
                && title.contains(&token())
                && !before.contains(&(tabtile_platform::raw_handle(w) as usize))
        })
        .filter(|(w, ..)| {
            tabtile_platform::window_info(w).is_ok_and(|i| i.frame.w * i.frame.h >= 400 * 300)
        })
        .map(|(w, ..)| w)
        .collect();
    if found.len() == 1 { found.pop() } else { None }
}

/// `fullscreen-matrix`：对每个目标做“模式退出”与“直接布局”两项实验，打印结果行。
pub fn fullscreen_matrix() -> bool {
    tabtile_platform::init_process();
    let targets = [
        Target {
            name: "itest-borderless",
            launch: || spawn_host(&["--title", "tabtile-itest-fs", "--borderless-fullscreen"]),
            find: |_| tabtile_platform::find_window("tabtile-itest-fs"),
            f11_mode: false,
        },
        Target {
            name: "edge",
            launch: || {
                start_detached(&[
                    "msedge",
                    "--new-window",
                    "--no-first-run",
                    "--hide-crash-restore-bubble",
                    &edge_url(),
                ])
            },
            find: |before| find_new_by_exe_class("msedge.exe", "Chrome_WidgetWin_1", before),
            f11_mode: true,
        },
        Target {
            name: "terminal",
            launch: || start_detached(&["wt", "--title", &token(), "--suppressApplicationTitle"]),
            find: |before| {
                find_new_by_exe_class(
                    "windowsterminal.exe",
                    "CASCADIA_HOSTING_WINDOW_CLASS",
                    before,
                )
            },
            f11_mode: true,
        },
    ];
    let mut ok = true;
    for t in targets {
        let before = top_handles();
        let Some(mut child) = (t.launch)() else {
            out!("target={} 启动失败", t.name);
            ok = false;
            continue;
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut found = None;
        while found.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
            found = (t.find)(&before);
        }
        let Some(w) = found else {
            out!("target={} 等不到窗口", t.name);
            ok = false;
            continue;
        };
        std::thread::sleep(Duration::from_millis(1500));
        let (exe, class) = tabtile_platform::list_top_windows()
            .into_iter()
            .find(|(x, ..)| x == &w)
            .map(|(_, _, c, e)| (e, c))
            .unwrap_or_default();
        let entered = if t.f11_mode {
            enter_with_f11(&w)
        } else {
            wait_until(3000, || in_fullscreen(&w))
        };
        out!(
            "diag: target={} entered={entered} facts={:?}",
            t.name,
            facts(&w)
        );
        let mode_exit = if t.f11_mode
            && entered
            && tabtile_platform::bring_to_front(HWND(tabtile_platform::raw_handle(&w) as *mut _))
        {
            send_f11();
            let restored = wait_until(1000, || {
                tabtile_platform::chrome_restored(tabtile_platform::window_style(&w))
            });
            std::thread::sleep(Duration::from_millis(1000));
            let stays = tabtile_platform::chrome_restored(tabtile_platform::window_style(&w))
                && !in_fullscreen(&w);
            if restored && stays { "ok" } else { "fail" }
        } else {
            "skip"
        };
        // 要求 F11 退出的目标必须真正验证过模式退出
        if t.f11_mode && mode_exit != "ok" {
            ok = false;
        }
        if t.f11_mode {
            // 失败出口核对：按住 Ctrl 时 exit_fullscreen 应超时且不发送 F11（窗口仍全屏）；松开后产品路径应成功退出。
            // 前提是目标已进入全屏且在前台；不满足时不按 Ctrl（按键会落到用户正在操作的窗口），直接记失败。
            let hwnd = HWND(tabtile_platform::raw_handle(&w) as *mut _);
            // SAFETY: 只读查询前台窗口。
            let ready = enter_with_f11(&w)
                && unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }
                    == hwnd;
            if ready {
                press(
                    windows::Win32::UI::Input::KeyboardAndMouse::VK_LCONTROL,
                    false,
                );
                let held = tabtile_platform::exit_fullscreen(&w);
                let still = in_fullscreen(&w);
                press(
                    windows::Win32::UI::Input::KeyboardAndMouse::VK_LCONTROL,
                    true,
                );
                let released = tabtile_platform::exit_fullscreen(&w);
                let pass = matches!(held, Err(tabtile_platform::PlatformError::Timeout(_)))
                    && still
                    && released.is_ok();
                ok &= pass;
                out!(
                    "target={} failure_exit held={held:?} still_fullscreen={still} product_exit={released:?} {}",
                    t.name,
                    if pass { "ok" } else { "FAIL" }
                );
            } else {
                ok = false;
                out!(
                    "target={} failure_exit 未进入全屏或不在前台，未发送按键 FAIL",
                    t.name
                );
            }
        }
        let re_entered = if t.f11_mode {
            enter_with_f11(&w)
        } else {
            entered
        };
        let direct = match (re_entered, facts(&w)) {
            (true, Some((_, _, mon, work, _))) => {
                let target = Rect {
                    x: work.x,
                    y: work.y,
                    w: work.w / 2,
                    h: work.h,
                };
                let _ = tabtile_platform::set_frame(&w, target);
                std::thread::sleep(Duration::from_millis(1000));
                match facts(&w) {
                    Some((style, frame, ..)) => format!(
                        "direct={} chrome={}",
                        if frame == mon {
                            "reexpanded"
                        } else if frame == target {
                            "frame_kept"
                        } else {
                            "moved_elsewhere"
                        },
                        u8::from(tabtile_platform::chrome_restored(style))
                    ),
                    None => "direct=gone chrome=?".into(),
                }
            }
            _ => "direct=skip chrome=?".into(),
        };
        out!(
            "target={} exe={exe} class={class} entered={entered} mode_exit={mode_exit} {direct}",
            t.name
        );
        if !t.f11_mode {
            let r = tabtile_platform::exit_fullscreen(&w);
            let pass = matches!(r, Err(tabtile_platform::PlatformError::Unsupported(_)));
            ok &= pass;
            out!(
                "target={} product_exit={r:?} {}",
                t.name,
                if pass { "ok" } else { "FAIL" }
            );
        }
        close(&w);
        let _ = child.kill();
        std::thread::sleep(Duration::from_millis(1000));
    }
    ok
}

/// `hotkey-smoke` 是否收到了热键。
static HOTKEY_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 冒烟测试的事件处理者：启动后注册 Ctrl+Alt+Left（id 1），收到后退出。
struct Smoke;

impl tabtile_platform::Handler for Smoke {
    fn handle(&mut self, event: tabtile_platform::Event, ctl: &mut tabtile_platform::Control) {
        match event {
            tabtile_platform::Event::Started => {
                let sc = "ctrl+alt+left".parse().expect("快捷键合法");
                let r = ctl.register_hotkey(1, &sc);
                out!("register: {r:?}");
                if r.is_err() {
                    ctl.quit();
                    return;
                }
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(500));
                    send_ctrl_alt_left();
                });
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(3));
                    out!("hotkey: timeout");
                    out!("exit: fail");
                    std::process::exit(1);
                });
            }
            tabtile_platform::Event::Hotkey(1) => {
                HOTKEY_OK.store(true, std::sync::atomic::Ordering::SeqCst);
                out!("hotkey: ok");
                ctl.quit();
            }
            other => out!("diag: event {other:?}"),
        }
    }
}

/// 用 SendInput 依次发送 Ctrl↓ Alt↓ Left↓ Left↑ Alt↑ Ctrl↑。
fn send_ctrl_alt_left() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LCONTROL, VK_LEFT, VK_LMENU};
    for (vk, up) in [
        (VK_LCONTROL, false),
        (VK_LMENU, false),
        (VK_LEFT, false),
        (VK_LEFT, true),
        (VK_LMENU, true),
        (VK_LCONTROL, true),
    ] {
        press(vk, up);
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// `hotkey-smoke` 子命令：注册 Ctrl+Alt+Left 并模拟按下，1 秒内应收到热键事件。
pub fn hotkey_smoke() -> bool {
    tabtile_platform::init_process();
    tabtile_platform::run(Box::new(Smoke));
    HOTKEY_OK.load(std::sync::atomic::Ordering::SeqCst)
}

// ---- layout / hotkeys 子命令使用的平台辅助 ----

/// 本测试启动的宿主进程。
static HOSTS: std::sync::Mutex<Vec<Child>> = std::sync::Mutex::new(Vec::new());
/// 本测试启动的常驻程序进程。
static APP: std::sync::Mutex<Option<Child>> = std::sync::Mutex::new(None);
/// 忽略名单中代表测试宿主的应用标识。
pub(crate) const HOST_APP_ID: &str = "tabtile-itest.exe";
/// 宿主按键记录中 Ctrl+Alt+Left 的特征。
pub(crate) const KEY_PATTERN: &str = "vk=37 ctrl=1 alt=1";

/// 测试前置：启用 Per-Monitor V2 DPI 感知。
pub(crate) fn prepare(_c: &mut Cases) -> bool {
    tabtile_platform::init_process();
    true
}

/// 启动一个测试宿主进程并等待其窗口。
pub(crate) fn open_host(title: &str, extra: &[&str]) -> Option<Window> {
    let mut args = vec!["--title", title];
    args.extend_from_slice(extra);
    HOSTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(spawn_host(&args));
    wait_window(title)
}

/// 结束全部测试宿主。
pub(crate) fn close_hosts() {
    for mut child in HOSTS.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        let _ = child.kill();
    }
}

/// 等待一段时间。
pub(crate) fn wait(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// 回读矩形是否等于期望。
pub(crate) fn rect_ok(expected: Rect, actual: Rect) -> bool {
    diff(expected, actual) == 0
}

/// 模拟用户点击窗口中心，把标题为 `title` 的窗口切到前台；1 秒内成为前台窗口返回 true。
pub(crate) fn activate(title: &str) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEINPUT, SendInput,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetCursorPos};
    let Some(w) = tabtile_platform::find_window(title) else {
        return false;
    };
    let Ok(f) = tabtile_platform::window_info(&w).map(|i| i.frame) else {
        return false;
    };
    let hwnd = HWND(tabtile_platform::raw_handle(&w) as *mut _);
    let button = |flags: MOUSE_EVENT_FLAGS| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    // SAFETY: 移动光标并注入一次左键单击；本进程为 Per-Monitor V2，坐标为物理像素。
    unsafe {
        let _ = SetCursorPos(f.x + f.w / 2, f.y + f.h / 2);
        SendInput(
            &[button(MOUSEEVENTF_LEFTDOWN), button(MOUSEEVENTF_LEFTUP)],
            size_of::<INPUT>() as i32,
        );
    }
    // SAFETY: 只读查询前台窗口。
    let ok = wait_until(1000, || unsafe { GetForegroundWindow() } == hwnd);
    wait(300);
    ok
}

/// 启动常驻程序（与本程序同目录的 tabtile.exe）。
pub(crate) fn start_app(config: &std::path::Path) {
    let exe = std::env::current_exe().map(|p| p.with_file_name("tabtile.exe"));
    match exe.and_then(|exe| Command::new(exe).arg("--config").arg(config).spawn()) {
        Ok(child) => *APP.lock().unwrap_or_else(|e| e.into_inner()) = Some(child),
        Err(e) => out!("diag: 启动 tabtile.exe 失败：{e}"),
    }
}

/// 结束常驻程序。
pub(crate) fn stop_app() {
    if let Some(mut child) = APP.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// 模拟按下 Ctrl+Alt+Left。
pub(crate) fn inject() {
    send_ctrl_alt_left();
}

/// 窗口的 DPI（GetDpiForWindow）。
pub(crate) fn window_dpi(w: &Window) -> u32 {
    // SAFETY: 只读查询窗口 DPI；句柄来自本测试找到的窗口。
    unsafe { GetDpiForWindow(HWND(tabtile_platform::raw_handle(w) as *mut _)) }
}

/// 全屏应用经热键退出：按住修饰键触发 ⌃⌥←，Edge 应退出全屏并布局到左半。
/// 调用前常驻程序已按不忽略任何应用的配置就绪。
pub(crate) fn fullscreen_hotkey(c: &mut Cases) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LCONTROL, VK_LEFT, VK_LMENU};
    let before = top_handles();
    let launched = start_detached(&[
        "msedge",
        "--new-window",
        "--no-first-run",
        "--hide-crash-restore-bubble",
        &edge_url(),
    ]);
    if launched.is_none() {
        c.check("fullscreen_hotkey", false, "启动 Edge 失败");
        return;
    }
    let found = (0..60).find_map(|_| {
        std::thread::sleep(Duration::from_millis(300));
        find_new_by_exe_class("msedge.exe", "Chrome_WidgetWin_1", &before)
    });
    let Some(w) = found else {
        c.check("fullscreen_hotkey", false, "等不到 Edge 窗口");
        return;
    };
    std::thread::sleep(Duration::from_millis(1500));
    if !enter_with_f11(&w) {
        c.check(
            "fullscreen_hotkey",
            false,
            format!("Edge 未进入全屏 facts={:?}", facts(&w)),
        );
        close(&w);
        return;
    }
    let expected = crate::layout::expected(
        Cmd::Action(Action::LeftHalf),
        &tabtile_core::config::Config::default(),
        0,
        tabtile_platform::window_info(&w).map(|i| i.frame).ok(),
    );
    // 组合键发给前台窗口：Edge 不在前台时不发，避免触发到用户正在操作的窗口
    let hwnd = HWND(tabtile_platform::raw_handle(&w) as *mut _);
    // SAFETY: 只读查询前台窗口。
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } != hwnd {
        c.check("fullscreen_hotkey", false, "Edge 不在前台，未发送组合键");
        close(&w);
        return;
    }
    for (vk, up) in [
        (VK_LCONTROL, false),
        (VK_LMENU, false),
        (VK_LEFT, false),
        (VK_LEFT, true),
    ] {
        press(vk, up);
        std::thread::sleep(Duration::from_millis(30));
    }
    std::thread::sleep(Duration::from_millis(300));
    press(VK_LMENU, true);
    press(VK_LCONTROL, true);
    let done = || {
        tabtile_platform::chrome_restored(tabtile_platform::window_style(&w))
            && expected
                .zip(tabtile_platform::window_info(&w).ok())
                .is_some_and(|(e, i)| rect_ok(e, i.frame))
    };
    let ok = wait_until(3000, done);
    c.check(
        "fullscreen_hotkey",
        ok,
        format!("expected={expected:?} facts={:?}", facts(&w)),
    );
    close(&w);
}

/// 在锁定前台的状态下打开宿主窗口，模拟“后台程序新开、创建时拿不到前台”的窗口。
pub(crate) fn open_host_in_background(title: &str) -> Option<Window> {
    use windows::Win32::UI::WindowsAndMessaging::{
        LSFW_LOCK, LSFW_UNLOCK, LockSetForegroundWindow,
    };
    // SAFETY: 锁定前台切换，打开窗口后解锁。
    let locked = unsafe { LockSetForegroundWindow(LSFW_LOCK) }.is_ok();
    if !locked {
        out!("diag: LockSetForegroundWindow 失败");
    }
    let w = open_host(title, &[]);
    wait(500);
    // SAFETY: 解除上面的锁定。
    let _ = unsafe { LockSetForegroundWindow(LSFW_UNLOCK) };
    w
}

/// 系统是否已判定窗口无响应（IsHungAppWindow）。
pub(crate) fn is_hung(w: &Window) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::IsHungAppWindow;
    // SAFETY: 只读查询窗口状态。
    unsafe { IsHungAppWindow(HWND(tabtile_platform::raw_handle(w) as *mut _)) }.as_bool()
}
