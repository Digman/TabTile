//! 绑定目标：布局动作、自定义尺寸与切换器各套的快捷键，供设置界面读写、查重与命名。

use serde::{Deserialize, Serialize};

use crate::action::{Action, Command};
use crate::config::Config;
use crate::config::default_switcher;
use crate::i18n::{self, Label, Lang};
use crate::shortcut::Shortcut;

/// 一个可以绑定快捷键的目标。`NewSwitcherSet` 表示“录到组合后追加的新一套”。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingTarget {
    Action(Action),
    Custom(usize),
    SwitcherSet(usize),
    NewSwitcherSet,
    /// “移到第 i 块显示器”（0 基）。
    Display(usize),
}

impl From<Command> for BindingTarget {
    fn from(cmd: Command) -> Self {
        match cmd {
            Command::Action(a) => BindingTarget::Action(a),
            Command::Custom(i) => BindingTarget::Custom(i),
            Command::Display(i) => BindingTarget::Display(i),
        }
    }
}

/// 目标当前的快捷键；未绑定或目标不存在时为 `None`。
pub fn binding(cfg: &Config, t: BindingTarget) -> Option<Shortcut> {
    match t {
        BindingTarget::Action(a) => cfg.bindings.get(&a).copied().flatten(),
        BindingTarget::Custom(i) => cfg.custom_sizes.get(i)?.shortcut,
        BindingTarget::SwitcherSet(i) => Some(cfg.switcher.sets.get(i)?.shortcut),
        BindingTarget::NewSwitcherSet => None,
        BindingTarget::Display(i) => cfg.display_shortcuts.get(i).copied().flatten(),
    }
}

/// 全部已绑定的布局命令与快捷键，按布局动作（`Action::ALL` 顺序）、自定义尺寸、显示器的顺序排列；
/// 注册、查重与切换器避让都以它为准，顺序即同一组合重复时的优先级。
pub fn command_shortcuts(cfg: &Config) -> Vec<(Command, Shortcut)> {
    let actions = Action::ALL
        .iter()
        .filter_map(|a| Some((Command::Action(*a), cfg.bindings.get(a).copied().flatten()?)));
    let customs = cfg
        .custom_sizes
        .iter()
        .enumerate()
        .filter_map(|(i, c)| Some((Command::Custom(i), c.shortcut?)));
    let displays = cfg
        .display_shortcuts
        .iter()
        .enumerate()
        .filter_map(|(i, s)| Some((Command::Display(i), (*s)?)));
    actions.chain(customs).chain(displays).collect()
}

/// 设置目标的快捷键，返回实际写入的目标：`NewSwitcherSet` 以默认第一套为模板追加一套，返回它的 `SwitcherSet` 下标。
/// `Display(i)` 超出现有长度时先以未绑定补齐再写入，写入后去掉末尾连续的未绑定项（序号不必是已连接的显示器）。
/// 切换器的套不能清除组合键；其他目标不存在时不修改配置。
pub fn set_binding(
    cfg: &mut Config,
    t: BindingTarget,
    sc: Option<Shortcut>,
) -> Result<BindingTarget, &'static str> {
    set_binding_localized(cfg, t, sc).map_err(|message| message.zh)
}

/// 与设置页共用的写绑定操作；失败时调用方可选择错误提示的语言。
pub fn set_binding_localized(
    cfg: &mut Config,
    t: BindingTarget,
    sc: Option<Shortcut>,
) -> Result<BindingTarget, Label> {
    match (t, sc) {
        (BindingTarget::Action(a), _) => {
            cfg.bindings.insert(a, sc);
        }
        (BindingTarget::Custom(i), _) => {
            cfg.custom_sizes.get_mut(i).ok_or(i18n::NO_TARGET)?.shortcut = sc;
        }
        (BindingTarget::SwitcherSet(_), None) => return Err(i18n::SET_REQUIRES_KEY),
        (BindingTarget::SwitcherSet(i), Some(s)) => {
            cfg.switcher
                .sets
                .get_mut(i)
                .ok_or(i18n::NO_TARGET)?
                .shortcut = s;
        }
        (BindingTarget::NewSwitcherSet, None) => return Err(i18n::NO_TARGET),
        (BindingTarget::Display(i), _) => {
            let list = &mut cfg.display_shortcuts;
            if list.len() <= i {
                list.resize(i + 1, None);
            }
            list[i] = sc;
            while list.last() == Some(&None) {
                list.pop();
            }
        }
        (BindingTarget::NewSwitcherSet, Some(s)) => {
            let mut set = default_switcher().sets.swap_remove(0);
            set.shortcut = s;
            cfg.switcher.sets.push(set);
            return Ok(BindingTarget::SwitcherSet(cfg.switcher.sets.len() - 1));
        }
    }
    Ok(t)
}

