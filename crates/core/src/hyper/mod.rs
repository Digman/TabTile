//! Hyper Key：把一个不常用的键变成 ⌃⌥⇧⌘（Windows 为 Ctrl+Alt+Shift+Win）的设置与判定。

mod convert;
mod keys;
pub use convert::*;
pub use keys::*;

use crate::binding::BindingTarget;
use crate::shortcut::Shortcut;
use crate::switcher::NoIntercept;
use serde::{Deserialize, Serialize};

/// 可以当 Hyper Key 的键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HyperKey {
    CapsLock,
    RightCmd,
    RightAlt,
    RightCtrl,
    RightShift,
    LeftCmd,
    LeftAlt,
    LeftCtrl,
    LeftShift,
}

impl HyperKey {
    /// 全部备选键（平台上可选哪些由 `choices` 决定）。
    pub const ALL: [HyperKey; 9] = [
        HyperKey::CapsLock,
        HyperKey::RightCmd,
        HyperKey::RightAlt,
        HyperKey::RightCtrl,
        HyperKey::RightShift,
        HyperKey::LeftCmd,
        HyperKey::LeftAlt,
        HyperKey::LeftCtrl,
        HyperKey::LeftShift,
    ];

    /// 写入配置的文字。
    pub fn name(self) -> &'static str {
        match self {
            HyperKey::CapsLock => "caps_lock",
            HyperKey::RightCmd => "right_cmd",
            HyperKey::RightAlt => "right_alt",
            HyperKey::RightCtrl => "right_ctrl",
            HyperKey::RightShift => "right_shift",
            HyperKey::LeftCmd => "left_cmd",
            HyperKey::LeftAlt => "left_alt",
            HyperKey::LeftCtrl => "left_ctrl",
            HyperKey::LeftShift => "left_shift",
        }
    }

    /// 由配置文字解析；不认识的文字返回 None（是否适用于本平台由 `choices` 判断）。
    pub fn parse(s: &str) -> Option<HyperKey> {
        HyperKey::ALL.into_iter().find(|k| k.name() == s)
    }

    /// 平台上可选的键，平时少用的排在前面：Windows 的 Cmd 即 Win 键，不提供右 Win（多数键盘没有）和右 Alt（很多键盘布局里是 AltGr）。
    pub fn choices(windows: bool) -> &'static [HyperKey] {
        if windows {
            &[
                HyperKey::CapsLock,
                HyperKey::RightCtrl,
                HyperKey::RightShift,
                HyperKey::LeftCtrl,
                HyperKey::LeftAlt,
                HyperKey::LeftShift,
                HyperKey::LeftCmd,
            ]
        } else {
            &HyperKey::ALL
        }
    }
}

/// 单独按下 Hyper Key（期间没按别的键）时做什么。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapAction {
    /// 照常切换大写锁定（含输入法用它切换中英文）；只在 Hyper Key 为大写锁定时有意义。
    CapsLock,
    Nothing,
}

impl TapAction {
    /// 写入配置的文字。
    pub fn name(self) -> &'static str {
        match self {
            TapAction::CapsLock => "caps_lock",
            TapAction::Nothing => "nothing",
        }
    }

    /// 由配置文字解析；不认识的文字返回 None。
    pub fn parse(s: &str) -> Option<TapAction> {
        [TapAction::CapsLock, TapAction::Nothing]
            .into_iter()
            .find(|t| t.name() == s)
    }
}

/// macOS 的中转键：选定的键先映射成它，再由 TabTile 识别为 Hyper。同样用某个功能键中转的其他 Hyper 工具
/// 同时开启时，两边会把对方的键也当成自己的 Hyper，所以做成可选；Windows 不需要中转。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HyperRelay {
    F17,
    F18,
    F19,
    /// macOS 能识别的最高功能键，很少有工具占用（用户 2026-12-20 选定为默认）。
    #[default]
    F20,
}

impl HyperRelay {
    /// 设置页的选项顺序。
    pub const ALL: [HyperRelay; 4] = [
        HyperRelay::F17,
        HyperRelay::F18,
        HyperRelay::F19,
        HyperRelay::F20,
    ];

    /// 写入配置的文字。
    pub fn name(self) -> &'static str {
        match self {
            HyperRelay::F17 => "f17",
            HyperRelay::F18 => "f18",
            HyperRelay::F19 => "f19",
            HyperRelay::F20 => "f20",
        }
    }

    /// 设置页与日志里显示的键名。
    pub fn label(self) -> &'static str {
        match self {
            HyperRelay::F17 => "F17",
            HyperRelay::F18 => "F18",
            HyperRelay::F19 => "F19",
            HyperRelay::F20 => "F20",
        }
    }

    /// 由配置文字解析；不认识的文字返回 None。
    pub fn parse(s: &str) -> Option<HyperRelay> {
        HyperRelay::ALL.into_iter().find(|r| r.name() == s)
    }
}

