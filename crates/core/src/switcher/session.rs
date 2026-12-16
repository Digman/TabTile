//! 切换器会话：一次打开到关闭之间的选中项、鼠标、操作键与列表刷新。

use super::model::{Item, ItemId};
use crate::shortcut::{Key, Mods, Shortcut};

/// Q 的确认时限：同一项在这段时间内第二次按下 Q 才退出应用。
pub const QUIT_CONFIRM_MS: u64 = 1500;

/// 切换器内对选中项的操作（W/M/F/Q/H）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKey {
    Close,
    Minimize,
    Fullscreen,
    Quit,
    Hide,
}

/// 会话内一次按键映射后的含义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKey {
    Next,
    Prev,
    Left,
    Right,
    Up,
    Down,
    Enter,
    Escape,
    Action(ActionKey),
}

/// 会话的输入。
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Key {
        key: NavKey,
        repeat: bool,
        now_ms: u64,
    },
    /// 同一套快捷键再次触发（等同 Next）。
    Reopen,
    HoldReleased,
    MouseMoved,
    Hover(usize),
    Click(usize),
    ClickOutside,
    /// 用打开时冻结的上下文重建的新列表。
    Refresh {
        items: Vec<Item>,
    },
    Tick {
        now_ms: u64,
    },
}

/// 会话的输出。
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    Redraw,
    SwitchTo(ItemId),
    Close,
    Perform(ActionKey, ItemId),
}

/// 一次切换器会话。
#[derive(Debug)]
pub struct Session {
    items: Vec<Item>,
    selected: usize,
    keep_open: bool,
    /// 浮层每行的项数，依次相加等于项数；导航按它上下移动。
    rows: Vec<usize>,
    mouse_moved: bool,
    quit_prompt: Option<(ItemId, u64)>,
    /// 为 false 时 W/M/F/Q/H 一律忽略（标签读取失败后回退的窗口列表只切换窗口）。
    actions: bool,
}

impl Session {
    /// 新建会话；列表为空返回 None。`columns` 为浮层实际每行个数。
    pub fn open(
        items: Vec<Item>,
        reverse: bool,
        keep_open: bool,
        columns: usize,
    ) -> Option<Session> {
        if items.is_empty() {
            return None;
        }
        let selected = if reverse {
            items.len() - 1
        } else {
            1.min(items.len() - 1)
        };
        let rows = equal_rows(items.len(), columns);
        Some(Session {
            items,
            selected,
            keep_open,
            rows,
            mouse_moved: false,
            quit_prompt: None,
            actions: true,
        })
    }

    /// 停用操作键：之后 W/M/F/Q/H 一律忽略。
    pub fn disable_actions(&mut self) {
        self.actions = false;
    }

    /// 浮层每行个数变化（列表或屏幕变化后由调用方重算）：按等长行设置导航行。
    pub fn set_columns(&mut self, columns: usize) {
        self.set_rows(&equal_rows(self.items.len(), columns));
    }

    /// 设置导航行（每行的项数，用于缩略图这类不等长的行）。由调用方按当前这一帧的排布给出。
    pub fn set_rows(&mut self, rows: &[usize]) {
        self.rows = rows.to_vec();
    }

    /// 选中项所在的 (行, 行内位置, 行首下标)；导航行与项数不一致时为 None。
    fn locate(&self) -> Option<(usize, usize, usize)> {
        let mut start = 0;
        for (r, &n) in self.rows.iter().enumerate() {
            if self.selected < start + n {
                return Some((r, self.selected - start, start));
            }
            start += n;
        }
        None
    }

