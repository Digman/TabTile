//! Hyper Key 按住期间的按键判定：平台拦截层把 Hyper 键与其他键的按下 / 抬起送进来，按结果放行、吞掉、
//! 触发 TabTile 快捷键或加上四个修饰键转发给前台应用。

use crate::shortcut::Key;

/// 判定用的规则：TabTile 的 ✦ 快捷键（主键 → 快捷键编号），以及单独点按时是否还原大写锁定。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HyperRules {
    pub hotkeys: Vec<(Key, u32)>,
    pub tap_caps_lock: bool,
}

/// 送进状态机的按键。平台不送修饰键（macOS 的修饰键变化、Windows 的 Shift / Ctrl / Alt / Win 各键）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HyperInput {
    HyperDown,
    HyperUp,
    /// `code` 为平台原始键码（macOS Carbon 键码、Windows 虚拟键码），用来配对按下与抬起；
    /// `key` 为 `None` 表示映射不到 `Key` 的键，永不命中快捷键；`repeat` 为自动重复。
    Key {
        code: u16,
        key: Option<Key>,
        down: bool,
        repeat: bool,
    },
}

/// 平台对这次按键要做的事。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HyperOutput {
    /// 原样放行。
    Pass,
    /// 吞掉，不交给任何应用。
    Swallow,
    /// 吞掉并触发该编号的 TabTile 快捷键。
    Hotkey(u32),
    /// 加上四个修饰键交给前台应用；`first` 为本次按住期间第一次转发（需要时先补按修饰键）。
    Forward { first: bool },
    /// Hyper 键松开（事件本身吞掉）：`tap` 为需要切换一次大写锁定，`forwarded` 为本次按住期间转发过按键（需要时放开补按的修饰键）。
    Released { tap: bool, forwarded: bool },
}

/// Hyper Key 的按住状态。
#[derive(Clone, Debug, Default)]
pub struct HyperState {
    held: bool,
    /// 本次按住期间按过别的键（松开时不算点按）。
    used: bool,
    /// 本次按住期间转发过按键。
    forwarded: bool,
    /// 触发快捷键后吞掉的键：其自动重复与抬起也吞掉，不论那时是否还按着 Hyper。
    swallowed: Vec<u16>,
    /// 本次按住期间转发过、还没抬起的键：抬起时同样加修饰键。
    forwarding: Vec<u16>,
}

impl HyperState {
    /// 按规则判定一次按键并更新状态。
    pub fn step(&mut self, input: HyperInput, rules: &HyperRules) -> HyperOutput {
        match input {
            HyperInput::HyperDown => {
                if !self.held {
                    self.held = true;
                    self.used = false;
                    self.forwarded = false;
                    // 上次按住期间转发、还没抬起的键：修饰键已在上次松开时放开，它们的抬起原样放行。
                    self.forwarding.clear();
                }
                HyperOutput::Swallow
            }
            HyperInput::HyperUp => {
                if !self.held {
                    return HyperOutput::Swallow;
                }
                self.held = false;
                HyperOutput::Released {
                    tap: !self.used && rules.tap_caps_lock,
                    forwarded: self.forwarded,
                }
            }
            HyperInput::Key {
                code,
                key,
                down: true,
                repeat,
            } => {
                if !self.held {
                    return HyperOutput::Pass;
                }
                self.used = true;
                if self.swallowed.contains(&code) {
                    return HyperOutput::Swallow;
                }
                let hit = key.and_then(|k| rules.hotkeys.iter().find(|(hk, _)| *hk == k));
                if let (false, Some(&(_, id))) = (repeat, hit) {
                    self.swallowed.push(code);
                    return HyperOutput::Hotkey(id);
                }
                if !self.forwarding.contains(&code) {
                    self.forwarding.push(code);
                }
                let first = !self.forwarded;
                self.forwarded = true;
                HyperOutput::Forward { first }
            }
            HyperInput::Key {
                code, down: false, ..
            } => {
                if let Some(i) = self.swallowed.iter().position(|&c| c == code) {
                    self.swallowed.swap_remove(i);
                    return HyperOutput::Swallow;
                }
                match self.forwarding.iter().position(|&c| c == code) {
                    Some(i) => {
                        self.forwarding.swap_remove(i);
                        if self.held {
                            HyperOutput::Forward { first: false }
                        } else {
                            HyperOutput::Pass
                        }
                    }
                    None => HyperOutput::Pass,
                }
            }
        }
    }

