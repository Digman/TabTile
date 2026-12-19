//! 浮层的内容与排布：由会话算出平台要画的图标格、文字和每行个数，以及浮层显示在哪块屏幕。

use super::layout::{DEFAULT_ASPECT, FOOTER_GAP, LINE_H, PanelLayout, TITLE_GAP, TITLE_H};
use super::model::{AppId, Badge, ItemId};
use super::session::Session;
use super::tab_session::{ConfirmKind, TabSession};
use super::tabs::{Browser, TabGroup, split_group};
use super::{OverlayPosition, Style};
use crate::geometry::{Display, Rect};
use crate::i18n::{self, Label, Lang};
use crate::repeat::WindowKey;
use unicode_segmentation::UnicodeSegmentation;

/// 图标格边长（逻辑单位）：图标 150 加四周留白。
pub const TILE: f64 = 170.0;
/// 图标在格内四周的留白：图标边长 = TILE − 2 × ICON_INSET = 150。
pub const ICON_INSET: f64 = 10.0;
/// 图标样式选中环在格内每边的内缩：环边长 = TILE − 2 × RING_INSET = 156。
pub const RING_INSET: f64 = 7.0;
/// 选中环的圆角半径。
pub const RING_RADIUS: f64 = 24.0;
/// 选中环的线宽。
pub const RING_WIDTH: f64 = 2.0;
/// 应用图标样式每行图标格下方的名字位高度：只有选中项在这里显示应用名，每行都留，面板大小不随选中项变化。
pub const NAME_H: f64 = 20.0;
/// 图标格之间的间距（逻辑单位）。
pub const GAP: f64 = 6.0;
/// 面板内边距（逻辑单位）。
pub const PADDING: f64 = 28.0;
/// 面板最大宽度占屏幕宽度的比例。
pub const MAX_WIDTH_RATIO: f64 = 0.8;
/// 角标（窗口数与状态）底板的高度（逻辑单位）。
pub const BADGE_H: f64 = 18.0;
/// 角标底板的圆角半径。
pub const BADGE_RADIUS: f64 = 6.0;
/// 角标文字左右各留的内边距。
pub const BADGE_PAD: f64 = 6.0;
/// 窗口数底板的最小宽度。
pub const COUNT_MIN_W: f64 = 22.0;
/// 应用图标样式里角标与格子边的距离：窗口数距上、右，状态距下、右。
pub const ICON_BADGE_INSET: f64 = 18.0;
/// 应用图标样式状态角标的最大宽度（`TILE − 2 × ICON_BADGE_INSET`），超出时文字尾部省略。
pub const ICON_BADGE_MAX_W: f64 = 134.0;
/// 缩略图选中卡信息行里名称至少要有的剩余宽度：不足时名称连同名称间距一起收起。
pub const NAME_MIN_W: f64 = 28.0;

/// 角标底板的宽度（逻辑单位）：实测字宽 `text_w`（逻辑单位）向上取整，加左右内边距；
/// `digits` 为窗口数时不小于 `COUNT_MIN_W`。
pub fn pill_width(text_w: f64, digits: bool) -> f64 {
    let w = text_w.ceil() + 2.0 * BADGE_PAD;
    if digits { w.max(COUNT_MIN_W) } else { w }
}

/// 一个图标格。
#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub app: AppId,
    pub app_name: String,
    pub badge: Option<&'static str>,
    /// 无窗口应用淡显。
    pub dimmed: bool,
    /// 窗口标题（标题列表样式每项显示）；无窗口应用为空。
    pub title: String,
    /// 可取缩略图时的窗口号；最小化、应用已隐藏、无窗口应用为 None。
    pub window: Option<WindowKey>,
    /// 窗口宽高比（宽 ÷ 高）；尺寸未知时为 `DEFAULT_ASPECT`。
    pub aspect: f64,
    /// 窗口在其他桌面上（按桌面归属，与角标优先级无关）。
    pub other_desktop: bool,
    /// 这一项代表的窗口数（见 `Item::windows`）；≥ 2 时画数字。
    pub windows: usize,
}

/// 平台绘制浮层所需的全部内容。
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayModel {
    /// 当前会话的界面语言，用于平台绘制的行文字。
    pub lang: Lang,
    pub tiles: Vec<Tile>,
    pub selected: usize,
    pub columns: usize,
    /// 面板顶部的标题行（应用图标与缩略图样式）：选中窗口的标题，窗口没有标题时为应用名，无窗口应用为“没有窗口”。
    pub title: String,
    pub hint: Option<&'static str>,
    pub prompt: Option<String>,
    /// 浮层所在屏幕的整块区域与缩放系数，面板居中于此。
    pub screen: Rect,
    pub scale: f64,
    /// 本套的样式。
    pub style: Style,
    /// 缩略图与标题列表样式的排布，由控制器按导航与视口规则填写；应用图标样式为 None。
    pub layout: Option<PanelLayout>,
    /// 本次会话允许截取或挂缩略图（缩略图样式且已授权）；由控制器填写。
    pub capture: bool,
    /// 标签列表的内容；窗口与应用列表为 None。
    pub tabs: Option<TabsView>,
    /// 平台在底部按键提示文字前画上下两个箭头（标签列表与其回退的窗口列表；文案里不含箭头）。
    pub arrows: bool,
    /// 标签列表有两个及以上窗口且开着按键提示时的第二段提示（“切换窗口”及其后的 Enter / W / Esc 提示）；其余为 None。
    /// 平台只在 `arrows` 为真且没有 `prompt` 时，于 `hint` 之后画左右两个箭头再画这段文字，放不下时截短它的末尾。
    pub window_hint: Option<&'static str>,
    /// 面板上沿距显示器上沿的逻辑距离（标签列表首次显示后固定）；None 时平台照旧居中。
    pub top: Option<f64>,
}

