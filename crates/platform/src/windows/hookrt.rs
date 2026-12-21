//! 切换快捷键的键盘钩子线程：在专用线程安装 `WH_KEYBOARD_LL`，回调里用 `hook::decide` 判定吞键或放行，
//! 把结果投递给主线程后立即返回；放行的键另向主窗口回报一次，供 `rawinput` 逐条核对。
//!
//! 钩子回调必须在 `LowLevelHooksTimeout`（Win10 1709+ 上限 1000ms）内返回，否则会被系统静默移除，
//! 所以回调里只用不向其他进程发消息的查询。

use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Instant;

use tabtile_core::shortcut::{Mods, Shortcut};
use tabtile_core::switcher::{Exception, NoIntercept, TriggerSpec, app_matches};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_LCONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GWL_STYLE, GetForegroundWindow, GetMessageW, GetWindowLongW,
    HC_ACTION, HHOOK, IsZoomed, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, MSG,
    MSLLHOOKSTRUCT, PostMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEWHEEL,
    WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
};

use super::hook::{
    HookConfig, HookMsg, HookState, KeyEvent, RecordStep, VK_NOOP, Verdict, decide, passthrough,
    record,
};
use super::hyper::{self, Filtered, HYPER_MARK};
use super::snapshot::real_pid;
use super::{
    event_loop, exe_name, from_rect, is_borderless_fullscreen, now_ms, rawinput, window_rect,
};
use crate::{DragPolicy, Event, OverlayMouse, Rect};
use tabtile_core::drag::{DragKind, DragSettings, Hover, HoverStep};

/// 投递给钩子线程：注入一次无操作键（`InjectNoop`）。
const WM_HK_NOOP: u32 = WM_APP + 1;
/// 投递给钩子线程：卸载并重装钩子，结果交给主线程的 `rawinput::on_reinstalled`。
const WM_HK_REINSTALL: u32 = WM_APP + 2;
/// 投递给钩子线程：wparam 为 1 时安装鼠标钩子，为 0 时卸载（拖动需要时仍保留）。
const WM_HK_MOUSE: u32 = WM_APP + 3;
/// 投递给钩子线程：鼠标拖动策略变了，按当前修饰键重新判定并调整鼠标钩子。
const WM_HK_DRAG: u32 = WM_APP + 4;
/// 投递给钩子线程：放弃鼠标拖动的这次按住（锁屏、策略关闭）。
const WM_HK_ABANDON: u32 = WM_APP + 5;

/// 鼠标拖动策略（`set_drag_policy`）；`None` 为不启用。
static DRAG: Mutex<Option<DragPolicy>> = Mutex::new(None);
/// 最近一次抓住窗口的拖动：钩子线程分配的编号与它最近一次光标位置，一起读写。只在抓住成功与跟随时发布，
/// 新手势判定窗口时不会改写它；拖动结束后保持不变，直到下一次抓住成功。主线程上旧拖动排队的跟随任务读到更新的编号时
/// 跳过，由旧拖动自己的结束任务（入队时已固定终点）写最终外框。
static DRAG_POINT: Mutex<(u32, i32, i32)> = Mutex::new((0, 0, 0));
/// 已投递、主线程还没处理的“跟随”任务：只投递一个，主线程处理时读最新位置（合并）。
static FOLLOW_PENDING: AtomicBool = AtomicBool::new(false);

/// 显示中的浮层面板（物理像素）与当前样式是否接管滚轮；None 为未显示，此时鼠标钩子不上报。
static PANEL: Mutex<Option<(Rect, bool)>> = Mutex::new(None);
/// 一行滚轮的增量（`WHEEL_DELTA`）。
const WHEEL_DELTA: i32 = 120;
/// 面板内滚轮累计的、不足一行的增量（正数表示向后）。
static WHEEL_REM: AtomicI32 = AtomicI32::new(0);
/// 诊断：本进程钩子累计吞掉的滚轮事件数。
static WHEEL_SWALLOWED: AtomicU64 = AtomicU64::new(0);

/// 诊断：本进程钩子累计吞掉的滚轮事件数（只供 smoke 断言）。
pub fn wheel_swallowed_count() -> u64 {
    WHEEL_SWALLOWED.load(Ordering::SeqCst)
}

/// 触发时前台为空（切换进行中）的最长等待。
const FG_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

/// 写慢回调日志的门槛（微秒）。
const SLOW_CALLBACK_US: u32 = 50_000;

/// 切换器是否启用（`set_switcher_policy`）。
static ENABLED: AtomicBool = AtomicBool::new(false);
/// 钩子侧的会话是否仍有效：打开会话时置位，主线程 `end_session` 时清除；回调发现已清除即结束钩子线程上的会话状态。
static IN_SESSION: AtomicBool = AtomicBool::new(false);
/// 鼠标拖动正在监听或拖动中（见 `drag_engaged`）。
static DRAG_ENGAGED: AtomicBool = AtomicBool::new(false);
/// 进行中的录制：0 为没有在录制，否则为 token + 1。
static RECORD: AtomicU64 = AtomicU64::new(0);
/// 要拦截的触发组合（`set_switcher_hotkeys`）。
static CONFIG: Mutex<HookConfig> = Mutex::new(HookConfig {
    triggers: Vec::new(),
});
/// 例外应用表与它的版本号；版本变化时钩子线程清空前台 HWND 缓存。
static EXCEPTIONS: Mutex<Vec<Exception>> = Mutex::new(Vec::new());
static EXCEPTIONS_EPOCH: AtomicU32 = AtomicU32::new(0);
/// 钩子线程 id（0 为未启动）与线程句柄。
static THREAD: AtomicU32 = AtomicU32::new(0);
static HANDLE: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
/// 诊断：累计重装次数、回调最长耗时（微秒）。
static REINSTALLS: AtomicU32 = AtomicU32::new(0);
static CALLBACK_MAX_US: AtomicU32 = AtomicU32::new(0);
/// 测试用：处理完第 n 个与 (vk, down) 相同的回调后自行卸载。
#[cfg(debug_assertions)]
static DROP_AFTER: Mutex<Option<(u16, bool, u32)>> = Mutex::new(None);