/// 开启 Hyper Key 时一键转换改动的一个快捷键，关闭时据此换回。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Converted {
    pub target: BindingTarget,
    pub before: Shortcut,
    pub after: Shortcut,
}

/// 配置里的 `hyper` 段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HyperSettings {
    /// 当 Hyper Key 的键；`None` 为关闭。
    pub key: Option<HyperKey>,
    pub tap: TapAction,
    /// macOS 的中转键；Windows 读写但不使用。
    pub relay: HyperRelay,
    /// 最近一次一键转换的记录；没转换过或已换回时为空。
    pub converted: Vec<Converted>,
}

impl Default for HyperSettings {
    fn default() -> Self {
        HyperSettings {
            key: None,
            tap: TapAction::CapsLock,
            relay: HyperRelay::F20,
            converted: Vec::new(),
        }
    }
}

/// 设置页显示的 Hyper Key 状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HyperStatus {
    #[default]
    Off,
    Active,
    NoAccessibility,
    Paused,
    /// macOS：键位映射被其他软件改掉，重新选择 Hyper Key 即可恢复。
    MappingLost,
    /// macOS：有软件给某个键盘单独设置了键位映射，整表写入会把它复制到所有键盘，所以没有写入。
    PerKeyboardMapping,
    /// 拦截层（macOS 事件拦截 / Windows 键盘钩子）没能运行。
    HookUnavailable,
}

/// 前台应用匹配到的例外规则为 `rule` 时 Hyper Key 是否让出：“前台时”与“全屏时”都让出（不看是否全屏），
/// “从不”与无匹配不让出。默认例外应用的规则都是“全屏时”，若照搬，窗口模式的虚拟机里大写锁定会变成中间键。
pub fn yields(rule: Option<NoIntercept>) -> bool {
    matches!(rule, Some(NoIntercept::Frontmost | NoIntercept::Fullscreen))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 大写锁定与左右两侧的修饰键都能当 Hyper Key，平时少用的排在前面（用户 2026-12-21 要求补上左侧修饰键与右 Shift）；
    /// Windows 不提供右 Alt（很多键盘布局里是 AltGr）和右 Win（多数键盘没有）。
    #[test]
    fn key_names_parse_and_choices_per_platform() {
        for k in HyperKey::ALL {
            assert_eq!(HyperKey::parse(k.name()), Some(k));
        }
        assert_eq!(HyperKey::parse("left_fn"), None);
        assert_eq!(
            HyperKey::choices(false)
                .iter()
                .map(|k| k.name())
                .collect::<Vec<_>>(),
            [
                "caps_lock",
                "right_cmd",
                "right_alt",
                "right_ctrl",
                "right_shift",
                "left_cmd",
                "left_alt",
                "left_ctrl",
                "left_shift",
            ]
        );
        assert_eq!(
            HyperKey::choices(true)
                .iter()
                .map(|k| k.name())
                .collect::<Vec<_>>(),
            [
                "caps_lock",
                "right_ctrl",
                "right_shift",
                "left_ctrl",
                "left_alt",
                "left_shift",
                "left_cmd",
            ]
        );
    }

    /// 中转键可选 F17–F20，配置文字为小写、显示为大写，默认 F20（用户 2026-12-20 选定），不认识的文字解析失败。
    #[test]
    fn relay_names_parse_and_default() {
        assert_eq!(
            HyperRelay::ALL.map(HyperRelay::name),
            ["f17", "f18", "f19", "f20"]
        );
        for r in HyperRelay::ALL {
            assert_eq!(HyperRelay::parse(r.name()), Some(r));
        }
        assert_eq!(HyperRelay::F20.label(), "F20");
        assert_eq!(HyperRelay::parse("f16"), None);
        assert_eq!(HyperRelay::default(), HyperRelay::F20);
        assert_eq!(HyperSettings::default().relay, HyperRelay::F20);
    }

    /// 前台应用匹配到“前台时”或“全屏时”规则就让出，“从不”与无匹配不让出（用户 2026-12-19 决定不看是否全屏）。
    #[test]
    fn yields_for_frontmost_and_fullscreen_rules() {
        assert!(yields(Some(NoIntercept::Frontmost)));
        assert!(yields(Some(NoIntercept::Fullscreen)));
        assert!(!yields(Some(NoIntercept::Never)));
        assert!(!yields(None));
    }
}
