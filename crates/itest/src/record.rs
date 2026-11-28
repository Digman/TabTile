//! `record-smoke` 子命令：平台层快捷键录制。普通组合、被系统截获的切换组合（macOS ⌘Tab、Windows Alt+Tab）、
//! Esc 取消、结束后不再抓取、新的录制作废旧 token；macOS 另核对录制前后系统 ⌘Tab 两个方向的开关保持原值。

use std::time::Duration;

use crate::harness::{self, on_main};
use crate::{Cases, out};

/// 一次注入的按键：先按下全部修饰键，再按下抬起主键，最后抬起修饰键。
#[derive(Clone, Copy)]
pub(crate) enum Mod {
    Ctrl,
    Alt,
    Shift,
    Cmd,
}

#[cfg(target_os = "macos")]
mod inject {
    use std::time::Duration;

    use objc2_core_graphics::{
        CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    };

    use super::Mod;

    pub const K: u16 = 0x28;
    pub const TAB: u16 = 0x30;
    pub const ESC: u16 = 0x35;

    fn code(m: Mod) -> (u16, CGEventFlags) {
        match m {
            Mod::Ctrl => (0x3B, CGEventFlags::MaskControl),
            Mod::Alt => (0x3A, CGEventFlags::MaskAlternate),
            Mod::Shift => (0x38, CGEventFlags::MaskShift),
            Mod::Cmd => (0x37, CGEventFlags::MaskCommand),
        }
    }

    fn post(key: u16, down: bool, flags: CGEventFlags) {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        if let Some(e) = CGEvent::new_keyboard_event(source.as_deref(), key, down) {
            CGEvent::set_flags(Some(&e), flags);
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
        }
        std::thread::sleep(Duration::from_millis(30));
    }

    /// 一组修饰键对应的事件标志（鼠标拖动用例给鼠标事件带上修饰键）。
    pub(crate) fn flags(mods: &[Mod]) -> CGEventFlags {
        mods.iter()
            .fold(CGEventFlags::empty(), |f, m| f | code(*m).1)
    }

    /// 只按下（`down` 为真）或只松开这组修饰键、不按主键：鼠标拖动用例在按住修饰键期间注入鼠标事件。
    pub(crate) fn hold(mods: &[Mod], down: bool) {
        if down {
            let mut flags = CGEventFlags::empty();
            for m in mods {
                let (c, f) = code(*m);
                flags |= f;
                post(c, true, flags);
            }
        } else {
            let mut flags = self::flags(mods);
            for m in mods.iter().rev() {
                let (c, f) = code(*m);
                flags &= !f;
                post(c, false, flags);
            }
        }
    }

    /// 在 `base` 一直按住的前提下按下或松开 `mods`：每个事件的修饰键标志都带上 `base`，
    /// 与真实键盘一致（只松开其中一个修饰键时，系统看到的仍按住其余的）。
    pub(crate) fn hold_over(base: &[Mod], mods: &[Mod], down: bool) {
        let mut flags = self::flags(base);
        if down {
            for m in mods {
                let (c, f) = code(*m);
                flags |= f;
                post(c, true, flags);
            }
        } else {
            flags |= self::flags(mods);
            for m in mods.iter().rev() {
                let (c, f) = code(*m);
                flags &= !f;
                post(c, false, flags);
            }
        }
    }

    pub(crate) fn chord(mods: &[Mod], key: Option<u16>) {
        let mut flags = CGEventFlags::empty();
        for m in mods {
            let (c, f) = code(*m);
            flags |= f;
            post(c, true, flags);
        }
        if let Some(k) = key {
            post(k, true, flags);
            post(k, false, flags);
        }
        for m in mods.iter().rev() {
            let (c, f) = code(*m);
            flags &= !f;
            post(c, false, flags);
        }
    }

    /// 前台应用的进程号。
    pub fn front() -> i32 {
        objc2_app_kit::NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map_or(0, |a| a.processIdentifier())
    }
}

#[cfg(windows)]
mod inject {
    use super::Mod;

    pub const K: u16 = 0x4B;
    pub const TAB: u16 = 0x09;
    pub const ESC: u16 = 0x1B;

    fn vk(m: Mod) -> u16 {
        match m {
            Mod::Ctrl => 0xA2,
            Mod::Alt => 0xA4,
            Mod::Shift => 0xA0,
            Mod::Cmd => 0x5B,
        }
    }

    /// 只按下（`down` 为真）或只松开这组修饰键、不按主键：鼠标拖动用例在按住修饰键期间注入鼠标事件。
    pub(crate) fn hold(mods: &[Mod], down: bool) {
        let seq: Vec<(u16, bool)> = if down {
            mods.iter().map(|m| (vk(*m), true)).collect()
        } else {
            mods.iter().rev().map(|m| (vk(*m), false)).collect()
        };
        crate::win_switcher::keys(&seq);
        std::thread::sleep(std::time::Duration::from_millis(40));
    }

