//! macOS 集成测试：用 TabTileTestHost.app 开出测试窗口，验证窗口读写、最小尺寸、不可缩放、全屏退出与焦点判定。

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use objc2_app_kit::{NSApplication, NSEventMask, NSRunningApplication};
use objc2_foundation::{MainThreadMarker, NSDate, NSDefaultRunLoopMode, NSString};
use tabtile_core::action::{Action, Command as Cmd};
use tabtile_core::app_info::APP_ID;
use tabtile_core::custom::CustomSize;
use tabtile_core::geometry::display_for;
use tabtile_core::layout::{LayoutInput, LayoutSettings, Outcome, RepeatMode, compute};
use tabtile_platform::{Rect, Window};

use crate::{Cases, diff};

/// 运转主运行循环一段时间，并经 NSApplication 分发事件。
/// 不运转时 `NSWorkspace.runningApplications` 不会更新，看不到之后新启动的测试宿主；
/// 不先 `finishLaunching` 再分发 AppKit 事件时，`NSScreen.visibleFrame` 不随 Dock 大小变化更新
/// （实测：每多一个宿主实例 Dock 缩小，可用高度 1010→1013→1015→1017，未分发时一直读到 1010）。
fn pump(d: Duration) {
    let mtm = MainThreadMarker::new().expect("在主线程运行");
    let app = NSApplication::sharedApplication(mtm);
    static LAUNCHED: std::sync::Once = std::sync::Once::new();
    LAUNCHED.call_once(|| app.finishLaunching());
    let until = NSDate::dateWithTimeIntervalSinceNow(d.as_secs_f64());
    // SAFETY: NSDefaultRunLoopMode 是系统常量。
    let mode = unsafe { NSDefaultRunLoopMode };
    while let Some(e) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
        NSEventMask::Any,
        Some(&until),
        mode,
        true,
    ) {
        app.sendEvent(&e);
    }
}

/// 测试宿主的 bundle id。
const HOST_ID: &str = "io.github.jason213.tabtile.testhost";

/// 测试宿主路径：与 TabTileITest.app 同在 target/ 下。
pub(crate) fn host_app() -> PathBuf {
    let exe = std::env::current_exe().expect("取得自身路径");
    // .../target/TabTileITest.app/Contents/MacOS/tabtile-itest → .../target
    let target = exe.ancestors().nth(4).expect("位于 app bundle 内");
    target.join("TabTileTestHost.app")
}

/// 以新实例启动测试宿主。
pub(crate) fn launch_host(args: &[&str]) {
    let status = Command::new("/usr/bin/open")
        .arg("-n")
        .arg(host_app())
        .arg("--args")
        .args(args)
        .status();
    if !status.is_ok_and(|s| s.success()) {
        crate::out!("diag: 启动测试宿主失败 {args:?}");
    }
}

/// 等待指定标题的窗口出现，最多 8 秒。
fn wait_window(title: &str) -> Option<Window> {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if let Some(w) = tabtile_platform::find_window(title) {
            return Some(w);
        }
        pump(Duration::from_millis(100));
    }
    for (pid, bundle, title) in tabtile_platform::list_windows() {
        crate::out!("diag: window pid={pid} bundle={bundle} title={title:?}");
    }
    None
}

/// 结束全部测试宿主实例。
pub(crate) fn quit_hosts() {
    for app in
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(HOST_ID))
            .iter()
    {
        app.terminate();
    }
    std::thread::sleep(Duration::from_millis(500));
}