/// 标签列表的面板内容：顶部标题行左侧为 `heading`、右侧为 `position`，下面逐行为 `lines`。
#[derive(Clone, Debug, PartialEq)]
pub struct TabsView {
    pub heading: String,
    pub position: String,
    pub lines: Vec<TabLine>,
}

/// 标签列表的一行。
#[derive(Clone, Debug, PartialEq)]
pub enum TabLine {
    /// 段头（多个窗口时每段一行）：窗口名与标签数；窗口项的计数为空串，不画。
    Section { label: String, count: String },
    /// 组名行：放在同一标签组的连续标签之前，`label` 为组名（未命名的组为“未命名分组”），`count` 为这些标签的数目。
    Group { label: String, count: String },
    /// 一个标签或窗口项：`tile` 为 `OverlayModel::tiles` 下标，`number` 为段内序号（窗口项为 None），
    /// `active` 只在已知是所在窗口的当前标签时为真（当前未知与窗口项都不画对勾），`indent` 为在标签组里（标题缩进）。
    Tab {
        tile: usize,
        number: Option<usize>,
        active: bool,
        indent: bool,
    },
}

/// 标签列表除会话本身以外的显示条件。
pub struct TabsChrome<'a> {
    /// 浏览器的应用标识（取图标）。
    pub app: &'a str,
    pub browser: Browser,
    pub show_hints: bool,
    /// 有关闭在进行中。
    pub busy: bool,
    /// 底部一行的提示（如部分标签不可用）；确认与关闭中的文案优先。
    pub notice: Option<Label>,
    /// 面板上沿，见 `OverlayModel::top`。
    pub top: Option<f64>,
}

/// 角标文字。
pub fn badge_text(b: Badge, lang: Lang) -> &'static str {
    match b {
        Badge::Fullscreen => i18n::FULL_SCREEN.text(lang),
        Badge::Minimized => i18n::MINIMIZED.text(lang),
        Badge::Hidden => i18n::HIDDEN.text(lang),
        Badge::OtherDesktop => i18n::OTHER_DESKTOP.text(lang),
    }
}

/// 底部按键提示：Windows 不列 H，F 写作“最大化”。
pub fn hint_text(windows: bool, lang: Lang) -> &'static str {
    if windows {
        i18n::WIN_HINT.text(lang)
    } else {
        i18n::MAC_HINT.text(lang)
    }
}

/// 每行图标个数：min(项数, ⌊(屏宽逻辑值 × 0.8 − 2×PADDING + GAP) ÷ (TILE + GAP)⌋)，至少 1。
pub fn columns(display: &Display, count: usize) -> usize {
    let width = f64::from(display.frame.w) / display.scale;
    let fit = ((width * MAX_WIDTH_RATIO - 2.0 * PADDING + GAP) / (TILE + GAP)).floor();
    (fit.max(0.0) as usize).min(count).max(1)
}

/// 应用图标样式第 `row` 行图标格的顶边（逻辑单位，相对面板顶）：上内边距、标题行及其间距之下，每行为图标格加名字位，行间留 `GAP`。
pub fn icons_row_y(row: usize) -> f64 {
    PADDING + TITLE_H + TITLE_GAP + row as f64 * (TILE + NAME_H + GAP)
}

/// 应用图标样式的面板高：上内边距、标题行、`rows` 行图标格与名字位、下内边距；`footer` 为真时另加底部提示行。
pub fn icons_height(rows: usize, footer: bool) -> f64 {
    let tiles = rows as f64 * (TILE + NAME_H) + rows.saturating_sub(1) as f64 * GAP;
    let footer = if footer { FOOTER_GAP + LINE_H } else { 0.0 };
    PADDING + TITLE_H + TITLE_GAP + tiles + footer + PADDING
}

/// 应用图标样式的可见行：返回 (首个可见行, 画几行的位置)。屏幕放得下全部行时为 (0, 行数)；放不下时按页显示，
/// 返回选中项所在页的首行与每页行数，面板不超出屏幕，顶部标题与底部一行可见。
///
/// 页与页不重叠，最后一页不满时后面的行位空着：每个可见项都只属于当前这一页，鼠标悬停到任何可见项都不会翻页，
/// 指针下的格子不会换成别的项。每页行数只由屏幕高度决定，底部一行不论当前有没有都按有来算：
/// 按键提示、Q 提示出现或消失时页不变。屏幕连一行都放不下时每页仍为一行（此时面板会超出屏幕）。
pub fn icons_view(m: &OverlayModel) -> (usize, usize) {
    let n = m.tiles.len().max(1);
    let cols = m.columns.clamp(1, n);
    let rows = n.div_ceil(cols);
    let screen_h = f64::from(m.screen.h) / m.scale;
    // 0 行且带底部一行时的面板高是图标行以外的固定高度；剩下的高度按“一行加行距”能放几行。
    let fit = ((screen_h - icons_height(0, true) + GAP) / (TILE + NAME_H + GAP)).floor();
    let page = if fit >= 1.0 { fit as usize } else { 1 };
    if rows <= page {
        return (0, rows);
    }
    ((m.selected / cols) / page * page, page)
}