    /// 移到上一行（`down` 为假）或下一行，行内位置不变；目标行较短时截到该行最后一项；没有该行时不动。
    fn vertical(&mut self, down: bool) -> Vec<Output> {
        let Some((r, pos, start)) = self.locate() else {
            return Vec::new();
        };
        let (row, row_start) = if down {
            match self.rows.get(r + 1) {
                Some(_) => (r + 1, start + self.rows[r]),
                None => return Vec::new(),
            }
        } else {
            match r.checked_sub(1) {
                Some(up) => (up, start - self.rows[up]),
                None => return Vec::new(),
            }
        };
        let target = row_start + pos.min(self.rows[row] - 1);
        if target < self.items.len() {
            self.select(target)
        } else {
            Vec::new()
        }
    }

    /// 当前列表。
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// 当前选中项的下标。
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// 正在等待第二次 Q 的项。
    pub fn quit_prompt(&self) -> Option<&ItemId> {
        self.quit_prompt.as_ref().map(|(id, _)| id)
    }

    /// 退出确认的截止时刻（`now_ms` 时钟）；没有进行中的确认时为 None。
    pub fn quit_deadline(&self) -> Option<u64> {
        self.quit_prompt.as_ref().map(|(_, d)| *d)
    }

    /// 处理一个输入，返回要执行的输出。
    pub fn input(&mut self, input: Input) -> Vec<Output> {
        let len = self.items.len();
        match input {
            Input::Key {
                key,
                repeat,
                now_ms,
            } => match key {
                NavKey::Next | NavKey::Right => self.select((self.selected + 1) % len),
                NavKey::Prev | NavKey::Left => self.select((self.selected + len - 1) % len),
                NavKey::Down => self.vertical(true),
                NavKey::Up => self.vertical(false),
                NavKey::Enter => vec![Output::SwitchTo(self.current())],
                NavKey::Escape => vec![Output::Close],
                NavKey::Action(_) if repeat || !self.actions => Vec::new(),
                NavKey::Action(action) => self.action(action, now_ms),
            },
            Input::Reopen => self.select((self.selected + 1) % len),
            Input::HoldReleased if self.keep_open => Vec::new(),
            Input::HoldReleased => vec![Output::SwitchTo(self.current())],
            Input::MouseMoved => {
                self.mouse_moved = true;
                Vec::new()
            }
            Input::Hover(i) if self.mouse_moved && i < len => self.select(i),
            Input::Hover(_) => Vec::new(),
            Input::Click(i) if i < len => vec![Output::SwitchTo(self.items[i].id.clone())],
            Input::Click(_) => Vec::new(),
            Input::ClickOutside => vec![Output::Close],
            Input::Refresh { items } => self.merge(items),
            Input::Tick { now_ms } => match self.quit_prompt {
                Some((_, deadline)) if now_ms >= deadline => {
                    self.quit_prompt = None;
                    vec![Output::Redraw]
                }
                _ => Vec::new(),
            },
        }
    }

    /// 当前选中项的标识。
    fn current(&self) -> ItemId {
        self.items[self.selected].id.clone()
    }

    /// 改选第 `i` 项；选中变化时清除 Q 提示并重画。
    fn select(&mut self, i: usize) -> Vec<Output> {
        if i == self.selected {
            return Vec::new();
        }
        self.selected = i;
        self.quit_prompt = None;
        vec![Output::Redraw]
    }

    /// 操作键：无窗口应用只响应 Q、H；Q 需要同一项在时限内按第二次。
    fn action(&mut self, action: ActionKey, now_ms: u64) -> Vec<Output> {
        let id = self.current();
        if self.items[self.selected].windowless
            && !matches!(action, ActionKey::Quit | ActionKey::Hide)
        {
            return Vec::new();
        }
        if action != ActionKey::Quit {
            return vec![Output::Perform(action, id)];
        }
        match &self.quit_prompt {
            Some((p, deadline)) if *p == id && now_ms < *deadline => {
                self.quit_prompt = None;
                // 同时重画去掉提示：应用拒绝退出或窗口还在时，浮层不能停在“再按 Q 退出”。
                vec![Output::Perform(ActionKey::Quit, id), Output::Redraw]
            }
            _ => {
                self.quit_prompt = Some((id, now_ms + QUIT_CONFIRM_MS));
                vec![Output::Redraw]
            }
        }
    }

