//! 物理键到 Windows 扫描码（Set-1）与虚拟键码的映射。
//!
//! 方向键、功能键等不随键盘布局变化的键直接用固定虚拟键码；字母、数字、符号键按物理位置的扫描码，
//! 经当前键盘布局换算为虚拟键码（布局变化时由应用层重新注册，Review Focus 3）。

use tabtile_core::shortcut::Key;
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW};

/// 不随布局变化的键的虚拟键码；字母、数字、符号键返回 `None`。
pub fn fixed_vk(key: Key) -> Option<u16> {
    use Key::*;
    Some(match key {
        Left => 0x25,
        Up => 0x26,
        Right => 0x27,
        Down => 0x28,
        Enter => 0x0D,
        Backspace => 0x08,
        Delete => 0x2E,
        Home => 0x24,
        End => 0x23,
        PageUp => 0x21,
        PageDown => 0x22,
        Space => 0x20,
        Tab => 0x09,
        Escape => 0x1B,
        F1 => 0x70,
        F2 => 0x71,
        F3 => 0x72,
        F4 => 0x73,
        F5 => 0x74,
        F6 => 0x75,
        F7 => 0x76,
        F8 => 0x77,
        F9 => 0x78,
        F10 => 0x79,
        F11 => 0x7A,
        F12 => 0x7B,
        _ => return None,
    })
}

/// 物理键的 Set-1 扫描码（方向键等扩展键为不含 E0 前缀的部分）。
pub fn scancode(key: Key) -> u32 {
    use Key::*;
    match key {
        Q => 0x10,
        W => 0x11,
        E => 0x12,
        R => 0x13,
        T => 0x14,
        Y => 0x15,
        U => 0x16,
        I => 0x17,
        O => 0x18,
        P => 0x19,
        A => 0x1E,
        S => 0x1F,
        D => 0x20,
        F => 0x21,
        G => 0x22,
        H => 0x23,
        J => 0x24,
        K => 0x25,
        L => 0x26,
        Z => 0x2C,
        X => 0x2D,
        C => 0x2E,
        V => 0x2F,
        B => 0x30,
        N => 0x31,
        M => 0x32,
        Digit1 => 0x02,
        Digit2 => 0x03,
        Digit3 => 0x04,
        Digit4 => 0x05,
        Digit5 => 0x06,
        Digit6 => 0x07,
        Digit7 => 0x08,
        Digit8 => 0x09,
        Digit9 => 0x0A,
        Digit0 => 0x0B,
        Minus => 0x0C,
        Equal => 0x0D,
        LeftBracket => 0x1A,
        RightBracket => 0x1B,
        Semicolon => 0x27,
        Quote => 0x28,
        Grave => 0x29,
        Backslash => 0x2B,
        Comma => 0x33,
        Period => 0x34,
        Slash => 0x35,
        Space => 0x39,
        Tab => 0x0F,
        Escape => 0x01,
        Enter => 0x1C,
        Backspace => 0x0E,
        Left => 0x4B,
        Right => 0x4D,
        Up => 0x48,
        Down => 0x50,
        Home => 0x47,
        End => 0x4F,
        PageUp => 0x49,
        PageDown => 0x51,
        Delete => 0x53,
        F1 => 0x3B,
        F2 => 0x3C,
        F3 => 0x3D,
        F4 => 0x3E,
        F5 => 0x3F,
        F6 => 0x40,
        F7 => 0x41,
        F8 => 0x42,
        F9 => 0x43,
        F10 => 0x44,
        F11 => 0x57,
        F12 => 0x58,
    }
}

/// 物理键在指定键盘布局下的虚拟键码。
pub fn vk_for(key: Key, hkl: HKL) -> u16 {
    // SAFETY: 只读查询键盘布局的映射。
    fixed_vk(key).unwrap_or_else(|| unsafe {
        MapVirtualKeyExW(scancode(key), MAPVK_VSC_TO_VK_EX, Some(hkl))
    } as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::altgr::test_layouts;
    use tabtile_core::shortcut::Key;

    #[test]
    fn fixed_vks() {
        assert_eq!(fixed_vk(Key::Left), Some(0x25));
        assert_eq!(fixed_vk(Key::Enter), Some(0x0D));
        assert_eq!(fixed_vk(Key::A), None);
    }

    #[test]
    fn vk_for_follows_layout() {
        test_layouts(&["00000409", "0000040C"], |h| {
            assert_eq!(vk_for(Key::Q, h[0]), 0x51);
            assert_eq!(vk_for(Key::Q, h[1]), 0x41);
        });
    }
}