thread_local! {
    /// 钩子线程上的判定状态。
    static STATE: RefCell<HookState> = RefCell::new(HookState::default());
    /// 当前安装的钩子。
    static HOOK: Cell<HHOOK> = const { Cell::new(HHOOK(std::ptr::null_mut())) };
    /// 当前安装的鼠标钩子（浮层显示期间，或鼠标拖动需要时）。
    static MOUSE_HOOK: Cell<HHOOK> = const { Cell::new(HHOOK(std::ptr::null_mut())) };
    /// 鼠标拖动一次按住的状态机与它所按的设置；未启用时为 `None`。
    static HOVER: RefCell<Option<(DragSettings, Hover)>> = const { RefCell::new(None) };
    /// 鼠标钩子最近一次收到的移动位置（只在钩子线程上用，抓住或跟随时才发布到 `DRAG_POINT`）。
    static CURSOR: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    /// 上次触发时的前台 HWND、例外表版本与该应用的例外规则（只有一项）。
    static CACHE: Cell<Option<(usize, u32, Option<NoIntercept>)>> = const { Cell::new(None) };
    /// 本次回调里等待前台的时长（慢回调日志用）。
    static FG_WAITED: Cell<std::time::Duration> = const { Cell::new(std::time::Duration::ZERO) };
}

/// 诊断与测试：钩子累计重装次数。
pub fn hook_reinstall_count() -> u32 {
    REINSTALLS.load(Ordering::SeqCst)
}

/// 诊断与测试：键盘钩子回调的最长耗时（微秒）。
pub fn hook_callback_max_us() -> u32 {
    CALLBACK_MAX_US.load(Ordering::SeqCst)
}

/// 只在 debug 构建：钩子处理完第 `n` 个与 (`vk`, `down`) 相同的回调时自行卸载且不通知主线程，模拟系统静默移除；其他键不计数。
#[cfg(debug_assertions)]
pub fn debug_drop_hook_after(vk: u16, down: bool, n: u32) {
    *DROP_AFTER.lock().unwrap_or_else(|e| e.into_inner()) = Some((vk, down, n.max(1)));
}

/// 设置要拦截的触发组合；钩子线程未启动时启动它并注册 Raw Input。返回钩子是否在运行。
pub(crate) fn set_triggers(triggers: Vec<TriggerSpec>) -> bool {
    CONFIG.lock().unwrap_or_else(|e| e.into_inner()).triggers = triggers;
    ensure_started()
}

/// 设置是否启用与例外应用表；例外表变化后钩子线程下次触发时重新判定前台应用。
pub(crate) fn set_policy(enabled: bool, exceptions: Vec<Exception>) {
    ENABLED.store(enabled, Ordering::SeqCst);
    *EXCEPTIONS.lock().unwrap_or_else(|e| e.into_inner()) = exceptions;
    EXCEPTIONS_EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// 设置鼠标拖动策略（`None` 为不启用）；启用时钩子线程未启动则启动它（修饰键靠键盘钩子观察）。必须在主线程调用。
pub(crate) fn set_drag_policy(policy: Option<DragPolicy>) {
    let on = policy.is_some();
    *DRAG.lock().unwrap_or_else(|e| e.into_inner()) = policy;
    if on && !ensure_started() {
        log::warn!("drag: 键盘钩子不可用，鼠标拖动不生效");
        return;
    }
    post_thread(WM_HK_DRAG, 0);
}

/// 最近一次抓住窗口的拖动的编号与光标位置。
pub(crate) fn drag_point() -> (u32, i32, i32) {
    *DRAG_POINT.lock().unwrap_or_else(|e| e.into_inner())
}

/// 钩子线程：发布拖动 `seq` 的光标位置（钩子线程上最近一次移动的位置）。
fn publish(seq: u32) {
    let (x, y) = CURSOR.get();
    *DRAG_POINT.lock().unwrap_or_else(|e| e.into_inner()) = (seq, x, y);
}

/// 主线程取走“跟随”任务：之后的光标移动会再投递一个。
pub(crate) fn follow_taken() {
    FOLLOW_PENDING.store(false, Ordering::SeqCst);
}

/// 主线程放弃这次按住（锁屏、策略关闭）：钩子线程按放弃处理，已抓住时投递结束，鼠标钩子按需卸载。
pub(crate) fn abandon_drag() {
    post_thread(WM_HK_ABANDON, 0);
}

/// 当前策略对应的拖动设置；未启用时为 `None`。
fn drag_settings() -> Option<DragSettings> {
    DRAG.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|p| DragSettings {
            enabled: true,
            move_mods: p.move_mods,
            resize_mods: p.resize_mods,
        })
}