/// macOS 限制（实测，测试宿主与“备忘录”相同）：窗口高度不能等于整个可用区域高度，
/// 目标占满可用高度时回读少 1pt。只在这种情况下放宽，其余仍要求零偏差。
fn full_height_short_by_one(expected: Rect, actual: Rect) -> bool {
    let full = tabtile_platform::displays()
        .iter()
        .any(|d| expected.y == d.work.y && expected.h == d.work.h);
    full && actual
        == Rect {
            h: expected.h - 1,
            ..expected
        }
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

/// `frames` 子命令。
pub fn frames() -> bool {
    let mut c = Cases::new();
    if !tabtile_platform::accessibility_trusted(true) {
        c.check("accessibility", false, "未获得辅助功能权限");
        return c.passed();
    }
    quit_hosts();
    for line in tabtile_platform::describe_screens() {
        crate::out!("diag: screen {line}");
    }
    crate::out!("diag: displays={:?}", tabtile_platform::displays());

    launch_host(&["--title", "tabtile-itest-A"]);
    match wait_window("tabtile-itest-A") {
        Some(w) => {
            let custom = [CustomSize {
                width: Some(800.0),
                height: Some(600.0),
                ..Default::default()
            }];
            let cases = [
                ("left_half", Cmd::Action(Action::LeftHalf)),
                ("right_half", Cmd::Action(Action::RightHalf)),
                ("top_left", Cmd::Action(Action::TopLeft)),
                ("center_800x600", Cmd::Custom(0)),
            ];
            for (name, cmd) in cases {
                let Some(expected) = target_for(cmd, &w, &custom) else {
                    c.check(name, false, "无法计算目标");
                    continue;
                };
                match tabtile_platform::set_frame(&w, expected) {
                    Ok(actual) => {
                        let d = diff(expected, actual);
                        let pass = d == 0 || full_height_short_by_one(expected, actual);
                        c.check(
                            name,
                            pass,
                            format!("expected={expected:?} actual={actual:?} diff={d}"),
                        );
                    }
                    Err(e) => c.check(name, false, format!("set_frame 失败：{e}")),
                }
            }
        }
        None => c.check("host_window", false, "等不到 tabtile-itest-A"),
    }

    // 应用开启了 AXEnhancedUserInterface（辅助功能类软件常会打开它）时，系统把每次位置、尺寸写入做成动画，
    // 动画期间的后续写入被丢弃：要按几次才到位。一次 set_frame 必须到位，且事后恢复该属性。
    launch_host(&["--title", "tabtile-itest-eui"]);
    match wait_window("tabtile-itest-eui") {
        Some(w) => {
            let small = tabtile_platform::window_info(&w).ok().and_then(|i| {
                let ds = tabtile_platform::displays();
                let d = ds.get(display_for(&i.frame, &ds)?)?;
                Some(Rect {
                    x: d.work.x + d.work.w / 4,
                    y: d.work.y + d.work.h / 4,
                    w: d.work.w / 3,
                    h: d.work.h / 3,
                })
            });
            let prepared = small.is_some_and(|r| tabtile_platform::set_frame(&w, r).is_ok());
            let on = set_enhanced_ui("tabtile-itest-eui", true);
            match target_for(Cmd::Action(Action::Maximize), &w, &[]) {
                Some(t) if prepared && on => {
                    let actual = tabtile_platform::set_frame(&w, t);
                    let restored = enhanced_ui("tabtile-itest-eui");
                    c.check(
                        "enhanced_ui_one_call",
                        actual.as_ref().is_ok_and(|a| rect_ok(t, *a)) && restored == Some(true),
                        format!("target={t:?} actual={actual:?} restored={restored:?}"),
                    );
                }
                t => c.check(
                    "enhanced_ui_one_call",
                    false,
                    format!("prepared={prepared} on={on} target={t:?}"),
                ),
            }
        }
        None => c.check("enhanced_ui_one_call", false, "等不到 tabtile-itest-eui"),
    }

    launch_host(&["--title", "tabtile-itest-min", "--min-size", "900x700"]);
    match wait_window("tabtile-itest-min") {
        Some(w) => match target_for(Cmd::Action(Action::FirstThird), &w, &[])
            .map(|t| (t, tabtile_platform::set_frame(&w, t)))
        {
            Some((t, Ok(actual))) => c.check(
                "min_size",
                actual.w >= 900,
                format!("target={t:?} actual={actual:?}"),
            ),
            other => c.check("min_size", false, format!("{other:?}")),
        },
        None => c.check("min_size", false, "等不到 tabtile-itest-min"),
    }

    launch_host(&["--title", "tabtile-itest-fixed", "--fixed"]);
    match wait_window("tabtile-itest-fixed").map(|w| tabtile_platform::window_info(&w)) {
        Some(Ok(info)) => c.check(
            "fixed_not_resizable",
            !info.resizable,
            format!("resizable={}", info.resizable),
        ),
        other => c.check("fixed_not_resizable", false, format!("{other:?}")),
    }

    launch_host(&["--title", "tabtile-itest-full", "--fullscreen"]);
    match wait_window("tabtile-itest-full") {
        Some(w) => {
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline
                && !tabtile_platform::window_info(&w).is_ok_and(|i| i.fullscreen)
            {
                pump(Duration::from_millis(100));
            }
            let entered = tabtile_platform::window_info(&w).is_ok_and(|i| i.fullscreen);
            let exited = tabtile_platform::exit_fullscreen(&w);
            let after = tabtile_platform::window_info(&w).map(|i| i.fullscreen);
            c.check(
                "exit_fullscreen",
                entered && exited.is_ok() && matches!(after, Ok(false)),
                format!("entered={entered} exit={exited:?} fullscreen_after={after:?}"),
            );
        }
        None => c.check("exit_fullscreen", false, "等不到 tabtile-itest-full"),
    }

    launch_host(&["--no-window"]);
    pump(Duration::from_millis(1500));
    let focused = tabtile_platform::focused_window();
    c.check(
        "no_window_host_has_no_focused_window",
        focused.is_none(),
        format!("focused={focused:?}"),
    );

    quit_hosts();
    c.passed()
}

/// `hotkey-smoke` 是否收到了热键。
static HOTKEY_OK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 冒烟测试的事件处理者：启动后注册 ⌃⌥←（id 1），收到后退出。
struct Smoke;

impl tabtile_platform::Handler for Smoke {
    fn handle(&mut self, event: tabtile_platform::Event, ctl: &mut tabtile_platform::Control) {
        match event {
            tabtile_platform::Event::Started => {
                let sc = "ctrl+alt+left".parse().expect("快捷键合法");
                let r = ctl.register_hotkey(1, &sc);
                crate::out!("register: {r:?}");
                crate::out!(
                    "diag: post_event_access={}",
                    objc2_core_graphics::CGPreflightPostEventAccess()
                );
                if r.is_err() {
                    ctl.quit();
                    return;
                }
                let d = "ctrl+alt+d".parse().expect("快捷键合法");
                crate::out!("diag: register d: {:?}", ctl.register_hotkey(2, &d));
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(500));
                    post_ctrl_alt(0x02);
                    std::thread::sleep(Duration::from_millis(300));
                    post_ctrl_alt(0x7B);
                });
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(3));
                    crate::out!("hotkey: timeout");
                    crate::out!("exit: fail");
                    std::process::exit(1);
                });
            }
            tabtile_platform::Event::Hotkey(2) => crate::out!("diag: hotkey d fired"),
            tabtile_platform::Event::Hotkey(1) => {
                HOTKEY_OK.store(true, std::sync::atomic::Ordering::SeqCst);
                crate::out!("hotkey: ok");
                ctl.quit();
            }
            other => crate::out!("diag: event {other:?}"),
        }
    }
}

