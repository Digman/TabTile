//! 标签列表会话：按窗口分段的标签行、选中与导航、确认切换，以及 W 关闭标签页的确认与结果处理。

use crate::repeat::WindowKey;
use crate::switcher::{
    ActionKey, Input, NavKey, QUIT_CONFIRM_MS, TabClose, TabId, TabInfo, TabRead, TabRef, TabStrip,
    TabTarget,
};

/// 标签列表里的一段（一个窗口）。`number` 为打开时的位置 + 1，本会话内不变（别的段移除后也不重排）；
/// `current` 为打开时这一段是否前台窗口，之后不随焦点变化；`entry` 为真时 `tabs` 恰好一项（窗口项）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabWindow {
    pub key: WindowKey,
    pub number: usize,
    pub current: bool,
    pub entry: bool,
    pub tabs: Vec<TabInfo>,
}

/// 关闭前要再按一次 W 的原因，优先级 `Final` > `WindowLast` > `Active`：全列表只剩这一行、
/// 所在窗口只剩这一个标签（关掉即关窗口）、它是所在窗口的当前标签。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmKind {
    Active,
    WindowLast,
    Final,
}

/// 标签会话的输出。
#[derive(Clone, Debug, PartialEq)]
pub enum TabOutput {
    /// 重画浮层。
    Redraw,
    /// 关闭浮层，不切换。
    Close,
    /// 切到标签 `tab`；`select` 为真表示它不是所在窗口已知的当前标签，要先在浏览器里选中它。
    Switch { tab: TabRef, select: bool },
    /// 切到窗口（选中的是窗口项）。
    Window(WindowKey),
    /// 关闭标签页；结果经 `TabSession::closed` 送回。
    CloseTab(TabTarget),
    /// 这一行不能在这里关闭（窗口项，或所在窗口当前标签未知），只提示。
    CloseRefused,
}

/// 一次标签列表会话。选中项按 (段, 段内序号) 保存，对外换算成全局序号（段头不占号）；段即浏览器窗口，← / → 在段之间跳。
#[derive(Debug)]
pub struct TabSession {
    windows: Vec<TabWindow>,
    selected: (usize, usize),
    keep_open: bool,
    mouse_moved: bool,
    /// 最近的前台窗口；None 表示未知。
    focus: Option<WindowKey>,
    /// 等待第二次 W 的目标、原因与截止时刻。
    confirm: Option<(TabTarget, ConfirmKind, u64)>,
    closing: Option<TabTarget>,
    reselect: bool,
}

impl TabSession {
    /// 新建会话；`strips` 为空返回 None。各段的 `tabs` 非空（`checked` 把空读取记为读不了）。
    /// 窗口顺序照传入；`current` 为打开时的前台窗口，只有第一段是它时才算当前窗口。
    /// 第一段是当前窗口且其当前行已知（窗口项那一行算当前）时，正向选它的下一行、反向选上一行，两头回绕；
    /// 否则选第一段首行。`keep_open` 为真时松开修饰键不确认。
    pub fn open(
        strips: Vec<TabStrip>,
        current: Option<WindowKey>,
        reverse: bool,
        keep_open: bool,
    ) -> Option<TabSession> {
        if strips.is_empty() {
            return None;
        }
        let windows = strips
            .into_iter()
            .enumerate()
            .map(|(i, s)| TabWindow {
                key: s.window,
                number: i + 1,
                current: i == 0 && Some(s.window) == current,
                entry: s.entry,
                tabs: s.tabs,
            })
            .collect();
        let mut session = TabSession {
            windows,
            selected: (0, 0),
            keep_open,
            mouse_moved: false,
            focus: current,
            confirm: None,
            closing: None,
            reselect: false,
        };
        let first = &session.windows[0];
        let active = if first.entry {
            Some(0)
        } else {
            first.tabs.iter().position(|t| t.active == Some(true))
        };
        if let Some(a) = active.filter(|_| first.current) {
            let len = session.tab_count();
            let g = if reverse {
                (a + len - 1) % len
            } else {
                (a + 1) % len
            };
            session.selected = session.locate(g);
        }
        Some(session)
    }

    /// 处理一个输入，返回要执行的输出。关闭进行中只有 Esc、点击浮层外、松开（非保持打开）起作用，
    /// 都关闭浮层；`MouseMoved` 照常记下。`Input::Refresh` 不用于标签会话，忽略。
    pub fn input(&mut self, input: Input) -> Vec<TabOutput> {
        match input {
            // 关闭进行中不会有确认（发出关闭时已清除），第一次 Esc 只撤销确认。
            Input::Key {
                key: NavKey::Escape,
                ..
            } => {
                if self.confirm.take().is_some() {
                    vec![TabOutput::Redraw]
                } else {
                    vec![TabOutput::Close]
                }
            }
            Input::ClickOutside => vec![TabOutput::Close],
            Input::HoldReleased if self.keep_open => Vec::new(),
            Input::HoldReleased if self.closing.is_some() || self.reselect => {
                vec![TabOutput::Close]
            }
            Input::HoldReleased => {
                self.confirm = None;
                self.confirm_selected()
            }
            // 平台只发一次 MouseMoved，关闭进行中也要记下，否则之后的悬停一直无效。
            Input::MouseMoved => {
                self.mouse_moved = true;
                Vec::new()
            }
            _ if self.closing.is_some() => Vec::new(),
            Input::Key {
                key,
                repeat,
                now_ms,
            } => self.key(key, repeat, now_ms),
            Input::Reopen => self.select((self.selected() + 1) % self.tab_count()),
            Input::Hover(i) if self.mouse_moved && i < self.tab_count() => self.select(i),
            Input::Click(i) if i < self.tab_count() => {
                self.selected = self.locate(i);
                self.reselect = false;
                self.confirm = None;
                self.confirm_selected()
            }
            Input::Hover(_) | Input::Click(_) | Input::Refresh { .. } => Vec::new(),
            Input::Tick { now_ms } => match self.confirm {
                Some((_, _, deadline)) if now_ms >= deadline => {
                    self.confirm = None;
                    vec![TabOutput::Redraw]
                }
                _ => Vec::new(),
            },
        }
    }