    /// 合并刷新后的列表：已有项保持顺序并原位更新，消失的移除，新项追加到末尾；
    /// 选中项仍在时保持，被移除时选原顺序里下一个仍存在的项，没有则选最后一项；变空时关闭。
    /// 新旧两项都代表整个应用（`by_app`）时按应用认同一项（代表窗口换了也原位更新），都不是时按 `id`，一项是一项不是时不认作同一项；
    /// Q 提示只在仍对应选中项时保留。
    fn merge(&mut self, fresh: Vec<Item>) -> Vec<Output> {
        if fresh.is_empty() {
            self.items.clear();
            return vec![Output::Close];
        }
        let same = |a: &Item, b: &Item| match (a.by_app, b.by_app) {
            (true, true) => a.app == b.app,
            (false, false) => a.id == b.id,
            _ => false,
        };
        let old_selected = self.selected;
        let mut merged: Vec<Item> = self
            .items
            .iter()
            .filter_map(|old| fresh.iter().find(|n| same(n, old)).cloned())
            .collect();
        merged.extend(
            fresh
                .iter()
                .filter(|n| !self.items.iter().any(|o| same(o, n)))
                .cloned(),
        );
        let survivor = self.items[old_selected..]
            .iter()
            .find_map(|o| merged.iter().position(|m| same(m, o)));
        let selected = survivor.unwrap_or(merged.len() - 1);
        if merged == self.items && selected == old_selected {
            return Vec::new();
        }
        // 选中项一变提示就清掉（见 `select`），合并前提示项必是选中项；窗口离开合并项后仍在列表里时不能把提示留在别的项上。
        if let Some((id, _)) = &self.quit_prompt
            && merged[selected].id != *id
        {
            self.quit_prompt = None;
        }
        self.items = merged;
        self.selected = selected;
        vec![Output::Redraw]
    }
}

/// 会话内一次非修饰键按下的映射。`set` 为本次会话那一套的正向组合，`held` 为当前按着的修饰键；不生效的键返回 None。
///
/// 规则按顺序取第一条命中的：完整重按本套组合为 Next；Tab 按着 Shift 为 Prev、否则 Next；
/// 本套触发键按着不属于本套的 Shift 为 Prev、否则 Next；方向键、Return、Escape、W/M/F/Q/H 各有固定含义。
pub fn session_key(set: &Shortcut, key: Key, held: Mods) -> Option<NavKey> {
    if key == set.key && held == set.mods {
        return Some(NavKey::Next);
    }
    if key == Key::Tab {
        return Some(if held.shift {
            NavKey::Prev
        } else {
            NavKey::Next
        });
    }
    if key == set.key {
        return Some(if held.shift && !set.mods.shift {
            NavKey::Prev
        } else {
            NavKey::Next
        });
    }
    let action = |a| Some(NavKey::Action(a));
    match key {
        Key::Left => Some(NavKey::Left),
        Key::Right => Some(NavKey::Right),
        Key::Up => Some(NavKey::Up),
        Key::Down => Some(NavKey::Down),
        Key::Enter => Some(NavKey::Enter),
        Key::Escape => Some(NavKey::Escape),
        Key::W => action(ActionKey::Close),
        Key::M => action(ActionKey::Minimize),
        Key::F => action(ActionKey::Fullscreen),
        Key::Q => action(ActionKey::Quit),
        Key::H => action(ActionKey::Hide),
        _ => None,
    }
}

/// 会话内 `session_key` 不用的一次按下是否放行给系统与其他应用：带 Ctrl、Alt、Cmd（Windows 为 Win）的组合与
/// 功能键（`function_key`，由平台按键码判断）放行，让截图等全局快捷键在切换器打开时可用；其余键（不带修饰键或只带
/// Shift，会输入文字）吞掉，以免输进切换器后面的应用。
pub fn session_passthrough(held: Mods, function_key: bool) -> bool {
    function_key || held.ctrl || held.alt || held.cmd
}