/// 钩子线程：按当前策略同步状态机。两组修饰键不变时保留进行中的按住（常驻程序在录制结束等时机会重新下发同样的策略）；
/// 变了时放弃旧的按住并按新设置新建，再按实际按住的修饰键判定一次。
fn sync_drag_policy() {
    let want = drag_settings();
    let current = HOVER.with_borrow(|h| h.as_ref().map(|(s, _)| *s));
    if want != current {
        hover_step(Hover::abandon);
        HOVER.with_borrow_mut(|h| *h = want.map(|s| (s, Hover::new(s))));
    }
    feed_mods(None);
}

/// 钩子线程：把一次输入交给状态机并处理它返回的步骤；未启用时什么也不做。
fn hover_step(input: impl FnOnce(&mut Hover) -> HoverStep) {
    let step = HOVER.with_borrow_mut(|h| h.as_mut().map_or(HoverStep::Idle, |(_, h)| input(h)));
    handle(step);
}

/// 钩子线程：把实际按住的修饰键交给状态机，再按需安装或卸载鼠标钩子。`ev` 同 `physical_mods`。
fn feed_mods(ev: Option<(u16, bool)>) {
    let mods = physical_mods(ev);
    hover_step(|h| h.mods(mods, now_ms()));
    refresh_mouse_hook();
}

/// 钩子线程：处理状态机返回的步骤。判定起点下的窗口只用不向其他进程发消息的查询，在钩子线程里直接完成；
/// 开始、跟随与结束投递给主线程。
fn handle(step: HoverStep) {
    match step {
        HoverStep::Idle => {}
        HoverStep::Grab { id, kind, x, y } => {
            let target = if RECORD.load(Ordering::SeqCst) != 0 {
                Err("recording")
            } else if IN_SESSION.load(Ordering::SeqCst) {
                Err("session")
            } else {
                drag_target(windows::Win32::Foundation::POINT { x, y }, kind)
            };
            let alt = HOVER.with_borrow_mut(|h| {
                h.as_mut().is_some_and(|(_, h)| {
                    h.grabbed(id, target.is_ok());
                    h.pressed().alt
                })
            });
            match target {
                Err(reason) => {
                    event_loop::post_job(move || log::info!("drag: skip {reason}"));
                }
                Ok(hwnd) => {
                    if alt {
                        // 系统只看到单独按放的 Alt 时会激活目标窗口的菜单栏：回调返回后注入一次无操作键。
                        post_thread(WM_HK_NOOP, 0);
                    }
                    let h = hwnd.0 as usize;
                    let seq = drag_point().0.wrapping_add(1);
                    publish(seq);
                    event_loop::post_job(move || super::drag::begin(h, kind, x, y, seq));
                }
            }
        }
        HoverStep::Follow => {
            publish(drag_point().0);
            post_follow();
        }
        HoverStep::End => {
            let (_, x, y) = drag_point();
            event_loop::post_job(move || super::drag::end(x, y));
        }
    }
}

/// 投递一个“跟随”任务（已有未处理的就不再投递，主线程处理时读最新位置）。
fn post_follow() {
    if !FOLLOW_PENDING.swap(true, Ordering::SeqCst) {
        event_loop::post_job(super::drag::follow);
    }
}

/// 鼠标拖动是否需要观察鼠标：有尚未结束的按住。
fn drag_listening() -> bool {
    HOVER.with_borrow(|h| h.as_ref().is_some_and(|(_, h)| h.listening()))
}

/// 按住期间按下的键是否说明用户在做别的事（放弃这次按住）：修饰键（含左右侧码与自动重复）、⇪、
/// 屏蔽 Alt 菜单时自己注入的无操作键都不算。
fn abandons(vk: u16) -> bool {
    vk != VK_NOOP
        && !matches!(
            VIRTUAL_KEY(vk),
            VK_SHIFT
                | VK_LSHIFT
                | VK_RSHIFT
                | VK_CONTROL
                | VK_LCONTROL
                | VK_RCONTROL
                | VK_MENU
                | VK_LMENU
                | VK_RMENU
                | VK_LWIN
                | VK_RWIN
                | VK_CAPITAL
        )
}

/// 钩子线程：按当前需要安装或卸载鼠标钩子（浮层显示中、鼠标拖动有尚未结束的按住）。
fn refresh_mouse_hook() {
    let panel = PANEL.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let listening = drag_listening();
    DRAG_ENGAGED.store(listening, Ordering::SeqCst);
    set_mouse_hook(panel || listening);
}

/// 鼠标拖动是否正在监听或拖动中（按住了某组拖动修饰键）；钩子线程更新，任意线程可读。悬停聚焦这时不切换窗口。
pub(crate) fn drag_engaged() -> bool {
    DRAG_ENGAGED.load(Ordering::SeqCst)
}

/// 切换器会话是否进行中（任意线程可读）。
pub(crate) fn in_session() -> bool {
    IN_SESSION.load(Ordering::SeqCst)
}