/// 由会话算出浮层内容。`windows` 表示运行在 Windows 上（决定按键提示）。
pub fn overlay_model(
    s: &Session,
    show_hints: bool,
    windows: bool,
    display: &Display,
    style: Style,
    lang: Lang,
) -> OverlayModel {
    let items = s.items();
    let current = &items[s.selected()];
    let title = if current.windowless {
        i18n::NO_WINDOWS.text(lang).to_owned()
    } else if current.title.is_empty() {
        current.app_name.clone()
    } else {
        current.title.clone()
    };
    let prompt = s
        .quit_prompt()
        .and_then(|id| items.iter().find(|i| i.id == *id))
        .map(|i| lang.quit_prompt(&i.app_name));
    OverlayModel {
        lang,
        tiles: items
            .iter()
            .map(|i| Tile {
                app: i.app.clone(),
                app_name: i.app_name.clone(),
                badge: i.badge.map(|b| badge_text(b, lang)),
                dimmed: i.windowless,
                title: i.title.clone(),
                window: match i.id {
                    ItemId::Window(k) if i.capturable => Some(k),
                    _ => None,
                },
                aspect: match i.size {
                    Some((w, h)) if w > 0 && h > 0 => f64::from(w) / f64::from(h),
                    _ => DEFAULT_ASPECT,
                },
                other_desktop: i.other_desktop,
                windows: i.windows,
            })
            .collect(),
        selected: s.selected(),
        columns: columns(display, items.len()),
        title,
        hint: show_hints.then(|| hint_text(windows, lang)),
        prompt,
        screen: display.frame,
        scale: display.scale,
        style,
        layout: None,
        capture: false,
        tabs: None,
        arrows: false,
        window_hint: None,
        top: None,
    }
}

/// 由标签会话算出浮层内容：标题列表样式，每个标签（或窗口项）一项，多个窗口时每段前有段头。
/// 底部一行依次取确认文案、关闭中、`notice`，与按键提示开关无关；`show_hints` 只决定常规按键提示。
/// 排布（`layout`）由控制器按 `tabs_layout` 填写。
pub fn tabs_overlay_model(
    t: &TabSession,
    c: &TabsChrome,
    display: &Display,
    lang: Lang,
) -> OverlayModel {
    let multi = t.windows().len() > 1;
    let mut tiles = Vec::with_capacity(t.tab_count());
    let mut lines = Vec::new();
    for w in t.windows() {
        if multi {
            let label = if w.current {
                i18n::CURRENT_WINDOW.text(lang).to_owned()
            } else {
                lang.tab_window(w.number)
            };
            let count = match w.tabs.len() {
                _ if w.entry => String::new(),
                1 => i18n::ONE_TAB.text(lang).to_owned(),
                n => lang.tab_count(n),
            };
            lines.push(TabLine::Section { label, count });
        }
        // 窗口项的标题是窗口标题，不拆组说明。
        let parts: Vec<(&str, Option<TabGroup>)> = w
            .tabs
            .iter()
            .map(|t| match w.entry {
                true => (t.title.as_str(), None),
                false => split_group(&t.title),
            })
            .collect();
        for (i, (tab, &(title, group))) in w.tabs.iter().zip(&parts).enumerate() {
            if let Some(g) = group.filter(|_| i == 0 || parts[i - 1].1 != group) {
                let run = parts[i..].iter().take_while(|p| p.1 == group).count();
                lines.push(TabLine::Group {
                    label: match g {
                        TabGroup::Named(name) => name.to_owned(),
                        TabGroup::Unnamed => i18n::UNNAMED_GROUP.text(lang).to_owned(),
                    },
                    count: match run {
                        1 => i18n::ONE_TAB.text(lang).to_owned(),
                        n => lang.tab_count(n),
                    },
                });
            }
            let title = match title {
                "" if w.entry => lang.tab_window(w.number),
                "" => lang.untitled_tab(i + 1),
                title => title.to_owned(),
            };
            lines.push(TabLine::Tab {
                tile: tiles.len(),
                number: (!w.entry).then_some(i + 1),
                active: !w.entry && tab.active == Some(true),
                indent: group.is_some(),
            });
            tiles.push(Tile {
                app: c.app.to_owned(),
                app_name: c.browser.name().to_owned(),
                badge: None,
                dimmed: false,
                title,
                window: None,
                aspect: DEFAULT_ASPECT,
                other_desktop: false,
                windows: 1,
            });
        }
    }
    let confirm = t.confirm().map(|kind| match kind {
        ConfirmKind::Active => i18n::CONFIRM_ACTIVE_TAB,
        ConfirmKind::WindowLast => i18n::CONFIRM_WINDOW_TAB,
        ConfirmKind::Final => i18n::CONFIRM_FINAL_TAB,
    });
    let prompt = confirm
        .or(c.busy.then_some(i18n::TAB_CLOSING))
        .or(c.notice)
        .map(|l| l.text(lang).to_owned());
    // 两个及以上窗口时 ← / → 能跳窗口，提示分成“↑↓ 选择”与“←→ 切换窗口 …”两段。
    let windows = t.windows().len() >= 2;
    let (hint, window_hint) = match (c.show_hints, windows) {
        (false, _) => (None, None),
        (true, false) => (Some(i18n::TABS_HINT.text(lang)), None),
        (true, true) => (
            Some(i18n::TABS_SELECT_HINT.text(lang)),
            Some(i18n::TABS_WINDOW_HINT.text(lang)),
        ),
    };
    OverlayModel {
        lang,
        selected: t.selected(),
        columns: 1,
        title: String::new(),
        hint,
        prompt,
        screen: display.frame,
        scale: display.scale,
        style: Style::List,
        layout: None,
        capture: false,
        tabs: Some(TabsView {
            heading: lang.tabs_heading(c.browser.name()),
            position: format!("{} / {}", t.selected() + 1, tiles.len()),
            lines,
        }),
        tiles,
        arrows: true,
        window_hint,
        top: c.top,
    }
}

