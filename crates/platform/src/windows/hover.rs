//! Windows：鼠标悬停聚焦（鼠标停在哪个窗口上，就把它提到最前面并获得焦点）。
//!
//! - 鼠标移动：主窗口注册 Raw Input 鼠标（后台也接收），只读光标位置交给核心 `Pacer`。不装低级鼠标钩子：
//!   Raw Input 不在系统的输入钩子链上，TabTile 卡住时不会拖慢鼠标。
//! - 计时：主窗口的原生定时器 `HOVER_TIMER`，按 `Pacer` 给的时刻设一次。
//! - 检查：读修饰键、鼠标键、显示器、切换器与拖动状态、前台线程的菜单状态；光标下的窗口用 `WindowFromPoint` 取根窗口，
//!   只用不向其他进程发消息的查询，按切换器的可切换规则筛选。
//! - 切换：在临时线程里调用 `activate::bring_to_front`（含前台锁的回退；回退会挂到前台线程的输入队列，放在主线程外，
//!   前台窗口无响应时不切换）。同一时刻只有一次切换。
//! - 按着鼠标键时的移动只更新位置基准；按下、松开鼠标键或用其他方式切换了窗口时，作废待做的检查。

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, Once};

use tabtile_core::hover_focus::{
    Moment, OwnRaise, Pacer, PauseKey, Skip, Spot, display_at, pre_check, spot_check,
};
use tabtile_core::shortcut::Mods;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU,
    VK_RBUTTON, VK_RWIN, VK_SHIFT, VK_XBUTTON1, VK_XBUTTON2,
};
use windows::Win32::UI::Input::{
    RAWINPUTDEVICE, RIDEV_INPUTSINK, RIDEV_REMOVE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GA_ROOTOWNER, GUI_INMENUMODE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, GUITHREADINFO,
    GetAncestor, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetShellWindow,
    GetWindowThreadProcessId, IsHungAppWindow, WindowFromPoint,
};

use super::activate::bring_to_front_if;
use super::snapshot::{flags_of, real_pid, title_of};
use super::switchable::{WindowFlags, is_switchable};
use super::{class_name, event_loop, exe_name, frame_bounds, hookrt, now_ms, process_id};
use crate::{HoverFocusSettings, Rect};

/// 悬停聚焦计时用的原生定时器 id（主窗口上，避开平台其他定时器）。
pub(crate) const HOVER_TIMER: usize = 0x205;

/// 作废代号：策略变化、用户用其他方式切换了窗口时加一。切换线程在每一步写入之前核对，变了就不再切换。
static EPOCH: AtomicU64 = AtomicU64::new(0);
/// 最近一次悬停切换的目标根窗口；切换线程写，主线程据此认出悬停自己引起的前台变化（只认一次）。
static RAISED: Mutex<OwnRaise> = Mutex::new(OwnRaise::new());

thread_local! {
    /// 当前策略；未启用时为 `None`。
    static POLICY: RefCell<Option<HoverFocusSettings>> = const { RefCell::new(None) };
    static PACER: RefCell<Option<Pacer>> = const { RefCell::new(None) };
}

/// 设置策略（主线程）；`None` 为不启用。与当前相同时什么也不做，不打断进行中的计时。
/// 启用时注册 Raw Input 鼠标，关闭时注销并取消定时器；键盘的 Raw Input 注册不受影响。
pub(crate) fn set_policy(policy: Option<HoverFocusSettings>) {
    if POLICY.with_borrow(|p| *p == policy) {
        return;
    }
    let was = POLICY.with_borrow(Option::is_some);
    let on = policy.is_some();
    PACER.with_borrow_mut(|p| {
        *p = policy
            .as_ref()
            .map(|s| Pacer::new(s.require_stop, s.delay_ms));
    });
    POLICY.with_borrow_mut(|p| *p = policy);
    EPOCH.fetch_add(1, Ordering::SeqCst);
    event_loop::kill_native_timer(HOVER_TIMER);
    if on != was {
        register_mouse(on);
    }
}

/// 在主窗口注册（`on`）或注销 Raw Input 鼠标输入。
fn register_mouse(on: bool) {
    let dev = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on {
            HWND(event_loop::main_hwnd() as *mut _)
        } else {
            HWND(std::ptr::null_mut())
        },
    };
    // SAFETY: 设备数组有效；注册时目标为本进程的主窗口，注销时目标为空（系统要求）。
    let r = unsafe { RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32) };
    if let Err(e) = r {
        log::warn!(
            "hover: Raw Input 鼠标{}失败：{e}",
            if on { "注册" } else { "注销" }
        );
    }
}