/// 把 `count` 项按每行 `columns` 个（至少 1）切成等长行，最后一行可以较短。
fn equal_rows(count: usize, columns: usize) -> Vec<usize> {
    let c = columns.max(1);
    (0..count.div_ceil(c))
        .map(|r| c.min(count - r * c))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::switcher::model::Item;

    fn item(id: u64) -> Item {
        Item {
            id: ItemId::Window(id),
            app: format!("app{id}"),
            app_name: format!("App{id}"),
            icon_path: String::new(),
            title: format!("w{id}"),
            badge: None,
            windowless: false,
            size: Some((1600, 1000)),
            capturable: true,
            other_desktop: false,
            windows: 1,
            by_app: false,
            raise_also: Vec::new(),
        }
    }

    fn items(ids: &[u64]) -> Vec<Item> {
        ids.iter().map(|i| item(*i)).collect()
    }

    fn key(k: NavKey, now_ms: u64) -> Input {
        Input::Key {
            key: k,
            repeat: false,
            now_ms,
        }
    }

    fn sel(s: &Session) -> ItemId {
        s.items()[s.selected()].id.clone()
    }

    fn mods(spec: &str) -> Mods {
        let mut m = Mods::default();
        for p in spec.split('+').filter(|p| !p.is_empty()) {
            match p {
                "ctrl" => m.ctrl = true,
                "alt" => m.alt = true,
                "shift" => m.shift = true,
                "cmd" => m.cmd = true,
                _ => panic!("{p}"),
            }
        }
        m
    }

    #[test]
    fn disabled_actions_ignore_wmfqh() {
        let mut s = Session::open(items(&[1, 2, 3]), false, false, 3).unwrap();
        s.disable_actions();
        for action in [
            ActionKey::Close,
            ActionKey::Minimize,
            ActionKey::Fullscreen,
            ActionKey::Quit,
            ActionKey::Hide,
        ] {
            assert_eq!(s.input(key(NavKey::Action(action), 0)), vec![]);
        }
        assert_eq!(s.quit_prompt(), None);
        assert_eq!(s.input(key(NavKey::Next, 0)), vec![Output::Redraw]);
        assert_eq!(
            s.input(key(NavKey::Enter, 0)),
            vec![Output::SwitchTo(ItemId::Window(3))]
        );
    }

    /// 切换器不用的键：带 Ctrl、Alt、Cmd（Windows 为 Win）的组合与功能键放行；不带修饰键或只带 Shift 的键吞掉。
    #[test]
    fn session_passthrough_combos_and_function_keys() {
        let m = |ctrl, alt, shift, cmd| Mods {
            ctrl,
            alt,
            shift,
            cmd,
        };
        assert!(!session_passthrough(m(false, false, false, false), false));
        assert!(!session_passthrough(m(false, false, true, false), false));
        assert!(session_passthrough(m(true, false, false, false), false));
        assert!(session_passthrough(m(false, true, false, false), false));
        assert!(session_passthrough(m(false, false, true, true), false));
        assert!(session_passthrough(m(false, false, false, false), true));
    }

    #[test]
    fn session_key_table() {
        use NavKey::*;
        let cases: &[(&str, Key, &str, Option<NavKey>)] = &[
            ("alt+tab", Key::Tab, "alt", Some(Next)),
            ("alt+tab", Key::Tab, "alt+shift", Some(Prev)),
            ("alt+tab", Key::Grave, "alt", None),
            ("alt+grave", Key::Grave, "alt", Some(Next)),
            ("alt+grave", Key::Tab, "alt", Some(Next)),
            ("alt+grave", Key::Grave, "alt+shift", Some(Prev)),
            ("alt+grave", Key::Grave, "", Some(Next)),
            ("ctrl+shift+grave", Key::Grave, "ctrl+shift", Some(Next)),
            ("ctrl+shift+grave", Key::Grave, "shift", Some(Next)),
            ("ctrl+shift+grave", Key::Tab, "", Some(Next)),
            ("ctrl+shift+grave", Key::Tab, "shift", Some(Prev)),
            ("ctrl+shift+grave", Key::Tab, "ctrl+shift", Some(Prev)),
            ("ctrl+shift+tab", Key::Tab, "ctrl+shift", Some(Next)),
            ("ctrl+shift+tab", Key::Tab, "shift", Some(Prev)),
            ("ctrl+shift+tab", Key::Tab, "", Some(Next)),
            ("alt+tab", Key::Left, "alt", Some(Left)),
            ("alt+tab", Key::Right, "alt", Some(Right)),
            ("alt+tab", Key::Up, "alt", Some(Up)),
            ("alt+tab", Key::Down, "alt", Some(Down)),
            ("alt+tab", Key::Enter, "alt", Some(Enter)),
            ("alt+tab", Key::Escape, "alt", Some(Escape)),
            ("alt+tab", Key::W, "alt", Some(Action(ActionKey::Close))),
            ("alt+tab", Key::M, "alt", Some(Action(ActionKey::Minimize))),
            (
                "alt+tab",
                Key::F,
                "alt",
                Some(Action(ActionKey::Fullscreen)),
            ),
            ("alt+tab", Key::Q, "alt", Some(Action(ActionKey::Quit))),
            ("alt+tab", Key::H, "alt", Some(Action(ActionKey::Hide))),
            ("alt+tab", Key::F5, "alt", None),
        ];
        for (set, k, held, want) in cases {
            let s: Shortcut = set.parse().unwrap();
            assert_eq!(
                session_key(&s, *k, mods(held)),
                *want,
                "{set} {k:?} held={held}"
            );
        }
    }

    #[test]
    fn initial_selection_second_single_reverse() {
        assert_eq!(
            sel(&Session::open(items(&[1, 2, 3]), false, false, 9).unwrap()),
            ItemId::Window(2)
        );
        assert_eq!(
            sel(&Session::open(items(&[1]), false, false, 9).unwrap()),
            ItemId::Window(1)
        );
        assert_eq!(
            sel(&Session::open(items(&[1, 2, 3]), true, false, 9).unwrap()),
            ItemId::Window(3)
        );
        assert!(Session::open(Vec::new(), false, false, 9).is_none());
    }

    #[test]
    fn quick_release_switches_to_second() {
        let mut s = Session::open(items(&[1, 2, 3]), false, false, 9).unwrap();
        assert_eq!(
            s.input(Input::HoldReleased),
            vec![Output::SwitchTo(ItemId::Window(2))]
        );
    }

    #[test]
    fn left_right_wrap_and_reopen() {
        let mut s = Session::open(items(&[1, 2, 3]), false, false, 9).unwrap();
        assert_eq!(s.input(key(NavKey::Next, 0)), vec![Output::Redraw]);
        assert_eq!(sel(&s), ItemId::Window(3));
        s.input(key(NavKey::Right, 0));
        assert_eq!(sel(&s), ItemId::Window(1));
        s.input(key(NavKey::Left, 0));
        assert_eq!(sel(&s), ItemId::Window(3));
        s.input(key(NavKey::Prev, 0));
        assert_eq!(sel(&s), ItemId::Window(2));
        s.input(Input::Reopen);
        assert_eq!(sel(&s), ItemId::Window(3));
        // 只有一项时移动不改变选中，也不重画。
        let mut one = Session::open(items(&[1]), false, false, 9).unwrap();
        assert!(one.input(key(NavKey::Next, 0)).is_empty());
    }

    #[test]
    fn up_down_by_rows() {
        let mut s = Session::open(items(&[0, 1, 2, 3, 4, 5, 6]), false, false, 3).unwrap();
        let mut go = |from: usize, k: NavKey| {
            s.selected = from;
            s.input(key(k, 0));
            s.selected
        };
        assert_eq!(go(0, NavKey::Down), 3);
        assert_eq!(go(3, NavKey::Down), 6);
        assert_eq!(go(4, NavKey::Down), 6);
        assert_eq!(go(6, NavKey::Down), 6);
        assert_eq!(go(4, NavKey::Up), 1);
        assert_eq!(go(1, NavKey::Up), 1);
    }

    #[test]
    fn rows_navigation() {
        // 不等长的行（缩略图样式）：[4, 2]。
        let mut s = Session::open(items(&[0, 1, 2, 3, 4, 5]), false, false, 3).unwrap();
        s.set_rows(&[4, 2]);
        let mut go = |from: usize, k: NavKey| {
            s.selected = from;
            s.input(key(k, 0));
            s.selected
        };
        assert_eq!(go(1, NavKey::Down), 5);
        assert_eq!(go(3, NavKey::Down), 5);
        assert_eq!(go(5, NavKey::Up), 1);
        assert_eq!(go(0, NavKey::Up), 0);
        assert_eq!(go(4, NavKey::Down), 4);
    }

    #[test]
    fn hover_needs_mouse_move() {
        let mut s = Session::open(items(&[1, 2, 3]), false, false, 9).unwrap();
        assert!(s.input(Input::Hover(2)).is_empty());
        assert_eq!(sel(&s), ItemId::Window(2));
        s.input(Input::MouseMoved);
        assert_eq!(s.input(Input::Hover(2)), vec![Output::Redraw]);
        assert_eq!(sel(&s), ItemId::Window(3));
        assert_eq!(
            s.input(Input::Click(0)),
            vec![Output::SwitchTo(ItemId::Window(1))]
        );
    }

    #[test]
    fn keep_open_ignores_release() {
        let mut s = Session::open(items(&[1, 2, 3]), false, true, 9).unwrap();
        assert!(s.input(Input::HoldReleased).is_empty());
        assert_eq!(
            s.input(key(NavKey::Enter, 0)),
            vec![Output::SwitchTo(ItemId::Window(2))]
        );
        assert_eq!(s.input(key(NavKey::Escape, 0)), vec![Output::Close]);
        assert_eq!(s.input(Input::ClickOutside), vec![Output::Close]);
    }

    #[test]
    fn action_keys_ignore_repeat() {
        let mut s = Session::open(items(&[1, 2]), false, false, 9).unwrap();
        let w = NavKey::Action(ActionKey::Close);
        assert_eq!(
            s.input(key(w, 0)),
            vec![Output::Perform(ActionKey::Close, ItemId::Window(2))]
        );
        assert!(
            s.input(Input::Key {
                key: w,
                repeat: true,
                now_ms: 10
            })
            .is_empty()
        );
        // 导航键的自动重复照常移动。
        assert_eq!(
            s.input(Input::Key {
                key: NavKey::Next,
                repeat: true,
                now_ms: 20
            }),
            vec![Output::Redraw]
        );
    }

    #[test]
    fn quit_double_press_variants() {
        let q = NavKey::Action(ActionKey::Quit);
        let quit2 = Output::Perform(ActionKey::Quit, ItemId::Window(2));
        let mut s = Session::open(items(&[1, 2, 3]), false, false, 9).unwrap();
        assert_eq!(s.input(key(q, 0)), vec![Output::Redraw]);
        assert_eq!(s.quit_prompt(), Some(&ItemId::Window(2)));
        // 确认后提示要从浮层上去掉：应用拒绝退出或窗口还在时，不能一直显示“再按 Q 退出”。
        assert_eq!(s.input(key(q, 1000)), vec![quit2.clone(), Output::Redraw]);
        assert_eq!(s.quit_prompt(), None);

        let mut s = Session::open(items(&[1, 2, 3]), false, false, 9).unwrap();
        s.input(key(q, 0));
        assert_eq!(s.input(key(q, 1600)), vec![Output::Redraw]);
        assert_eq!(s.quit_prompt(), Some(&ItemId::Window(2)));

        let mut s = Session::open(items(&[1, 2, 3]), false, false, 9).unwrap();
        s.input(key(q, 0));
        s.input(key(NavKey::Next, 100));
        assert_eq!(s.quit_prompt(), None);
        assert_eq!(s.input(key(q, 200)), vec![Output::Redraw]);
        assert_eq!(s.quit_prompt(), Some(&ItemId::Window(3)));
    }

    #[test]
    fn quit_prompt_cleared_by_tick() {
        let mut s = Session::open(items(&[1, 2]), false, false, 9).unwrap();
        s.input(key(NavKey::Action(ActionKey::Quit), 0));
        assert!(s.input(Input::Tick { now_ms: 1000 }).is_empty());
        assert!(s.quit_prompt().is_some());
        assert_eq!(
            s.input(Input::Tick {
                now_ms: QUIT_CONFIRM_MS
            }),
            vec![Output::Redraw]
        );
        assert_eq!(s.quit_prompt(), None);
    }

    #[test]
    fn windowless_item_only_quit_and_hide() {
        let mut app = item(9);
        app.id = ItemId::App(9);
        app.windowless = true;
        let mut s = Session::open(vec![app], false, false, 9).unwrap();
        for a in [ActionKey::Close, ActionKey::Minimize, ActionKey::Fullscreen] {
            assert!(s.input(key(NavKey::Action(a), 0)).is_empty(), "{a:?}");
        }
        assert_eq!(
            s.input(key(NavKey::Action(ActionKey::Hide), 0)),
            vec![Output::Perform(ActionKey::Hide, ItemId::App(9))]
        );
        assert_eq!(
            s.input(key(NavKey::Action(ActionKey::Quit), 0)),
            vec![Output::Redraw]
        );
    }

    #[test]
    fn merge_keeps_selected_id() {
        let mut s = Session::open(items(&[1, 2, 3]), false, false, 9).unwrap();
        assert_eq!(
            s.input(Input::Refresh {
                items: items(&[2, 3])
            }),
            vec![Output::Redraw]
        );
        assert_eq!((s.selected(), sel(&s)), (0, ItemId::Window(2)));
        let mut b = items(&[2, 3]);
        b[0].title = "新标题".into();
        assert_eq!(s.input(Input::Refresh { items: b }), vec![Output::Redraw]);
        assert_eq!(s.items()[0].title, "新标题");
        assert_eq!(sel(&s), ItemId::Window(2));
        // 没有变化时不重画。
        let same = s.items().to_vec();
        assert!(s.input(Input::Refresh { items: same }).is_empty());
    }

    /// 应用 `app` 的合并项，由窗口 `id` 代表，共 `windows` 个窗口。
    fn grouped(id: u64, app: &str, windows: usize) -> Item {
        let mut i = item(id);
        i.app = app.into();
        i.windows = windows;
        i.by_app = true;
        i
    }

    /// 取不到应用标识的普通窗口项。
    fn no_app(id: u64) -> Item {
        let mut i = item(id);
        i.app = String::new();
        i
    }

    fn quit(s: &mut Session) {
        s.input(key(NavKey::Action(ActionKey::Quit), 0));
        assert!(s.quit_prompt().is_some());
    }

    #[test]
    fn refresh_keeps_merged_item_in_place_when_representative_changes() {
        let mut s =
            Session::open(vec![item(9), grouped(1, "a", 2), item(3)], false, false, 9).unwrap();
        assert_eq!(sel(&s), ItemId::Window(1));
        s.input(Input::Refresh {
            items: vec![item(9), grouped(2, "a", 1), item(3)],
        });
        let ids: Vec<ItemId> = s.items().iter().map(|i| i.id.clone()).collect();
        assert_eq!(
            ids,
            vec![ItemId::Window(9), ItemId::Window(2), ItemId::Window(3)]
        );
        assert_eq!(s.selected(), 1);
        assert_eq!(s.items()[1].windows, 1);
    }

    #[test]
    fn refresh_matches_by_id_when_not_by_app() {
        let mut a = items(&[1, 2, 3]);
        a[0].app = "a".into();
        a[1].app = "a".into();
        let mut s = Session::open(a.clone(), false, false, 9).unwrap();
        s.input(key(NavKey::Prev, 0));
        assert_eq!(sel(&s), ItemId::Window(1));
        s.input(Input::Refresh {
            items: a[1..].to_vec(),
        });
        assert_eq!((s.selected(), sel(&s)), (0, ItemId::Window(2)));
    }

    #[test]
    fn refresh_drops_quit_prompt_when_representative_changes() {
        let mut s =
            Session::open(vec![item(9), grouped(1, "a", 2), item(3)], false, false, 9).unwrap();
        quit(&mut s);
        s.input(Input::Refresh {
            items: vec![item(9), grouped(2, "a", 1), item(3)],
        });
        assert_eq!(s.quit_prompt(), None);
    }

    #[test]
    fn refresh_never_duplicates_when_identity_kind_changes() {
        let mut s = Session::open(
            vec![no_app(1), grouped(2, "a", 2), item(3)],
            false,
            false,
            9,
        )
        .unwrap();
        s.input(Input::Refresh {
            items: vec![grouped(1, "a", 2), item(3)],
        });
        let ids: Vec<ItemId> = s.items().iter().map(|i| i.id.clone()).collect();
        assert_eq!(ids, vec![ItemId::Window(1), ItemId::Window(3)]);
    }

    #[test]
    fn refresh_drops_quit_prompt_when_window_leaves_group() {
        let mut s = Session::open(vec![grouped(1, "a", 2), item(3)], false, false, 9).unwrap();
        s.input(key(NavKey::Prev, 0));
        assert_eq!(sel(&s), ItemId::Window(1));
        quit(&mut s);
        s.input(Input::Refresh {
            items: vec![grouped(2, "a", 1), item(3), no_app(1)],
        });
        assert_eq!(sel(&s), ItemId::Window(2));
        assert_eq!(s.quit_prompt(), None);
    }

    #[test]
    fn merge_selected_removed_picks_next_survivor() {
        let mut s = Session::open(items(&[1, 2, 3, 4]), false, false, 9).unwrap();
        s.input(Input::Refresh {
            items: items(&[1, 4, 5]),
        });
        let ids: Vec<_> = s.items().iter().map(|i| i.id.clone()).collect();
        assert_eq!(
            ids,
            vec![ItemId::Window(1), ItemId::Window(4), ItemId::Window(5)]
        );
        assert_eq!(sel(&s), ItemId::Window(4));
        // 后面没有幸存项时选最后一项。
        let mut s = Session::open(items(&[1, 2]), false, false, 9).unwrap();
        s.input(Input::Refresh { items: items(&[1]) });
        assert_eq!(sel(&s), ItemId::Window(1));
    }

    #[test]
    fn close_keeps_open_and_next_selected() {
        let mut s = Session::open(items(&[1, 2, 3]), false, false, 9).unwrap();
        assert_eq!(
            s.input(key(NavKey::Action(ActionKey::Close), 0)),
            vec![Output::Perform(ActionKey::Close, ItemId::Window(2))]
        );
        assert_eq!(
            s.input(Input::Refresh {
                items: items(&[1, 3])
            }),
            vec![Output::Redraw]
        );
        assert_eq!(sel(&s), ItemId::Window(3));
    }

    #[test]
    fn merge_to_empty_closes() {
        let mut s = Session::open(items(&[1, 2]), false, false, 9).unwrap();
        assert_eq!(
            s.input(Input::Refresh { items: Vec::new() }),
            vec![Output::Close]
        );
    }
}
