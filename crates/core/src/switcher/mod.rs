//! 窗口切换器中与平台无关的部分：快照模型、最近使用记录、过滤排序、会话状态机、浮层内容、触发组合与例外判定。

mod filter;
mod layout;
mod model;
mod overlay;
mod recency;
mod session;
mod tab_session;
mod tabs;
mod theme;

pub use filter::{ListContext, badge_of, build_list};
pub use layout::{
    ASPECT_MAX, ASPECT_MIN, BoxF, CARD_HEAD, CARD_HEAD_GAP, CARD_MIN_INNER_W, CARD_PAD,
    DEFAULT_ASPECT, FOOTER_GAP, GROUP_CHIP_H, GROUP_H, GROUP_INDENT, ItemBox, LINE_H, LIST_ICON,
    LIST_W_RATIO, MAX_HEIGHT_RATIO, MIN_PANEL_W, PanelLayout, ROW_GAP, ROW_H, SECTION_GAP,
    SECTION_H, TAB_ROW_GAP, TAB_ROW_H, TABS_HEAD_GAP, TABS_HEAD_H, THUMB_MIN_H, THUMB_ROWS,
    THUMB_ROWS_PORTRAIT, TITLE_GAP, TITLE_H, list_layout, style_layout, tabs_layout,
    thumbnail_layout,
};
pub use model::{AppId, AppRecord, Badge, Item, ItemId, Snapshot, WindowRecord};
pub use overlay::{
    BADGE_H, BADGE_PAD, BADGE_RADIUS, COUNT_MIN_W, GAP, ICON_BADGE_INSET, ICON_BADGE_MAX_W,
    ICON_INSET, MAX_WIDTH_RATIO, NAME_H, NAME_MIN_W, OverlayModel, PADDING, RING_INSET,
    RING_RADIUS, RING_WIDTH, TILE, TabLine, TabsChrome, TabsView, Tile, badge_text, columns,
    hint_text, icons_height, icons_row_y, icons_view, middle_ellipsis, overlay_display,
    overlay_model, pill_width, tabs_overlay_model,
};
pub use recency::{MAX_APPS, MAX_WINDOWS, Recency};
pub use session::{
    ActionKey, Input, NavKey, Output, QUIT_CONFIRM_MS, Session, session_key, session_passthrough,
};
pub use tab_session::{ConfirmKind, TabOutput, TabSession, TabWindow};
pub use tabs::{
    Browser, DialogCheck, MEMORY_LABELS, SelectOps, TabClose, TabGroup, TabId, TabInfo, TabRead,
    TabRef, TabStrip, TabTable, TabTarget, browser_of, checked, clean_tab_title, close_confirmed,
    close_selected, poll_close, preflight, split_group, switch_index, switched, tabs_browser,
};
pub use theme::{OverlayTheme, Rgba, overlay_theme};

use crate::binding::BindingTarget;
use crate::shortcut::Shortcut;

/// 列出哪些应用的窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppScope {
    All,
    Current,
    Others,
}

/// 列出哪些屏幕上的窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenScope {
    All,
    SwitcherScreen,
}

/// 列出哪些桌面上的窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopScope {
    All,
    Current,
}

/// 某类窗口的位置：正常显示、排在末尾或不显示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Show,
    End,
    Hide,
}

/// 排序方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Recent,
    Created,
    Name,
}

/// 浮层样式：应用图标、窗口缩略图、标题列表（后两种两平台都按同一份排布绘制）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Icons,
    Thumbnails,
    List,
}

/// 松开按住键时的行为。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnRelease {
    Switch,
    KeepOpen,
}

/// 例外应用在什么情况下不拦截切换快捷键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoIntercept {
    Never,
    Frontmost,
    Fullscreen,
}

/// 浮层显示在哪块屏幕上。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayPosition {
    MouseScreen,
    FocusedWindowScreen,
    PrimaryScreen,
}