/// 此刻实际按住的修饰键：按左右两侧的系统按键状态，任一侧按下都算。钩子判定状态里的修饰键左右不分，
/// 只松开同名键的一侧、录制或钩子重装之后会过时，鼠标拖动的判定以这里为准。
/// `ev` 为低级键盘钩子正在处理的按键（虚拟键码、是否按下）：回调先于系统按键状态更新，这一键按它修正；
/// 只带通用码的注入按左侧处理。
fn physical_mods(ev: Option<(u16, bool)>) -> Mods {
    let ev = ev.map(|(vk, down)| {
        let side = match VIRTUAL_KEY(vk) {
            VK_SHIFT => VK_LSHIFT,
            VK_CONTROL => VK_LCONTROL,
            VK_MENU => VK_LMENU,
            v => v,
        };
        (side, down)
    });
    let held = |vk: VIRTUAL_KEY| match ev {
        Some((v, down)) if v == vk => down,
        // SAFETY: 只读查询按键的物理状态。
        _ => (unsafe { GetAsyncKeyState(i32::from(vk.0)) }) < 0,
    };
    Mods {
        ctrl: held(VK_LCONTROL) || held(VK_RCONTROL),
        alt: held(VK_LMENU) || held(VK_RMENU),
        shift: held(VK_LSHIFT) || held(VK_RSHIFT),
        cmd: held(VK_LWIN) || held(VK_RWIN),
    }
}

/// 本进程是否以提升的权限运行（查一次后缓存）。
pub(crate) fn self_elevated() -> bool {
    static SELF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SELF.get_or_init(|| elevated(std::process::id()))
}

/// 进程是否以提升的权限运行；查不到时按提升处理（打不开的进程本来也动不了它的窗口）。
pub(crate) fn elevated(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: 只读查询进程令牌的提升状态，用完关闭句柄；都不向其他进程发消息。
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return true;
        };
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok();
        let _ = CloseHandle(process);
        if !opened {
            return true;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut e).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        !ok || e.TokenIsElevated != 0
    }
}

/// 钩子线程：(x, y) 处可拖动的顶层窗口。只用不向其他进程发消息的查询（钩子回调有时限）。
///
/// # Errors
/// 桌面、任务栏、不可见窗口为 `no-window`；本进程窗口为 `own`；无响应为 `hung`；最大化为 `maximized`；
/// 无边框全屏为 `fullscreen`；调整大小时窗口不可调整大小为 `fixed`；本进程未提升而目标进程提升为 `elevated`
/// （写入会被系统拒绝，按设计原样放行点击）；在布局忽略表中为 `ignored`。
fn drag_target(
    pt: windows::Win32::Foundation::POINT,
    kind: DragKind,
) -> Result<HWND, &'static str> {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::WS_THICKFRAME;
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetClassNameW, GetShellWindow, GetWindowThreadProcessId,
        IsHungAppWindow, IsWindowVisible, WindowFromPoint,
    };
    // SAFETY: 只读查询窗口与所属进程。
    unsafe {
        let hit = WindowFromPoint(pt);
        let root = GetAncestor(hit, GA_ROOT);
        if root.is_invalid() || root == GetShellWindow() || !IsWindowVisible(root).as_bool() {
            return Err("no-window");
        }
        let mut class = [0u16; 64];
        let n = usize::try_from(GetClassNameW(root, &mut class)).unwrap_or(0);
        let class = String::from_utf16_lossy(&class[..n]);
        if matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return Err("no-window");
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(root, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return Err("own");
        }
        if IsHungAppWindow(root).as_bool() {
            return Err("hung");
        }
        if IsZoomed(root).as_bool() {
            return Err("maximized");
        }
        if borderless_fullscreen(root) {
            return Err("fullscreen");
        }
        if kind == DragKind::Resize && GetWindowLongW(root, GWL_STYLE) as u32 & WS_THICKFRAME.0 == 0
        {
            return Err("fixed");
        }
        if !self_elevated() && elevated(pid) {
            return Err("elevated");
        }
        let exe = exe_name(pid);
        let ignored = DRAG
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|p| p.ignored_apps.iter().any(|a| a.eq_ignore_ascii_case(&exe)));
        if ignored {
            return Err("ignored");
        }
        Ok(root)
    }
}

/// 鼠标钩子里的拖动处理，事件一律放行：无按键的移动交给状态机（按实际按住的修饰键复核）；各鼠标键按下、
/// 按着鼠标键的移动（如按住修饰键前已开始拖文件）按放弃处理，与 macOS 一致。
fn drag_mouse(msg: u32, info: &MSLLHOOKSTRUCT) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
    };
    use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;
    let button_down = || {
        [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
            .iter()
            // SAFETY: 只读查询鼠标键的物理状态。
            .any(|vk| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0)
    };
    match msg {
        WM_MOUSEMOVE if button_down() => hover_step(Hover::abandon),
        WM_MOUSEMOVE => {
            let (x, y) = (info.pt.x, info.pt.y);
            let mods = physical_mods(None);
            let step = HOVER.with_borrow_mut(|h| {
                h.as_mut()
                    .map_or(HoverStep::Idle, |(_, h)| h.moved(x, y, mods, now_ms()))
            });
            // 只在钩子线程记下；抓住成功或跟随时才发布（`handle`）。复核不符而结束时不发布：修饰键在这次移动之前
            // 就已松开，窗口停在上一次的位置。
            CURSOR.set((x, y));
            handle(step);
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            hover_step(Hover::abandon);
        }
        _ => return,
    }
    refresh_mouse_hook();
}

/// 结束钩子侧的会话：之后的按键不再按会话吞掉。可在主线程任意时刻调用。
pub(crate) fn end_session() {
    IN_SESSION.store(false, Ordering::SeqCst);
}