/// 用 CGEventPost（HID 层）按真实打字顺序发送 ⌃⌥+键：先按下 Control、Option，再按下抬起该键，最后抬起修饰键。
fn post_ctrl_alt(code: u16) {
    use objc2_core_graphics::{
        CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    };
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    let ctrl = CGEventFlags::MaskControl;
    // 方向键的真实按键事件带数字键盘与 Fn 标志，热键匹配会比对它们（实测：不带时 ⌃⌥← 不触发，⌃⌥D 触发）。
    let arrow = if (0x7B..=0x7E).contains(&code) {
        CGEventFlags::MaskNumericPad | CGEventFlags::MaskSecondaryFn
    } else {
        CGEventFlags::empty()
    };
    let both = CGEventFlags::MaskControl | CGEventFlags::MaskAlternate | arrow;
    let steps: [(u16, bool, CGEventFlags); 6] = [
        (0x3B, true, ctrl),
        (0x3A, true, both),
        (code, true, both),
        (code, false, both),
        (0x3A, false, ctrl),
        (0x3B, false, CGEventFlags::empty()),
    ];
    for (key, down, flags) in steps {
        let Some(e) = CGEvent::new_keyboard_event(source.as_deref(), key, down) else {
            return;
        };
        CGEvent::set_flags(Some(&e), flags);
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// `hotkey-smoke` 子命令：注册 ⌃⌥← 并模拟按下，1 秒内应收到热键事件。
pub fn hotkey_smoke() -> bool {
    tabtile_platform::run(Box::new(Smoke));
    HOTKEY_OK.load(std::sync::atomic::Ordering::SeqCst)
}

// ---- layout / hotkeys 子命令使用的平台辅助 ----

/// 忽略名单中代表测试宿主的应用标识。
pub(crate) const HOST_APP_ID: &str = HOST_ID;
/// 宿主按键记录中 ⌃⌥← 的特征。
pub(crate) const KEY_PATTERN: &str = "keycode=123 ctrl=1 alt=1";

/// 测试前置：确认辅助功能授权，结束残留的测试宿主。不动用户正在使用的 TabTile。
pub(crate) fn prepare(c: &mut Cases) -> bool {
    if !tabtile_platform::accessibility_trusted(true) {
        c.check("accessibility", false, "未获得辅助功能权限");
        return false;
    }
    quit_hosts();
    true
}

/// 本测试启动的常驻程序进程号：只结束这些实例。
static STARTED_APPS: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

/// 当前运行的常驻程序实例的进程号。
fn app_pids() -> Vec<i32> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(APP_ID))
        .iter()
        .map(|a| a.processIdentifier())
        .collect()
}

