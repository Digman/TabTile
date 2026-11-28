//! 把指定窗口切到前台。
//!
//! Windows 限制哪些进程可以设置前台窗口；实测托盘进程单用 `SetForegroundWindow` 常常失败，
//! 需要依次回退到 `AttachThreadInput`、注入“Alt 按下、无操作键 0xE8、Alt 抬起”、`SwitchToThisWindow`。

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SW_RESTORE,
    SetForegroundWindow, ShowWindow, SwitchToThisWindow,
};

/// 目标窗口当前是否为前台窗口。
pub fn is_front(hwnd: HWND) -> bool {
    // SAFETY: 只读查询前台窗口。
    unsafe { GetForegroundWindow() == hwnd }
}

/// 注入 Alt 按下、无操作键 0xE8 按下抬起、Alt 抬起，以解除前台锁。
/// 中间不夹无操作键时，Alt 抬起会让前台窗口进入菜单模式。
fn tap_alt() {
    let key = |vk, flags| INPUT {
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
    let noop = VIRTUAL_KEY(0xE8);
    let seq = [
        key(VK_MENU, KEYBD_EVENT_FLAGS(0)),
        key(noop, KEYBD_EVENT_FLAGS(0)),
        key(noop, KEYEVENTF_KEYUP),
        key(VK_MENU, KEYEVENTF_KEYUP),
    ];
    // SAFETY: 有效的 INPUT 数组。
    unsafe { SendInput(&seq, size_of::<INPUT>() as i32) };
}

/// 依次尝试几种方法把窗口切到前台；以最终 `GetForegroundWindow() == hwnd` 为准，成功返回 true。
pub fn bring_to_front(target: HWND) -> bool {
    bring_to_front_if(target, || true)
}

/// 同 `bring_to_front`，但在每一次写入（恢复窗口、设前台、挂输入队列、置顶、注入按键、`SwitchToThisWindow`）之前调用
/// `still`：返回 false 时立即停止，不再写入、不再注入按键；已挂上的输入队列照常解除。
/// 悬停聚焦在后台线程用它，期间关闭、暂停或用户切换了窗口就放弃。
pub fn bring_to_front_if(target: HWND, still: impl Fn() -> bool) -> bool {
    if !still() {
        return false;
    }
    // SAFETY: 以下均为对目标窗口与线程输入状态的标准调用，失败只影响本次切换。
    unsafe {
        if IsIconic(target).as_bool() {
            let _ = ShowWindow(target, SW_RESTORE);
            if !still() {
                return false;
            }
        }
        if SetForegroundWindow(target).as_bool() && is_front(target) {
            return true;
        }
        if !still() {
            return false;
        }
        let own = GetCurrentThreadId();
        let fg_thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        if fg_thread != 0 && fg_thread != own && AttachThreadInput(own, fg_thread, true).as_bool() {
            let mut go = still();
            if go {
                let _ = BringWindowToTop(target);
                go = still();
            }
            if go {
                let _ = SetForegroundWindow(target);
            }
            // 挂上了就要解除，中途放弃也一样。
            let _ = AttachThreadInput(own, fg_thread, false);
            if !go {
                return false;
            }
            if is_front(target) {
                return true;
            }
        }
        // 挂输入队列成功、失败或没有挂，注入按键之前都再核对一次。
        if !still() {
            return false;
        }
        tap_alt();
        if !still() {
            return false;
        }
        if SetForegroundWindow(target).as_bool() && is_front(target) {
            return true;
        }
        if !still() {
            return false;
        }
        SwitchToThisWindow(target, true);
    }
    is_front(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// 一开始就判为已作废时立即停止：只问一次，不做任何切换。
    #[test]
    fn cancelled_before_first_step_stops() {
        let asked = Cell::new(0);
        let ok = bring_to_front_if(HWND(std::ptr::null_mut()), || {
            asked.set(asked.get() + 1);
            false
        });
        assert!(!ok);
        assert_eq!(asked.get(), 1);
    }
}