/// 开始录制快捷键：下一次按下的非修饰键由钩子吞掉并以 `Event::Recorded` 送回主线程。
/// 钩子线程未启动时启动它；启动不了时返回错误。
pub(crate) fn begin_record(token: u32) -> Result<(), crate::PlatformError> {
    if !ensure_started() {
        return Err(crate::PlatformError::Unsupported(
            tabtile_core::i18n::RECORD_HOOK_FAILED,
        ));
    }
    RECORD.store(u64::from(token) + 1, Ordering::SeqCst);
    Ok(())
}

/// 结束录制。可在主线程任意时刻调用。鼠标拖动的修饰键判定在录制期间照常更新（录制中不抓窗口），结束时已是最新。
pub(crate) fn end_record() {
    RECORD.store(0, Ordering::SeqCst);
}

/// 请钩子线程卸载并重装钩子。
pub(crate) fn request_reinstall() {
    post_thread(WM_HK_REINSTALL, 0);
}

/// 停止钩子线程并等待它退出（事件循环结束时）。
pub(crate) fn stop() {
    post_thread(WM_QUIT, 0);
    if let Some(h) = HANDLE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = h.join();
    }
    THREAD.store(0, Ordering::SeqCst);
    hyper::reset();
}

/// 钩子线程是否在运行（Hyper Key 的状态用）。
pub(crate) fn running() -> bool {
    HANDLE.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// 向钩子线程投递一条消息（参数为 `wparam`）；线程未启动时什么也不做。
fn post_thread(msg: u32, wparam: usize) {
    let id = THREAD.load(Ordering::SeqCst);
    if id != 0 {
        // SAFETY: 向钩子线程的消息队列投递值类型消息。
        let _ = unsafe { PostThreadMessageW(id, msg, WPARAM(wparam), LPARAM(0)) };
    }
}

/// 设置显示中的浮层面板（物理像素，None 为已隐藏）：有面板时监听面板外的鼠标按下并投递 `ClickOutside`；
/// `wheel` 为真（标题列表、缩略图样式）时把面板内的滚轮转为 `Scroll` 并吞掉（浮层不取得焦点，滚轮默认发给焦点窗口）。
/// 面板区域立即生效（隐藏后的点击不再上报），鼠标钩子由钩子线程随后安装或卸载；隐藏或改变接管方式时清零滚轮余数。
/// 必须在主线程调用。
pub(crate) fn watch_clicks(panel: Option<Rect>, wheel: bool) {
    let new = panel.map(|r| (r, wheel));
    let was = std::mem::replace(&mut *PANEL.lock().unwrap_or_else(|e| e.into_inner()), new);
    if was.map(|p| p.1) != new.map(|p| p.1) {
        WHEEL_REM.store(0, Ordering::SeqCst);
    }
    if was.is_some() == panel.is_some() || (panel.is_some() && !ensure_started()) {
        return;
    }
    post_thread(WM_HK_MOUSE, usize::from(panel.is_some()));
}

/// 启动钩子线程（已启动时直接返回 true）；同时在主窗口注册 Raw Input 键盘输入，注册失败时撤销钩子并返回 false。
pub(crate) fn ensure_started() -> bool {
    let mut handle = HANDLE.lock().unwrap_or_else(|e| e.into_inner());
    if handle.is_some() {
        return true;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        // SAFETY: 查询本线程 id。
        THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
        let ok = install();
        let _ = tx.send(ok);
        // 等启动方确认 Raw Input 已注册再进入消息循环，否则直接卸载退出（不依赖向线程投递退出消息）。
        if ok && go_rx.recv().unwrap_or(false) {
            thread_loop();
        }
        // SAFETY: 卸载本线程安装的钩子；已被系统移除时调用失败，忽略。
        let _ = unsafe { UnhookWindowsHookEx(HOOK.get()) };
        set_mouse_hook(false);
    });
    if !rx.recv().unwrap_or(false) {
        let _ = h.join();
        THREAD.store(0, Ordering::SeqCst);
        log::error!("switcher: 安装键盘钩子失败");
        return false;
    }
    // 没有 Raw Input 就发现不了钩子被系统静默移除：撤销本次安装，让切换器组合记为未生效。
    if !rawinput::register() {
        let _ = go_tx.send(false);
        let _ = h.join();
        THREAD.store(0, Ordering::SeqCst);
        return false;
    }
    let _ = go_tx.send(true);
    *handle = Some(h);
    true
}

/// 钩子线程的消息循环：低级钩子要求安装线程持续取消息；处理无操作键注入与重装请求。
fn thread_loop() {
    let mut msg = MSG::default();
    // SAFETY: 标准消息循环。
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        match msg.message {
            WM_HK_NOOP => {
                send_noop(0);
            }
            WM_HK_MOUSE => set_mouse_hook(msg.wParam.0 != 0 || drag_listening()),
            WM_HK_DRAG => sync_drag_policy(),
            WM_HK_ABANDON => {
                hover_step(Hover::abandon);
                refresh_mouse_hook();
            }
            WM_HK_REINSTALL => {
                // 先取走旧会话的标志再装新钩子：新钩子收到的触发会重新置位，不会被这次失效误清。
                let aborted = IN_SESSION.swap(false, Ordering::SeqCst);
                // SAFETY: 卸载本线程此前安装的钩子；已被系统移除时调用失败，忽略。
                let _ = unsafe { UnhookWindowsHookEx(HOOK.get()) };
                let ok = install();
                REINSTALLS.fetch_add(1, Ordering::SeqCst);
                event_loop::post_job(move || rawinput::on_reinstalled(ok, aborted));
            }
            // SAFETY: 分派本线程的其他消息。
            _ => unsafe {
                DispatchMessageW(&msg);
            },
        }
    }
}

