//! 开启 Hyper Key 时把布局类快捷键一键换成 ✦ + 原主键，关闭时换回。

use super::Converted;
use crate::binding::{BindingTarget, binding, command_shortcuts, set_binding};
use crate::config::Config;
use crate::shortcut::{Mods, Shortcut};
use std::cmp::Reverse;

/// 一键转换的改动清单：要改的快捷键，以及因目标组合已被占用而保留原样的目标；两者都按候选顺序
/// （`command_shortcuts` 的顺序：布局动作、自定义尺寸、显示器）列出。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvertPlan {
    pub changes: Vec<Converted>,
    pub kept: Vec<BindingTarget>,
}

/// 计算把布局动作、自定义尺寸、移到指定显示器的快捷键换成“四修饰键 + 原主键”时的改动清单（不改配置）。
///
/// 未绑定的和已经是四修饰键的跳过；其余按修饰键组合分组，个数多的组先换（个数相同按组内第一项出现的先后），
/// 目标组合已被配置里任何快捷键（含切换器组合、此前已换好的）占用时保留原样。
pub fn plan_convert(cfg: &Config) -> ConvertPlan {
    let all = command_shortcuts(cfg);
    let mut taken: Vec<Shortcut> = all
        .iter()
        .map(|(_, s)| *s)
        .chain(cfg.switcher.sets.iter().map(|set| set.shortcut))
        .collect();
    let candidates: Vec<(BindingTarget, Shortcut)> = all
        .into_iter()
        .filter(|(_, s)| !s.is_hyper())
        .map(|(cmd, s)| (cmd.into(), s))
        .collect();
    let mut groups: Vec<(Mods, Vec<usize>)> = Vec::new();
    for (i, (_, s)) in candidates.iter().enumerate() {
        match groups.iter_mut().find(|(m, _)| *m == s.mods) {
            Some((_, members)) => members.push(i),
            None => groups.push((s.mods, vec![i])),
        }
    }
    // 稳定排序：个数相同的组保持首次出现的先后。
    groups.sort_by_key(|(_, members)| Reverse(members.len()));
    let mut converts = vec![false; candidates.len()];
    for &i in groups.iter().flat_map(|(_, members)| members) {
        let after = Shortcut {
            mods: Mods::ALL,
            key: candidates[i].1.key,
        };
        if !taken.contains(&after) {
            taken.push(after);
            converts[i] = true;
        }
    }
    let mut plan = ConvertPlan {
        changes: Vec::new(),
        kept: Vec::new(),
    };
    for ((target, before), convert) in candidates.into_iter().zip(converts) {
        if convert {
            plan.changes.push(Converted {
                target,
                before,
                after: Shortcut {
                    mods: Mods::ALL,
                    key: before.key,
                },
            });
        } else {
            plan.kept.push(target);
        }
    }
    plan
}

/// 按改动清单改写快捷键，并把这些改动记为转换记录（供关闭 Hyper Key 时换回）。
pub fn apply_convert(cfg: &mut Config, plan: &ConvertPlan) {
    for c in &plan.changes {
        // 目标取自同一份配置，写入不会失败；万一目标已不存在则跳过。
        let _ = set_binding(cfg, c.target, Some(c.after));
    }
    cfg.hyper.converted = plan.changes.clone();
}

