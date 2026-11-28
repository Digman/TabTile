//! 无边框全屏的判定、退出全屏的证据，以及发送按键前等待修饰键松开。
//!
//! 两个概念要分开：“退出应用的全屏模式”以窗口边框恢复（`chrome_restored`）为证据；
//! 直接改窗口矩形只能证明定位成功，不能证明退出了全屏。

use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::{WS_CAPTION, WS_THICKFRAME};

use crate::Rect;

/// 可能处于无边框全屏的候选判据：未最大化、可见外框等于整块显示器、没有标题栏和可调边框。
/// 只是候选，不能证明应用处于或已退出全屏模式。
pub fn is_borderless_fullscreen(style: u32, frame: Rect, monitor: Rect, zoomed: bool) -> bool {
    !zoomed && frame == monitor && style & (WS_CAPTION.0 | WS_THICKFRAME.0) == 0
}

/// 应用已恢复窗口边框（含标题栏或可调边框），作为“退出全屏模式”的独立证据。
pub fn chrome_restored(style: u32) -> bool {
    style & (WS_CAPTION.0 | WS_THICKFRAME.0) != 0
}

/// 已验证可用 F11 退出全屏模式的（进程名, 窗口类），逐个实测过。
/// 只按配对收录，不按窗口类推广到其他进程。
pub const F11_EXIT: [(&str, &str); 2] = [
    ("msedge.exe", "Chrome_WidgetWin_1"),
    ("windowsterminal.exe", "CASCADIA_HOSTING_WINDOW_CLASS"),
];

/// 发送一次 F11（按下与抬起），返回成功注入的事件数。
pub(crate) fn send_f11() -> u32 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
        VK_F11,
    };
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_F11,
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
            size_of::<INPUT>() as i32,
        )
    }
}

/// 左右 Shift、Ctrl、Alt、Win 的虚拟键码。
const MODIFIERS: [u16; 8] = [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0x5B, 0x5C];

/// 等待全部修饰键松开：每 `poll_ms` 检查一次，全部松开返回 true；超过 `timeout_ms` 返回 false。
/// 经热键触发时用户往往还按着修饰键，此时注入的按键会带上这些修饰键。
pub fn wait_released(is_down: impl Fn(u16) -> bool, timeout_ms: u64, poll_ms: u64) -> bool {
    let started = Instant::now();
    loop {
        if !MODIFIERS.iter().any(|&vk| is_down(vk)) {
            return true;
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(poll_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rect;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{
        WS_CAPTION, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
    };

    const MON: Rect = Rect {
        x: 0,
        y: 0,
        w: 2560,
        h: 1440,
    };

    #[test]
    fn detects_borderless_candidate() {
        let popup = (WS_POPUP | WS_VISIBLE).0;
        assert!(is_borderless_fullscreen(popup, MON, MON, false));
        assert!(!is_borderless_fullscreen(
            popup | WS_CAPTION.0,
            MON,
            MON,
            false
        ));
        assert!(!is_borderless_fullscreen(
            popup,
            Rect { h: 1392, ..MON },
            MON,
            false
        ));
        assert!(!is_borderless_fullscreen(popup, MON, MON, true));
    }

    #[test]
    fn chrome_restored_needs_frame_styles() {
        assert!(!chrome_restored(WS_POPUP.0));
        assert!(chrome_restored(WS_OVERLAPPEDWINDOW.0));
    }

    #[test]
    fn wait_released_returns_when_all_up() {
        assert!(wait_released(|_| false, 1000, 20));
    }

    #[test]
    fn wait_released_times_out_when_held() {
        let started = Instant::now();
        assert!(!wait_released(|vk| vk == 0xA2, 100, 20));
        assert!(started.elapsed() >= Duration::from_millis(100));
    }
}