    /// 关闭进行中以外的按键。Down / Up 不回绕；← / → 跳到上一个 / 下一个窗口（两头回绕），只有一个窗口时不动；
    /// 要求重选时 Enter、W 无效；W 以外的操作键与按住重复的 W 忽略。
    fn key(&mut self, key: NavKey, repeat: bool, now_ms: u64) -> Vec<TabOutput> {
        let len = self.tab_count();
        let g = self.selected();
        let n = self.windows.len();
        match key {
            NavKey::Next => self.select((g + 1) % len),
            NavKey::Prev => self.select((g + len - 1) % len),
            NavKey::Left | NavKey::Right if n < 2 => Vec::new(),
            NavKey::Right => self.select(self.landing((self.selected.0 + 1) % n)),
            NavKey::Left => self.select(self.landing((self.selected.0 + n - 1) % n)),
            NavKey::Down => self.select((g + 1).min(len - 1)),
            NavKey::Up => self.select(g.saturating_sub(1)),
            NavKey::Enter if self.reselect => Vec::new(),
            NavKey::Enter => {
                self.confirm = None;
                self.confirm_selected()
            }
            NavKey::Action(ActionKey::Close) if !repeat && !self.reselect => self.close_key(now_ms),
            // Esc 已在 `input` 里处理。
            NavKey::Action(_) | NavKey::Escape => Vec::new(),
        }
    }

    /// 改选第 `g` 行并重画；选中不变时不输出，但要求重选时照样清除标记并重画。改选撤销确认。
    fn select(&mut self, g: usize) -> Vec<TabOutput> {
        if g == self.selected() && !self.reselect {
            return Vec::new();
        }
        self.selected = self.locate(g);
        self.reselect = false;
        self.confirm = None;
        vec![TabOutput::Redraw]
    }

    /// 确认选中行：焦点窗口那一段的当前行只关闭浮层；窗口项切窗口；已知的当前标签直接切过去，
    /// 其余（含当前未知的窗口）先选中再切。焦点未知时不当作已在前台。
    fn confirm_selected(&self) -> Vec<TabOutput> {
        let (s, i) = self.selected;
        let w = &self.windows[s];
        let active = w.entry || w.tabs[i].active == Some(true);
        if active && self.focus == Some(w.key) {
            return vec![TabOutput::Close];
        }
        if w.entry {
            return vec![TabOutput::Window(w.key)];
        }
        vec![TabOutput::Switch {
            tab: TabRef {
                window: w.key,
                id: w.tabs[i].id,
            },
            select: !active,
        }]
    }

    /// W：窗口项或所在窗口当前未知时拒绝；需要确认时第一次只登记，同一目标在截止前再按才发出关闭。
    fn close_key(&mut self, now_ms: u64) -> Vec<TabOutput> {
        let (s, i) = self.selected;
        let w = &self.windows[s];
        let Some(active) = w.tabs[i].active.filter(|_| !w.entry) else {
            return vec![TabOutput::CloseRefused];
        };
        let target = TabTarget {
            window: w.key,
            id: w.tabs[i].id,
            index: i,
            count: w.tabs.len(),
            active,
        };
        let kind = if self.tab_count() == 1 {
            Some(ConfirmKind::Final)
        } else if target.count == 1 {
            Some(ConfirmKind::WindowLast)
        } else if active {
            Some(ConfirmKind::Active)
        } else {
            None
        };
        let Some(kind) = kind else {
            self.closing = Some(target);
            return vec![TabOutput::CloseTab(target)];
        };
        match self.confirm {
            Some((pending, _, deadline)) if pending == target && now_ms < deadline => {
                self.confirm = None;
                self.closing = Some(target);
                // 同时重画去掉提示：关闭失败时浮层不能停在“再按 W”。
                vec![TabOutput::CloseTab(target), TabOutput::Redraw]
            }
            _ => {
                self.confirm = Some((target, kind, now_ms + QUIT_CONFIRM_MS));
                vec![TabOutput::Redraw]
            }
        }
    }

    /// 送回关闭结果；`target` 不是进行中的关闭时忽略。都清除关闭中与确认状态。
    /// `Closed` 替换该段后依次选原右邻、原左邻（按身份），都不在则夹紧到原位置；`Changed` 替换后原选中身份
    /// 仍在则选它，否则夹紧到原位置，并要求重选；读不了时不动列表、要求重选。窗口没了（`Gone`）移除该段，
    /// 选下一段首行，没有下一段选上一段末行，全空时关闭浮层。`Failed` 不动列表；`Blocked`、`Unsure` 关闭浮层。
    pub fn closed(&mut self, target: &TabTarget, result: TabClose) -> Vec<TabOutput> {
        if self.closing != Some(*target) {
            return Vec::new();
        }
        self.closing = None;
        self.confirm = None;
        let (read, changed) = match result {
            TabClose::Failed => return vec![TabOutput::Redraw],
            TabClose::Blocked | TabClose::Unsure => return vec![TabOutput::Close],
            TabClose::Closed(read) => (read, false),
            TabClose::Changed(read) => (read, true),
        };
        // 关闭进行中不改选，选中行就是关闭目标；要求重选时 W 无效，所以此前不会有重选标记。
        let (s, index) = self.selected;
        self.reselect = changed;
        let (tabs, entry) = match read {
            TabRead::Tabs(tabs) => (tabs, false),
            TabRead::Window(tab) => (vec![tab], true),
            TabRead::Unreadable => {
                self.reselect = true;
                return vec![TabOutput::Redraw];
            }
            TabRead::Gone => {
                self.windows.remove(s);
                if self.windows.is_empty() {
                    return vec![TabOutput::Close];
                }
                self.selected = match self.windows.get(s) {
                    Some(_) => (s, 0),
                    None => (s - 1, self.windows[s - 1].tabs.len() - 1),
                };
                return vec![TabOutput::Redraw];
            }
        };
        let old = &self.windows[s].tabs;
        let right = old.get(index + 1).map(|t| t.id);
        let left = index.checked_sub(1).map(|j| old[j].id);
        let pos = |id: TabId| tabs.iter().position(|t| t.id == id);
        let kept = if changed {
            pos(target.id)
        } else {
            right.and_then(pos).or_else(|| left.and_then(pos))
        };
        let i = kept.unwrap_or(index.min(tabs.len() - 1));
        let window = &mut self.windows[s];
        window.tabs = tabs;
        window.entry = entry;
        self.selected = (s, i);
        vec![TabOutput::Redraw]
    }

