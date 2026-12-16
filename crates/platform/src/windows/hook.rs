//! Windows 切换快捷键的低级键盘钩子判定、输入核对与主动探测。
//!
//! 本模块只放纯函数与纯状态：钩子回调里调用 `decide` 决定吞键或放行，主线程用 `InputMatcher` 把钩子回报的按键
//! 与 Raw Input 收到的按键逐条核对，有疑问时用 `ProbeTracker` 主动探测钩子是否仍然有效。线程与系统调用见 `hookrt.rs`。

use std::collections::{HashSet, VecDeque};

use tabtile_core::shortcut::{Key, Mods, Shortcut};
use tabtile_core::switcher::{NavKey, NoIntercept, TriggerSpec, session_key, session_passthrough};

use super::keymap;

/// 未分配的虚拟键码：按住 Alt 时注入它，使松开 Alt 不激活前台窗口的菜单栏；也用于主动探测。
pub const VK_NOOP: u16 = 0xE8;

/// 钩子收到的一个键盘事件。
#[derive(Clone, Copy, Debug)]
pub struct KeyEvent {
    pub vk: u16,
    pub scan: u16,
    pub down: bool,
    /// `KBDLLHOOKSTRUCT.time`。
    pub time: u32,
    /// 回调入口的 `now_ms()`，用作 `Open.at_ms`。
    pub now_ms: u64,
}

/// 钩子的配置：要拦截的触发组合。
#[derive(Clone, Debug, Default)]
pub struct HookConfig {
    pub triggers: Vec<TriggerSpec>,
}

/// 进行中的会话。
#[derive(Clone, Debug)]
struct Session {
    forward: Shortcut,
    hold: Mods,
    released: bool,
}

/// 钩子线程上的状态：当前按着的修饰键、会话、已按下的非修饰键（用于判断自动重复）。
#[derive(Clone, Debug, Default)]
pub struct HookState {
    mods: Mods,
    session: Option<Session>,
    pressed: HashSet<u16>,
    /// 会话中放行了按下的键（组合键与功能键），它们的抬起也放行，免得前台应用以为键一直按着。
    passed: HashSet<u16>,
    /// 有修饰键按下后，系统还没有看到任何其他键。此时吞掉按键会让系统以为修饰键是单独按下的：
    /// 单独的 Alt 激活菜单栏、单独的 Shift 切换输入法中英文、单独的 Win 打开开始菜单。
    fresh: bool,
}

impl HookState {
    /// 以当前修饰键状态新建（钩子安装或重装时）。
    pub fn new(mods: Mods) -> Self {
        HookState {
            mods,
            fresh: mods != Mods::default(),
            ..Default::default()
        }
    }

    /// 是否在会话中。
    pub fn in_session(&self) -> bool {
        self.session.is_some()
    }

    /// 结束会话（主线程结束会话、钩子重装时）。
    pub fn end_session(&mut self) {
        self.session = None;
        self.pressed.clear();
        self.passed.clear();
    }
}

/// 回调的处理结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Swallow,
}

/// 钩子交给主线程或自身线程的消息。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookMsg {
    Open {
        set: usize,
        reverse: bool,
        at_ms: u64,
    },
    Key {
        key: NavKey,
        repeat: bool,
    },
    HoldReleased,
    /// 注入一次无操作键（由钩子线程在回调返回后执行）。
    InjectNoop,
}

/// 修饰键虚拟键码对应的修饰键；不是修饰键时为 None。
fn modifier(vk: u16) -> Option<fn(&mut Mods) -> &mut bool> {
    match vk {
        0x10 | 0xA0 | 0xA1 => Some(|m| &mut m.shift),
        0x11 | 0xA2 | 0xA3 => Some(|m| &mut m.ctrl),
        0x12 | 0xA4 | 0xA5 => Some(|m| &mut m.alt),
        0x5B | 0x5C => Some(|m| &mut m.cmd),
        _ => None,
    }
}