/// 启动一个测试宿主实例并等待其窗口。
pub(crate) fn open_host(title: &str, extra: &[&str]) -> Option<Window> {
    let mut args = vec!["--title", title];
    args.extend_from_slice(extra);
    launch_host(&args);
    let w = wait_window(title);
    // 新实例的 Dock 图标会让 Dock 缩小、可用区域变大：等它稳定后再计算期望值
    pump(Duration::from_millis(1500));
    w
}

/// 结束全部测试宿主。
pub(crate) fn close_hosts() {
    quit_hosts();
}

/// 等待一段时间，同时运转运行循环。
pub(crate) fn wait(ms: u64) {
    pump(Duration::from_millis(ms));
}

/// 回读矩形是否符合期望（允许 macOS 占满可用高度时少 1pt）。
pub(crate) fn rect_ok(expected: Rect, actual: Rect) -> bool {
    diff(expected, actual) == 0 || full_height_short_by_one(expected, actual)
}

/// 标题为 `title` 的宿主所在应用的 AX 应用元素。
fn host_app_element(
    title: &str,
) -> Option<objc2_core_foundation::CFRetained<objc2_application_services::AXUIElement>> {
    let (pid, ..) = tabtile_platform::list_windows()
        .into_iter()
        .find(|(_, _, t)| t == title)?;
    // SAFETY: 为有效进程号创建应用 AX 元素。
    Some(unsafe { objc2_application_services::AXUIElement::new_application(pid) })
}

/// 读取宿主应用的 AXEnhancedUserInterface；读不到为 None。
fn enhanced_ui(title: &str) -> Option<bool> {
    use objc2_core_foundation::{CFBoolean, CFString, CFType};
    let app = host_app_element(title)?;
    let mut v: *const CFType = std::ptr::null();
    // SAFETY: 输出指针有效；成功时得到 +1 引用，交给 CFRetained 管理。
    unsafe {
        let err = app.copy_attribute_value(
            &CFString::from_str("AXEnhancedUserInterface"),
            std::ptr::NonNull::from(&mut v),
        );
        if err != objc2_application_services::AXError::Success || v.is_null() {
            return None;
        }
        let v = objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new_unchecked(
            v as *mut CFType,
        ));
        v.downcast::<CFBoolean>().ok().map(|b| b.as_bool())
    }
}