/// 在钩子线程上安装（`on`）或卸载低级鼠标钩子；已是目标状态时什么也不做。
fn set_mouse_hook(on: bool) {
    let current = MOUSE_HOOK.get();
    if on == !current.is_invalid() {
        return;
    }
    if on {
        // SAFETY: 获取本模块句柄并安装全局低级鼠标钩子；回调为静态函数。
        let hook = unsafe {
            GetModuleHandleW(None).ok().and_then(|m| {
                SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(HINSTANCE(m.0)), 0).ok()
            })
        };
        match hook {
            Some(h) => MOUSE_HOOK.set(h),
            None => log::error!("overlay: 安装鼠标钩子失败"),
        }
    } else {
        // SAFETY: 卸载本线程安装的鼠标钩子。
        let _ = unsafe { UnhookWindowsHookEx(current) };
        MOUSE_HOOK.set(HHOOK(std::ptr::null_mut()));
    }
}

/// 鼠标钩子：显示浮层期间，任一按键在面板外按下时投递 `ClickOutside`，点击本身照常放行；
/// 当前样式接管滚轮时，面板内的滚轮每满一行（120）投递一次 `Scroll`（朝用户转动的负增量为正），余数累计，事件吞掉。
unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: HC_ACTION 时 lparam 指向系统提供的 MSLLHOOKSTRUCT（坐标为按显示器感知的物理像素）。
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        drag_mouse(wparam.0 as u32, info);
    }
    if code == HC_ACTION as i32 && wparam.0 as u32 == WM_MOUSEWHEEL {
        // SAFETY: HC_ACTION 时 lparam 指向系统提供的 MSLLHOOKSTRUCT（坐标为按显示器感知的物理像素）。
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let pt = info.pt;
        let take = PANEL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|(r, wheel)| {
                wheel && pt.x >= r.x && pt.x < r.x + r.w && pt.y >= r.y && pt.y < r.y + r.h
            });
        if take {
            let delta = i32::from((info.mouseData >> 16) as u16 as i16);
            let mut rem = WHEEL_REM.load(Ordering::SeqCst) - delta;
            let mut rows = Vec::new();
            while rem >= WHEEL_DELTA {
                rem -= WHEEL_DELTA;
                rows.push(1);
            }
            while rem <= -WHEEL_DELTA {
                rem += WHEEL_DELTA;
                rows.push(-1);
            }
            WHEEL_REM.store(rem, Ordering::SeqCst);
            WHEEL_SWALLOWED.fetch_add(1, Ordering::SeqCst);
            if !rows.is_empty() {
                event_loop::post_job(move || {
                    for r in rows {
                        event_loop::dispatch(Event::Overlay(OverlayMouse::Scroll(r)));
                    }
                });
            }
            return LRESULT(1);
        }
    }
    if code == HC_ACTION as i32
        && matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        // SAFETY: HC_ACTION 时 lparam 指向系统提供的 MSLLHOOKSTRUCT（坐标为按显示器感知的物理像素）。
        let pt = unsafe { (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt };
        let outside = PANEL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|(r, _)| {
                !(pt.x >= r.x && pt.x < r.x + r.w && pt.y >= r.y && pt.y < r.y + r.h)
            });
        if outside {
            event_loop::post_job(|| {
                event_loop::dispatch(Event::Overlay(OverlayMouse::ClickOutside))
            });
        }
    }
    // SAFETY: 原样交给下一个钩子。
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// 安装钩子并按当前修饰键状态重置判定状态（清除会话与已按下的键）。
fn install() -> bool {
    // SAFETY: 获取本模块句柄并安装全局低级键盘钩子；回调为静态函数。
    let hook = unsafe {
        GetModuleHandleW(None).ok().and_then(|m| {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(HINSTANCE(m.0)), 0).ok()
        })
    };
    // SAFETY: 只读查询修饰键的物理状态。
    let held = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0;
    let mods = Mods {
        ctrl: held(VK_CONTROL),
        alt: held(VK_MENU),
        shift: held(VK_SHIFT),
        cmd: held(VK_LWIN) || held(VK_RWIN),
    };
    STATE.with_borrow_mut(|s| *s = HookState::new(mods));
    // 重装前后可能漏掉了 Hyper 键的抬起：放开补按的修饰键，按住状态从头开始。
    hyper::reset();
    // 重装前后可能漏掉了修饰键事件：按实际按键重新判定鼠标拖动。
    feed_mods(None);
    match hook {
        Some(h) => {
            HOOK.set(h);
            true
        }
        None => false,
    }
}

/// 注入一次无操作键 0xE8 的按下与抬起，`extra` 写入 `dwExtraInfo`；返回成功注入的事件数。
pub(crate) fn send_noop(extra: usize) -> u32 {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(VK_NOOP),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: extra,
            },
        },
    };
    // SAFETY: 有效的 INPUT 数组。
    unsafe {
        SendInput(
            &[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)],
            size_of::<INPUT>() as i32,
        )
    }
}