/// `held` 是否包含 `hold` 的全部修饰键。
fn holds(held: Mods, hold: Mods) -> bool {
    (!hold.ctrl || held.ctrl)
        && (!hold.alt || held.alt)
        && (!hold.shift || held.shift)
        && (!hold.cmd || held.cmd)
}

/// 按键对应的物理键：不随布局变化的键按虚拟键码，其余按扫描码；扫描码为 0（只带虚拟键码的注入）时按美式布局的虚拟键码。
pub fn key_for(vk: u16, scan: u16) -> Option<Key> {
    if let Some(k) = Key::ALL
        .iter()
        .copied()
        .find(|k| keymap::fixed_vk(*k) == Some(vk))
    {
        return Some(k);
    }
    if scan != 0
        && let Some(k) = Key::ALL
            .iter()
            .copied()
            .find(|k| keymap::fixed_vk(*k).is_none() && keymap::scancode(*k) == u32::from(scan))
    {
        return Some(k);
    }
    use Key::*;
    let letters = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    let digits = [
        Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    ];
    match vk {
        0x41..=0x5A => Some(letters[usize::from(vk - 0x41)]),
        0x30..=0x39 => Some(digits[usize::from(vk - 0x30)]),
        0xC0 => Some(Grave),
        0xBD => Some(Minus),
        0xBB => Some(Equal),
        0xDB => Some(LeftBracket),
        0xDD => Some(RightBracket),
        0xBA => Some(Semicolon),
        0xDE => Some(Quote),
        0xBC => Some(Comma),
        0xBE => Some(Period),
        0xBF => Some(Slash),
        0xDC => Some(Backslash),
        _ => None,
    }
}

/// 钩子回调的判定。`enabled` 为切换器是否启用；`passthrough` 只在触发组合出现且已启用时调用，为 true 时把组合交还给前台应用。
pub fn decide(
    state: &mut HookState,
    ev: KeyEvent,
    cfg: &HookConfig,
    enabled: bool,
    passthrough: impl FnOnce() -> bool,
) -> (Verdict, Vec<HookMsg>) {
    if ev.vk == VK_NOOP {
        state.fresh = false;
        return (Verdict::Pass, Vec::new());
    }
    if let Some(flag) = modifier(ev.vk) {
        *flag(&mut state.mods) = ev.down;
        state.fresh |= ev.down;
        let mut out = Vec::new();
        if let Some(s) = state.session.as_mut()
            && !ev.down
            && !s.released
            && !holds(state.mods, s.hold)
        {
            s.released = true;
            out.push(HookMsg::HoldReleased);
        }
        return (Verdict::Pass, out);
    }
    let key = key_for(ev.vk, ev.scan);
    if let Some(s) = state.session.as_ref() {
        if !ev.down {
            if state.passed.remove(&ev.vk) {
                return (Verdict::Pass, Vec::new());
            }
            state.pressed.remove(&ev.vk);
            return (Verdict::Swallow, Vec::new());
        }
        let nav = key.and_then(|k| session_key(&s.forward, k, state.mods));
        // 切换器用不到的组合键与功能键（F1–F24、PrintScreen）放行；系统已看到修饰键之后的键，不必再注入无操作键。
        let function_key = (0x70..=0x87).contains(&ev.vk) || ev.vk == 0x2C;
        if nav.is_none() && session_passthrough(state.mods, function_key) {
            state.passed.insert(ev.vk);
            state.fresh = false;
            return (Verdict::Pass, Vec::new());
        }
        let repeat = !state.pressed.insert(ev.vk);
        let mut out: Vec<HookMsg> = nav
            .map(|key| HookMsg::Key { key, repeat })
            .into_iter()
            .collect();
        if std::mem::take(&mut state.fresh) {
            out.push(HookMsg::InjectNoop);
        }
        return (Verdict::Swallow, out);
    }
    let trigger = key.filter(|_| ev.down).and_then(|k| {
        cfg.triggers
            .iter()
            .find(|t| t.shortcut.key == k && t.shortcut.mods == state.mods)
    });
    let Some(t) = trigger.filter(|_| enabled && !passthrough()) else {
        state.fresh &= !ev.down;
        return (Verdict::Pass, Vec::new());
    };
    let forward = cfg
        .triggers
        .iter()
        .find(|f| f.set == t.set && !f.reverse)
        .map_or(t.shortcut, |f| f.shortcut);
    state.session = Some(Session {
        forward,
        hold: forward.mods,
        released: false,
    });
    state.pressed.insert(ev.vk);
    let mut out = vec![HookMsg::Open {
        set: t.set,
        reverse: t.reverse,
        at_ms: ev.now_ms,
    }];
    if std::mem::take(&mut state.fresh) {
        out.push(HookMsg::InjectNoop);
    }
    (Verdict::Swallow, out)
}