    /// 撤销进行中的确认（如浮层被别的原因重画）；有确认被撤销时返回 true。
    pub fn cancel_confirm(&mut self) -> bool {
        self.confirm.take().is_some()
    }

    /// 记下最近的前台窗口（None 为未知）；确认时据此判断选中的当前行是否已在前台。
    pub fn set_focus(&mut self, focus: Option<WindowKey>) {
        self.focus = focus;
    }

    /// 各段，按显示顺序。
    pub fn windows(&self) -> &[TabWindow] {
        &self.windows
    }

    /// 行数（窗口项算一行）。
    pub fn tab_count(&self) -> usize {
        self.windows.iter().map(|w| w.tabs.len()).sum()
    }

    /// 选中行的全局序号（段头不占号）。
    pub fn selected(&self) -> usize {
        let (s, i) = self.selected;
        self.windows[..s]
            .iter()
            .map(|w| w.tabs.len())
            .sum::<usize>()
            + i
    }

    /// 等待第二次 W 的原因；没有进行中的确认时为 None。
    pub fn confirm(&self) -> Option<ConfirmKind> {
        self.confirm.map(|(_, kind, _)| kind)
    }

    /// 确认的截止时刻（`now_ms` 时钟）；没有进行中的确认时为 None。
    pub fn confirm_deadline(&self) -> Option<u64> {
        self.confirm.map(|(_, _, deadline)| deadline)
    }

    /// 已发出、还没送回结果的关闭目标。
    pub fn closing(&self) -> Option<TabTarget> {
        self.closing
    }

    /// 关闭结果显示列表已变化，要先改选（导航、悬停或点击）才能再按 W、Enter 或松开切换。
    pub fn needs_reselect(&self) -> bool {
        self.reselect
    }

    /// 跳到第 `s` 段时选中的全局序号：该窗口的当前行（窗口项那一行算当前），当前未知时取首行。
    /// 停在当前标签，确认时即原样切到那个窗口。
    fn landing(&self, s: usize) -> usize {
        let w = &self.windows[s];
        let row = if w.entry {
            0
        } else {
            w.tabs
                .iter()
                .position(|t| t.active == Some(true))
                .unwrap_or(0)
        };
        self.windows[..s]
            .iter()
            .map(|w| w.tabs.len())
            .sum::<usize>()
            + row
    }