/// 主线程收到一条 Raw Input 鼠标输入（`button_flags` 为它的 `usButtonFlags`）：是移动时读当前光标位置交给 `Pacer`，
/// 需要时设定时器。
pub(crate) fn on_mouse_input(button_flags: u16) {
    if !is_motion(button_flags) {
        // 按下或松开鼠标键：拖动、点击期间排下的检查作废，松手后鼠标不动就不切换。
        PACER.with_borrow_mut(|p| {
            if let Some(p) = p.as_mut() {
                p.cancel();
            }
        });
        return;
    }
    let mut pt = POINT::default();
    // SAFETY: pt 为有效的输出结构。
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }
    if button_held() {
        PACER.with_borrow_mut(|p| {
            if let Some(p) = p.as_mut() {
                p.track(pt.x, pt.y);
            }
        });
        return;
    }
    if let Some(due) =
        PACER.with_borrow_mut(|p| p.as_mut().and_then(|p| p.moved(pt.x, pt.y, now_ms())))
    {
        set_timer(due);
    }
}

/// 前台窗口变成 `hwnd`（主线程）。悬停自己刚切过去的不算；其余视为用户用其他方式切换了窗口：
/// 作废待做的检查和已派出、还没写入的切换。
pub(crate) fn on_focus_changed(hwnd: HWND) {
    // SAFETY: 只读查询根窗口。
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if RAISED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(root.0 as usize as u64, now_ms())
    {
        return;
    }
    PACER.with_borrow_mut(|p| {
        if let Some(p) = p.as_mut() {
            p.cancel();
        }
    });
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// 是否按着任一鼠标键（物理状态）。
fn button_held() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        // SAFETY: 只读查询按键的物理状态。
        .any(|vk| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0)
}

/// 一条 Raw Input 鼠标输入是否算移动：带按键或滚轮变化（`usButtonFlags` 不为 0）的不算。
/// 处理输入时读到的光标位置可能还停在上一条移动之前，松开鼠标键那条输入若算作移动，会被当成一次新的移动而切换窗口。
fn is_motion(button_flags: u16) -> bool {
    button_flags == 0
}

/// 把定时器设到 `due`（`now_ms` 时钟）。
fn set_timer(due: u64) {
    let ms = due.saturating_sub(now_ms()).max(1) as u32;
    event_loop::set_native_timer(HOVER_TIMER, ms);
}

/// 定时器到点（主线程）：`SetTimer` 是周期定时器，先取消；再按 `Pacer` 的结果重设和/或检查。
pub(crate) fn on_timer() {
    event_loop::kill_native_timer(HOVER_TIMER);
    let Some(wake) = PACER.with_borrow_mut(|p| p.as_mut().map(|p| p.fired(now_ms()))) else {
        return;
    };
    if let Some(next) = wake.next_ms {
        set_timer(next);
    }
    if wake.check {
        check();
    }
}

/// 检查一次：读此刻的事实，条件都满足时把光标下的窗口切到前台。
fn check() {
    let Some(settings) = POLICY.with_borrow(Clone::clone) else {
        return;
    };
    let mut pt = POINT::default();
    // SAFETY: pt 为有效的输出结构。
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }
    let displays = super::displays();
    // SAFETY: 只读查询按键的物理状态。
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0;
    let moment = Moment {
        displays: displays.len(),
        held: Mods {
            ctrl: down(VK_CONTROL),
            alt: down(VK_MENU),
            shift: down(VK_SHIFT),
            cmd: down(VK_LWIN) || down(VK_RWIN),
        },
        button_held: button_held(),
        switcher_open: hookrt::in_session(),
        drag_engaged: hookrt::drag_engaged(),
        menu_open: menu_open(),
        by_activation: false,
    };
    if let Err(skip) = pre_check(&settings, &moment) {
        log_skip(skip);
        return;
    }
    let target = target_at(pt);
    // SAFETY: 只读查询前台窗口与其根窗口。
    let fg = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    let focused_frame = if fg.is_invalid() {
        None
    } else {
        frame_bounds(fg)
    };
    let spot = target.map(|(root, frame)| Spot {
        app: exe_name(real_pid(root)),
        frame,
        is_focused: root == fg,
        focused_frame,
        cursor_display: display_at(&displays, pt.x, pt.y),
        focused_display: focused_frame.and_then(|f| {
            let (cx, cy) = f.center();
            display_at(&displays, cx, cy)
        }),
    });
    match (spot_check(&settings, spot.as_ref()), target, spot) {
        (Ok(()), Some((root, _)), Some(spot)) => raise(root, spot.app, settings.pause_key),
        (Err(skip), _, _) => log_skip(skip),
        _ => {}
    }
}