/// 中间省略：放得下原样返回；否则保留不超过 `max_w` 四分之一的结尾，再取能放下的最长开头，中间接“…”；
/// 连“…”都放不下时返回“…”。按扩展字符簇切分，不切开组合字符与表情。`measure` 给出一段文字的宽度，
/// 须随文字变长而不减（二分查找依赖这一点）。
pub fn middle_ellipsis(text: &str, max_w: f64, measure: impl Fn(&str) -> f64) -> String {
    const ELLIPSIS: &str = "…";
    if measure(text) <= max_w {
        return text.to_owned();
    }
    if measure(ELLIPSIS) > max_w {
        return ELLIPSIS.to_owned();
    }
    let bounds: Vec<usize> = text
        .grapheme_indices(true)
        .map(|(i, _)| i)
        .chain([text.len()])
        .collect();
    let n = bounds.len() - 1;
    // 满足 `fits` 的最大 k（0..=limit）；`fits(0)` 视为成立，k 增大后一旦不成立就不再成立。
    let longest = |limit: usize, fits: &dyn Fn(usize) -> bool| {
        let (mut lo, mut hi) = (0, limit);
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    };
    let tail_k = longest(n, &|k| measure(&text[bounds[n - k]..]) <= max_w / 4.0);
    let tail = &text[bounds[n - tail_k]..];
    let head_k = longest(n - tail_k, &|k| {
        measure(&format!("{}{ELLIPSIS}{tail}", &text[..bounds[k]])) <= max_w
    });
    format!("{}{ELLIPSIS}{tail}", &text[..bounds[head_k]])
}

