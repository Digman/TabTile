//! 快捷键模型：修饰键 + 物理键，按规范字符串存储（如 "ctrl+alt+left"），各平台载入时映射。
//!
//! `cmd` 在 macOS 上是 ⌘，在 Windows 上是 Win 键；解析时 `win` 视为 `cmd` 的别名。

use std::fmt;
use std::str::FromStr;

/// 修饰键组合。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
}

impl Mods {
    /// 四个修饰键都按下，即 Hyper Key 发出的组合（✦）。
    pub const ALL: Mods = Mods {
        ctrl: true,
        alt: true,
        shift: true,
        cmd: true,
    };
}

/// 物理键（按美式键盘的键位命名）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[rustfmt::skip]
pub enum Key {
    A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    Left, Right, Up, Down, Enter, Backspace, Delete, Equal, Minus,
    LeftBracket, RightBracket, Semicolon, Quote, Comma, Period, Slash, Backslash, Grave,
    Space, Tab, Escape, Home, End, PageUp, PageDown,
    F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
}

/// 一个快捷键。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Shortcut {
    pub mods: Mods,
    pub key: Key,
}

/// 每个键的规范名称与显示文字（字母、数字、符号用其字符；其余用可读名称）。
#[rustfmt::skip]
const KEYS: [(Key, &str, &str); 73] = {
    use Key::*;
    [
        (A, "a", "A"), (B, "b", "B"), (C, "c", "C"), (D, "d", "D"), (E, "e", "E"), (F, "f", "F"),
        (G, "g", "G"), (H, "h", "H"), (I, "i", "I"), (J, "j", "J"), (K, "k", "K"), (L, "l", "L"),
        (M, "m", "M"), (N, "n", "N"), (O, "o", "O"), (P, "p", "P"), (Q, "q", "Q"), (R, "r", "R"),
        (S, "s", "S"), (T, "t", "T"), (U, "u", "U"), (V, "v", "V"), (W, "w", "W"), (X, "x", "X"),
        (Y, "y", "Y"), (Z, "z", "Z"),
        (Digit0, "0", "0"), (Digit1, "1", "1"), (Digit2, "2", "2"), (Digit3, "3", "3"), (Digit4, "4", "4"),
        (Digit5, "5", "5"), (Digit6, "6", "6"), (Digit7, "7", "7"), (Digit8, "8", "8"), (Digit9, "9", "9"),
        (Left, "left", "Left"), (Right, "right", "Right"), (Up, "up", "Up"), (Down, "down", "Down"),
        (Enter, "enter", "Enter"), (Backspace, "backspace", "Backspace"), (Delete, "delete", "Delete"),
        (Equal, "equal", "="), (Minus, "minus", "-"), (LeftBracket, "left_bracket", "["),
        (RightBracket, "right_bracket", "]"), (Semicolon, "semicolon", ";"), (Quote, "quote", "'"),
        (Comma, "comma", ","), (Period, "period", "."), (Slash, "slash", "/"), (Backslash, "backslash", "\\"),
        (Grave, "grave", "`"), (Space, "space", "Space"), (Tab, "tab", "Tab"), (Escape, "escape", "Esc"),
        (Home, "home", "Home"), (End, "end", "End"), (PageUp, "page_up", "PageUp"), (PageDown, "page_down", "PageDown"),
        (F1, "f1", "F1"), (F2, "f2", "F2"), (F3, "f3", "F3"), (F4, "f4", "F4"), (F5, "f5", "F5"),
        (F6, "f6", "F6"), (F7, "f7", "F7"), (F8, "f8", "F8"), (F9, "f9", "F9"), (F10, "f10", "F10"),
        (F11, "f11", "F11"), (F12, "f12", "F12"),
    ]
};

impl Key {
    /// 全部按键。
    pub const ALL: [Key; 73] = {
        let mut out = [Key::A; 73];
        let mut i = 0;
        while i < 73 {
            out[i] = KEYS[i].0;
            i += 1;
        }
        out
    };