/// 例外判定的纯函数部分：`rule` 为前台应用匹配到的例外规则（无匹配为 None），`fullscreen` 仅在规则为 Fullscreen 时调用。
pub fn passthrough(rule: Option<NoIntercept>, fullscreen: impl FnOnce() -> bool) -> bool {
    match rule {
        Some(NoIntercept::Frontmost) => true,
        Some(NoIntercept::Fullscreen) => fullscreen(),
        Some(NoIntercept::Never) | None => false,
    }
}

/// 把左右修饰键归一为通用虚拟键码（Raw Input 报告通用码，钩子报告左右码）。
pub fn normalize_vk(vk: u16) -> u16 {
    match vk {
        0xA0 | 0xA1 => 0x10,
        0xA2 | 0xA3 => 0x11,
        0xA4 | 0xA5 => 0x12,
        other => other,
    }
}

/// 单条输入的核对结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawCheck {
    Matched,
    Pending { deadline_ms: u64 },
}

/// 到期复核的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recheck {
    Matched,
    /// 未匹配，或记录溢出后无法确定：交给 probe 确认。
    Suspect,
}

/// 记录容量；有条目被覆盖时置溢出标记。
const MATCHER_CAPACITY: usize = 256;
/// 复核等待时间。
const RECHECK_MS: u64 = 50;

/// 主线程上的输入核对：钩子放行的键记为 (vk, down, time)，键盘 WM_INPUT 按同样三元组逐条核对。
#[derive(Debug, Default)]
pub struct InputMatcher {
    seen: VecDeque<(u16, bool, u32)>,
    overflowed: bool,
    pending: VecDeque<((u16, bool, u32), u64)>,
}

impl InputMatcher {
    /// 钩子回报一个放行的键。
    pub fn on_hook(&mut self, vk: u16, down: bool, time: u32) {
        self.seen.push_back((normalize_vk(vk), down, time));
        if self.seen.len() > MATCHER_CAPACITY {
            self.seen.pop_front();
            self.overflowed = true;
        }
    }

    /// 在已回报的记录里找到并消耗一条。
    fn take(&mut self, item: (u16, bool, u32)) -> bool {
        match self.seen.iter().position(|x| *x == item) {
            Some(i) => {
                self.seen.remove(i);
                true
            }
            None => false,
        }
    }

    /// Raw Input 收到一个键：找到相同三元组则消耗它；否则记为待复核，截止时间为 now_ms + 50。
    pub fn on_raw(&mut self, vk: u16, down: bool, time: u32, now_ms: u64) -> RawCheck {
        let item = (normalize_vk(vk), down, time);
        if self.take(item) {
            return RawCheck::Matched;
        }
        let deadline_ms = now_ms + RECHECK_MS;
        self.pending.push_back((item, deadline_ms));
        RawCheck::Pending { deadline_ms }
    }