/// 一套切换快捷键及其设置。
#[derive(Clone, Debug, PartialEq)]
pub struct SwitcherSet {
    pub shortcut: Shortcut,
    pub apps: AppScope,
    pub screens: ScreenScope,
    pub desktops: DesktopScope,
    pub minimized: Placement,
    pub hidden: Placement,
    pub fullscreen: Placement,
    pub windowless: Placement,
    pub order: Order,
    pub style: Style,
    pub on_release: OnRelease,
    pub show_hints: bool,
    /// 同一应用的窗口合并为一项（`apps` 为 `Current` 时不生效）。
    pub group_by_app: bool,
    /// 应用范围为当前应用、前台是受支持的浏览器时列出标签页；`apps` 不是 `Current` 时不生效。
    pub browser_tabs: bool,
}

/// 切换器的全局设置与各套快捷键。
#[derive(Clone, Debug, PartialEq)]
pub struct SwitcherConfig {
    pub position: OverlayPosition,
    pub show_delay_ms: u32,
    pub sets: Vec<SwitcherSet>,
}

/// 一个例外应用：`app` 在 macOS 上写 bundle id，在 Windows 上写 exe 文件名。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exception {
    pub app: String,
    /// 是否在切换器列表里隐藏它的窗口。
    pub hide: bool,
    pub no_intercept: NoIntercept,
}

/// 一个要注册的触发组合：`set` 为套号，`reverse` 为派生的反向组合。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TriggerSpec {
    pub set: usize,
    pub shortcut: Shortcut,
    pub reverse: bool,
}

/// 应用标识 `app` 是否对应例外表或隐藏列表里的名字 `name`。
///
/// 完全相等，或 `app` 的文件名部分（最后一个 `/` 或 `\` 之后）相等即匹配，不区分大小写。
pub fn app_matches(app: &str, name: &str) -> bool {
    let file = app.rsplit(['/', '\\']).next().unwrap_or(app);
    app.eq_ignore_ascii_case(name) || file.eq_ignore_ascii_case(name)
}

/// 按优先级（布局快捷键 > 第一套正向 > 第二套正向 > 各套派生的反向）算出要注册的触发组合。
///
/// `taken` 给出已占用的布局快捷键与绑定目标。
/// 冲突返回被占用的套号与占用方的绑定目标，供日志和界面分别命名。派生的反向重复时不注册、也不算冲突。返回的组合按套号排列，每套正向在前、反向在后。
pub fn plan_triggers(
    sets: &[SwitcherSet],
    taken: &[(Shortcut, BindingTarget)],
) -> (Vec<TriggerSpec>, Vec<(usize, BindingTarget)>) {
    let mut used = taken.to_vec();
    let mut conflicts = Vec::new();
    let mut forward = vec![false; sets.len()];
    for (i, set) in sets.iter().enumerate() {
        if let Some((_, owner)) = used.iter().find(|(s, _)| *s == set.shortcut) {
            conflicts.push((i, *owner));
            continue;
        }
        forward[i] = true;
        used.push((set.shortcut, BindingTarget::SwitcherSet(i)));
    }
    let mut triggers = Vec::new();
    for (i, set) in sets.iter().enumerate().filter(|(i, _)| forward[*i]) {
        triggers.push(TriggerSpec {
            set: i,
            shortcut: set.shortcut,
            reverse: false,
        });
        if set.shortcut.mods.shift {
            continue;
        }
        let mut reverse = set.shortcut;
        reverse.mods.shift = true;
        if !used.iter().any(|(s, _)| *s == reverse) {
            used.push((reverse, BindingTarget::SwitcherSet(i)));
            triggers.push(TriggerSpec {
                set: i,
                shortcut: reverse,
                reverse: true,
            });
        }
    }
    (triggers, conflicts)
}