    /// 是否正按住 Hyper Key。
    pub fn held(&self) -> bool {
        self.held
    }

    /// 拦截没收到 Hyper 键的抬起（安全输入期间、拦截被系统停用期间）：结束这次按住，不算点按。触发过快捷键的键的抬起照旧吞掉。
    pub fn release_unseen(&mut self) {
        self.held = false;
    }

    /// 录制在拦截之外吞掉了一次按键：松开 Hyper 时不算点按。
    pub fn mark_used(&mut self) {
        self.used = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> HyperRules {
        HyperRules {
            hotkeys: vec![(Key::Left, 8)],
            tap_caps_lock: true,
        }
    }

    fn k(key: Key, down: bool, repeat: bool) -> HyperInput {
        HyperInput::Key {
            code: key as u16,
            key: Some(key),
            down,
            repeat,
        }
    }

    /// 单独点按：开了“保留大写锁定”才报 tap，按下与抬起本身都吞掉。
    #[test]
    fn tap_alone_restores_caps() {
        let (mut s, r) = (HyperState::default(), rules());
        assert_eq!(s.step(HyperInput::HyperDown, &r), HyperOutput::Swallow);
        assert_eq!(
            s.step(HyperInput::HyperUp, &r),
            HyperOutput::Released {
                tap: true,
                forwarded: false
            }
        );
        let off = HyperRules {
            tap_caps_lock: false,
            ..rules()
        };
        s.step(HyperInput::HyperDown, &off);
        assert_eq!(
            s.step(HyperInput::HyperUp, &off),
            HyperOutput::Released {
                tap: false,
                forwarded: false
            }
        );
    }

    /// 命中 ✦ 快捷键：按下触发一次，自动重复与抬起都吞掉，松开 Hyper 不算点按。
    #[test]
    fn hotkey_swallows_down_repeat_and_up() {
        let (mut s, r) = (HyperState::default(), rules());
        s.step(HyperInput::HyperDown, &r);
        assert_eq!(
            s.step(k(Key::Left, true, false), &r),
            HyperOutput::Hotkey(8)
        );
        assert_eq!(s.step(k(Key::Left, true, true), &r), HyperOutput::Swallow);
        assert_eq!(s.step(k(Key::Left, false, false), &r), HyperOutput::Swallow);
        assert_eq!(
            s.step(HyperInput::HyperUp, &r),
            HyperOutput::Released {
                tap: false,
                forwarded: false
            }
        );
    }

    /// 没命中的键加修饰键转发：只有第一个标 first（平台据此先补按修饰键），映射不到 Key 的键也转发。
    #[test]
    fn unmatched_keys_forward_with_first_flag() {
        let (mut s, r) = (HyperState::default(), rules());
        s.step(HyperInput::HyperDown, &r);
        assert_eq!(
            s.step(k(Key::W, true, false), &r),
            HyperOutput::Forward { first: true }
        );
        assert_eq!(
            s.step(k(Key::W, true, true), &r),
            HyperOutput::Forward { first: false }
        );
        let other = |down| HyperInput::Key {
            code: 999,
            key: None,
            down,
            repeat: false,
        };
        assert_eq!(
            s.step(other(true), &r),
            HyperOutput::Forward { first: false }
        );
        assert_eq!(
            s.step(other(false), &r),
            HyperOutput::Forward { first: false }
        );
        assert_eq!(
            s.step(k(Key::W, false, false), &r),
            HyperOutput::Forward { first: false }
        );
        assert_eq!(
            s.step(HyperInput::HyperUp, &r),
            HyperOutput::Released {
                tap: false,
                forwarded: true
            }
        );
    }

    /// 只看主键：平台不送修饰键，按住 ⇧ 时平台照样送 Left，仍命中 ✦←。
    #[test]
    fn real_modifiers_do_not_block_match() {
        let (mut s, r) = (HyperState::default(), rules());
        s.step(HyperInput::HyperDown, &r);
        assert_eq!(
            s.step(k(Key::Left, true, false), &r),
            HyperOutput::Hotkey(8)
        );
    }

    /// 先松开 Hyper 再松开触发过快捷键的键：抬起仍吞掉；之后不按 Hyper 再按该键原样放行。
    #[test]
    fn key_up_after_hyper_release_is_swallowed() {
        let (mut s, r) = (HyperState::default(), rules());
        s.step(HyperInput::HyperDown, &r);
        assert_eq!(
            s.step(k(Key::Left, true, false), &r),
            HyperOutput::Hotkey(8)
        );
        s.step(HyperInput::HyperUp, &r);
        assert_eq!(s.step(k(Key::Left, false, false), &r), HyperOutput::Swallow);
        assert_eq!(s.step(k(Key::Left, true, false), &r), HyperOutput::Pass);
        assert_eq!(s.step(k(Key::Left, false, false), &r), HyperOutput::Pass);
    }

    /// 拦截没收到 Hyper 键的抬起（安全输入期间、拦截被系统停用期间）：结束这次按住，之后打字不再带修饰键；
    /// 触发过快捷键的键的抬起仍吞掉；迟到的 Hyper 抬起不算点按。
    #[test]
    fn unseen_release_ends_hold_without_tap() {
        let (mut s, r) = (HyperState::default(), rules());
        s.step(HyperInput::HyperDown, &r);
        assert_eq!(
            s.step(k(Key::Left, true, false), &r),
            HyperOutput::Hotkey(8)
        );
        s.release_unseen();
        assert!(!s.held());
        assert_eq!(s.step(k(Key::A, true, false), &r), HyperOutput::Pass);
        assert_eq!(s.step(k(Key::Left, false, false), &r), HyperOutput::Swallow);
        assert_eq!(s.step(HyperInput::HyperUp, &r), HyperOutput::Swallow);
    }

    /// 按下没经过 Hyper 的键，抬起原样放行（避免发出只有修饰键的空组合）；转发过的键在 Hyper 松开后抬起也放行。
    #[test]
    fn key_up_without_forwarded_down_passes() {
        let (mut s, r) = (HyperState::default(), rules());
        assert_eq!(s.step(k(Key::A, true, false), &r), HyperOutput::Pass);
        s.step(HyperInput::HyperDown, &r);
        assert_eq!(s.step(k(Key::A, false, false), &r), HyperOutput::Pass);
        assert_eq!(
            s.step(HyperInput::HyperUp, &r),
            HyperOutput::Released {
                tap: true,
                forwarded: false
            }
        );
        s.step(HyperInput::HyperDown, &r);
        s.step(k(Key::W, true, false), &r);
        s.step(HyperInput::HyperUp, &r);
        assert_eq!(s.step(k(Key::W, false, false), &r), HyperOutput::Pass);
    }

    /// 转发过的键在下一次按住 Hyper 时才抬起：不能当作已补按修饰键（平台已在上次松开时放开修饰键）。
    #[test]
    fn forwarded_key_from_previous_hold_passes() {
        let (mut s, r) = (HyperState::default(), rules());
        s.step(HyperInput::HyperDown, &r);
        s.step(k(Key::W, true, false), &r);
        s.step(HyperInput::HyperUp, &r);
        s.step(HyperInput::HyperDown, &r);
        assert_eq!(s.step(k(Key::W, false, false), &r), HyperOutput::Pass);
        assert_eq!(
            s.step(k(Key::Q, true, false), &r),
            HyperOutput::Forward { first: true }
        );
    }

    /// Hyper 键自身的自动重复吞掉且不重置状态：之前转发的标记保留到松开。
    #[test]
    fn hyper_autorepeat_is_swallowed() {
        let (mut s, r) = (HyperState::default(), rules());
        s.step(HyperInput::HyperDown, &r);
        assert_eq!(
            s.step(k(Key::W, true, false), &r),
            HyperOutput::Forward { first: true }
        );
        assert_eq!(s.step(HyperInput::HyperDown, &r), HyperOutput::Swallow);
        assert!(s.held());
        assert_eq!(
            s.step(HyperInput::HyperUp, &r),
            HyperOutput::Released {
                tap: false,
                forwarded: true
            }
        );
        assert!(!s.held());
        assert_eq!(s.step(HyperInput::HyperUp, &r), HyperOutput::Swallow);
    }

    /// 未按住时其他键原样放行；录制吞掉按键后调 mark_used，松开 Hyper 不再算点按。
    #[test]
    fn keys_pass_when_not_held() {
        let (mut s, r) = (HyperState::default(), rules());
        assert_eq!(s.step(k(Key::W, true, false), &r), HyperOutput::Pass);
        assert_eq!(s.step(k(Key::W, false, false), &r), HyperOutput::Pass);
        s.step(HyperInput::HyperDown, &r);
        s.mark_used();
        assert_eq!(
            s.step(HyperInput::HyperUp, &r),
            HyperOutput::Released {
                tap: false,
                forwarded: false
            }
        );
    }
}