/// 记一行不切换的原因：常见的“已是焦点”“不是窗口”“同一显示器”“忽略”“会压住焦点窗口”只记 debug，其余记 info。
fn log_skip(skip: Skip) {
    match skip {
        Skip::Focused | Skip::NotWindow | Skip::SameDisplay | Skip::Ignored | Skip::Covers => {
            log::debug!("hover: skip {}", skip.as_str());
        }
        _ => log::info!("hover: skip {}", skip.as_str()),
    }
}

/// 交给切换线程的一次切换。
struct RaiseJob {
    /// 目标根窗口句柄。
    raw: usize,
    app: String,
    /// 派出时的作废代号。
    epoch: u64,
    pause_key: PauseKey,
}

/// 待做的切换：只留最新的一个，切换线程取走后执行；新的到来时替换还没开始的旧的。
static PENDING: Mutex<Option<RaiseJob>> = Mutex::new(None);
/// 有新的待做切换时唤醒切换线程。
static WAKE: Condvar = Condvar::new();

/// 把切换交给专用的切换线程（首次调用时启动它）：同一时刻只有一个切换在进行；进行中又选出的目标只保留最新的一个，
/// 光标经过的旧目标不会在之后补切。
fn raise(root: HWND, app: String, pause_key: PauseKey) {
    static WORKER: Once = Once::new();
    WORKER.call_once(|| {
        std::thread::spawn(|| {
            loop {
                let job = {
                    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(job) = pending.take() {
                            break job;
                        }
                        pending = WAKE.wait(pending).unwrap_or_else(|e| e.into_inner());
                    }
                };
                run_raise(&job);
            }
        });
    });
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(RaiseJob {
        raw: root.0 as usize,
        app,
        epoch: EPOCH.load(Ordering::SeqCst),
        pause_key,
    });
    WAKE.notify_one();
}

/// 在切换线程上执行一次切换。开始时与切到前台的每一次写入之前都核对：作废代号仍是派出时的（期间没有关闭、改策略或
/// 用户切换窗口），光标仍在目标上，目标与前台窗口都有响应，没有按着暂停键或鼠标键，切换器没打开、没在拖动窗口、
/// 前台没有打开的菜单；任一不满足就放弃。失败时顺带记下目标是否以管理员身份运行。
fn run_raise(job: &RaiseJob) {
    let root = HWND(job.raw as *mut _);
    let still = || {
        let mut pt = POINT::default();
        // SAFETY: 只读查询光标位置、光标处的根窗口、前台窗口及目标与前台窗口是否无响应。
        let (under, fg_hung, target_hung) = unsafe {
            let under = if GetCursorPos(&mut pt).is_ok() {
                GetAncestor(WindowFromPoint(pt), GA_ROOT)
            } else {
                HWND::default()
            };
            (
                under,
                IsHungAppWindow(GetForegroundWindow()).as_bool(),
                IsHungAppWindow(root).as_bool(),
            )
        };
        EPOCH.load(Ordering::SeqCst) == job.epoch
            && under == root
            && !fg_hung
            && !target_hung
            && !held_now(job.pause_key)
            && !hookrt::in_session()
            && !hookrt::drag_engaged()
            && !menu_open()
    };
    if !still() {
        log::info!("hover: skip cancelled");
        return;
    }
    RAISED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .note(job.raw as u64, now_ms());
    if bring_to_front_if(root, still) {
        log::info!("hover: raise {}", job.app);
    } else {
        RAISED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let elevated = hookrt::elevated(real_pid(root));
        log::info!("hover: raise failed {} elevated={elevated}", job.app);
    }
}