/// 前台应用 `app` 及其前台窗口是否全屏时，是否应把切换快捷键交还给它。
///
/// 取第一个匹配 `app` 的例外：`Frontmost` 为 true，`Fullscreen` 取 `fullscreen`，`Never` 为 false；没有匹配为 false。
pub fn exception_blocks(exceptions: &[Exception], app: &str, fullscreen: bool) -> bool {
    match exceptions
        .iter()
        .find(|e| app_matches(app, &e.app))
        .map(|e| e.no_intercept)
    {
        Some(NoIntercept::Frontmost) => true,
        Some(NoIntercept::Fullscreen) => fullscreen,
        Some(NoIntercept::Never) | None => false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 默认第一套的设置，快捷键为 `shortcut`。
    pub(crate) fn set_with(shortcut: &str) -> SwitcherSet {
        SwitcherSet {
            shortcut: shortcut.parse().unwrap(),
            apps: AppScope::All,
            screens: ScreenScope::All,
            desktops: DesktopScope::All,
            minimized: Placement::Show,
            hidden: Placement::Show,
            fullscreen: Placement::Show,
            windowless: Placement::End,
            order: Order::Recent,
            style: Style::Icons,
            on_release: OnRelease::Switch,
            show_hints: true,
            group_by_app: false,
            browser_tabs: true,
        }
    }

    fn trig(set: usize, s: &str, reverse: bool) -> TriggerSpec {
        TriggerSpec {
            set,
            shortcut: s.parse().unwrap(),
            reverse,
        }
    }

    #[test]
    fn hidden_apps_and_app_matches() {
        let cases = [
            ("com.b", "COM.B", true),
            (r"c:\program files\x\mstsc.exe", "MSTSC.EXE", true),
            (r"c:\program files\x\mstsc.exe", "mstsc", false),
            ("/applications/utm.app", "utm.app", true),
            ("com.apple.safari", "safari", false),
        ];
        for (app, name, want) in cases {
            assert_eq!(app_matches(app, name), want, "{app} vs {name}");
        }
    }

    #[test]
    fn exception_rules() {
        let ex = |rule| Exception {
            app: "mstsc.exe".into(),
            hide: false,
            no_intercept: rule,
        };
        let app = r"c:\windows\system32\mstsc.exe";
        let cases = [
            (NoIntercept::Frontmost, false, true),
            (NoIntercept::Fullscreen, true, true),
            (NoIntercept::Fullscreen, false, false),
            (NoIntercept::Never, true, false),
        ];
        for (rule, fullscreen, want) in cases {
            assert_eq!(
                exception_blocks(&[ex(rule)], app, fullscreen),
                want,
                "{rule:?} {fullscreen}"
            );
        }
        assert!(!exception_blocks(
            &[ex(NoIntercept::Frontmost)],
            "notepad.exe",
            true
        ));
        // 取第一个匹配的例外。
        let two = [ex(NoIntercept::Never), ex(NoIntercept::Frontmost)];
        assert!(!exception_blocks(&two, app, true));
    }

    #[test]
    fn plan_triggers_priority() {
        let defaults = [set_with("alt+tab"), set_with("alt+grave")];
        let (t, c) = plan_triggers(&defaults, &[]);
        assert_eq!(
            t,
            vec![
                trig(0, "alt+tab", false),
                trig(0, "alt+shift+tab", true),
                trig(1, "alt+grave", false),
                trig(1, "alt+shift+grave", true),
            ]
        );
        assert!(c.is_empty());

        let taken = [(
            "alt+tab".parse().unwrap(),
            BindingTarget::Action(crate::action::Action::LeftHalf),
        )];
        let (t, c) = plan_triggers(&defaults, &taken);
        assert_eq!(
            t,
            vec![
                trig(1, "alt+grave", false),
                trig(1, "alt+shift+grave", true)
            ]
        );
        assert_eq!(
            c,
            vec![(0, BindingTarget::Action(crate::action::Action::LeftHalf))]
        );

        let (t, c) = plan_triggers(&[set_with("alt+tab"), set_with("alt+shift+tab")], &[]);
        assert_eq!(
            t,
            vec![trig(0, "alt+tab", false), trig(1, "alt+shift+tab", false)]
        );
        assert!(c.is_empty());

        let (t, c) = plan_triggers(&[set_with("alt+tab"), set_with("alt+tab")], &[]);
        assert_eq!(
            t,
            vec![trig(0, "alt+tab", false), trig(0, "alt+shift+tab", true)]
        );
        assert_eq!(c, vec![(1, BindingTarget::SwitcherSet(0))]);

        let (t, _) = plan_triggers(&[set_with("ctrl+shift+grave")], &[]);
        assert_eq!(t, vec![trig(0, "ctrl+shift+grave", false)]);

        // 派生的反向与布局快捷键重复时让位。
        let taken = [(
            "alt+shift+tab".parse().unwrap(),
            BindingTarget::Action(crate::action::Action::RightHalf),
        )];
        let (t, c) = plan_triggers(&[set_with("alt+tab")], &taken);
        assert_eq!(t, vec![trig(0, "alt+tab", false)]);
        assert!(c.is_empty());
    }
}