/// 当前前台窗口及其例外规则（应用名按前台 HWND 缓存一项）；前台切换中最多等 `FG_WAIT`，仍没有前台窗口时为 `None`。
pub(crate) fn front_rule() -> Option<(HWND, Option<NoIntercept>)> {
    // SAFETY: 只读查询前台窗口。
    let mut fg = unsafe { GetForegroundWindow() };
    // 前台切换进行中（例如刚点击另一个窗口）时前台会短暂为空：最多等 FG_WAIT 让切换完成，仍为空时按无例外处理。
    let deadline = Instant::now() + FG_WAIT;
    while fg.is_invalid() && Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(1));
        // SAFETY: 同上。
        fg = unsafe { GetForegroundWindow() };
    }
    FG_WAITED.set(FG_WAIT.saturating_sub(deadline.saturating_duration_since(Instant::now())));
    if fg.is_invalid() {
        return None;
    }
    let epoch = EXCEPTIONS_EPOCH.load(Ordering::SeqCst);
    let rule = match CACHE.get() {
        Some((h, e, rule)) if h == fg.0 as usize && e == epoch => rule,
        _ => {
            let app = exe_name(real_pid(fg));
            let rule = EXCEPTIONS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|e| app_matches(&app, &e.app))
                .map(|e| e.no_intercept);
            CACHE.set(Some((fg.0 as usize, epoch, rule)));
            rule
        }
    };
    Some((fg, rule))
}

/// 触发组合出现时是否交还给前台应用：按当时的前台窗口判定例外规则，没有前台窗口时按无例外处理。
fn passthrough_now() -> bool {
    front_rule().is_some_and(|(fg, rule)| passthrough(rule, || borderless_fullscreen(fg)))
}

/// 窗口是否为无边框全屏：无边框窗口的窗口矩形即可见外框，不调用 DWM。
fn borderless_fullscreen(hwnd: HWND) -> bool {
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 只读查询窗口样式、所在显示器与最大化状态。
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return false;
        }
        window_rect(hwnd).is_some_and(|frame| {
            is_borderless_fullscreen(
                style,
                frame,
                from_rect(mi.rcMonitor),
                IsZoomed(hwnd).as_bool(),
            )
        })
    }
}

/// 把判定结果投递出去：事件交给主线程，无操作键注入交给本线程（回调返回后执行）。
/// `at_ms` 为本次按键的回调入口时刻，随会话按键一起交给主线程。返回打开会话的事件是否投递失败（主线程消息队列已满）；失败时调用方撤销钩子侧的会话。
fn deliver(msgs: Vec<HookMsg>, at_ms: u64) -> bool {
    let mut open_failed = false;
    for m in msgs {
        match m {
            HookMsg::InjectNoop => {
                // SAFETY: 投递给本线程的消息队列，回调返回后处理。
                let _ = unsafe {
                    PostThreadMessageW(GetCurrentThreadId(), WM_HK_NOOP, WPARAM(0), LPARAM(0))
                };
            }
            HookMsg::Open {
                set,
                reverse,
                at_ms,
            } => {
                IN_SESSION.store(true, Ordering::SeqCst);
                open_failed = !event_loop::post_job(move || {
                    event_loop::dispatch(Event::SwitcherOpen {
                        set,
                        reverse,
                        at_ms,
                    })
                });
            }
            HookMsg::Key { key, repeat } => {
                event_loop::post_job(move || {
                    event_loop::dispatch(Event::SessionKey { key, repeat, at_ms })
                });
            }
            HookMsg::HoldReleased => {
                event_loop::post_job(|| event_loop::dispatch(Event::HoldReleased));
            }
        }
    }
    open_failed
}

