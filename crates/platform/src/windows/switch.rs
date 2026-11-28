//! Windows 切换到窗口与切换器内的窗口操作。

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, IsIconic, IsZoomed, PostMessageW, SW_MINIMIZE, SW_RESTORE,
    ShowWindow, WM_CLOSE,
};
use windows::core::BOOL;

use super::snapshot::real_pid;
use super::{Window, bring_to_front, ensure_responsive, set_maximized};
use crate::{ActionKey, ItemId, PlatformError};

/// 切到前台后等待其生效的上限：前台切换可能异步生效。
const FRONT_WAIT: Duration = Duration::from_millis(300);

/// 列表项对应的窗口句柄；Windows 没有无窗口应用项。
fn hwnd_of(item: &ItemId) -> Result<HWND, PlatformError> {
    match item {
        ItemId::Window(key) => Ok(HWND(*key as usize as *mut _)),
        ItemId::App(_) => Err(PlatformError::Unsupported(
            tabtile_core::i18n::NO_WINDOWLESS_WIN,
        )),
    }
}

/// 切换到窗口：最小化的先还原，再走切前台回退链；以前台窗口确实为目标判定成功，否则返回 `Timeout`。
/// 其他虚拟桌面上的窗口由系统随前台切换一并切换桌面。必须在主线程调用。
pub fn activate(item: &ItemId) -> Result<(), PlatformError> {
    let hwnd = hwnd_of(item)?;
    ensure_responsive(hwnd)?;
    // SAFETY: 对目标窗口的状态查询与还原。
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    bring_to_front(hwnd);
    let deadline = Instant::now() + FRONT_WAIT;
    loop {
        // SAFETY: 只读查询前台窗口。
        if unsafe { GetForegroundWindow() } == hwnd {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(PlatformError::Timeout(tabtile_core::i18n::FOREGROUND));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 进程 `pid` 的全部顶层窗口（含隐藏的、不在切换器列表里的）。
fn top_windows_of(pid: u32) -> Vec<HWND> {
    struct Search {
        pid: u32,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam 指向 top_windows_of 栈上的 Search，回调期间有效。
        let s = unsafe { &mut *(lparam.0 as *mut Search) };
        if real_pid(hwnd) == s.pid {
            s.found.push(hwnd);
        }
        BOOL(1)
    }
    let mut s = Search {
        pid,
        found: Vec::new(),
    };
    // SAFETY: 回调只在 EnumWindows 返回前被调用。
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut s as isize)) };
    s.found
}

/// 切换器内的操作：W 关闭窗口、M 在最小化与还原间切换、F 在最大化与还原间切换、Q 向该进程的全部顶层窗口发送 `WM_CLOSE`；
/// H 在 Windows 上不支持。写操作前检查窗口是否无响应。必须在主线程调用。
pub fn perform(action: ActionKey, item: &ItemId) -> Result<(), PlatformError> {
    let hwnd = hwnd_of(item)?;
    if action == ActionKey::Hide {
        return Err(PlatformError::Unsupported(tabtile_core::i18n::NO_HIDE_WIN));
    }
    ensure_responsive(hwnd)?;
    let close = |h: HWND| {
        // SAFETY: 向窗口投递关闭消息，不等待处理。
        unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) }
            .map_err(|e| PlatformError::Os(e.to_string()))
    };
    match action {
        ActionKey::Close => close(hwnd),
        ActionKey::Minimize => {
            // SAFETY: 切换目标窗口的最小化状态。
            unsafe {
                let cmd = if IsIconic(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_MINIMIZE
                };
                let _ = ShowWindow(hwnd, cmd);
            }
            Ok(())
        }
        ActionKey::Fullscreen => {
            // SAFETY: 只读查询是否最大化。
            let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
            set_maximized(&Window(hwnd), !zoomed)
        }
        ActionKey::Quit => {
            let windows = top_windows_of(real_pid(hwnd));
            if windows.is_empty() {
                return Err(PlatformError::Gone);
            }
            windows.into_iter().try_for_each(close)
        }
        ActionKey::Hide => unreachable!("已在上面处理"),
    }
}