/// 已绑定 `sc` 的目标（布局动作、自定义尺寸、显示器、切换器各套的正向组合），跳过 `except` 本身。
pub fn binding_owner(cfg: &Config, sc: Shortcut, except: BindingTarget) -> Option<BindingTarget> {
    let commands = command_shortcuts(cfg)
        .into_iter()
        .map(|(cmd, s)| (BindingTarget::from(cmd), s));
    let sets = cfg
        .switcher
        .sets
        .iter()
        .enumerate()
        .map(|(i, set)| (BindingTarget::SwitcherSet(i), set.shortcut));
    commands
        .chain(sets)
        .find(|(t, s)| *t != except && *s == sc)
        .map(|(t, _)| t)
}

/// 目标在菜单、提示与冲突原因中的名称。
pub fn target_name(cfg: &Config, t: BindingTarget, lang: Lang) -> String {
    match t {
        BindingTarget::Action(a) => a.label(lang).to_owned(),
        BindingTarget::Custom(i) => cfg
            .custom_sizes
            .get(i)
            .map_or_else(|| lang.custom_name(i + 1), |c| c.name.clone()),
        BindingTarget::SwitcherSet(i) => lang.switcher_set_name(i),
        BindingTarget::NewSwitcherSet => i18n::NEW_SET.text(lang).into(),
        BindingTarget::Display(i) => lang.display_name(i + 1),
    }
}