/// 此刻是否按着暂停键或任一鼠标键（物理状态，任意线程可读）。
fn held_now(pause_key: PauseKey) -> bool {
    // SAFETY: 只读查询按键的物理状态。
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0;
    let paused = match pause_key {
        PauseKey::Ctrl => down(VK_CONTROL),
        PauseKey::Alt => down(VK_MENU),
        PauseKey::Off => false,
    };
    paused || button_held()
}

/// 前台窗口的线程是否正处于菜单或右键菜单中。
fn menu_open() -> bool {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 只读查询前台窗口所属线程的界面状态；info 的 cbSize 已设置。
    unsafe {
        let tid = GetWindowThreadProcessId(GetForegroundWindow(), None);
        GetGUIThreadInfo(tid, &mut info).is_ok()
            && (info.flags & (GUI_INMENUMODE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE)).0 != 0
    }
}

/// 光标处的普通应用窗口（根窗口）与它的可见外框；桌面、任务栏、菜单、本进程、无响应、被系统隐藏、
/// 不可切换（对话框按它的根所有者判断）的窗口为 None。只用不向其他进程发消息的查询。
fn target_at(pt: POINT) -> Option<(HWND, Rect)> {
    // SAFETY: 以下均为对窗口句柄的只读查询。
    let root = unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) };
    // SAFETY: 同上。
    let shell = unsafe { GetShellWindow() };
    if root.is_invalid() || root == shell || !normal_class(&class_name(root)) {
        return None;
    }
    // SAFETY: 只读查询本进程号与窗口是否无响应。
    if process_id(root) == unsafe { GetCurrentProcessId() }
        || unsafe { IsHungAppWindow(root) }.as_bool()
    {
        return None;
    }
    let (flags, cloak) = flags_of(root, &title_of(root));
    // SAFETY: 只读查询根所有者。
    let owner = unsafe { GetAncestor(root, GA_ROOTOWNER) };
    let owner_flags =
        (flags.owner_visible && owner != root).then(|| flags_of(owner, &title_of(owner)).0);
    if cloak != 0 || !hoverable(&flags, owner_flags.as_ref()) {
        return None;
    }
    frame_bounds(root).map(|f| (root, f))
}

/// 光标下的根窗口是否算普通应用窗口：本身可切换；或是由可见所有者拥有、本身不是工具窗（对话框一类）、
/// 且根所有者（`owner`）可切换。工具窗不走所有者回退。
fn hoverable(own: &WindowFlags, owner: Option<&WindowFlags>) -> bool {
    is_switchable(own)
        || (own.visible
            && own.owner_visible
            && (!own.tool || own.app_window)
            && owner.is_some_and(is_switchable))
}

/// 根窗口的类名是否可能是普通应用窗口：桌面（Progman、WorkerW）、任务栏（Shell_TrayWnd、
/// Shell_SecondaryTrayWnd）、菜单（#32768）不是。
fn normal_class(class: &str) -> bool {
    !matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "#32768"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 桌面、任务栏与菜单的根窗口类名不算普通应用窗口。
    #[test]
    fn normal_class_excludes_shell_and_menus() {
        for c in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "#32768",
        ] {
            assert!(!normal_class(c), "{c}");
        }
        assert!(normal_class("MSPaintApp"));
    }

    /// 光标下根窗口的判断：可切换的窗口算；由可见所有者拥有的对话框按根所有者判断；工具窗不走所有者回退。
    #[test]
    fn hoverable_follows_switcher_rules() {
        let normal = WindowFlags {
            visible: true,
            titled: true,
            ..Default::default()
        };
        let dialog = WindowFlags {
            owner_visible: true,
            ..normal
        };
        let tool = WindowFlags {
            tool: true,
            ..dialog
        };
        assert!(hoverable(&normal, None));
        assert!(hoverable(&dialog, Some(&normal)));
        assert!(!hoverable(&dialog, None));
        assert!(!hoverable(&dialog, Some(&tool)));
        assert!(!hoverable(&tool, Some(&normal)));
        assert!(hoverable(
            &WindowFlags {
                app_window: true,
                ..tool
            },
            Some(&normal)
        ));
    }

    /// 带按键或滚轮变化的鼠标输入不算移动。
    #[test]
    fn button_and_wheel_input_is_not_motion() {
        assert!(is_motion(0));
        assert!(!is_motion(0x0001));
        assert!(!is_motion(0x0002));
        assert!(!is_motion(0x0400));
    }
}
