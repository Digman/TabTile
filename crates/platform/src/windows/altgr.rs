//! Ctrl+Alt 与 AltGr 的冲突检测（探测不改变键盘状态，覆盖死键）。

use tabtile_core::shortcut::{Key, Mods};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayoutList, ToUnicodeEx};

use super::keymap::{scancode, vk_for};

/// 按下某个组合键后键盘布局产生的输出。
#[derive(Debug, PartialEq)]
pub enum KeyOutput {
    None,
    Char(String),
    Dead,
}

/// ToUnicodeEx 的 wFlags 位 2：不改变内核键盘状态（Windows 10 1607 起）。
const NO_STATE_CHANGE: u32 = 0x4;

/// 在指定布局下按 `mods` 按下 `key` 会产生什么。Ctrl+Alt 即 AltGr（同时置右 Alt）。
pub fn output(hkl: HKL, key: Key, mods: Mods) -> KeyOutput {
    let mut state = [0u8; 256];
    let mut down = |vk: usize| state[vk] = 0x80;
    if mods.ctrl {
        down(0x11);
        down(0xA2);
    }
    if mods.alt {
        down(0x12);
        down(0xA5);
    }
    if mods.shift {
        down(0x10);
        down(0xA0);
    }
    let mut buf = [0u16; 8];
    // SAFETY: 缓冲区有效；NO_STATE_CHANGE 使探测不影响死键等键盘状态。
    let n = unsafe {
        ToUnicodeEx(
            u32::from(vk_for(key, hkl)),
            scancode(key),
            &state,
            &mut buf,
            NO_STATE_CHANGE,
            Some(hkl),
        )
    };
    match n {
        0 => KeyOutput::None,
        n if n < 0 => KeyOutput::Dead,
        n => KeyOutput::Char(String::from_utf16_lossy(&buf[..n as usize])),
    }
}

/// Ctrl+Alt(+Shift)+`key` 在用户已安装的任一键盘布局中是否会经 AltGr 产生字符或死键；冲突时返回说明。
pub fn conflict(key: Key, shift: bool) -> Option<tabtile_core::i18n::Localized<String>> {
    // SAFETY: 先取数量再取列表，缓冲区大小一致。
    let layouts: Vec<HKL> = unsafe {
        let n = GetKeyboardLayoutList(None);
        let mut v = vec![HKL::default(); n.max(0) as usize];
        let got = GetKeyboardLayoutList(Some(&mut v));
        v.truncate(got.max(0) as usize);
        v
    };
    let mods = Mods {
        ctrl: true,
        alt: true,
        shift,
        cmd: false,
    };
    layouts.into_iter().find_map(|h| {
        let lang = (h.0 as usize) & 0xFFFF;
        match output(h, key, mods) {
            KeyOutput::None => None,
            KeyOutput::Char(c) => Some(tabtile_core::i18n::Localized::render(|ui| {
                ui.altgr_char(lang, &c)
            })),
            KeyOutput::Dead => Some(tabtile_core::i18n::Localized::render(|ui| {
                ui.altgr_dead(lang)
            })),
        }
    })
}

/// 测试用：串行加载指定布局（KLID，如 "00000407"）后执行 `f`，结束时卸载测试前不存在的布局。
#[cfg(test)]
pub(crate) fn test_layouts(klids: &[&str], f: impl FnOnce(&[HKL])) {
    use std::sync::Mutex;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        KLF_NOTELLSHELL, LoadKeyboardLayoutW, UnloadKeyboardLayout,
    };
    use windows::core::HSTRING;
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: 测试中加载与卸载键盘布局。
    unsafe {
        let mut before = vec![HKL::default(); 64];
        let n = GetKeyboardLayoutList(Some(&mut before));
        before.truncate(n.max(0) as usize);
        let loaded: Vec<HKL> = klids
            .iter()
            .map(|k| {
                LoadKeyboardLayoutW(&HSTRING::from(*k), KLF_NOTELLSHELL).expect("加载键盘布局")
            })
            .collect();
        f(&loaded);
        for h in loaded.iter().filter(|h| !before.contains(h)) {
            let _ = UnloadKeyboardLayout(*h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabtile_core::shortcut::{Key, Mods};

    fn ca() -> Mods {
        Mods {
            ctrl: true,
            alt: true,
            ..Default::default()
        }
    }

    #[test]
    fn altgr_chars() {
        test_layouts(&["00000407", "0000040C", "00000415", "00000409"], |h| {
            assert_eq!(output(h[0], Key::Q, ca()), KeyOutput::Char("@".into()));
            assert_eq!(output(h[1], Key::Digit0, ca()), KeyOutput::Char("@".into()));
            assert_eq!(output(h[2], Key::A, ca()), KeyOutput::Char("ą".into()));
            assert_eq!(output(h[3], Key::A, ca()), KeyOutput::None);
        });
    }

    #[test]
    fn altgr_dead_key() {
        test_layouts(&["0000040C"], |h| {
            assert_eq!(output(h[0], Key::Digit2, ca()), KeyOutput::Dead)
        });
    }

    #[test]
    fn probe_has_no_side_effect() {
        test_layouts(&["0000040C"], |h| {
            assert_eq!(output(h[0], Key::Digit2, ca()), KeyOutput::Dead);
            assert_eq!(
                output(h[0], Key::N, Mods::default()),
                KeyOutput::Char("n".into())
            );
        });
    }
}