    /// 规范名称，例如 `left`、`a`、`page_up`。
    pub fn name(self) -> &'static str {
        KEYS.iter()
            .find(|(k, _, _)| *k == self)
            .map(|(_, n, _)| *n)
            .expect("KEYS 覆盖全部按键")
    }

    /// Windows 风格的显示文字；macOS 在此基础上把方向键、回车、退格、删除换成符号。
    fn display(self) -> &'static str {
        KEYS.iter()
            .find(|(k, _, _)| *k == self)
            .map(|(_, _, d)| *d)
            .expect("KEYS 覆盖全部按键")
    }

    /// 按规范名称查找按键（不区分大小写）。
    fn from_name(name: &str) -> Option<Key> {
        KEYS.iter()
            .find(|(_, n, _)| n.eq_ignore_ascii_case(name))
            .map(|(k, _, _)| *k)
    }
}

impl FromStr for Shortcut {
    type Err = String;

    /// 解析 `ctrl+alt+left` 形式的字符串：修饰键为 ctrl、alt、shift、cmd（win 为 cmd 的别名），恰好一个主键。
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse_localized(text).map_err(|err| err.zh)
    }
}

impl Shortcut {
    /// 从配置字符串读取快捷键；失败时保留两种诊断，包含原按键或修饰键。
    pub(crate) fn parse_localized(text: &str) -> Result<Self, crate::i18n::Localized<String>> {
        use crate::i18n::Localized;
        let mut mods = Mods::default();
        let mut key = None;
        for part in text.split('+').map(|p| p.trim().to_ascii_lowercase()) {
            let flag = match part.as_str() {
                "ctrl" => &mut mods.ctrl,
                "alt" => &mut mods.alt,
                "shift" => &mut mods.shift,
                "cmd" | "win" => &mut mods.cmd,
                other => {
                    let k = Key::from_name(other)
                        .ok_or_else(|| Localized::render(|lang| lang.unknown_key(other)))?;
                    if key.replace(k).is_some() {
                        return Err(Localized::render(|lang| lang.multiple_keys(text)));
                    }
                    continue;
                }
            };
            if std::mem::replace(flag, true) {
                return Err(Localized::render(|lang| lang.duplicate_mod(text, &part)));
            }
        }
        key.map(|key| Shortcut { mods, key })
            .ok_or_else(|| Localized::render(|lang| lang.missing_key(text)))
    }
}

impl fmt::Display for Shortcut {
    /// 规范形式，修饰键固定为 ctrl、alt、shift、cmd 的顺序。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [
            (self.mods.ctrl, "ctrl"),
            (self.mods.alt, "alt"),
            (self.mods.shift, "shift"),
            (self.mods.cmd, "cmd"),
        ] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(self.key.name())
    }
}

impl Shortcut {
    /// 是否恰好按下四个修饰键（Hyper Key 能发出的组合）。
    pub fn is_hyper(&self) -> bool {
        self.mods == Mods::ALL
    }

    /// 界面显示文字：macOS 用 ⌃⌥⇧⌘ 符号（如 "⌃⌥←"），Windows 用 "Ctrl+Alt+Left" 形式（cmd 显示为 Win）。
    pub fn label(&self, mac: bool) -> String {
        self.label_as(mac, false)
    }

    /// 同 `label`；`hyper` 为 Hyper Key 已开启，此时四修饰键快捷键的修饰键部分显示为一个 ✦。
    pub fn label_as(&self, mac: bool, hyper: bool) -> String {
        let caps = self.keycaps_as(mac, hyper);
        if mac { caps.concat() } else { caps.join("+") }
    }

    /// 按键帽逐个列出：修饰键按 ⌃⌥⇧⌘（Windows 为 Ctrl、Alt、Shift、Win）的顺序在前，主键在最后。
    pub fn keycaps(&self, mac: bool) -> Vec<String> {
        self.keycaps_as(mac, false)
    }