    /// 处理所有已到截止时间的待复核输入；返回其中是否有 Suspect，以及剩余待复核里最早的截止时间。
    pub fn recheck_due(&mut self, now_ms: u64) -> (Option<Recheck>, Option<u64>) {
        let mut result = None;
        while let Some(&(item, deadline)) = self.pending.front() {
            if deadline > now_ms {
                break;
            }
            self.pending.pop_front();
            let r = if self.take(item) {
                Recheck::Matched
            } else {
                Recheck::Suspect
            };
            if result != Some(Recheck::Suspect) {
                result = Some(r);
            }
        }
        (result, self.pending.front().map(|(_, d)| *d))
    }

    /// 清空（钩子重装后）。
    pub fn clear(&mut self) {
        *self = InputMatcher::default();
    }
}

/// 主动探测的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Alive,
    Dead,
    Inconclusive,
}

/// 一次主动探测：注入的 0xE8 按下与抬起带本次编号（`dwExtraInfo`），只统计带这个编号的回报。
#[derive(Clone, Copy, Debug)]
pub struct ProbeTracker {
    id: usize,
    down: bool,
    up: bool,
}

impl ProbeTracker {
    /// 新建一次探测；`id` 为本次注入写入 `dwExtraInfo` 的编号。
    pub fn new(id: usize) -> Self {
        ProbeTracker {
            id,
            down: false,
            up: false,
        }
    }

    /// 钩子回报一个键（含其 `dwExtraInfo`）。
    pub fn on_hook(&mut self, vk: u16, down: bool, extra_info: usize) {
        if vk == VK_NOOP && extra_info == self.id {
            if down {
                self.down = true;
            } else {
                self.up = true;
            }
        }
    }

    /// `injected` 为 SendInput 的返回值：小于 2 → Inconclusive；本次编号的按下与抬起都收到 → Alive；否则 Dead。
    pub fn result(&self, injected: u32) -> Probe {
        if injected < 2 {
            Probe::Inconclusive
        } else if self.down && self.up {
            Probe::Alive
        } else {
            Probe::Dead
        }
    }
}

/// 录制时一个按键事件的处理结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordStep {
    /// 修饰键或抬起：放行，录制继续。
    Pass,
    /// 映射不了的按下：吞掉，录制继续。
    Swallow,
    /// 录制结束（按下被吞掉）：`shortcut` 为 `None` 表示不带修饰键的 Esc（取消）；`inject_noop` 时需注入无操作键，
    /// 避免系统把之前单独按下的 Alt、Win 当作激活菜单或开始菜单。
    Done {
        shortcut: Option<Shortcut>,
        inject_noop: bool,
    },
}