/// 录到的组合能否作为快捷键：至少含 ⌃、⌥、⌘（Windows 为 Ctrl、Alt、Win）之一。
pub fn recordable(sc: Shortcut) -> bool {
    sc.mods.ctrl || sc.mods.alt || sc.mods.cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::config::Config;
    use crate::config::default_switcher;
    use crate::custom::{CustomSize, Position, TargetDisplay};

    fn sc(s: &str) -> Shortcut {
        s.parse().unwrap()
    }

    fn cfg_with_custom(name: &str, shortcut: Option<&str>) -> Config {
        let mut cfg = Config::default();
        cfg.bindings.values_mut().for_each(|v| *v = None);
        cfg.custom_sizes.push(CustomSize {
            name: name.into(),
            shortcut: shortcut.map(sc),
            position: Position::Center,
            width: Some(0.5),
            height: None,
            display: TargetDisplay::Same,
        });
        cfg
    }

    #[test]
    fn owner_finds_action_custom_and_set() {
        let mut cfg = cfg_with_custom("中", Some("ctrl+alt+shift+c"));
        cfg.bindings
            .insert(Action::MoveUp, Some(sc("ctrl+alt+shift+up")));
        let set0 = cfg.switcher.sets[0].shortcut;
        let owner = |s: Shortcut| binding_owner(&cfg, s, BindingTarget::NewSwitcherSet);
        assert_eq!(
            owner(sc("ctrl+alt+shift+up")),
            Some(BindingTarget::Action(Action::MoveUp))
        );
        assert_eq!(
            owner(sc("ctrl+alt+shift+c")),
            Some(BindingTarget::Custom(0))
        );
        assert_eq!(owner(set0), Some(BindingTarget::SwitcherSet(0)));
        assert_eq!(
            binding_owner(
                &cfg,
                sc("ctrl+alt+shift+up"),
                BindingTarget::Action(Action::MoveUp)
            ),
            None,
            "跳过自身"
        );
        assert_eq!(owner(sc("ctrl+alt+shift+k")), None);
    }

    #[test]
    fn new_switcher_set_appends_from_template() {
        let mut cfg = Config::default();
        let got = set_binding(
            &mut cfg,
            BindingTarget::NewSwitcherSet,
            Some(sc("ctrl+grave")),
        );
        assert_eq!(got, Ok(BindingTarget::SwitcherSet(3)));
        assert_eq!(cfg.switcher.sets.len(), 4);
        let mut want = default_switcher().sets[0].clone();
        want.shortcut = sc("ctrl+grave");
        assert_eq!(cfg.switcher.sets[3], want);
        assert_eq!(
            binding(&cfg, BindingTarget::SwitcherSet(3)),
            Some(sc("ctrl+grave"))
        );
    }

    #[test]
    fn switcher_set_cannot_be_cleared() {
        let mut cfg = Config::default();
        let before = cfg.clone();
        assert_eq!(
            set_binding(&mut cfg, BindingTarget::SwitcherSet(0), None),
            Err("切换器每套必须有组合键")
        );
        assert_eq!(
            set_binding(&mut cfg, BindingTarget::NewSwitcherSet, None),
            Err("目标不存在")
        );
        assert_eq!(
            set_binding(&mut cfg, BindingTarget::Custom(5), Some(sc("ctrl+alt+k"))),
            Err("目标不存在")
        );
        assert_eq!(cfg, before);
    }

    #[test]
    fn set_binding_updates_action_and_custom() {
        let mut cfg = cfg_with_custom("中", None);
        let t = BindingTarget::Action(Action::MoveUp);
        assert_eq!(set_binding(&mut cfg, t, Some(sc("ctrl+alt+up"))), Ok(t));
        assert_eq!(binding(&cfg, t), Some(sc("ctrl+alt+up")));
        assert_eq!(set_binding(&mut cfg, t, None), Ok(t));
        assert_eq!(binding(&cfg, t), None);
        let c = BindingTarget::Custom(0);
        assert_eq!(set_binding(&mut cfg, c, Some(sc("ctrl+alt+m"))), Ok(c));
        assert_eq!(cfg.custom_sizes[0].shortcut, Some(sc("ctrl+alt+m")));
    }

    /// 录到超出列表长度的显示器序号时用“未绑定”补齐；清除最后一项后去掉末尾的未绑定项。
    #[test]
    fn set_display_pads_and_trims() {
        let mut cfg = Config::default();
        let t = BindingTarget::Display(2);
        assert_eq!(set_binding(&mut cfg, t, Some(sc("ctrl+alt+cmd+3"))), Ok(t));
        assert_eq!(
            cfg.display_shortcuts,
            vec![None, None, Some(sc("ctrl+alt+cmd+3"))]
        );
        assert_eq!(binding(&cfg, t), Some(sc("ctrl+alt+cmd+3")));
        assert_eq!(binding(&cfg, BindingTarget::Display(7)), None);
        assert_eq!(set_binding(&mut cfg, t, None), Ok(t));
        assert!(cfg.display_shortcuts.is_empty());
    }

    /// 查重覆盖显示器快捷键。
    #[test]
    fn owner_finds_display() {
        let cfg = Config {
            display_shortcuts: vec![None, Some(sc("ctrl+alt+shift+9"))],
            ..Config::default()
        };
        assert_eq!(
            binding_owner(
                &cfg,
                sc("ctrl+alt+shift+9"),
                BindingTarget::Action(Action::LeftHalf)
            ),
            Some(BindingTarget::Display(1))
        );
    }

    /// 汇总按布局动作、自定义尺寸、显示器的顺序列出已绑定的项（顺序即冲突时的优先级）。
    #[test]
    fn command_shortcuts_lists_all_kinds() {
        let mut cfg = cfg_with_custom("中", Some("ctrl+alt+shift+c"));
        for v in cfg.bindings.values_mut() {
            *v = None;
        }
        cfg.bindings
            .insert(Action::MoveUp, Some(sc("ctrl+alt+shift+up")));
        cfg.display_shortcuts = vec![None, Some(sc("ctrl+alt+shift+2"))];
        assert_eq!(
            command_shortcuts(&cfg),
            vec![
                (Command::Action(Action::MoveUp), sc("ctrl+alt+shift+up")),
                (Command::Custom(0), sc("ctrl+alt+shift+c")),
                (Command::Display(1), sc("ctrl+alt+shift+2")),
            ]
        );
    }

    #[test]
    fn target_names() {
        let cfg = cfg_with_custom("居中 800", None);
        assert_eq!(
            target_name(&cfg, BindingTarget::Action(Action::MoveUp), Lang::Zh),
            "贴上"
        );
        assert_eq!(
            target_name(&cfg, BindingTarget::Action(Action::LeftHalf), Lang::Zh),
            "左半"
        );
        assert_eq!(
            target_name(&cfg, BindingTarget::Custom(0), Lang::Zh),
            "居中 800"
        );
        assert_eq!(
            target_name(&cfg, BindingTarget::SwitcherSet(1), Lang::Zh),
            "切换器第二套"
        );
        assert_eq!(
            target_name(&cfg, BindingTarget::SwitcherSet(10), Lang::Zh),
            "切换器第11套"
        );
        assert_eq!(
            target_name(&cfg, BindingTarget::NewSwitcherSet, Lang::Zh),
            "新的一套切换快捷键"
        );
        assert_eq!(
            target_name(&cfg, BindingTarget::Display(2), Lang::Zh),
            "移到第 3 块显示器"
        );
        assert_eq!(
            target_name(&cfg, BindingTarget::Display(0), Lang::En),
            "Move to Display 1"
        );
    }

    #[test]
    fn recordable_needs_ctrl_alt_or_cmd() {
        assert!(!recordable(sc("shift+a")));
        assert!(!recordable(sc("f1")));
        assert!(recordable(sc("alt+tab")));
        assert!(recordable(sc("cmd+tab")));
        assert!(recordable(sc("ctrl+f1")));
    }

    #[test]
    fn binding_target_json_shape() {
        let cases = [
            (
                BindingTarget::Action(Action::MoveUp),
                r#"{"action":"move_up"}"#,
            ),
            (BindingTarget::Custom(0), r#"{"custom":0}"#),
            (BindingTarget::SwitcherSet(1), r#"{"switcher_set":1}"#),
            (BindingTarget::NewSwitcherSet, r#""new_switcher_set""#),
            (BindingTarget::Display(2), r#"{"display":2}"#),
        ];
        for (t, json) in cases {
            assert_eq!(serde_json::to_string(&t).unwrap(), json);
            assert_eq!(serde_json::from_str::<BindingTarget>(json).unwrap(), t);
        }
    }
}
