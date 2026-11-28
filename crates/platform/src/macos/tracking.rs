//! macOS 会话期间的窗口变化跟踪：为快照涉及的进程建 AXObserver，加上 NSWorkspace 的应用通知，
//! 合并为每 50ms 至多一次 `Event::WindowsChanged`。只在会话期间订阅。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};

use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{CFRetained, CFRunLoop, CFString, kCFRunLoopDefaultMode};

use super::{event_loop, mainq};
use crate::Event;

/// 合并窗口变化的间隔。
pub(crate) const COALESCE_MS: u32 = 50;
/// 注册通知时对应用元素设的消息超时：无响应的应用不拖住主线程。
const REGISTER_TIMEOUT_SECS: f32 = 0.1;
/// 在应用元素上订阅的通知（对应用内所有元素生效）。
const NOTIFICATIONS: [&str; 6] = [
    "AXWindowCreated",
    "AXUIElementDestroyed",
    "AXWindowMoved",
    "AXTitleChanged",
    "AXWindowMiniaturized",
    "AXWindowDeminiaturized",
];

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
    static OBSERVERS: RefCell<HashMap<i32, CFRetained<AXObserver>>> = RefCell::new(HashMap::new());
    /// 正在后台注册观察者的进程。
    static INFLIGHT: RefCell<HashSet<i32>> = RefCell::new(HashSet::new());
}

/// AXObserver 回调（在主运行循环上调用）：任一已订阅的窗口通知到达即记一次变化；参数由系统提供，回调内不保留。
unsafe extern "C-unwind" fn on_ax_note(
    _obs: NonNull<AXObserver>,
    _element: NonNull<AXUIElement>,
    _note: NonNull<CFString>,
    _refcon: *mut c_void,
) {
    note_change();
}

/// 后台线程建好、交给主线程的观察者。
struct SendObserver(CFRetained<AXObserver>);

// SAFETY: CF 对象的引用计数线程安全；观察者在后台线程创建并注册通知后只移交给主线程，此后只在主线程使用。
unsafe impl Send for SendObserver {}

/// 开始或补充跟踪：为尚未订阅、也不在注册中的进程建观察者。由 `Control::track_changes` 调用。
///
/// 注册通知要向目标应用发消息，无响应的应用会让每个通知都等到超时，所以注册放在后台线程，
/// 主线程（打开切换器的路径）不做跨进程调用；注册好后经主队列交回主线程加入运行循环。
pub(crate) fn start_change_tracking(pids: &[i32]) {
    ACTIVE.set(true);
    let todo: Vec<i32> = OBSERVERS.with_borrow(|map| {
        INFLIGHT.with_borrow_mut(|inflight| {
            pids.iter()
                .copied()
                .filter(|p| !map.contains_key(p) && inflight.insert(*p))
                .collect()
        })
    });
    if todo.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        for pid in todo {
            let observer = register(pid).map(SendObserver);
            mainq::run(move || adopt(pid, observer));
        }
    });
}

/// 在调用线程上为 `pid` 建观察者并在应用元素上注册通知；第一个通知就超时（应用无响应）时放弃，返回 None，下次会话再试。
fn register(pid: i32) -> Option<CFRetained<AXObserver>> {
    let mut raw: *mut AXObserver = null_mut();
    // SAFETY: 回调为静态函数，输出指针有效。
    if unsafe { AXObserver::create(pid, Some(on_ax_note), NonNull::from(&mut raw)) }
        != AXError::Success
    {
        return None;
    }
    // SAFETY: 创建成功时 raw 为 +1 引用。
    let observer = NonNull::new(raw).map(|p| unsafe { CFRetained::from_raw(p) })?;
    // SAFETY: 应用元素与通知名有效；先设超时，再逐个注册；不需要 refcon。
    unsafe {
        let app = AXUIElement::new_application(pid);
        let _ = app.set_messaging_timeout(REGISTER_TIMEOUT_SECS);
        for (i, name) in NOTIFICATIONS.iter().enumerate() {
            let err = observer.add_notification(&app, &CFString::from_str(name), null_mut());
            if i == 0 && err == AXError::CannotComplete {
                return None;
            }
        }
    }
    Some(observer)
}

/// 主线程收下后台注册好的观察者：会话已结束或该进程已有观察者时丢弃，否则加入主运行循环。
fn adopt(pid: i32, observer: Option<SendObserver>) {
    INFLIGHT.with_borrow_mut(|inflight| inflight.remove(&pid));
    let Some(SendObserver(observer)) = observer else {
        return;
    };
    let Some(main) = CFRunLoop::main() else {
        return;
    };
    if !ACTIVE.get() {
        return;
    }
    OBSERVERS.with_borrow_mut(|map| {
        if map.contains_key(&pid) {
            return;
        }
        // SAFETY: kCFRunLoopDefaultMode 是系统常量；运行循环源属于该观察者。
        unsafe { main.add_source(Some(&*observer.run_loop_source()), kCFRunLoopDefaultMode) };
        map.insert(pid, observer);
    });
}

/// 停止跟踪：移除全部观察者与待发的合并定时器。由 `Control::end_session` 调用。
pub(crate) fn stop_change_tracking() {
    ACTIVE.set(false);
    PENDING.set(false);
    event_loop::cancel_changes_timer();
    let Some(main) = CFRunLoop::main() else {
        return;
    };
    // SAFETY: kCFRunLoopDefaultMode 是系统常量。
    let mode = unsafe { kCFRunLoopDefaultMode };
    OBSERVERS.with_borrow_mut(|map| {
        for (_, o) in map.drain() {
            // SAFETY: 取回该观察者自己的运行循环源。
            main.remove_source(Some(&*unsafe { o.run_loop_source() }), mode);
        }
    });
}

/// 应用退出：移除它的观察者。
pub(crate) fn forget_pid(pid: i32) {
    let Some(o) = OBSERVERS.with_borrow_mut(|map| map.remove(&pid)) else {
        return;
    };
    if let Some(main) = CFRunLoop::main() {
        // SAFETY: 系统常量与该观察者自己的运行循环源。
        unsafe { main.remove_source(Some(&*o.run_loop_source()), kCFRunLoopDefaultMode) };
    }
}

/// 有窗口变化：会话中且没有待发的合并时，50ms 后发出一次 `WindowsChanged`。
pub(crate) fn note_change() {
    if !ACTIVE.get() || PENDING.get() {
        return;
    }
    PENDING.set(true);
    event_loop::schedule_changes_timer(COALESCE_MS);
}

/// 合并定时器到点。
pub(crate) fn changes_due() {
    PENDING.set(false);
    if ACTIVE.get() {
        event_loop::dispatch(Event::WindowsChanged);
    }
}