    /// 同 `keycaps`；`hyper` 为 Hyper Key 已开启，此时四修饰键快捷键的修饰键合成一个 "✦" 键帽。
    pub fn keycaps_as(&self, mac: bool, hyper: bool) -> Vec<String> {
        let m = self.mods;
        let names = if mac {
            ["⌃", "⌥", "⇧", "⌘"]
        } else {
            ["Ctrl", "Alt", "Shift", "Win"]
        };
        let mut caps: Vec<String> = if hyper && self.is_hyper() {
            vec!["✦".to_owned()]
        } else {
            [m.ctrl, m.alt, m.shift, m.cmd]
                .into_iter()
                .zip(names)
                .filter(|&(on, _)| on)
                .map(|(_, n)| n.to_owned())
                .collect()
        };
        caps.push(
            match (mac, self.key) {
                (true, Key::Left) => "←",
                (true, Key::Right) => "→",
                (true, Key::Up) => "↑",
                (true, Key::Down) => "↓",
                (true, Key::Enter) => "↩",
                (true, Key::Backspace) => "⌫",
                (true, Key::Delete) => "⌦",
                (_, k) => k.display(),
            }
            .to_owned(),
        );
        caps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_roundtrip() {
        let s: Shortcut = "Ctrl+Alt+Left".parse().unwrap();
        assert_eq!(
            s,
            Shortcut {
                mods: Mods {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                },
                key: Key::Left
            }
        );
        assert_eq!(s.to_string(), "ctrl+alt+left");
        assert!("win+a".parse::<Shortcut>().unwrap().mods.cmd);
        assert_eq!(
            "cmd+shift+alt+ctrl+f12"
                .parse::<Shortcut>()
                .unwrap()
                .to_string(),
            "ctrl+alt+shift+cmd+f12"
        );
        for key in Key::ALL {
            let s = Shortcut {
                mods: Mods::default(),
                key,
            };
            assert_eq!(s.to_string().parse::<Shortcut>().unwrap(), s);
        }
    }

    #[test]
    fn shortcut_errors() {
        assert!("ctrl+alt".parse::<Shortcut>().is_err());
        assert!("ctrl+foo".parse::<Shortcut>().is_err());
        assert!("ctrl+ctrl+a".parse::<Shortcut>().is_err());
        assert!("a+b".parse::<Shortcut>().is_err());
    }

    #[test]
    fn labels() {
        let l = |s: &str, mac: bool| s.parse::<Shortcut>().unwrap().label(mac);
        assert_eq!(l("ctrl+alt+left", true), "⌃⌥←");
        assert_eq!(l("ctrl+alt+left", false), "Ctrl+Alt+Left");
        assert_eq!(l("ctrl+alt+cmd+right", true), "⌃⌥⌘→");
        assert_eq!(l("ctrl+alt+cmd+right", false), "Ctrl+Alt+Win+Right");
        assert_eq!(l("ctrl+alt+backspace", true), "⌃⌥⌫");
        assert_eq!(l("ctrl+alt+backspace", false), "Ctrl+Alt+Backspace");
        assert_eq!(l("ctrl+alt+shift+u", true), "⌃⌥⇧U");
        assert_eq!(l("ctrl+alt+equal", false), "Ctrl+Alt+=");
    }

    /// 键帽按修饰键在前、主键在后逐个列出，拼起来与显示文字一致。
    #[test]
    fn keycaps_match_label() {
        let sc = |s: &str| s.parse::<Shortcut>().unwrap();
        assert_eq!(
            sc("ctrl+shift+cmd+left").keycaps(true),
            ["⌃", "⇧", "⌘", "←"]
        );
        assert_eq!(sc("ctrl+alt+left").keycaps(false), ["Ctrl", "Alt", "Left"]);
        for s in [
            "cmd+tab",
            "alt+tab",
            "ctrl+alt+cmd+right",
            "ctrl+shift+cmd+equal",
        ] {
            assert_eq!(sc(s).keycaps(true).concat(), sc(s).label(true), "{s}");
            assert_eq!(sc(s).keycaps(false).join("+"), sc(s).label(false), "{s}");
        }
    }

    /// Hyper 开启时四修饰键快捷键显示为 ✦；其余快捷键、或 Hyper 关闭时照旧显示修饰键。
    #[test]
    fn hyper_label_mac_and_windows() {
        let h: Shortcut = "ctrl+alt+shift+cmd+left".parse().unwrap();
        assert!(h.is_hyper());
        assert_eq!(h.label_as(true, true), "✦←");
        assert_eq!(h.label_as(false, true), "✦+Left");
        assert_eq!(h.keycaps_as(true, true), ["✦", "←"]);
        assert_eq!(h.label_as(true, false), "⌃⌥⇧⌘←");
        let n: Shortcut = "ctrl+cmd+left".parse().unwrap();
        assert!(!n.is_hyper());
        assert_eq!(n.label_as(true, true), "⌃⌘←");
        assert_eq!(n.label_as(false, true), "Ctrl+Win+Left");
    }
}