/// 按转换记录换回：当前绑定仍等于转换结果的设回转换前的组合，之后改过的不动；最后清空记录。
pub fn revert_convert(cfg: &mut Config) {
    for c in std::mem::take(&mut cfg.hyper.converted) {
        if binding(cfg, c.target) == Some(c.after) {
            let _ = set_binding(cfg, c.target, Some(c.before));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::config::default_bindings;
    use crate::custom::CustomSize;

    fn sc(s: &str) -> Shortcut {
        s.parse().unwrap()
    }

    fn cfg_with(windows: bool) -> Config {
        Config {
            bindings: default_bindings(windows),
            ..Default::default()
        }
    }

    /// macOS 默认：16 个 ⌃⇧⌘ 快捷键换成 ✦；移到上 / 下一个显示器（⌃⌥⌘←/→）会撞上 ✦←/→，保留。
    #[test]
    fn default_mac_converts_16_keeps_display_pair() {
        let plan = plan_convert(&cfg_with(false));
        assert_eq!(plan.changes.len(), 16);
        assert_eq!(
            plan.kept,
            [
                BindingTarget::Action(Action::NextDisplay),
                BindingTarget::Action(Action::PreviousDisplay)
            ]
        );
        let left = plan
            .changes
            .iter()
            .find(|c| c.target == BindingTarget::Action(Action::LeftHalf))
            .unwrap();
        assert_eq!(left.before, sc("ctrl+shift+cmd+left"));
        assert_eq!(left.after, sc("ctrl+alt+shift+cmd+left"));
    }

    /// Windows 默认：19 个 Ctrl+Alt 快捷键换成 ✦；最大化高度与移到上 / 下一个显示器撞车保留，按候选顺序列出。
    #[test]
    fn default_windows_converts_19_keeps_three() {
        let plan = plan_convert(&cfg_with(true));
        assert_eq!(plan.changes.len(), 19);
        assert_eq!(
            plan.kept,
            [
                BindingTarget::Action(Action::MaximizeHeight),
                BindingTarget::Action(Action::NextDisplay),
                BindingTarget::Action(Action::PreviousDisplay),
            ]
        );
    }

    /// 目标组合已被切换器占用时保留原样。
    #[test]
    fn switcher_shortcut_blocks_target() {
        let mut cfg = cfg_with(false);
        cfg.bindings.values_mut().for_each(|v| *v = None);
        cfg.custom_sizes.push(CustomSize {
            name: "x".into(),
            shortcut: Some(sc("ctrl+alt+x")),
            ..Default::default()
        });
        cfg.switcher.sets[0].shortcut = sc("ctrl+alt+shift+cmd+x");
        let plan = plan_convert(&cfg);
        assert!(plan.changes.is_empty());
        assert_eq!(plan.kept, [BindingTarget::Custom(0)]);
    }

    /// 换回只恢复“当前仍是转换结果”的项，用户之后自己改过的不动；换回后清空记录。
    #[test]
    fn apply_then_revert_restores_untouched_only() {
        let mut cfg = cfg_with(false);
        let plan = plan_convert(&cfg);
        apply_convert(&mut cfg, &plan);
        assert_eq!(cfg.hyper.converted.len(), 16);
        assert_eq!(
            cfg.bindings[&Action::RightHalf],
            Some(sc("ctrl+alt+shift+cmd+right"))
        );
        cfg.bindings
            .insert(Action::LeftHalf, Some(sc("ctrl+cmd+l")));
        revert_convert(&mut cfg);
        assert_eq!(cfg.bindings[&Action::LeftHalf], Some(sc("ctrl+cmd+l")));
        assert_eq!(
            cfg.bindings[&Action::RightHalf],
            Some(sc("ctrl+shift+cmd+right"))
        );
        assert_eq!(
            cfg.bindings[&Action::NextDisplay],
            Some(sc("ctrl+alt+cmd+right"))
        );
        assert!(cfg.hyper.converted.is_empty());
    }

    /// 撞车时个数多的修饰键组优先：排在前面但只有一项的 ⌃⌥K 让给后面两项一组的 ⌃⇧⌘K。
    #[test]
    fn larger_group_wins_collision() {
        let mut cfg = cfg_with(false);
        cfg.bindings.values_mut().for_each(|v| *v = None);
        cfg.bindings
            .insert(Action::LeftHalf, Some(sc("ctrl+alt+k")));
        cfg.bindings
            .insert(Action::Maximize, Some(sc("ctrl+shift+cmd+k")));
        cfg.bindings
            .insert(Action::Center, Some(sc("ctrl+shift+cmd+j")));
        let plan = plan_convert(&cfg);
        assert_eq!(plan.kept, [BindingTarget::Action(Action::LeftHalf)]);
        assert_eq!(plan.changes.len(), 2);
    }

    /// 已经是四修饰键的与未绑定的既不转换也不算保留。
    #[test]
    fn already_hyper_and_unbound_are_skipped() {
        let mut cfg = cfg_with(false);
        cfg.bindings
            .insert(Action::LeftHalf, Some(sc("ctrl+alt+shift+cmd+left")));
        cfg.bindings.insert(Action::Center, None);
        let plan = plan_convert(&cfg);
        let touched =
            |t: BindingTarget| plan.changes.iter().any(|c| c.target == t) || plan.kept.contains(&t);
        assert!(!touched(BindingTarget::Action(Action::LeftHalf)));
        assert!(!touched(BindingTarget::Action(Action::Center)));
        assert_eq!(plan.changes.len(), 14);
    }
}