/// 录制快捷键：修饰键更新状态并放行，抬起放行；按下的非修饰键结束录制。
pub fn record(state: &mut HookState, ev: KeyEvent) -> RecordStep {
    if ev.vk == VK_NOOP {
        state.fresh = false;
        return RecordStep::Pass;
    }
    if let Some(flag) = modifier(ev.vk) {
        *flag(&mut state.mods) = ev.down;
        state.fresh |= ev.down;
        return RecordStep::Pass;
    }
    if !ev.down {
        return RecordStep::Pass;
    }
    let Some(key) = key_for(ev.vk, ev.scan) else {
        return RecordStep::Swallow;
    };
    let mods = state.mods;
    RecordStep::Done {
        shortcut: (key != Key::Escape || mods != Mods::default()).then_some(Shortcut { mods, key }),
        inject_noop: std::mem::take(&mut state.fresh),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALT: u16 = 0xA4;
    const SHIFT: u16 = 0xA0;
    const TAB: u16 = 0x09;
    const GRAVE: u16 = 0xC0;
    const W: u16 = 0x57;

    fn key(vk: u16, down: bool) -> KeyEvent {
        KeyEvent {
            vk,
            scan: 0,
            down,
            time: 0,
            now_ms: 0,
        }
    }

    #[test]
    fn record_takes_next_key_with_mods() {
        let mut st = HookState::default();
        assert_eq!(record(&mut st, key(ALT, true)), RecordStep::Pass);
        assert_eq!(
            record(&mut st, key(TAB, true)),
            RecordStep::Done {
                shortcut: Some("alt+tab".parse().unwrap()),
                inject_noop: true
            },
            "Alt 后第一个按键被吞，要注入无操作键防止激活菜单"
        );
    }

    #[test]
    fn record_escape_alone_cancels_and_keyup_passes() {
        let mut st = HookState::default();
        assert_eq!(record(&mut st, key(W, false)), RecordStep::Pass);
        assert_eq!(record(&mut st, key(SHIFT, true)), RecordStep::Pass);
        assert_eq!(record(&mut st, key(SHIFT, false)), RecordStep::Pass);
        assert_eq!(
            record(&mut st, key(0x1B, true)),
            RecordStep::Done {
                shortcut: None,
                inject_noop: true
            }
        );
    }

    #[test]
    fn record_swallows_unmapped_key() {
        let mut st = HookState::default();
        assert_eq!(record(&mut st, key(0xAD, true)), RecordStep::Swallow);
    }

    fn cfg(sets: &[(&str, bool, usize)]) -> HookConfig {
        HookConfig {
            triggers: sets
                .iter()
                .map(|(s, reverse, set)| TriggerSpec {
                    set: *set,
                    shortcut: s.parse().unwrap(),
                    reverse: *reverse,
                })
                .collect(),
        }
    }

    fn default_cfg() -> HookConfig {
        cfg(&[
            ("alt+tab", false, 0),
            ("alt+shift+tab", true, 0),
            ("alt+grave", false, 1),
            ("alt+shift+grave", true, 1),
        ])
    }

    fn ev(vk: u16, down: bool) -> KeyEvent {
        KeyEvent {
            vk,
            scan: 0,
            down,
            time: 0,
            now_ms: 7,
        }
    }

    /// 依次送入按键，返回每个事件的判定与消息。
    fn run(
        state: &mut HookState,
        c: &HookConfig,
        keys: &[(u16, bool)],
    ) -> Vec<(Verdict, Vec<HookMsg>)> {
        keys.iter()
            .map(|(vk, down)| decide(state, ev(*vk, *down), c, true, || false))
            .collect()
    }

    #[test]
    fn alt_tab_opens_swallows_and_injects_noop() {
        let mut s = HookState::default();
        let out = run(&mut s, &default_cfg(), &[(ALT, true), (TAB, true)]);
        assert_eq!(out[0], (Verdict::Pass, vec![]));
        assert_eq!(
            out[1],
            (
                Verdict::Swallow,
                vec![
                    HookMsg::Open {
                        set: 0,
                        reverse: false,
                        at_ms: 7
                    },
                    HookMsg::InjectNoop
                ]
            )
        );
        assert!(s.in_session());
    }

    #[test]
    fn reverse_and_second_set_and_grave_in_session() {
        let c = default_cfg();
        let mut s = HookState::default();
        let out = run(&mut s, &c, &[(ALT, true), (SHIFT, true), (TAB, true)]);
        assert_eq!(
            out[2].1[0],
            HookMsg::Open {
                set: 0,
                reverse: true,
                at_ms: 7
            }
        );
        let mut s = HookState::default();
        let out = run(
            &mut s,
            &c,
            &[
                (ALT, true),
                (GRAVE, true),
                (GRAVE, false),
                (GRAVE, true),
                (GRAVE, false),
                (SHIFT, true),
                (GRAVE, true),
                (SHIFT, false),
                (TAB, true),
            ],
        );
        assert_eq!(
            out[1].1[0],
            HookMsg::Open {
                set: 1,
                reverse: false,
                at_ms: 7
            }
        );
        assert_eq!(
            out[3].1,
            vec![HookMsg::Key {
                key: NavKey::Next,
                repeat: false
            }]
        );
        // 会话中新按下的 Shift 之后第一个被吞的键前注入无操作键（见 fresh_modifier_gets_noop_before_first_swallowed_key）。
        assert_eq!(
            out[6].1,
            vec![
                HookMsg::Key {
                    key: NavKey::Prev,
                    repeat: false
                },
                HookMsg::InjectNoop
            ]
        );
        assert_eq!(
            out[8].1,
            vec![HookMsg::Key {
                key: NavKey::Next,
                repeat: false
            }]
        );
    }

    #[test]
    fn passthrough_and_disabled_pass() {
        let c = default_cfg();
        let mut s = HookState::default();
        decide(&mut s, ev(ALT, true), &c, true, || false);
        assert_eq!(
            decide(&mut s, ev(TAB, true), &c, true, || true),
            (Verdict::Pass, vec![])
        );
        assert!(!s.in_session());
        let mut called = false;
        assert_eq!(
            decide(&mut s, ev(TAB, true), &c, false, || {
                called = true;
                false
            }),
            (Verdict::Pass, vec![])
        );
        assert!(!called && !s.in_session());
    }

    #[test]
    fn session_maps_keys_and_repeat() {
        let mut s = HookState::default();
        let out = run(
            &mut s,
            &default_cfg(),
            &[
                (ALT, true),
                (TAB, true),
                (W, true),
                (W, true),
                (W, false),
                (0x25, true),
            ],
        );
        assert_eq!(
            out[2],
            (
                Verdict::Swallow,
                vec![HookMsg::Key {
                    key: NavKey::Action(tabtile_core::switcher::ActionKey::Close),
                    repeat: false
                }]
            )
        );
        assert_eq!(
            out[3].1,
            vec![HookMsg::Key {
                key: NavKey::Action(tabtile_core::switcher::ActionKey::Close),
                repeat: true
            }]
        );
        assert_eq!(out[4], (Verdict::Swallow, vec![]));
        assert_eq!(
            out[5].1,
            vec![HookMsg::Key {
                key: NavKey::Left,
                repeat: false
            }]
        );
    }

    #[test]
    fn release_emits_hold_released_once() {
        let mut s = HookState::default();
        let out = run(
            &mut s,
            &default_cfg(),
            &[
                (ALT, true),
                (TAB, true),
                (ALT, false),
                (ALT, true),
                (ALT, false),
            ],
        );
        assert_eq!(out[2], (Verdict::Pass, vec![HookMsg::HoldReleased]));
        assert_eq!(out[4], (Verdict::Pass, vec![]));
    }

    /// 会话中切换器不用的键：带 Ctrl、Alt、Win 的组合与功能键（F1–F24、PrintScreen）连同抬起一起放行，让截图等全局快捷键
    /// 可用；不带这些修饰键的键（松开 Alt 后按字母、只按 Shift 加字母）按下与抬起都吞掉，以免输进后面的应用。
    #[test]
    fn other_keys_in_session_pass_only_as_combo_or_function_key() {
        const A: u16 = 0x41;
        const S: u16 = 0x53;
        const LWIN: u16 = 0x5B;
        let mut s = HookState::default();
        let out = run(
            &mut s,
            &default_cfg(),
            &[
                (ALT, true),
                (TAB, true),
                (A, true),
                (A, false),
                (ALT, false),
                (0x74, true),
                (0x74, false),
                (0x2C, true),
                (0x2C, false),
                (A, true),
                (A, false),
                (SHIFT, true),
                (A, true),
                (A, false),
                (SHIFT, false),
                (LWIN, true),
                (SHIFT, true),
                (S, true),
                (S, false),
                (W, true),
            ],
        );
        let verdicts: Vec<Verdict> = out.iter().map(|o| o.0).collect();
        use Verdict::{Pass, Swallow};
        assert_eq!(
            verdicts,
            [
                Pass, Swallow, Pass, Pass, Pass, Pass, Pass, Pass, Pass, Swallow, Swallow, Pass,
                Swallow, Swallow, Pass, Pass, Pass, Pass, Pass, Swallow,
            ]
        );
        // 放行的组合让系统看到了修饰键之后的键，不再注入无操作键；Win+W 仍是关闭动作。
        assert!(out[2].1.is_empty() && out[17].1.is_empty());
        assert_eq!(
            out[19].1,
            vec![HookMsg::Key {
                key: NavKey::Action(tabtile_core::switcher::ActionKey::Close),
                repeat: false
            }]
        );
        // 会话外的普通键放行。
        let mut s = HookState::default();
        assert_eq!(
            run(&mut s, &default_cfg(), &[(W, true)])[0],
            (Verdict::Pass, vec![])
        );
    }

    #[test]
    fn fresh_modifier_gets_noop_before_first_swallowed_key() {
        // 会话中按下 Shift 后第一个被吞的键前注入一次（否则输入法把单独的 Shift 当作中英切换）；之后不再重复。
        let mut s = HookState::default();
        let prev = HookMsg::Key {
            key: NavKey::Prev,
            repeat: false,
        };
        let out = run(
            &mut s,
            &default_cfg(),
            &[
                (ALT, true),
                (TAB, true),
                (TAB, false),
                (TAB, true),
                (TAB, false),
                (SHIFT, true),
                (TAB, true),
                (TAB, false),
                (TAB, true),
                (SHIFT, false),
            ],
        );
        assert!(out[1].1.contains(&HookMsg::InjectNoop));
        assert!(
            !out[3].1.contains(&HookMsg::InjectNoop),
            "Alt 已注入过，不重复"
        );
        assert_eq!(out[6].1, vec![prev, HookMsg::InjectNoop]);
        assert_eq!(out[8].1, vec![prev]);
    }

    #[test]
    fn non_alt_trigger_injects_noop_and_seen_noop_clears() {
        // Ctrl、Win 作为按住键时同样注入（Win 单独抬起会打开开始菜单）。
        let c = cfg(&[("ctrl+f12", false, 0), ("cmd+tab", false, 1)]);
        let mut s = HookState::default();
        let out = run(&mut s, &c, &[(0xA2, true), (0x7B, true)]);
        assert!(out[1].1.contains(&HookMsg::InjectNoop));
        let mut s = HookState::default();
        let out = run(&mut s, &c, &[(0x5B, true), (TAB, true)]);
        assert!(out[1].1.contains(&HookMsg::InjectNoop));
        // 系统已经看到修饰键之后的其他键（含无操作键本身）时不再注入。
        let mut s = HookState::default();
        let out = run(
            &mut s,
            &default_cfg(),
            &[(ALT, true), (VK_NOOP, true), (VK_NOOP, false), (TAB, true)],
        );
        assert!(!out[3].1.contains(&HookMsg::InjectNoop));
    }

    #[test]
    fn noop_key_passes() {
        let mut s = HookState::default();
        let out = run(
            &mut s,
            &default_cfg(),
            &[(ALT, true), (TAB, true), (VK_NOOP, true), (VK_NOOP, false)],
        );
        assert_eq!(out[2], (Verdict::Pass, vec![]));
        assert_eq!(out[3], (Verdict::Pass, vec![]));
    }

    #[test]
    fn input_matcher_rules() {
        let mut m = InputMatcher::default();
        m.on_hook(0x41, true, 100);
        assert_eq!(m.on_raw(0x41, true, 100, 0), RawCheck::Matched);
        // 同一时刻的按下与抬起各自匹配。
        m.on_hook(0x42, true, 200);
        m.on_hook(0x42, false, 200);
        assert_eq!(m.on_raw(0x42, false, 200, 0), RawCheck::Matched);
        assert_eq!(m.on_raw(0x42, true, 200, 0), RawCheck::Matched);
        // 原始输入先到、钩子回报随后到：复核时匹配。
        assert_eq!(
            m.on_raw(0x43, true, 300, 1000),
            RawCheck::Pending { deadline_ms: 1050 }
        );
        m.on_hook(0x43, true, 300);
        assert_eq!(m.recheck_due(1050), (Some(Recheck::Matched), None));
        // 没有对应回报：到期为 Suspect。
        assert_eq!(
            m.on_raw(0x44, true, 400, 2000),
            RawCheck::Pending { deadline_ms: 2050 }
        );
        assert_eq!(m.recheck_due(2049), (None, Some(2050)));
        assert_eq!(m.recheck_due(2050), (Some(Recheck::Suspect), None));
        // 反例：会话中吞掉 5 个键（既无回报也无原始输入），之后钩子失效，下一个原始输入到期为 Suspect。
        let mut m = InputMatcher::default();
        for t in 0..5 {
            m.on_hook(0x10, true, t);
            m.on_raw(0x10, true, t, 0);
        }
        assert_eq!(
            m.on_raw(0x75, true, 900, 3000),
            RawCheck::Pending { deadline_ms: 3050 }
        );
        assert_eq!(m.recheck_due(3050).0, Some(Recheck::Suspect));
    }

    #[test]
    fn matcher_overflow_is_suspect_not_dead() {
        let mut m = InputMatcher::default();
        for t in 0..300 {
            m.on_hook(0x41, true, t);
        }
        let mut suspect = false;
        for t in 0..300 {
            if let RawCheck::Pending { .. } = m.on_raw(0x41, true, t, 0) {
                suspect |= m.recheck_due(100).0 == Some(Recheck::Suspect);
            }
        }
        assert!(suspect, "前 44 条被覆盖，应得到 Suspect 而不是直接判定失效");
    }

    #[test]
    fn recheck_timer_uses_earliest_deadline() {
        let mut m = InputMatcher::default();
        m.on_raw(0x41, true, 1, 0);
        m.on_raw(0x42, true, 2, 30);
        assert_eq!(m.recheck_due(50), (Some(Recheck::Suspect), Some(80)));
        assert_eq!(m.recheck_due(80), (Some(Recheck::Suspect), None));
    }

    #[test]
    fn probe_tracker_rules() {
        let mut p = ProbeTracker::new(9);
        p.on_hook(VK_NOOP, true, 9);
        p.on_hook(VK_NOOP, false, 9);
        assert_eq!(p.result(2), Probe::Alive);
        let mut p = ProbeTracker::new(9);
        p.on_hook(VK_NOOP, true, 9);
        assert_eq!(p.result(2), Probe::Dead);
        // 混入一对普通 0xE8：仍按本次编号判断。
        let mut p = ProbeTracker::new(9);
        p.on_hook(VK_NOOP, true, 0);
        p.on_hook(VK_NOOP, true, 9);
        p.on_hook(VK_NOOP, false, 0);
        p.on_hook(VK_NOOP, false, 9);
        assert_eq!(p.result(2), Probe::Alive);
        // 只有普通 0xE8 的回报不能代替。
        let mut p = ProbeTracker::new(9);
        p.on_hook(VK_NOOP, true, 0);
        p.on_hook(VK_NOOP, false, 0);
        assert_eq!(p.result(2), Probe::Dead);
        assert_eq!(ProbeTracker::new(9).result(0), Probe::Inconclusive);
        assert_eq!(ProbeTracker::new(9).result(1), Probe::Inconclusive);
    }

    #[test]
    fn key_for_mapping() {
        assert_eq!(key_for(0x09, 0x0F), Some(Key::Tab));
        assert_eq!(key_for(0x57, 0), Some(Key::W));
        assert_eq!(
            key_for(0x41, 0x10),
            Some(Key::Q),
            "扫描码优先（AZERTY 上 Q 键位产生 VK A）"
        );
        assert_eq!(key_for(0xC0, 0), Some(Key::Grave));
        assert_eq!(key_for(0x25, 0), Some(Key::Left));
    }
}