    /// 在 `base` 一直按住的前提下按下或松开 `mods`。Windows 按物理按键状态判定，与只按放 `mods` 相同。
    pub(crate) fn hold_over(_base: &[Mod], mods: &[Mod], down: bool) {
        hold(mods, down);
    }

    pub(crate) fn chord(mods: &[Mod], key: Option<u16>) {
        let mut seq: Vec<(u16, bool)> = mods.iter().map(|m| (vk(*m), true)).collect();
        if let Some(k) = key {
            seq.extend([(k, true), (k, false)]);
        }
        seq.extend(mods.iter().rev().map(|m| (vk(*m), false)));
        crate::win_switcher::keys(&seq);
        std::thread::sleep(std::time::Duration::from_millis(40));
    }

    /// 前台窗口句柄。
    pub fn front() -> isize {
        // SAFETY: 只读查询。
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize
    }
}

#[cfg(target_os = "macos")]
pub(crate) use inject::flags;
use inject::{ESC, K, TAB, front};
pub(crate) use inject::{chord, hold, hold_over};

/// 系统切换组合：macOS ⌘Tab，Windows Alt+Tab。
#[cfg(target_os = "macos")]
const SWITCH_MOD: Mod = Mod::Cmd;
#[cfg(windows)]
const SWITCH_MOD: Mod = Mod::Alt;

/// 开始一次录制。
fn begin(token: u32) -> bool {
    on_main(move |ctl| ctl.begin_recording(token)).is_ok()
}

/// 等待 `token` 的录制结果，返回事件文本。
fn result(from: usize, token: u32) -> Option<String> {
    let pat = format!("Recorded {{ token: {token},");
    harness::wait_event(from, &pat, Duration::from_secs(2))?;
    harness::events_since(from)
        .into_iter()
        .find(|e| e.contains(&pat))
}

pub fn record_smoke() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        let ctrl_alt = "mods: Mods { ctrl: true, alt: true, shift: false, cmd: false }";

        let from = harness::mark();
        let ok = begin(1);
        chord(&[Mod::Ctrl, Mod::Alt], Some(K));
        let got = result(from, 1);
        c.check(
            "record-plain",
            ok && got
                .as_deref()
                .is_some_and(|e| e.contains(ctrl_alt) && e.contains("key: K")),
            format!("{got:?}"),
        );

        let before = front();
        let from = harness::mark();
        let ok = begin(2);
        chord(&[SWITCH_MOD], Some(TAB));
        let got = result(from, 2);
        std::thread::sleep(Duration::from_secs(1));
        let after = front();
        c.check(
            "record-system-switch",
            ok && got.as_deref().is_some_and(|e| e.contains("key: Tab")),
            format!("{got:?}"),
        );
        c.check(
            "record-no-system-switcher",
            before == after,
            format!("front {before} -> {after}"),
        );

        let from = harness::mark();
        let ok = begin(3);
        chord(&[Mod::Shift], None);
        chord(&[], Some(ESC));
        let got = result(from, 3);
        std::thread::sleep(Duration::from_millis(300));
        let n = harness::events_since(from)
            .iter()
            .filter(|e| e.contains("Recorded"))
            .count();
        c.check(
            "record-escape",
            ok && n == 1 && got.as_deref().is_some_and(|e| e.contains("shortcut: None")),
            format!("n={n} {got:?}"),
        );

        let from = harness::mark();
        on_main(|ctl| ctl.end_recording());
        chord(&[Mod::Ctrl, Mod::Alt], Some(K));
        std::thread::sleep(Duration::from_secs(1));
        let stray = harness::events_since(from)
            .iter()
            .any(|e| e.contains("Recorded"));
        c.check("record-ended", !stray, "");

        let from = harness::mark();
        let ok = begin(4) && begin(5);
        chord(&[Mod::Ctrl, Mod::Alt], Some(K));
        let got = result(from, 5);
        let old = harness::events_since(from)
            .iter()
            .any(|e| e.contains("Recorded { token: 4,"));
        c.check(
            "record-replaced",
            ok && got.is_some() && !old,
            format!("{got:?}"),
        );

        #[cfg(target_os = "macos")]
        {
            let original = [1, 2].map(tabtile_platform::symbolic_hotkey_enabled);
            for initial in [true, false] {
                for id in [1, 2] {
                    tabtile_platform::set_symbolic_hotkey_enabled(id, initial);
                }
                let from = harness::mark();
                let ok = begin(6);
                chord(&[], Some(ESC));
                let got = result(from, 6);
                let now = [1, 2].map(tabtile_platform::symbolic_hotkey_enabled);
                c.check(
                    "record-cmdtab-baseline",
                    ok && got.is_some() && now == [initial; 2],
                    format!("initial={initial} now={now:?}"),
                );
            }
            for (id, on) in [1, 2].into_iter().zip(original) {
                tabtile_platform::set_symbolic_hotkey_enabled(id, on);
            }
        }
        out!("record-smoke: done");
        c.passed()
    })
}