/// 测试用：计数到第 n 个相同的回调时卸载钩子并写日志。
#[cfg(debug_assertions)]
fn maybe_drop_for_test(vk: u16, down: bool) {
    let mut slot = DROP_AFTER.lock().unwrap_or_else(|e| e.into_inner());
    let Some((v, d, n)) = *slot else { return };
    if v != vk || d != down {
        return;
    }
    if n > 1 {
        *slot = Some((v, d, n - 1));
        return;
    }
    *slot = None;
    // SAFETY: 卸载本线程安装的钩子；回调返回后不再被调用。
    let _ = unsafe { UnhookWindowsHookEx(HOOK.get()) };
    // 只在测试参数触发时出现，用 info 级别以便常驻程序的日志（Info 级）记下它。
    log::info!("hook: dropped for test vk={vk} down={down}");
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 {
        // SAFETY: 原样交给下一个钩子。
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let started = Instant::now();
    FG_WAITED.set(std::time::Duration::ZERO);
    // SAFETY: HC_ACTION 时 lparam 指向系统提供的 KBDLLHOOKSTRUCT。
    let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    if kb.dwExtraInfo == HYPER_MARK {
        // Hyper 注入的按键不做任何判定；照常回报，Raw Input 会收到它们。
        rawinput::post_hook_seen(kb.vkCode as u16, down, true, kb.time, kb.dwExtraInfo);
        // SAFETY: 原样交给下一个钩子。
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let ev = KeyEvent {
        vk: kb.vkCode as u16,
        scan: kb.scanCode as u16,
        down,
        time: kb.time,
        now_ms: now_ms(),
    };
    // 鼠标拖动：按住期间按了非修饰键，说明在按快捷键或打字，放弃这次按住（先于快捷键判定）。
    if down && abandons(ev.vk) {
        hover_step(Hover::abandon);
    }
    let rec = RECORD.load(Ordering::SeqCst);
    // SAFETY: 只读按键状态。回调时系统还没记下这次按键，读到的是此前的状态。
    let was_down = unsafe { GetAsyncKeyState(i32::from(ev.vk)) } < 0;
    match hyper::filter(ev, kb.flags.0 & LLKHF_EXTENDED.0 != 0, rec != 0, was_down) {
        Filtered::Continue => {}
        Filtered::Handled => return LRESULT(1),
        Filtered::Recorded(key) => {
            finish_record(
                rec,
                Some(Shortcut {
                    mods: Mods::ALL,
                    key,
                }),
                true,
            );
            return LRESULT(1);
        }
    }
    if rec != 0 {
        // 录制期间修饰键照常放行，拖动判定照常更新：录制一结束（含从设置窗口取消）就能立即拖动。
        feed_mods(Some((ev.vk, down)));
        match STATE.with_borrow_mut(|state| record(state, ev)) {
            RecordStep::Pass => {}
            RecordStep::Swallow => return LRESULT(1),
            RecordStep::Done {
                shortcut,
                inject_noop,
            } => {
                finish_record(rec, shortcut, false);
                if inject_noop {
                    deliver(vec![HookMsg::InjectNoop], ev.now_ms);
                }
                return LRESULT(1);
            }
        }
        let injected = kb.flags.0 & LLKHF_INJECTED.0 != 0;
        rawinput::post_hook_seen(ev.vk, down, injected, ev.time, kb.dwExtraInfo);
        // SAFETY: 把事件交给下一个钩子，参数原样传递。
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let (verdict, msgs) = STATE.with_borrow_mut(|state| {
        if state.in_session() && !IN_SESSION.load(Ordering::SeqCst) {
            state.end_session();
        }
        let cfg = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
        decide(
            state,
            ev,
            &cfg,
            ENABLED.load(Ordering::SeqCst),
            passthrough_now,
        )
    });
    if deliver(msgs, ev.now_ms) {
        // 主线程收不到打开事件，也就不会结束会话：撤销钩子侧的会话，之后的按键照常放行。
        IN_SESSION.store(false, Ordering::SeqCst);
        STATE.with_borrow_mut(HookState::end_session);
    }
    // 鼠标拖动：把实际按住的修饰键交给状态机，按需安装或卸载鼠标钩子。
    feed_mods(Some((ev.vk, down)));
    if verdict == Verdict::Pass {
        let injected = kb.flags.0 & LLKHF_INJECTED.0 != 0;
        rawinput::post_hook_seen(ev.vk, down, injected, ev.time, kb.dwExtraInfo);
    }
    #[cfg(debug_assertions)]
    maybe_drop_for_test(ev.vk, down);
    let us = started.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
    CALLBACK_MAX_US.fetch_max(us, Ordering::SeqCst);
    // 慢回调日志交给主线程写，回调里不做文件 I/O。
    if us >= SLOW_CALLBACK_US {
        let (vk, waited) = (ev.vk, FG_WAITED.get().as_micros());
        event_loop::post_job(move || {
            log::warn!(
                "hook: 回调耗时 {us}us vk={vk} down={down} verdict={verdict:?} 等待前台 {waited}us"
            );
        });
    }
    if verdict == Verdict::Swallow {
        return LRESULT(1);
    }
    // SAFETY: 把事件交给下一个钩子，参数原样传递。
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// 以 `shortcut` 结束录制（`rec` 为回调开始时读到的录制标记，`hyper` 为按住 Hyper 录到的组合）：
/// 只有第一次结束录制的按键发出结果，主线程同时结束录制时以先到者为准。
fn finish_record(rec: u64, shortcut: Option<Shortcut>, hyper: bool) {
    if RECORD
        .compare_exchange(rec, 0, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let token = (rec - 1) as u32;
        event_loop::post_job(move || {
            event_loop::dispatch(Event::Recorded {
                token,
                shortcut,
                hyper,
            })
        });
    }
}

/// 向主窗口投递一条消息（主窗口不存在时丢弃）。
pub(crate) fn post_main(msg: u32, wparam: usize, lparam: isize) {
    let hwnd = event_loop::main_hwnd();
    if hwnd != 0 {
        // SAFETY: 投递值类型消息到主窗口。
        let _ = unsafe {
            PostMessageW(
                Some(HWND(hwnd as *mut _)),
                msg,
                WPARAM(wparam),
                LPARAM(lparam),
            )
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noop_and_modifier_keys_do_not_abandon() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CAPITAL, VK_F18, VK_LEFT, VK_TAB};
        // 修饰键（含自动重复与左右侧码）、⇪、屏蔽 Alt 菜单时自己注入的无操作键都不算“按了其他键”。
        for vk in [VK_LMENU, VK_MENU, VK_RCONTROL, VK_LWIN, VK_CAPITAL] {
            assert!(!abandons(vk.0), "vk={:#x}", vk.0);
        }
        assert!(!abandons(VK_NOOP));
        for vk in [0x41, VK_LEFT.0, VK_TAB.0, VK_F18.0] {
            assert!(abandons(vk), "vk={vk:#x}");
        }
    }
}
