//! Windows：按住修饰键、移动鼠标来移动 / 调整窗口（悬停模式）的主线程部分。
//!
//! 钩子线程（`hookrt`）用核心 `Hover` 判定一次按住、判定起点下的窗口，经主线程任务投递开始、跟随与结束，鼠标与键盘事件一律放行；
//! 这里按 `DRAG_APPLY_MS` 合并写入外框。写入用 `SWP_ASYNCWINDOWPOS`，目标窗口无响应时不等待。

use std::cell::RefCell;

use tabtile_core::drag::{DRAG_APPLY_MS, Drag, DragKind};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetWindowPos,
};

use super::{
    compensate, event_loop, exe_name, frame_bounds, hookrt, now_ms, process_id, window_rect,
};
use crate::Rect;

/// 拖动跟随的合并定时器（主窗口上的原生定时器 id）。
pub(crate) const DRAG_TIMER: usize = 0x204;

/// 进行中的拖动。
struct Active {
    /// 钩子线程分配的拖动编号（`hookrt::drag_point`）。
    seq: u32,
    hwnd: HWND,
    drag: Drag,
    /// 最近一次算出的外框（可能还没写入）。
    last: Rect,
    /// 上次写入的时刻（`now_ms`）。
    applied_ms: u64,
    /// 本次拖动已记过一次写入被拒（以管理员权限运行的窗口），不再重复记。
    denied: bool,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
}

/// 以起点 (x, y) 开始编号为 `seq` 的拖动 `hwnd`：读可见外框，提到前台（设不成只记日志），并立即按钩子发布的光标位置
/// 追上光标（不依赖“跟随”任务：上一次拖动未处理的跟随会占住合并标志）。窗口已不存在时放弃这次拖动，
/// 之后钩子投递的跟随与结束找不到进行中的拖动，什么也不做。
pub(crate) fn begin(hwnd: usize, kind: DragKind, x: i32, y: i32, seq: u32) {
    let hwnd = HWND(hwnd as *mut std::ffi::c_void);
    let Some(frame) = frame_bounds(hwnd) else {
        log::info!("drag: skip no-window");
        return;
    };
    // SAFETY: 把目标窗口设为前台；系统的前台限制可能使它失败，失败时照常拖动。
    if !unsafe { SetForegroundWindow(hwnd) }.as_bool() {
        log::info!("drag: 未能把目标窗口设为前台");
    }
    let name = match kind {
        DragKind::Move => "move",
        DragKind::Resize => "resize",
    };
    log::info!(
        "drag: start kind={name} app={} frame={frame:?}",
        exe_name(process_id(hwnd))
    );
    let mut drag = Drag::begin(kind, frame, x, y);
    // 只有调整大小用得到应用的最小尺寸；移动不向窗口询问，忙碌的窗口不会让起拖停顿。
    if kind == DragKind::Resize {
        let (min_w, min_h) = min_frame(hwnd);
        drag = drag.with_min(min_w, min_h);
    }
    ACTIVE.with_borrow_mut(|a| {
        *a = Some(Active {
            seq,
            hwnd,
            drag,
            last: frame,
            applied_ms: 0,
            denied: false,
        });
    });
    catch_up();
}

/// 跟随光标（钩子投递的“跟随”任务）。
pub(crate) fn follow() {
    hookrt::follow_taken();
    catch_up();
}

/// 按钩子发布的光标位置更新进行中的拖动：距上次写入不足 `DRAG_APPLY_MS` 时设定时器，到点再写最新外框。
/// 发布的编号不是这次拖动时（钩子已开始下一次拖动），什么也不做，由这次拖动的结束任务写最终外框。
fn catch_up() {
    let (seq, x, y) = hookrt::drag_point();
    ACTIVE.with_borrow_mut(|a| {
        let Some(a) = a.as_mut().filter(|a| a.seq == seq) else {
            return;
        };
        let r = a.drag.frame_at(x, y);
        if r == a.last {
            return;
        }
        a.last = r;
        let since = now_ms().saturating_sub(a.applied_ms);
        if since >= DRAG_APPLY_MS {
            apply(a);
        } else {
            event_loop::set_native_timer(DRAG_TIMER, (DRAG_APPLY_MS - since) as u32);
        }
    });
}

/// 合并定时器到点：写最新外框。
pub(crate) fn on_timer() {
    event_loop::kill_native_timer(DRAG_TIMER);
    ACTIVE.with_borrow_mut(|a| {
        if let Some(a) = a.as_mut() {
            apply(a);
        }
    });
}

/// 结束（松开或加按修饰键、放弃）：按最后的光标位置写最终外框。
pub(crate) fn end(x: i32, y: i32) {
    event_loop::kill_native_timer(DRAG_TIMER);
    if let Some(mut a) = ACTIVE.with_borrow_mut(Option::take) {
        a.last = a.drag.frame_at(x, y);
        apply(&mut a);
        log::info!("drag: end frame={:?}", a.last);
    }
}

/// 结束进行中的拖动（锁屏、策略关闭）：请钩子线程放弃这次按住，主线程立即丢弃拖动。保留已写入的外框。
pub(crate) fn abort() {
    hookrt::abandon_drag();
    discard();
}

/// 丢弃主线程上进行中的拖动（不写最终外框）；没有拖动时什么也不做。
fn discard() {
    event_loop::kill_native_timer(DRAG_TIMER);
    if ACTIVE.with_borrow_mut(Option::take).is_some() {
        log::info!("drag: aborted");
    }
}

/// 窗口声明的最小可见外框尺寸：向它询问最小跟踪尺寸（`WM_GETMINMAXINFO`，系统消息跨进程自动封送），
/// 减去窗口矩形与可见外框之差（透明边框）。无响应或查询失败时为 (0, 0)，即只用默认下限。
fn min_frame(hwnd: HWND) -> (i32, i32) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        MINMAXINFO, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETMINMAXINFO,
    };
    let mut mmi = MINMAXINFO::default();
    // SAFETY: lparam 指向本栈上的 MINMAXINFO；系统消息跨进程时由系统封送；最多等 100ms，目标无响应时立即返回。
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETMINMAXINFO,
            WPARAM(0),
            LPARAM((&raw mut mmi) as isize),
            SMTO_ABORTIFHUNG,
            100,
            None,
        )
    }
    .0 != 0;
    let (Some(wr), Some(fb), true) = (window_rect(hwnd), frame_bounds(hwnd), ok) else {
        return (0, 0);
    };
    // 窗口矩形比可见外框多出的透明边框。
    let (bw, bh) = (wr.w - fb.w, wr.h - fb.h);
    (mmi.ptMinTrackSize.x - bw, mmi.ptMinTrackSize.y - bh)
}

/// 写入 `a.last`：可见外框按当前边框换算成窗口矩形，不改变 Z 序与激活状态，不等待目标窗口处理。
fn apply(a: &mut Active) {
    a.applied_ms = now_ms();
    let (Some(wr), Some(fb)) = (window_rect(a.hwnd), frame_bounds(a.hwnd)) else {
        return;
    };
    let r = compensate(a.last, wr, fb);
    // SAFETY: 对目标窗口定位；异步写入，目标窗口无响应时不等待。
    if let Err(e) = unsafe {
        SetWindowPos(
            a.hwnd,
            None,
            r.x,
            r.y,
            r.w,
            r.h,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        )
    } && !a.denied
    {
        a.denied = true;
        log::info!("drag: denied {e}");
    }
}