    /// 全局序号 `g` 对应的 (段, 段内序号)；超出时取最后一行。
    fn locate(&self, mut g: usize) -> (usize, usize) {
        for (s, w) in self.windows.iter().enumerate() {
            if g < w.tabs.len() {
                return (s, g);
            }
            g -= w.tabs.len();
        }
        let last = self.windows.len() - 1;
        (last, self.windows[last].tabs.len() - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W1: WindowKey = 10;
    const W2: WindowKey = 11;
    const W3: WindowKey = 12;

    fn t(id: u64, active: Option<bool>) -> TabInfo {
        TabInfo {
            id: TabId(id),
            title: format!("t{id}"),
            active,
        }
    }

    /// 窗口 `key` 的标签 `ids`；`active` 为当前标签的身份，None 表示该窗口当前未知（全部 None）。
    fn tabs(ids: &[u64], active: Option<u64>) -> Vec<TabInfo> {
        ids.iter()
            .map(|&id| t(id, active.map(|a| a == id)))
            .collect()
    }

    fn strip(key: WindowKey, ids: &[u64], active: Option<u64>) -> TabStrip {
        TabStrip {
            window: key,
            tabs: tabs(ids, active),
            entry: false,
        }
    }

    fn entry(key: WindowKey, id: u64) -> TabStrip {
        TabStrip {
            window: key,
            tabs: vec![t(id, Some(true))],
            entry: true,
        }
    }

    fn key(k: NavKey, now_ms: u64) -> Input {
        Input::Key {
            key: k,
            repeat: false,
            now_ms,
        }
    }

    fn w(now_ms: u64) -> Input {
        key(NavKey::Action(ActionKey::Close), now_ms)
    }

    fn open(strips: Vec<TabStrip>, current: Option<WindowKey>) -> TabSession {
        TabSession::open(strips, current, false, false).unwrap()
    }

    /// 选中行的标签身份。
    fn sel_id(s: &TabSession) -> u64 {
        let mut g = s.selected();
        for w in s.windows() {
            if g < w.tabs.len() {
                return w.tabs[g].id.0;
            }
            g -= w.tabs.len();
        }
        panic!("选中越界");
    }

    /// 对选中行按 W，需要确认时再按一次，返回关闭目标。
    fn close_selected(s: &mut TabSession) -> TabTarget {
        let out = s.input(w(0));
        if s.closing().is_none() {
            assert_eq!(out, vec![TabOutput::Redraw]);
            s.input(w(1));
        }
        s.closing().expect("应已发出关闭")
    }

    #[test]
    fn opens_on_tab_after_active() {
        let strips = || {
            vec![
                strip(W1, &[1, 2, 3, 4], Some(2)),
                strip(W2, &[5, 6], Some(5)),
            ]
        };
        assert_eq!(open(strips(), Some(W1)).selected(), 2);
        let s = TabSession::open(strips(), Some(W1), true, false).unwrap();
        assert_eq!(s.selected(), 0);
    }

    #[test]
    fn active_last_goes_to_next_window_first() {
        let s = open(
            vec![
                strip(W1, &[1, 2, 3, 4], Some(4)),
                strip(W2, &[5, 6], Some(5)),
            ],
            Some(W1),
        );
        assert_eq!(s.selected(), 4);
    }

    #[test]
    fn last_window_end_wraps_to_first() {
        let s = open(vec![strip(W1, &[1, 2], Some(2))], Some(W1));
        assert_eq!(s.selected(), 0);
    }

    #[test]
    fn reverse_from_first_wraps_to_last() {
        let s = TabSession::open(
            vec![strip(W1, &[1, 2], Some(1)), strip(W2, &[3, 4], Some(3))],
            Some(W1),
            true,
            false,
        )
        .unwrap();
        assert_eq!(s.selected(), 3);
    }

    #[test]
    fn no_strips_is_none() {
        assert!(TabSession::open(vec![], Some(W1), false, false).is_none());
    }

    #[test]
    fn current_window_missing_selects_first_tab() {
        let strips = || vec![strip(W1, &[1, 2], Some(2)), strip(W2, &[3, 4], Some(3))];
        for reverse in [false, true] {
            let s = TabSession::open(strips(), Some(19), reverse, false).unwrap();
            assert_eq!(s.selected(), 0);
            assert!(!s.windows()[0].current);
        }
    }

    #[test]
    fn current_active_unknown_selects_first_tab() {
        for reverse in [false, true] {
            let single =
                TabSession::open(vec![strip(W1, &[1, 2, 3], None)], Some(W1), reverse, false)
                    .unwrap();
            assert_eq!(single.selected(), 0);
            let multi = TabSession::open(
                vec![strip(W1, &[1, 2], None), strip(W2, &[3, 4], Some(4))],
                Some(W1),
                reverse,
                false,
            )
            .unwrap();
            assert_eq!(multi.selected(), 0);
            assert!(multi.windows()[0].current);
        }
    }

    #[test]
    fn current_window_entry_opens_on_next_section() {
        let strips = || vec![entry(W1, 1), strip(W2, &[2, 3], Some(2))];
        assert_eq!(open(strips(), Some(W1)).selected(), 1);
        let s = TabSession::open(strips(), Some(W1), true, false).unwrap();
        assert_eq!(s.selected(), 2);
    }

    #[test]
    fn w_in_unknown_active_window_refused() {
        let mut s = open(
            vec![strip(W1, &[1, 2], Some(2)), strip(W2, &[3, 4], None)],
            Some(W1),
        );
        assert_eq!(s.selected(), 2);
        assert_eq!(s.input(w(0)), vec![TabOutput::CloseRefused]);
        assert_eq!(s.closing(), None);
        assert_eq!(s.confirm(), None);
    }

    #[test]
    fn entry_row_switches_window_and_w_refused() {
        let strips = || vec![strip(W1, &[1, 2], Some(2)), entry(W2, 9)];
        let mut s = open(strips(), Some(W1));
        assert_eq!(s.selected(), 2);
        assert_eq!(s.input(key(NavKey::Enter, 0)), vec![TabOutput::Window(W2)]);
        let mut s = open(strips(), Some(W1));
        assert_eq!(s.input(w(0)), vec![TabOutput::CloseRefused]);
        assert_eq!(s.closing(), None);
    }

    #[test]
    fn unknown_active_window_switch_selects() {
        let mut s = open(
            vec![strip(W1, &[1, 2], Some(2)), strip(W2, &[3, 4], None)],
            Some(W1),
        );
        assert_eq!(
            s.input(key(NavKey::Enter, 0)),
            vec![TabOutput::Switch {
                tab: TabRef {
                    window: W2,
                    id: TabId(3)
                },
                select: true
            }]
        );
    }

    #[test]
    fn numbers_stable_after_section_removed() {
        let mut s = open(
            vec![
                strip(W1, &[1, 2], Some(2)),
                strip(W2, &[3], Some(3)),
                strip(W3, &[4, 5], Some(5)),
            ],
            Some(W1),
        );
        assert_eq!(sel_id(&s), 3);
        let target = close_selected(&mut s);
        assert_eq!(
            s.closed(&target, TabClose::Closed(TabRead::Gone)),
            vec![TabOutput::Redraw]
        );
        let numbers: Vec<usize> = s.windows().iter().map(|w| w.number).collect();
        assert_eq!(numbers, [1, 3]);
    }

    #[test]
    fn navigation_wraps_only_for_next_prev_reopen() {
        let mut s = open(
            vec![strip(W1, &[1, 2], Some(1)), strip(W2, &[3, 4], Some(3))],
            Some(W1),
        );
        assert_eq!(s.selected(), 1);
        assert_eq!(s.input(key(NavKey::Next, 0)), vec![TabOutput::Redraw]);
        s.input(key(NavKey::Next, 0));
        assert_eq!(s.selected(), 3);
        s.input(key(NavKey::Next, 0));
        assert_eq!(s.selected(), 0);
        s.input(key(NavKey::Prev, 0));
        assert_eq!(s.selected(), 3);
        s.input(Input::Reopen);
        assert_eq!(s.selected(), 0);
        s.input(key(NavKey::Prev, 0));
        assert_eq!(s.selected(), 3);
        assert_eq!(s.input(key(NavKey::Down, 0)), vec![]);
        assert_eq!(s.selected(), 3);
        s.input(key(NavKey::Up, 0));
        s.input(key(NavKey::Up, 0));
        s.input(key(NavKey::Up, 0));
        assert_eq!(s.selected(), 0);
        assert_eq!(s.input(key(NavKey::Up, 0)), vec![]);
        assert_eq!(s.selected(), 0);
        s.input(key(NavKey::Down, 0));
        assert_eq!(s.selected(), 1);
    }

    /// ← / → 跳到上一个 / 下一个窗口的当前标签（当前未知取首行），两头回绕；以选中行所在的段为起点；按住重复同样一次一个窗口。
    #[test]
    fn left_right_jump_windows_and_wrap() {
        let mut s = open(
            vec![
                strip(W1, &[1, 2, 3], Some(1)),
                strip(W2, &[4, 5], Some(5)),
                strip(W3, &[6, 7], None),
            ],
            Some(W1),
        );
        assert_eq!(s.selected(), 1);
        assert_eq!(s.input(key(NavKey::Right, 0)), vec![TabOutput::Redraw]);
        assert_eq!(s.selected(), 4);
        let repeat = Input::Key {
            key: NavKey::Right,
            repeat: true,
            now_ms: 0,
        };
        s.input(repeat);
        assert_eq!(s.selected(), 5);
        s.input(key(NavKey::Right, 0));
        assert_eq!(s.selected(), 0);
        s.input(key(NavKey::Left, 0));
        assert_eq!(s.selected(), 5);
        s.input(key(NavKey::Up, 0));
        s.input(key(NavKey::Up, 0));
        assert_eq!(s.selected(), 3);
        s.input(key(NavKey::Left, 0));
        assert_eq!(s.selected(), 0);
    }

    /// 跳到窗口项那一段停在它唯一的一行，Enter 切窗口；当前未知的窗口停在首行。
    #[test]
    fn jump_lands_on_entry_and_unknown_active() {
        let mut s = open(vec![entry(W1, 9), strip(W2, &[3, 4], None)], None);
        assert_eq!(s.selected(), 0);
        s.input(key(NavKey::Right, 0));
        assert_eq!(s.selected(), 1);
        s.input(key(NavKey::Right, 0));
        assert_eq!(s.selected(), 0);
        assert_eq!(s.input(key(NavKey::Enter, 0)), vec![TabOutput::Window(W1)]);
    }

    /// 只有一个窗口时 ← / → 不改选、不重画。
    #[test]
    fn single_window_left_right_do_nothing() {
        let mut s = open(vec![strip(W1, &[1, 2, 3], Some(1))], Some(W1));
        let before = s.selected();
        assert_eq!(s.input(key(NavKey::Right, 0)), vec![]);
        assert_eq!(s.input(key(NavKey::Left, 0)), vec![]);
        assert_eq!(s.selected(), before);
    }

    /// 等待第二次 W 时跳窗口与其他改选一样撤销确认。
    #[test]
    fn jump_clears_confirm() {
        let mut s = open(
            vec![strip(W1, &[1, 2], Some(1)), strip(W2, &[3, 4], Some(3))],
            Some(W1),
        );
        s.input(key(NavKey::Up, 0));
        assert_eq!(s.selected(), 0);
        s.input(w(0));
        assert!(s.confirm().is_some());
        assert_eq!(s.input(key(NavKey::Right, 0)), vec![TabOutput::Redraw]);
        assert_eq!(s.confirm(), None);
        assert_eq!(s.selected(), 2);
    }

    /// 选中行在窗口中间时按 ← 直接去上一个窗口（回绕），不先回本窗口首行。
    #[test]
    fn left_from_middle_row_goes_to_previous_window() {
        let mut s = open(
            vec![strip(W1, &[1, 2, 3], Some(1)), strip(W2, &[4, 5], Some(5))],
            Some(W1),
        );
        assert_eq!(s.selected(), 1);
        assert_eq!(s.input(key(NavKey::Left, 0)), vec![TabOutput::Redraw]);
        assert_eq!(s.selected(), 4);
    }

    /// 多个窗口时，关闭进行中 ← / → 与其他改选一样无效。
    #[test]
    fn closing_ignores_left_right() {
        let mut s = open(
            vec![strip(W1, &[1, 2, 3], Some(1)), strip(W2, &[4, 5], Some(5))],
            Some(W1),
        );
        close_selected(&mut s);
        let before = s.selected();
        assert_eq!(s.input(key(NavKey::Right, 1)), vec![]);
        assert_eq!(s.input(key(NavKey::Left, 1)), vec![]);
        assert_eq!(s.selected(), before);
    }

    /// 标签页有变化、等待重选时，跳窗口算一次改选，清除重选标记。
    #[test]
    fn jump_clears_reselect() {
        let mut s = open(
            vec![strip(W1, &[1, 2], Some(1)), strip(W2, &[3, 4], Some(3))],
            Some(W1),
        );
        let target = close_selected(&mut s);
        s.closed(
            &target,
            TabClose::Changed(TabRead::Tabs(tabs(&[1, 2], Some(1)))),
        );
        assert!(s.needs_reselect());
        assert_eq!(s.input(key(NavKey::Right, 10)), vec![TabOutput::Redraw]);
        assert!(!s.needs_reselect());
        assert_eq!(s.selected(), 2);
    }

    #[test]
    fn hover_needs_mouse_moved_and_click_confirms() {
        let mut s = open(
            vec![strip(W1, &[1, 2], Some(1)), strip(W2, &[3, 4], Some(4))],
            Some(W1),
        );
        assert_eq!(s.input(Input::Hover(3)), vec![]);
        assert_eq!(s.selected(), 1);
        assert_eq!(s.input(Input::MouseMoved), vec![]);
        assert_eq!(s.input(Input::Hover(3)), vec![TabOutput::Redraw]);
        assert_eq!(s.selected(), 3);
        assert_eq!(s.input(Input::Hover(9)), vec![]);
        assert_eq!(
            s.input(Input::Click(2)),
            vec![TabOutput::Switch {
                tab: TabRef {
                    window: W2,
                    id: TabId(3)
                },
                select: true
            }]
        );
        assert_eq!(s.input(Input::Click(9)), vec![]);
    }

    #[test]
    fn confirm_current_window_active_only_closes() {
        let mut s = open(vec![strip(W1, &[1, 2], Some(1))], Some(W1));
        s.input(key(NavKey::Prev, 0));
        assert_eq!(s.selected(), 0);
        assert_eq!(s.input(key(NavKey::Enter, 0)), vec![TabOutput::Close]);
    }

    #[test]
    fn confirm_after_focus_moved_switches_back() {
        let back = TabOutput::Switch {
            tab: TabRef {
                window: W2,
                id: TabId(2),
            },
            select: false,
        };
        let strips = || vec![strip(W2, &[1, 2], Some(2)), strip(W1, &[3], Some(3))];
        let mut s = open(strips(), Some(W2));
        s.set_focus(Some(W1));
        s.input(key(NavKey::Prev, 0));
        assert_eq!(s.selected(), 1);
        assert_eq!(s.input(key(NavKey::Enter, 0)), vec![back.clone()]);
        let mut s = open(strips(), Some(W2));
        s.set_focus(None);
        s.input(key(NavKey::Prev, 0));
        assert_eq!(s.input(key(NavKey::Enter, 0)), vec![back]);
        let mut s = open(vec![entry(W2, 5), strip(W1, &[3], Some(3))], Some(W2));
        s.set_focus(Some(W1));
        s.input(key(NavKey::Prev, 0));
        assert_eq!(s.selected(), 0);
        assert_eq!(s.input(key(NavKey::Enter, 0)), vec![TabOutput::Window(W2)]);
    }

    #[test]
    fn confirm_other_window_active_switches_without_select() {
        let mut s = open(
            vec![strip(W1, &[1, 2], Some(1)), strip(W2, &[3, 4], Some(3))],
            Some(W1),
        );
        s.input(key(NavKey::Next, 0));
        assert_eq!(sel_id(&s), 3);
        assert_eq!(
            s.input(key(NavKey::Enter, 0)),
            vec![TabOutput::Switch {
                tab: TabRef {
                    window: W2,
                    id: TabId(3)
                },
                select: false
            }]
        );
    }

    #[test]
    fn confirm_background_switches_with_select() {
        let mut s = open(vec![strip(W1, &[1, 2, 3, 4], Some(2))], Some(W1));
        assert_eq!(
            s.input(key(NavKey::Enter, 0)),
            vec![TabOutput::Switch {
                tab: TabRef {
                    window: 10,
                    id: TabId(3)
                },
                select: true
            }]
        );
    }

    #[test]
    fn release_switches_unless_keep_open() {
        let strips = || vec![strip(W1, &[1, 2, 3, 4], Some(2))];
        let switch = TabOutput::Switch {
            tab: TabRef {
                window: W1,
                id: TabId(3),
            },
            select: true,
        };
        let mut s = open(strips(), Some(W1));
        assert_eq!(s.input(Input::HoldReleased), vec![switch]);
        let mut s = TabSession::open(strips(), Some(W1), false, true).unwrap();
        assert_eq!(s.input(Input::HoldReleased), vec![]);
    }

    #[test]
    fn w_closes_background_tab_at_once() {
        let mut s = open(vec![strip(W1, &[1, 2, 3, 4], Some(2))], Some(W1));
        let target = TabTarget {
            window: 10,
            id: TabId(3),
            index: 2,
            count: 4,
            active: false,
        };
        assert_eq!(s.input(w(0)), vec![TabOutput::CloseTab(target)]);
        assert_eq!(s.closing(), Some(target));
        assert_eq!(s.confirm(), None);
    }

    #[test]
    fn w_active_needs_second_press_within_1500() {
        let strips = || vec![strip(W1, &[1, 2, 3, 4], Some(2))];
        let target = TabTarget {
            window: W1,
            id: TabId(2),
            index: 1,
            count: 4,
            active: true,
        };
        let mut s = open(strips(), Some(W1));
        s.input(key(NavKey::Prev, 0));
        assert_eq!(s.input(w(0)), vec![TabOutput::Redraw]);
        assert_eq!(s.confirm(), Some(ConfirmKind::Active));
        assert_eq!(s.confirm_deadline(), Some(1500));
        assert_eq!(s.closing(), None);
        assert_eq!(
            s.input(w(1499)),
            vec![TabOutput::CloseTab(target), TabOutput::Redraw]
        );
        assert_eq!(s.closing(), Some(target));
        assert_eq!(s.confirm(), None);
        let mut s = open(strips(), Some(W1));
        s.input(key(NavKey::Prev, 0));
        s.input(w(0));
        assert_eq!(s.input(w(1500)), vec![TabOutput::Redraw]);
        assert_eq!(s.confirm_deadline(), Some(3000));
        assert_eq!(s.closing(), None);
    }

    #[test]
    fn confirm_priority_final_window_active() {
        let mut s = open(vec![strip(W1, &[1], Some(1))], Some(W1));
        s.input(w(0));
        assert_eq!(s.confirm(), Some(ConfirmKind::Final));
        let mut s = open(
            vec![strip(W1, &[1], Some(1)), strip(W2, &[2, 3], Some(2))],
            Some(W1),
        );
        s.input(key(NavKey::Prev, 0));
        assert_eq!(sel_id(&s), 1);
        s.input(w(0));
        assert_eq!(s.confirm(), Some(ConfirmKind::WindowLast));
        let mut s = open(
            vec![strip(W1, &[1, 2], Some(1)), strip(W2, &[3], Some(3))],
            Some(W1),
        );
        s.input(key(NavKey::Prev, 0));
        assert_eq!(sel_id(&s), 1);
        s.input(w(0));
        assert_eq!(s.confirm(), Some(ConfirmKind::Active));
    }

    #[test]
    fn final_counts_entry_rows() {
        let mut s = open(vec![strip(W1, &[1], Some(1)), entry(W2, 9)], Some(W1));
        s.input(key(NavKey::Prev, 0));
        assert_eq!(sel_id(&s), 1);
        s.input(w(0));
        assert_eq!(s.confirm(), Some(ConfirmKind::WindowLast));
    }

    #[test]
    fn repeat_w_and_mfqh_ignored() {
        let mut s = open(vec![strip(W1, &[1, 2, 3], Some(2))], Some(W1));
        let repeat = Input::Key {
            key: NavKey::Action(ActionKey::Close),
            repeat: true,
            now_ms: 0,
        };
        assert_eq!(s.input(repeat), vec![]);
        for action in [
            ActionKey::Minimize,
            ActionKey::Fullscreen,
            ActionKey::Quit,
            ActionKey::Hide,
        ] {
            assert_eq!(s.input(key(NavKey::Action(action), 0)), vec![]);
        }
        assert_eq!(s.closing(), None);
        assert_eq!(s.confirm(), None);
    }

    #[test]
    fn selection_change_and_tick_clear_confirm() {
        let strips = || vec![strip(W1, &[1, 2, 3], Some(2))];
        let mut s = open(strips(), Some(W1));
        s.input(key(NavKey::Prev, 0));
        s.input(w(0));
        assert!(s.confirm().is_some());
        assert_eq!(s.input(key(NavKey::Next, 10)), vec![TabOutput::Redraw]);
        assert_eq!(s.confirm(), None);
        let mut s = open(strips(), Some(W1));
        s.input(key(NavKey::Prev, 0));
        s.input(w(0));
        assert_eq!(s.input(Input::Tick { now_ms: 1499 }), vec![]);
        assert!(s.confirm().is_some());
        assert_eq!(
            s.input(Input::Tick { now_ms: 1500 }),
            vec![TabOutput::Redraw]
        );
        assert_eq!(s.confirm(), None);
        s.input(w(1600));
        assert!(s.cancel_confirm());
        assert_eq!(s.confirm(), None);
        assert!(!s.cancel_confirm());
    }

    #[test]
    fn escape_cancels_confirm_before_closing_overlay() {
        let mut s = open(vec![strip(W1, &[1, 2, 3], Some(2))], Some(W1));
        s.input(key(NavKey::Prev, 0));
        s.input(w(0));
        assert_eq!(s.input(key(NavKey::Escape, 10)), vec![TabOutput::Redraw]);
        assert_eq!(s.confirm(), None);
        assert_eq!(s.input(key(NavKey::Escape, 20)), vec![TabOutput::Close]);
    }

    #[test]
    fn enter_and_release_during_confirm_switch_not_close() {
        let strips = || vec![strip(W1, &[1, 2, 3], Some(2)), strip(W2, &[4], Some(4))];
        let switch = TabOutput::Switch {
            tab: TabRef {
                window: W2,
                id: TabId(4),
            },
            select: false,
        };
        let mut s = open(strips(), Some(W1));
        s.input(key(NavKey::Next, 0));
        assert_eq!(sel_id(&s), 4);
        s.input(w(0));
        assert_eq!(s.confirm(), Some(ConfirmKind::WindowLast));
        assert_eq!(s.input(key(NavKey::Enter, 10)), vec![switch.clone()]);
        assert_eq!(s.closing(), None);
        let mut s = open(strips(), Some(W1));
        s.input(key(NavKey::Next, 0));
        s.input(w(0));
        assert_eq!(s.input(Input::HoldReleased), vec![switch]);
        assert_eq!(s.closing(), None);
        assert_eq!(s.confirm(), None);
    }

    #[test]
    fn while_closing_only_escape_outside_and_release_act() {
        let strips = || vec![strip(W1, &[1, 2, 3, 4], Some(2))];
        let closing = |keep_open| {
            let mut s = TabSession::open(strips(), Some(W1), false, keep_open).unwrap();
            assert!(matches!(s.input(w(0))[..], [TabOutput::CloseTab(_)]));
            s
        };
        let mut s = closing(false);
        for input in [
            key(NavKey::Next, 1),
            key(NavKey::Prev, 1),
            key(NavKey::Down, 1),
            key(NavKey::Enter, 1),
            w(2),
            Input::Reopen,
            Input::MouseMoved,
            Input::Hover(0),
            Input::Click(0),
            Input::Tick { now_ms: 5000 },
        ] {
            assert_eq!(s.input(input), vec![]);
        }
        assert_eq!(s.selected(), 2);
        assert_eq!(s.input(key(NavKey::Escape, 3)), vec![TabOutput::Close]);
        assert_eq!(
            closing(false).input(Input::ClickOutside),
            vec![TabOutput::Close]
        );
        assert_eq!(
            closing(false).input(Input::HoldReleased),
            vec![TabOutput::Close]
        );
        assert_eq!(closing(true).input(Input::HoldReleased), vec![]);
    }

    #[test]
    fn mouse_moved_during_closing_enables_later_hover() {
        let mut s = open(vec![strip(W1, &[1, 2, 3, 4], Some(2))], Some(W1));
        let target = close_selected(&mut s);
        assert_eq!(s.input(Input::MouseMoved), vec![]);
        let after = TabRead::Tabs(tabs(&[1, 2, 4], Some(2)));
        assert_eq!(
            s.closed(&target, TabClose::Closed(after)),
            vec![TabOutput::Redraw]
        );
        assert_eq!(s.input(Input::Hover(0)), vec![TabOutput::Redraw]);
        assert_eq!(s.selected(), 0);
    }

    #[test]
    fn closed_right_neighbour_fills() {
        let mut s = open(vec![strip(W1, &[1, 2, 3, 4], Some(1))], Some(W1));
        s.input(key(NavKey::Next, 0));
        assert_eq!(sel_id(&s), 3);
        let target = close_selected(&mut s);
        let after = TabRead::Tabs(tabs(&[1, 2, 4], Some(1)));
        assert_eq!(
            s.closed(&target, TabClose::Closed(after)),
            vec![TabOutput::Redraw]
        );
        assert_eq!(s.selected(), 2);
        assert_eq!(sel_id(&s), 4);
        assert_eq!(s.tab_count(), 3);
        assert_eq!(s.closing(), None);
    }

    #[test]
    fn closed_rightmost_takes_left() {
        let mut s = open(vec![strip(W1, &[1, 2, 3, 4], Some(1))], Some(W1));
        s.input(key(NavKey::Prev, 0));
        s.input(key(NavKey::Prev, 0));
        assert_eq!(sel_id(&s), 4);
        let target = close_selected(&mut s);
        let after = TabRead::Tabs(tabs(&[1, 2, 3], Some(1)));
        s.closed(&target, TabClose::Closed(after));
        assert_eq!(s.selected(), 2);
        assert_eq!(sel_id(&s), 3);
    }

    #[test]
    fn closed_prefers_original_neighbours_by_id() {
        let mut s = open(vec![strip(W1, &[1, 2, 3], Some(1))], Some(W1));
        assert_eq!(sel_id(&s), 2);
        let target = close_selected(&mut s);
        s.closed(
            &target,
            TabClose::Closed(TabRead::Tabs(tabs(&[1, 9, 3], Some(1)))),
        );
        assert_eq!(sel_id(&s), 3);
        let mut s = open(vec![strip(W1, &[1, 2], Some(1))], Some(W1));
        assert_eq!(sel_id(&s), 2);
        let target = close_selected(&mut s);
        s.closed(
            &target,
            TabClose::Closed(TabRead::Tabs(tabs(&[1, 9], Some(1)))),
        );
        assert_eq!(sel_id(&s), 1);
    }

    #[test]
    fn closed_to_entry_selects_entry_row() {
        let mut s = open(vec![strip(W1, &[1, 2], Some(1))], Some(W1));
        let target = close_selected(&mut s);
        s.closed(&target, TabClose::Closed(TabRead::Window(t(9, Some(true)))));
        assert!(s.windows()[0].entry);
        assert_eq!(s.tab_count(), 1);
        assert_eq!(sel_id(&s), 9);
    }

    #[test]
    fn closed_window_selects_next_section_first() {
        let mut s = open(
            vec![
                strip(W1, &[1, 2], Some(1)),
                strip(W2, &[3], Some(3)),
                strip(W3, &[4, 5], Some(4)),
            ],
            Some(W1),
        );
        s.input(key(NavKey::Next, 0));
        assert_eq!(sel_id(&s), 3);
        let target = close_selected(&mut s);
        s.closed(&target, TabClose::Closed(TabRead::Gone));
        assert_eq!(s.selected(), 2);
        assert_eq!(sel_id(&s), 4);
        assert_eq!(s.windows()[1].number, 3);
    }

    #[test]
    fn closed_last_section_selects_previous_last() {
        let mut s = open(
            vec![strip(W1, &[1, 2], Some(1)), strip(W2, &[3], Some(3))],
            Some(W1),
        );
        s.input(key(NavKey::Next, 0));
        assert_eq!(sel_id(&s), 3);
        let target = close_selected(&mut s);
        s.closed(&target, TabClose::Closed(TabRead::Gone));
        assert_eq!(s.selected(), 1);
        assert_eq!(sel_id(&s), 2);
    }

    #[test]
    fn closed_everything_closes() {
        let mut s = open(vec![strip(W1, &[1], Some(1))], Some(W1));
        let target = close_selected(&mut s);
        assert_eq!(
            s.closed(&target, TabClose::Closed(TabRead::Gone)),
            vec![TabOutput::Close]
        );
    }

    #[test]
    fn failed_keeps_rows() {
        let mut s = open(vec![strip(W1, &[1, 2, 3, 4], Some(2))], Some(W1));
        let before = s.windows().to_vec();
        let target = close_selected(&mut s);
        assert_eq!(s.closed(&target, TabClose::Failed), vec![TabOutput::Redraw]);
        assert_eq!(s.windows(), &before[..]);
        assert_eq!(s.selected(), 2);
        assert_eq!(s.closing(), None);
        assert!(!s.needs_reselect());
    }

    #[test]
    fn blocked_and_unsure_close() {
        for result in [TabClose::Blocked, TabClose::Unsure] {
            let mut s = open(vec![strip(W1, &[1, 2, 3, 4], Some(2))], Some(W1));
            let target = close_selected(&mut s);
            assert_eq!(s.closed(&target, result), vec![TabOutput::Close]);
        }
    }

    #[test]
    fn changed_unreadable_requires_reselect() {
        let mut s = open(vec![strip(W1, &[1, 2, 3, 4], Some(2))], Some(W1));
        let before = s.windows().to_vec();
        let target = close_selected(&mut s);
        assert_eq!(
            s.closed(&target, TabClose::Changed(TabRead::Unreadable)),
            vec![TabOutput::Redraw]
        );
        assert_eq!(s.windows(), &before[..]);
        assert!(s.needs_reselect());
        assert_eq!(s.input(w(10)), vec![]);
        assert_eq!(s.input(key(NavKey::Next, 10)), vec![TabOutput::Redraw]);
        assert!(!s.needs_reselect());
    }

    #[test]
    fn changed_gone_last_section_closes() {
        let mut s = open(vec![strip(W1, &[1, 2, 3], Some(1))], Some(W1));
        let target = close_selected(&mut s);
        assert_eq!(
            s.closed(&target, TabClose::Changed(TabRead::Gone)),
            vec![TabOutput::Close]
        );
    }

    #[test]
    fn changed_keeps_selected_identity_when_present() {
        let strips = || vec![strip(W1, &[1, 2, 3], Some(1))];
        let mut s = open(strips(), Some(W1));
        s.input(key(NavKey::Next, 0));
        assert_eq!(sel_id(&s), 3);
        let target = close_selected(&mut s);
        s.closed(
            &target,
            TabClose::Changed(TabRead::Tabs(tabs(&[3, 1, 2], Some(1)))),
        );
        assert_eq!(s.selected(), 0);
        assert_eq!(sel_id(&s), 3);
        assert!(s.needs_reselect());
        let mut s = open(strips(), Some(W1));
        s.input(key(NavKey::Next, 0));
        let target = close_selected(&mut s);
        s.closed(
            &target,
            TabClose::Changed(TabRead::Tabs(tabs(&[1, 2], Some(1)))),
        );
        assert_eq!(s.selected(), 1);
    }

    #[test]
    fn changed_requires_reselect_before_w_or_release() {
        let strips = || vec![strip(W1, &[1, 2, 3, 4], Some(2))];
        let changed = || {
            let mut s = open(strips(), Some(W1));
            let target = close_selected(&mut s);
            s.closed(
                &target,
                TabClose::Changed(TabRead::Tabs(tabs(&[1, 2, 3, 4], Some(2)))),
            );
            assert!(s.needs_reselect());
            s
        };
        let mut s = changed();
        assert_eq!(s.input(w(10)), vec![]);
        assert_eq!(s.input(key(NavKey::Enter, 10)), vec![]);
        assert_eq!(s.input(Input::HoldReleased), vec![TabOutput::Close]);
        let mut s = changed();
        assert_eq!(s.input(key(NavKey::Next, 10)), vec![TabOutput::Redraw]);
        assert!(!s.needs_reselect());
        assert!(matches!(s.input(w(20))[..], [TabOutput::CloseTab(_)]));
        let mut s = changed();
        s.input(Input::MouseMoved);
        assert_eq!(s.input(Input::Hover(2)), vec![TabOutput::Redraw]);
        assert!(!s.needs_reselect());
    }

    #[test]
    fn single_tab_changed_reselect_by_nav() {
        let mut s = open(vec![strip(W1, &[1], Some(1))], Some(W1));
        let target = close_selected(&mut s);
        s.closed(
            &target,
            TabClose::Changed(TabRead::Tabs(tabs(&[1], Some(1)))),
        );
        assert!(s.needs_reselect());
        assert_eq!(s.input(key(NavKey::Next, 10)), vec![TabOutput::Redraw]);
        assert!(!s.needs_reselect());
    }

    #[test]
    fn result_for_other_target_ignored() {
        let mut s = open(vec![strip(W1, &[1, 2, 3, 4], Some(2))], Some(W1));
        let target = close_selected(&mut s);
        let other = TabTarget {
            id: TabId(4),
            index: 3,
            ..target
        };
        assert_eq!(s.closed(&other, TabClose::Closed(TabRead::Gone)), vec![]);
        assert_eq!(s.closing(), Some(target));
        assert_eq!(s.tab_count(), 4);
    }
}