/// 浮层显示在哪块屏幕：按设置取光标所在屏、焦点窗口所在屏或主屏；
/// 取不到时依次退回光标所在屏、主屏（frame 左上角为 (0,0)）、第 0 块。
pub fn overlay_display(
    pos: OverlayPosition,
    cursor: Option<usize>,
    focused: Option<usize>,
    displays: &[Display],
) -> usize {
    let valid = |i: Option<usize>| i.filter(|i| *i < displays.len());
    let primary = displays
        .iter()
        .position(|d| d.frame.x == 0 && d.frame.y == 0);
    let target = match pos {
        OverlayPosition::MouseScreen => cursor,
        OverlayPosition::FocusedWindowScreen => focused,
        OverlayPosition::PrimaryScreen => primary,
    };
    valid(target).or(valid(cursor)).or(primary).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::switcher::model::{Item, ItemId};
    use crate::switcher::session::{ActionKey, Input, NavKey};
    use crate::switcher::{Browser, TabId, TabInfo, TabSession, TabStrip};
    use unicode_segmentation::UnicodeSegmentation;

    fn display(x: i32, w: i32, scale: f64) -> Display {
        let frame = Rect {
            x,
            y: 0,
            w,
            h: 1000,
        };
        Display {
            id: x as u64,
            frame,
            work: frame,
            scale,
        }
    }

    fn item(
        id: ItemId,
        app_name: &str,
        title: &str,
        badge: Option<Badge>,
        windowless: bool,
    ) -> Item {
        Item {
            id,
            app: app_name.to_lowercase(),
            app_name: app_name.into(),
            icon_path: String::new(),
            title: title.into(),
            badge,
            windowless,
            size: (!windowless).then_some((1600, 1000)),
            capturable: !windowless,
            other_desktop: false,
            windows: usize::from(!windowless),
            by_app: false,
            raise_also: Vec::new(),
        }
    }

    #[test]
    fn tile_fields_from_items() {
        let mut min = item(
            ItemId::Window(2),
            "Notes",
            "笔记",
            Some(Badge::Minimized),
            false,
        );
        min.capturable = false;
        let mut other = item(
            ItemId::Window(3),
            "Zed",
            "z",
            Some(Badge::Fullscreen),
            false,
        );
        other.other_desktop = true;
        other.windows = 3;
        let mut unknown = item(ItemId::Window(4), "Term", "t", None, false);
        unknown.size = Some((0, 0));
        let items = vec![
            item(ItemId::Window(1), "Safari", "首页", None, false),
            min,
            other,
            item(ItemId::App(9), "Music", "", None, true),
            unknown,
        ];
        let s = Session::open(items, false, false, 3).unwrap();
        let m = overlay_model(
            &s,
            false,
            false,
            &display(0, 1800, 1.0),
            Style::Thumbnails,
            Lang::Zh,
        );
        assert_eq!(m.style, Style::Thumbnails);
        assert_eq!((m.layout.clone(), m.capture), (None, false));
        let t = &m.tiles;
        assert_eq!(
            (t[0].window, t[0].aspect, t[0].title.as_str()),
            (Some(1), 1.6, "首页")
        );
        assert_eq!(t[1].window, None);
        // 角标为“全屏”时，其他桌面标志仍按桌面归属给出。
        assert!(t[2].other_desktop && t[2].window == Some(3));
        assert_eq!((t[0].windows, t[2].windows), (1, 3));
        assert_eq!(
            (t[3].window, t[3].aspect, t[3].title.as_str()),
            (None, DEFAULT_ASPECT, "")
        );
        assert_eq!(t[4].aspect, DEFAULT_ASPECT);
    }

    #[test]
    fn pill_width_measured_with_digit_minimum() {
        assert_eq!(pill_width(5.0, true), 22.0);
        assert_eq!(pill_width(30.2, false), 43.0);
        assert_eq!(pill_width(5.0, false), 17.0);
        assert_eq!(pill_width(13.4, true), 26.0);
    }

    #[test]
    fn texts_match_spec() {
        assert_eq!(badge_text(Badge::Fullscreen, Lang::Zh), "全屏");
        assert_eq!(badge_text(Badge::Minimized, Lang::Zh), "最小化");
        assert_eq!(badge_text(Badge::Hidden, Lang::Zh), "已隐藏");
        assert_eq!(badge_text(Badge::OtherDesktop, Lang::Zh), "其他桌面");
        assert_eq!(
            hint_text(false, Lang::Zh),
            "W 关闭  M 最小化  F 全屏  Q 退出  H 隐藏"
        );
        assert_eq!(
            hint_text(true, Lang::Zh),
            "W 关闭  M 最小化  F 最大化  Q 退出"
        );
    }

    #[test]
    fn model_for_window_and_windowless() {
        let items = vec![
            item(ItemId::Window(1), "Safari", "首页", None, false),
            item(
                ItemId::Window(2),
                "Notes",
                "",
                Some(Badge::Minimized),
                false,
            ),
            item(ItemId::App(9), "Music", "", None, true),
        ];
        let d = display(0, 1800, 1.0);
        let mut s = Session::open(items, false, false, 3).unwrap();
        let m = overlay_model(&s, false, false, &d, Style::Icons, Lang::Zh);
        assert_eq!(m.tiles.len(), 3);
        assert_eq!(m.tiles[1].badge, Some("最小化"));
        assert!(m.tiles[2].dimmed && !m.tiles[0].dimmed);
        assert_eq!((m.selected, m.columns), (1, 3));
        // 窗口没有标题时，顶部标题行用应用名。
        assert_eq!(m.title, "Notes");
        assert_eq!(
            (m.screen, m.scale, m.hint, m.prompt.clone()),
            (d.frame, 1.0, None, None)
        );
        s.input(Input::Key {
            key: NavKey::Next,
            repeat: false,
            now_ms: 0,
        });
        let m = overlay_model(&s, false, false, &d, Style::Icons, Lang::Zh);
        // 无窗口应用：顶部标题行显示“没有窗口”，应用名由平台画在选中项下方。
        assert_eq!(m.title, "没有窗口");
        s.input(Input::Key {
            key: NavKey::Next,
            repeat: false,
            now_ms: 0,
        });
        let m = overlay_model(&s, false, false, &d, Style::Icons, Lang::Zh);
        assert_eq!(m.title, "首页");
    }

    /// 英文模型保留应用原名，并按平台生成完整提示。
    #[test]
    fn overlay_text_in_english() {
        use crate::i18n::Lang;
        let mut session = Session::open(
            vec![item(ItemId::App(9), "Notes", "", Some(Badge::Hidden), true)],
            false,
            false,
            9,
        )
        .unwrap();
        let d = display(0, 1800, 1.0);
        let m = overlay_model(&session, true, false, &d, Style::Icons, Lang::En);
        assert_eq!(m.title, "No windows");
        assert_eq!(
            m.hint,
            Some("W Close  M Minimize  F Full Screen  Q Quit  H Hide")
        );
        assert_eq!(
            hint_text(true, Lang::En),
            "W Close  M Minimize  F Maximize  Q Quit"
        );
        for (badge, label) in [
            (Badge::Fullscreen, "Full Screen"),
            (Badge::Minimized, "Minimized"),
            (Badge::Hidden, "Hidden"),
            (Badge::OtherDesktop, "Other Desktop"),
        ] {
            assert_eq!(badge_text(badge, Lang::En), label);
        }
        assert_eq!(m.tiles[0].badge, Some("Hidden"));
        session.input(Input::Key {
            key: NavKey::Action(ActionKey::Quit),
            repeat: false,
            now_ms: 0,
        });
        assert_eq!(
            overlay_model(&session, true, false, &d, Style::Icons, Lang::En)
                .prompt
                .as_deref(),
            Some("Press Q again to quit “Notes”")
        );
    }

    #[test]
    fn hints_and_prompt() {
        let items = vec![
            item(ItemId::Window(1), "Notes", "a", None, false),
            item(ItemId::Window(2), "Safari", "b", None, false),
        ];
        let d = display(0, 1800, 1.0);
        let mut s = Session::open(items, false, false, 9).unwrap();
        assert_eq!(
            overlay_model(&s, true, true, &d, Style::Icons, Lang::Zh).hint,
            Some(hint_text(true, Lang::Zh))
        );
        s.input(Input::Key {
            key: NavKey::Action(ActionKey::Quit),
            repeat: false,
            now_ms: 0,
        });
        assert_eq!(
            overlay_model(&s, true, false, &d, Style::Icons, Lang::Zh)
                .prompt
                .as_deref(),
            Some("再按 Q 退出「Safari」")
        );
    }

    #[test]
    fn icons_geometry() {
        // 上内边距 28 + 标题行 22 + 间距 12 = 62；每行 = 图标格 170 + 名字位 20，行距 6。
        assert_eq!(icons_row_y(0), 62.0);
        assert_eq!(icons_row_y(1), 258.0);
        assert_eq!(icons_height(1, false), 280.0);
        // 用户主屏 17 个应用排 2 行、带提示行：486 → 506。
        assert_eq!(icons_height(2, true), 506.0);
    }

    /// 应用图标样式、`n` 项、屏幕 w×h（缩放 1）、选中第 `selected` 项的模型；`hints` 为真时带底部提示行。
    fn icons_model(n: u64, w: i32, h: i32, selected: usize, hints: bool) -> OverlayModel {
        let frame = Rect { x: 0, y: 0, w, h };
        let d = Display {
            id: 1,
            frame,
            work: frame,
            scale: 1.0,
        };
        let items = (1..=n)
            .map(|k| item(ItemId::Window(k), "App", "t", None, false))
            .collect();
        let s = Session::open(items, false, false, 3).unwrap();
        let mut m = overlay_model(&s, hints, false, &d, Style::Icons, Lang::Zh);
        m.selected = selected;
        m
    }

    #[test]
    fn icons_view_fits_screen() {
        // 放得下时显示全部行：2560×1440 每行 11 个，17 项排 2 行。
        assert_eq!(icons_view(&icons_model(17, 2560, 1440, 16, true)), (0, 2));
        // 1366×768 每行 5 个：15 项排 3 行，面板高 702，放得下。
        assert_eq!(icons_view(&icons_model(15, 1366, 768, 14, true)), (0, 3));
    }

    #[test]
    fn icons_view_pages_when_rows_overflow() {
        // 1366×768、16 项排 4 行：面板高 898 超出屏高，每页 3 行（702）。
        // 选中项在前 3 行时显示第 0–2 行；在第 3 行时翻到第 2 页，从第 3 行起（页与页不重叠，末页后两行空着）。
        assert_eq!(icons_view(&icons_model(16, 1366, 768, 0, true)), (0, 3));
        assert_eq!(icons_view(&icons_model(16, 1366, 768, 14, true)), (0, 3));
        assert_eq!(icons_view(&icons_model(16, 1366, 768, 15, true)), (3, 3));
        // 没有底部一行时每页行数不变。
        assert_eq!(icons_view(&icons_model(16, 1366, 768, 15, false)), (3, 3));
        // 30 项排 6 行：每页 3 行，选中第 3–5 行时显示第 3–5 行。
        assert_eq!(icons_view(&icons_model(30, 1366, 768, 15, true)), (3, 3));
        assert_eq!(icons_view(&icons_model(30, 1366, 768, 29, true)), (3, 3));
        // 屏幕连一行都放不下时仍显示选中项所在的一行。
        assert_eq!(icons_view(&icons_model(12, 1366, 200, 7, true)), (1, 1));
    }

    #[test]
    fn icons_view_stable_under_hover_and_prompt() {
        // 鼠标只能悬停到可见项：选中项始终可见；悬停任何一个可见项后可见行不变（否则指针下的格子会换成别的项，
        // 原地点击切到错误的窗口）；按键提示、Q 提示出现或消失也不改变可见行。
        let screens = [
            (16u64, 1366, 768),
            (30, 1366, 768),
            (11, 1020, 692),
            (25, 1440, 900),
            (12, 1366, 200),
        ];
        for (n, w, h) in screens {
            for selected in 0..n as usize {
                let m = icons_model(n, w, h, selected, true);
                let view = icons_view(&m);
                let rows = view.0..view.0 + view.1;
                assert!(
                    rows.contains(&(selected / m.columns)),
                    "{n} {w}x{h} {selected}"
                );
                for j in (0..n as usize).filter(|j| rows.contains(&(j / m.columns))) {
                    let mut hovered = m.clone();
                    hovered.selected = j;
                    assert_eq!(icons_view(&hovered), view, "{n} {w}x{h} {selected}→{j}");
                }
                let mut bare = m.clone();
                bare.hint = None;
                assert_eq!(icons_view(&bare), view, "无提示 {n} {w}x{h} {selected}");
                bare.prompt = Some("再按 Q 退出「App」".into());
                assert_eq!(icons_view(&bare), view, "Q 提示 {n} {w}x{h} {selected}");
            }
        }
    }

    #[test]
    fn columns_by_screen_width() {
        // 格子 170、间距 6、内边距 28：(1440 − 56 + 6) ÷ 176 = 7.9。
        assert_eq!(columns(&display(0, 1800, 1.0), 40), 7);
        assert_eq!(columns(&display(0, 1800, 1.0), 3), 3);
        // 2560 物理像素、1.5 倍：逻辑宽 1706.7 → (1365.3 − 56 + 6) ÷ 176 = 7.5。
        assert_eq!(columns(&display(0, 2560, 1.5), 40), 7);
        assert_eq!(columns(&display(0, 2560, 1.0), 40), 11);
        assert_eq!(columns(&display(0, 100, 1.0), 5), 1);
    }

    #[test]
    fn overlay_display_choice() {
        let ds = [
            display(-1920, 1920, 1.0),
            display(0, 1800, 1.0),
            display(1800, 1600, 1.0),
        ];
        assert_eq!(
            overlay_display(OverlayPosition::MouseScreen, Some(2), Some(0), &ds),
            2
        );
        assert_eq!(
            overlay_display(OverlayPosition::FocusedWindowScreen, Some(2), Some(0), &ds),
            0
        );
        assert_eq!(
            overlay_display(OverlayPosition::PrimaryScreen, Some(2), Some(0), &ds),
            1
        );
        // 取不到目标屏：退回光标所在屏，再退回主屏，最后第 0 块。
        assert_eq!(
            overlay_display(OverlayPosition::FocusedWindowScreen, Some(2), None, &ds),
            2
        );
        assert_eq!(
            overlay_display(OverlayPosition::MouseScreen, None, None, &ds),
            1
        );
        assert_eq!(
            overlay_display(OverlayPosition::MouseScreen, Some(7), None, &ds),
            1
        );
        let no_primary = [display(100, 1000, 1.0), display(1100, 1000, 1.0)];
        assert_eq!(
            overlay_display(OverlayPosition::PrimaryScreen, None, None, &no_primary),
            0
        );
    }

    /// 窗口 `key` 的一段：标签标题 `titles`，下标 `active` 为当前；`entry` 为真时是窗口项（只给一个标题）。
    fn tab_strip(key: WindowKey, titles: &[&str], active: usize, entry: bool) -> TabStrip {
        TabStrip {
            window: key,
            tabs: titles
                .iter()
                .enumerate()
                .map(|(i, t)| TabInfo {
                    id: TabId(key * 100 + i as u64),
                    title: (*t).into(),
                    active: Some(i == active),
                })
                .collect(),
            entry,
        }
    }

    fn chrome(show_hints: bool, busy: bool, notice: Option<i18n::Label>) -> TabsChrome<'static> {
        TabsChrome {
            app: "com.google.Chrome",
            browser: Browser::Chrome,
            show_hints,
            busy,
            notice,
            top: None,
        }
    }

    fn tabs_session(strips: Vec<TabStrip>) -> TabSession {
        TabSession::open(strips, Some(1), false, false).unwrap()
    }

    #[test]
    fn tabs_model_sections_heading_and_position() {
        let s = tabs_session(vec![
            tab_strip(1, &["a", "b", "c", "d"], 1, false),
            tab_strip(2, &["e", "f"], 0, false),
        ]);
        let c = TabsChrome {
            top: Some(120.0),
            ..chrome(true, false, None)
        };
        let m = tabs_overlay_model(&s, &c, &display(0, 2560, 1.0), Lang::Zh);
        let view = m.tabs.as_ref().unwrap();
        let lines = &view.lines;
        assert_eq!(view.heading, "Google Chrome 标签页");
        assert_eq!(view.position, "3 / 6");
        assert_eq!(lines.len(), 8);
        assert!(
            matches!(&lines[0], TabLine::Section { label, count } if label == "当前窗口" && count == "4 个标签页")
        );
        assert!(matches!(&lines[5], TabLine::Section { label, .. } if label == "窗口 2"));
        assert!(matches!(
            lines[2],
            TabLine::Tab {
                tile: 1,
                number: Some(2),
                active: true,
                indent: false
            }
        ));
        assert!(matches!(
            lines[6],
            TabLine::Tab {
                tile: 4,
                number: Some(1),
                active: true,
                indent: false
            }
        ));
        assert_eq!(
            (m.tiles.len(), m.style, m.selected, m.arrows, m.capture),
            (6, Style::List, 2, true, false)
        );
        assert_eq!((m.columns, m.title.as_str(), m.top), (1, "", Some(120.0)));
        assert_eq!(m.tiles[0].app, "com.google.Chrome");
        assert_eq!(m.tiles[0].app_name, "Google Chrome");
        assert_eq!(m.tiles[2].title, "c");
        assert_eq!(m.hint, Some(i18n::TABS_SELECT_HINT.text(Lang::Zh)));
        assert_eq!(m.window_hint, Some(i18n::TABS_WINDOW_HINT.text(Lang::Zh)));
        assert_eq!(m.prompt, None);
    }

    /// 两个及以上窗口且开着按键提示时，提示分两段：↑↓ 选择，←→ 切换窗口及其余按键；一个窗口或关掉提示时没有第二段。
    #[test]
    fn tabs_hint_window_segment() {
        let d = display(0, 2560, 1.0);
        let two = tabs_session(vec![
            tab_strip(1, &["a", "b"], 0, false),
            tab_strip(2, &["c"], 0, false),
        ]);
        let m = tabs_overlay_model(&two, &chrome(true, false, None), &d, Lang::Zh);
        assert_eq!(
            (m.hint, m.window_hint, m.arrows),
            (
                Some(i18n::TABS_SELECT_HINT.text(Lang::Zh)),
                Some(i18n::TABS_WINDOW_HINT.text(Lang::Zh)),
                true
            )
        );
        let off = tabs_overlay_model(&two, &chrome(false, false, None), &d, Lang::Zh);
        assert_eq!((off.hint, off.window_hint), (None, None));
        let one = tabs_session(vec![tab_strip(1, &["a", "b"], 0, false)]);
        let m = tabs_overlay_model(&one, &chrome(true, false, None), &d, Lang::En);
        assert_eq!(
            (m.hint, m.window_hint),
            (Some(i18n::TABS_HINT.text(Lang::En)), None)
        );
    }

    /// 同一组的连续标签前加一行组名（名称与标签数），组内标签缩进、标题去掉组说明；序号仍按窗口内顺序连续编，
    /// 相邻的两个组各有一行组名。
    #[test]
    fn tabs_model_groups_get_header_and_indent() {
        let s = tabs_session(vec![tab_strip(
            1,
            &[
                "a",
                "b - Part of group Work",
                "c - Part of group Work",
                "d",
                "e - Part of unnamed group",
                "f - Part of group Work",
            ],
            0,
            false,
        )]);
        let m = tabs_overlay_model(
            &s,
            &chrome(true, false, None),
            &display(0, 2560, 1.0),
            Lang::Zh,
        );
        let tab = |tile: usize, indent: bool| TabLine::Tab {
            tile,
            number: Some(tile + 1),
            active: tile == 0,
            indent,
        };
        let group = |label: &str, count: &str| TabLine::Group {
            label: label.into(),
            count: count.into(),
        };
        assert_eq!(
            m.tabs.as_ref().unwrap().lines,
            vec![
                tab(0, false),
                group("Work", "2 个标签页"),
                tab(1, true),
                tab(2, true),
                tab(3, false),
                group("未命名分组", "1 个标签页"),
                tab(4, true),
                group("Work", "1 个标签页"),
                tab(5, true),
            ]
        );
        let titles: Vec<&str> = m.tiles.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["a", "b", "c", "d", "e", "f"]);
        assert_eq!(m.tabs.as_ref().unwrap().position, "2 / 6");
    }

    #[test]
    fn single_window_has_no_sections_and_untitled_named() {
        let s = tabs_session(vec![tab_strip(1, &["a", "", "c"], 0, false)]);
        let m = tabs_overlay_model(
            &s,
            &chrome(true, false, None),
            &display(0, 2560, 1.0),
            Lang::Zh,
        );
        let lines = &m.tabs.as_ref().unwrap().lines;
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|l| matches!(l, TabLine::Tab { .. })));
        assert_eq!(m.tiles[1].title, "标签页 2");
        assert_eq!(m.tabs.as_ref().unwrap().position, "2 / 3");
    }

    #[test]
    fn entry_row_has_no_number_check_or_count() {
        let s = tabs_session(vec![
            tab_strip(1, &["a", "b"], 0, false),
            tab_strip(2, &[""], 0, true),
        ]);
        let m = tabs_overlay_model(
            &s,
            &chrome(true, false, None),
            &display(0, 2560, 1.0),
            Lang::Zh,
        );
        let lines = &m.tabs.as_ref().unwrap().lines;
        assert!(
            matches!(&lines[3], TabLine::Section { label, count } if label == "窗口 2" && count.is_empty())
        );
        assert!(matches!(
            lines[4],
            TabLine::Tab {
                tile: 2,
                number: None,
                active: false,
                indent: false
            }
        ));
        assert_eq!(m.tiles[2].title, "窗口 2");
    }

    #[test]
    fn english_tab_counts() {
        let s = tabs_session(vec![
            tab_strip(1, &["a"], 0, false),
            tab_strip(2, &["b", "c"], 0, false),
        ]);
        let m = tabs_overlay_model(
            &s,
            &chrome(true, false, None),
            &display(0, 2560, 1.0),
            Lang::En,
        );
        let view = m.tabs.as_ref().unwrap();
        assert_eq!(view.heading, "Google Chrome tabs");
        assert!(
            matches!(&view.lines[0], TabLine::Section { label, count } if label == "Current window" && count == "1 tab")
        );
        assert!(
            matches!(&view.lines[2], TabLine::Section { label, count } if label == "Window 2" && count == "2 tabs")
        );
    }

    #[test]
    fn tabs_prompt_precedence_independent_of_hints() {
        let d = display(0, 2560, 1.0);
        let partial = Some(i18n::TABS_PARTIAL);
        let mut s = tabs_session(vec![tab_strip(1, &["a", "b", "c"], 1, false)]);
        s.input(Input::Key {
            key: NavKey::Prev,
            repeat: false,
            now_ms: 0,
        });
        s.input(Input::Key {
            key: NavKey::Action(ActionKey::Close),
            repeat: false,
            now_ms: 0,
        });
        let m = tabs_overlay_model(&s, &chrome(false, true, partial), &d, Lang::Zh);
        assert_eq!(
            m.prompt.as_deref(),
            Some(i18n::CONFIRM_ACTIVE_TAB.text(Lang::Zh))
        );
        assert_eq!(m.hint, None);
        let s = tabs_session(vec![tab_strip(1, &["a", "b", "c"], 1, false)]);
        let busy = tabs_overlay_model(&s, &chrome(false, true, partial), &d, Lang::Zh);
        assert_eq!(
            busy.prompt.as_deref(),
            Some(i18n::TAB_CLOSING.text(Lang::Zh))
        );
        let notice = tabs_overlay_model(&s, &chrome(false, false, partial), &d, Lang::En);
        assert_eq!(
            notice.prompt.as_deref(),
            Some(i18n::TABS_PARTIAL.text(Lang::En))
        );
        let none = tabs_overlay_model(&s, &chrome(true, false, None), &d, Lang::Zh);
        assert_eq!(none.prompt, None);
        assert_eq!(none.hint, Some(i18n::TABS_HINT.text(Lang::Zh)));
    }

    #[test]
    fn middle_ellipsis_keeps_quarter_tail() {
        let w = |s: &str| s.graphemes(true).count() as f64;
        assert_eq!(
            middle_ellipsis("abcdefghijklmnopqrstuvwxyz", 13.0, w),
            "abcdefghi…xyz"
        );
        assert_eq!(middle_ellipsis("short", 13.0, w), "short");
        assert_eq!(middle_ellipsis("ab👨‍👩‍👧cdefghijklmnop", 8.0, w), "ab👨‍👩‍👧cd…op");
        assert_eq!(middle_ellipsis("abc", 0.5, w), "…");
    }
}