/// 写入宿主应用的 AXEnhancedUserInterface，并回读确认。
fn set_enhanced_ui(title: &str, on: bool) -> bool {
    use objc2_core_foundation::{CFBoolean, CFString};
    let Some(app) = host_app_element(title) else {
        return false;
    };
    // SAFETY: 写入布尔属性 AXEnhancedUserInterface。
    unsafe {
        app.set_attribute_value(
            &CFString::from_str("AXEnhancedUserInterface"),
            CFBoolean::new(on),
        );
    }
    enhanced_ui(title) == Some(on)
}

/// 把标题为 `title` 的宿主窗口所在应用切到前台（AXFrontmost），并等待它成为焦点窗口，最多 2 秒。
pub(crate) fn activate(title: &str) -> bool {
    use objc2_application_services::AXUIElement;
    use objc2_core_foundation::{CFBoolean, CFString};
    pump(Duration::from_millis(100));
    let Some((pid, ..)) = tabtile_platform::list_windows()
        .into_iter()
        .find(|(_, _, t)| t == title)
    else {
        return false;
    };
    // SAFETY: 为有效进程号创建应用 AX 元素，并写入布尔属性 AXFrontmost。
    unsafe {
        let app = AXUIElement::new_application(pid);
        app.set_attribute_value(&CFString::from_str("AXFrontmost"), CFBoolean::new(true));
    }
    let key = |w: Option<Window>| {
        w.and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| i.key)
    };
    let want = key(tabtile_platform::find_window(title));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if want.is_some() && key(tabtile_platform::focused_window()) == want {
            return true;
        }
        pump(Duration::from_millis(50));
    }
    false
}

/// 后台启动常驻程序（`open -g` 不抢前台），记下新实例的进程号。
pub(crate) fn start_app(config: &std::path::Path) {
    let before = app_pids();
    let app = host_app().with_file_name("TabTile.app");
    let status = Command::new("/usr/bin/open")
        .args(["-g", "-n"])
        .arg(app)
        .arg("--args")
        .arg("--config")
        .arg(config)
        // ⌘Tab 恢复记录放到测试目录，不动本机常驻实例的记录。
        .arg("--cmdtab-record-dir")
        .arg(config.with_file_name("state"))
        .status();
    if !status.is_ok_and(|s| s.success()) {
        crate::out!("diag: 启动 TabTile.app 失败");
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let new: Vec<i32> = app_pids()
            .into_iter()
            .filter(|p| !before.contains(p))
            .collect();
        match new.as_slice() {
            [pid] => {
                STARTED_APPS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(*pid);
                return;
            }
            [] => pump(Duration::from_millis(100)),
            // 同时出现多个新实例时无法确认哪个是本测试启动的：一个都不登记，结束时也不会去关它们
            many => {
                crate::out!("diag: 同时出现多个新的 TabTile 实例 {many:?}，不登记为测试实例");
                return;
            }
        }
    }
    crate::out!("diag: 3 秒内没有看到新启动的 TabTile 实例");
}

/// 结束本测试启动的常驻程序：先正常退出，3 秒内未结束则强制结束。用户原有的实例不受影响。
pub(crate) fn stop_app() {
    let pids: Vec<i32> = STARTED_APPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    let ours = || {
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(APP_ID))
            .iter()
            .filter(|a| pids.contains(&a.processIdentifier()))
            .collect::<Vec<_>>()
    };
    for app in ours() {
        app.terminate();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !ours().is_empty() {
        pump(Duration::from_millis(100));
    }
    for app in ours() {
        app.forceTerminate();
    }
}

/// 模拟按下 ⌃⌥←。
pub(crate) fn inject() {
    post_ctrl_alt(0x7B);
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetCurrentEventTime() -> f64;
}

/// Carbon 的当前事件时间（开机以来的秒数）换算为毫秒，用于核对它与 `tabtile_platform::now_ms` 同一基准。
pub(crate) fn carbon_event_time_ms() -> u64 {
    // SAFETY: 无参数的只读查询。
    (unsafe { GetCurrentEventTime() } * 1000.0) as u64
}
