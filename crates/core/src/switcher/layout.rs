//! 缩略图、标题列表两种样式的面板排布：纯函数，两平台按同一份结果绘制。
//!
//! 坐标为逻辑单位（macOS 为点，Windows 为 DIP），相对面板左上角。

use super::Style;
use super::overlay::{GAP, MAX_WIDTH_RATIO, OverlayModel, PADDING, TabLine};

/// 面板最大高度占屏幕高度的比例。
pub const MAX_HEIGHT_RATIO: f64 = 0.8;
/// 面板最小宽度：放得下单段按键提示一行（标签列表多窗口时的两段提示在窄面板上截短末尾）。屏幕 80% 小于它时取屏幕上限。
pub const MIN_PANEL_W: f64 = 380.0;
/// 面板顶部标题行的行高、与下方内容的间距（应用图标与缩略图样式；标题统一显示在面板顶部正中）。
pub const TITLE_H: f64 = 22.0;
pub const TITLE_GAP: f64 = 12.0;
/// 底部提示行与上方内容的间距、提示行高；有 hint 或 prompt 时才占位。
pub const FOOTER_GAP: f64 = 12.0;
pub const LINE_H: f64 = 18.0;
/// 缩略图行数上限：横屏 3 行，竖屏（逻辑高大于宽）6 行。
pub const THUMB_ROWS: usize = 3;
pub const THUMB_ROWS_PORTRAIT: usize = 6;
/// 预览最小高度（小屏）。
pub const THUMB_MIN_H: f64 = 60.0;
/// 窗口多时逐步缩小预览以全部放进面板，预览高最低缩到这个值（最大尺寸本来更小时不缩）；再放不下才按行滚动。
pub const THUMB_FIT_MIN_H: f64 = 120.0;
/// 卡片内边距、预览下方一行的行高（选中项在这里显示图标 28 与应用名）、预览与这一行的间距。
pub const CARD_PAD: f64 = 12.0;
pub const CARD_HEAD: f64 = 28.0;
pub const CARD_HEAD_GAP: f64 = 8.0;
/// 卡片最小内宽，保证应用名可读。
pub const CARD_MIN_INNER_W: f64 = 160.0;
/// 宽高比截断范围；窗口尺寸未知时用默认宽高比。
pub const ASPECT_MIN: f64 = 0.6;
pub const ASPECT_MAX: f64 = 2.2;
pub const DEFAULT_ASPECT: f64 = 1.6;
/// 标题列表：面板宽占面板最大宽的比例、行高（7 + 标题 21 + 应用名 17 + 7）、行距、小图标边长。
pub const LIST_W_RATIO: f64 = 0.6;
pub const ROW_H: f64 = 52.0;
pub const ROW_GAP: f64 = 2.0;
pub const LIST_ICON: f64 = 30.0;
/// 标签列表：顶部标题行（浏览器名与位置）的行高与下方间距、段头行高、段间距、标签行高与行距。
pub const TABS_HEAD_H: f64 = 30.0;
pub const TABS_HEAD_GAP: f64 = 12.0;
pub const SECTION_H: f64 = 32.0;
pub const SECTION_GAP: f64 = 8.0;
pub const TAB_ROW_H: f64 = 38.0;
pub const TAB_ROW_GAP: f64 = 2.0;
/// 标签列表里组名行的高度（逻辑点），紧挨在组内第一个标签之上；组名胶囊在其中垂直居中。
pub const GROUP_H: f64 = 28.0;
/// 组名胶囊（组名与标签数的中性浅底圆角块）的高度（逻辑点），两个平台绘制共用。
pub const GROUP_CHIP_H: f64 = 20.0;
/// 组内标签的标题相对于标题列的缩进（逻辑点），给连接组内标签的竖线留位置；两个平台绘制共用。
pub const GROUP_INDENT: f64 = 18.0;
/// 组内竖线的下端比组内最后一个标签的底边高出的距离（逻辑点），让竖线止于标签文字附近而不贴着行底。
const GROUP_RAIL_INSET: f64 = 8.0;
/// 标签列表滚动条的宽度与最小高度。
const SCROLL_THUMB_W: f64 = 3.0;
const SCROLL_THUMB_MIN_H: f64 = 16.0;

/// 卡片内除预览外的固定高度：上下内边距、预览下方一行、预览与这一行的间距。
const CARD_CHROME: f64 = 2.0 * CARD_PAD + CARD_HEAD + CARD_HEAD_GAP;

/// 一个矩形（逻辑单位，相对面板左上角）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// 一项的位置：整项外框，缩略图样式另有预览框。
#[derive(Clone, Debug, PartialEq)]
pub struct ItemBox {
    pub frame: BoxF,
    pub preview: Option<BoxF>,
}

/// 一帧面板的排布。
#[derive(Clone, Debug, PartialEq)]
pub struct PanelLayout {
    pub width: f64,
    pub height: f64,
    /// 下标同 `tiles`；不在可视区的为 None。
    pub items: Vec<Option<ItemBox>>,
    /// 全部行的项数。
    pub rows: Vec<usize>,
    pub first_row: usize,
    pub visible_rows: usize,
    /// 缩略图预览高度；列表为 0。
    pub preview_h: f64,
    /// 每项的缩略图预览宽，下标同 `tiles`，含不在可视区的项（离屏项的截图结果按它核对尺寸）；列表为空。
    pub preview_w: Vec<f64>,
    /// 底部提示行顶边；无 hint 且无 prompt 时为 None。
    pub footer_y: Option<f64>,
    /// 标签列表可见的段头：`TabsView::lines` 的下标与外框，含吸附在顶部的段头；其他样式为空。
    pub sections: Vec<(usize, BoxF)>,
    /// 标签列表溢出时右内边距里的滚动条；其他样式与不溢出时为 None。
    pub scroll_thumb: Option<BoxF>,
    /// 标签列表里组内标签左侧竖线的纵向范围：(组内第一个标签的下标, 上边, 下边)，只含有可见组内标签的组；
    /// 横向位置随标题列由平台绘制决定。其他样式为空。
    pub rails: Vec<(usize, f64, f64)>,
}

/// 屏幕给出的上限：面板最大宽高与扣除内边距、提示行后的可用高。
struct Bounds {
    max_w: f64,
    avail_h: f64,
    footer: f64,
    portrait: bool,
}

/// 按模型的屏幕与提示行算面板上限。
fn bounds(m: &OverlayModel) -> Bounds {
    let w = f64::from(m.screen.w) / m.scale;
    let h = f64::from(m.screen.h) / m.scale;
    let footer = if m.hint.is_some() || m.prompt.is_some() {
        FOOTER_GAP + LINE_H
    } else {
        0.0
    };
    Bounds {
        max_w: (w * MAX_WIDTH_RATIO).floor(),
        avail_h: (h * MAX_HEIGHT_RATIO).floor() - 2.0 * PADDING - footer,
        footer,
        portrait: h > w,
    }
}

/// 首个可见行：先截到 [0, 行数 − 可见行数]，`follow_row` 为 Some 时再做最小滚动让该行可见。
fn viewport(rows: usize, visible: usize, first_row: usize, follow_row: Option<usize>) -> usize {
    let first = first_row.min(rows - visible);
    match follow_row {
        Some(r) if r < first => r,
        Some(r) if r >= first + visible => r + 1 - visible,
        _ => first,
    }
}

/// 第 `item` 项所在的行。
fn row_of(rows: &[usize], item: usize) -> Option<usize> {
    let mut start = 0;
    rows.iter().position(|n| {
        start += n;
        item < start
    })
}

/// 可见行数：至少 1 行，不超过总行数。
fn visible_rows(total: usize, avail_h: f64, row_h: f64, gap: f64) -> usize {
    let fit = ((avail_h + gap) / (row_h + gap)).floor();
    total.min(if fit >= 1.0 { fit as usize } else { 1 })
}

/// 缩略图样式的排布：面板顶部先留出标题行；预览高先取屏高与行数上限算出的最大值，按宽高比排卡片，放不下时换行；
/// 行数超出面板时逐步缩小预览，直到全部放下，最低缩到 `THUMB_FIT_MIN_H`（最大值本来更小时不缩），仍放不下才按行滚动。
/// 卡片内预览在上，下方留一行（高 `CARD_HEAD`）给选中项的图标与应用名。
/// `first_row` 为希望的首个可见行；`follow` 为需要保持可见的项下标（跟随选中项时为 Some）。
pub fn thumbnail_layout(m: &OverlayModel, first_row: usize, follow: Option<usize>) -> PanelLayout {
    let b = bounds(m);
    // 标题行占掉的高度只算在缩略图样式上，标题列表不变。
    let head = TITLE_H + TITLE_GAP;
    let avail_h = b.avail_h - head;
    let cap = if b.portrait {
        THUMB_ROWS_PORTRAIT
    } else {
        THUMB_ROWS
    } as f64;
    let max_ph = (((avail_h - (cap - 1.0) * GAP) / cap).floor() - CARD_CHROME).max(THUMB_MIN_H);
    let content_w = b.max_w - 2.0 * PADDING;
    // 按预览高 `ph` 排卡片：返回每张卡片的 (卡片宽, 预览宽)、每行项数与每行宽。
    let pack = |ph: f64| {
        let cards: Vec<(f64, f64)> = m
            .tiles
            .iter()
            .map(|t| {
                let pw = (ph * t.aspect.clamp(ASPECT_MIN, ASPECT_MAX))
                    .round()
                    .min(content_w - 2.0 * CARD_PAD);
                (pw.max(CARD_MIN_INNER_W) + 2.0 * CARD_PAD, pw)
            })
            .collect();
        let mut rows: Vec<usize> = Vec::new();
        let mut row_w: Vec<f64> = Vec::new();
        for (cw, _) in &cards {
            match (rows.last_mut(), row_w.last_mut()) {
                (Some(n), Some(w)) if *w + GAP + cw <= content_w => {
                    *n += 1;
                    *w += GAP + cw;
                }
                _ => {
                    rows.push(1);
                    row_w.push(*cw);
                }
            }
        }
        (cards, rows, row_w)
    };
    // 从最大尺寸起每次缩 1 点，直到全部行放进可用高或到达下限。
    let floor_ph = THUMB_FIT_MIN_H.min(max_ph);
    let mut ph = max_ph;
    let (cards, rows, row_w) = loop {
        let packed = pack(ph);
        let n = packed.1.len() as f64;
        if n * (ph + CARD_CHROME) + (n - 1.0) * GAP <= avail_h || ph <= floor_ph {
            break packed;
        }
        ph -= 1.0;
    };
    let ch = ph + CARD_CHROME;
    let vr = visible_rows(rows.len(), avail_h, ch, GAP);
    let first = viewport(
        rows.len(),
        vr,
        first_row,
        follow.and_then(|i| row_of(&rows, i)),
    );
    let widest = row_w.iter().copied().fold(0.0, f64::max);
    let width = (widest + 2.0 * PADDING).max(MIN_PANEL_W).min(b.max_w);
    let content_h = vr as f64 * ch + vr.saturating_sub(1) as f64 * GAP;
    let mut items = vec![None; cards.len()];
    let mut start: usize = rows[..first].iter().sum();
    for k in 0..vr {
        let n = rows[first + k];
        let mut x = (width - row_w[first + k]) / 2.0;
        let y = PADDING + head + k as f64 * (ch + GAP);
        for (i, &(cw, pw)) in cards.iter().enumerate().skip(start).take(n) {
            items[i] = Some(ItemBox {
                frame: BoxF { x, y, w: cw, h: ch },
                preview: Some(BoxF {
                    x: x + (cw - pw) / 2.0,
                    y: y + CARD_PAD,
                    w: pw,
                    h: ph,
                }),
            });
            x += cw + GAP;
        }
        start += n;
    }
    PanelLayout {
        width,
        height: 2.0 * PADDING + head + content_h + b.footer,
        items,
        rows,
        first_row: first,
        visible_rows: vr,
        preview_h: ph,
        preview_w: cards.iter().map(|&(_, pw)| pw).collect(),
        footer_y: (b.footer > 0.0).then_some(PADDING + head + content_h + FOOTER_GAP),
        sections: Vec::new(),
        scroll_thumb: None,
        rails: Vec::new(),
    }
}

/// 标题列表样式的排布：一行一项，超过可见行数时按行滚动。参数含义同 `thumbnail_layout`。
pub fn list_layout(m: &OverlayModel, first_row: usize, follow: Option<usize>) -> PanelLayout {
    let b = bounds(m);
    let n = m.tiles.len();
    let width = list_width(&b);
    let vr = visible_rows(n, b.avail_h, ROW_H, ROW_GAP);
    let first = viewport(n, vr, first_row, follow);
    let content_h = vr as f64 * ROW_H + vr.saturating_sub(1) as f64 * ROW_GAP;
    let mut items = vec![None; n];
    for k in 0..vr {
        items[first + k] = Some(ItemBox {
            frame: BoxF {
                x: PADDING,
                y: PADDING + k as f64 * (ROW_H + ROW_GAP),
                w: width - 2.0 * PADDING,
                h: ROW_H,
            },
            preview: None,
        });
    }
    PanelLayout {
        width,
        height: 2.0 * PADDING + content_h + b.footer,
        items,
        rows: vec![1; n],
        first_row: first,
        visible_rows: vr,
        preview_h: 0.0,
        preview_w: Vec::new(),
        footer_y: (b.footer > 0.0).then_some(PADDING + content_h + FOOTER_GAP),
        sections: Vec::new(),
        scroll_thumb: None,
        rails: Vec::new(),
    }
}

/// 标题列表与标签列表的面板宽：面板最大宽的 `LIST_W_RATIO`，不小于 `MIN_PANEL_W`，不超过屏幕上限。
fn list_width(b: &Bounds) -> f64 {
    (b.max_w * LIST_W_RATIO)
        .round()
        .max(MIN_PANEL_W)
        .min(b.max_w)
}

/// 标签列表的排布：顶部留标题行，每个标签一行，多个窗口时每段前有段头，标签组的第一个标签之上有组名行（取自
/// `m.tabs` 的行；段头与组名行都放进 `sections`）。按标签滚动：`first` 为希望的首个可见标签，可见区先放它所在段的
/// 段头（吸附在顶部），再依次放标签，跨段时插入段间距与段头，组名行只随组内第一个标签出现（不吸附），放不下就停，
/// 不以没有标签的段头或组名行结尾；`first` 不超过“从它起全部放得下”的最小值，`follow` 为 Some 时再做最小滚动
/// 让该标签可见。全部放得下时面板高按内容，否则固定为上限高，并在右内边距放滚动条。至少放一个标签。组内（缩进）
/// 标签的竖线范围放进 `rails`。
pub fn tabs_layout(m: &OverlayModel, first: usize, follow: Option<usize>) -> PanelLayout {
    let b = bounds(m);
    let n = m.tiles.len();
    let width = list_width(&b);
    let head = TABS_HEAD_H + TABS_HEAD_GAP;
    let avail = b.avail_h - head;
    let top = PADDING + head;
    // 每个标签所在段的段头、紧挨在它之前的组名行在 `lines` 里的下标；只有一个窗口时没有段头。缩进标签另记所属组
    // （组名行下标, 组内第一个标签），组内标签紧跟在组名行之后连续排列。
    let mut section_of = vec![None; n];
    let mut group_of = vec![None; n];
    let mut member = vec![None; n];
    let (mut section, mut group, mut run) = (None, None, None);
    for (li, line) in m.tabs.iter().flat_map(|v| v.lines.iter()).enumerate() {
        match line {
            TabLine::Section { .. } => section = Some(li),
            TabLine::Group { .. } => group = Some(li),
            TabLine::Tab { tile, indent, .. } => {
                section_of[*tile] = section;
                group_of[*tile] = group.take();
                run = match (indent, group_of[*tile]) {
                    (false, _) => None,
                    (true, Some(g)) => Some((g, *tile)),
                    (true, None) => run,
                };
                member[*tile] = run;
            }
        }
    }
    // 从第 `f` 个标签起排：返回可见标签 (下标, 顶边)、可见段头与组名行 (行下标, 顶边, 高) 与内容底边。
    let fill = |f: usize| {
        let mut tabs: Vec<(usize, f64)> = Vec::new();
        let mut heads: Vec<(usize, f64, f64)> = Vec::new();
        let mut y = top;
        if let Some(h) = section_of[f] {
            heads.push((h, y, SECTION_H));
            y += SECTION_H;
        }
        for i in f..n {
            let new_section = i > f && section_of[i] != section_of[i - 1];
            let gap = match () {
                _ if new_section => SECTION_GAP + SECTION_H,
                _ if i > f => TAB_ROW_GAP,
                _ => 0.0,
            };
            let group_h = group_of[i].map_or(0.0, |_| GROUP_H);
            if i > f && y + gap + group_h + TAB_ROW_H > top + avail {
                break;
            }
            if let Some(h) = section_of[i].filter(|_| new_section) {
                heads.push((h, y + SECTION_GAP, SECTION_H));
            }
            y += gap;
            if let Some(g) = group_of[i] {
                heads.push((g, y, GROUP_H));
                y += GROUP_H;
            }
            tabs.push((i, y));
            y += TAB_ROW_H;
        }
        (tabs, heads, y)
    };
    let shows = |f: usize, i: usize| fill(f).0.iter().any(|&(k, _)| k == i);
    let max_first = (0..n).find(|&f| shows(f, n - 1)).unwrap_or(n - 1);
    let mut first = first.min(max_first);
    match follow {
        Some(i) if i < first => first = i,
        Some(i) => {
            while first < i && !shows(first, i) {
                first += 1;
            }
        }
        None => {}
    }
    let (tabs, heads, bottom) = fill(first);
    // 组内竖线：同组连续的可见标签合成一段；组名行可见时从胶囊底边起，否则从首个可见组内标签的顶边起。
    let mut rails: Vec<(usize, f64, f64)> = Vec::new();
    for &(i, y) in &tabs {
        let Some((g, start)) = member[i] else {
            continue;
        };
        let end = y + TAB_ROW_H - GROUP_RAIL_INSET;
        match rails.last_mut() {
            Some(r) if r.0 == start => r.2 = end,
            _ => {
                let top = heads
                    .iter()
                    .find(|h| h.0 == g)
                    .map_or(y, |h| h.1 + (GROUP_H + GROUP_CHIP_H) / 2.0);
                rails.push((start, top, end));
            }
        }
    }
    let all = first == 0 && tabs.len() == n;
    let content_h = if all { bottom - top } else { avail };
    let row = |y: f64, h: f64| BoxF {
        x: PADDING,
        y,
        w: width - 2.0 * PADDING,
        h,
    };
    let mut items = vec![None; n];
    for &(i, y) in &tabs {
        items[i] = Some(ItemBox {
            frame: row(y, TAB_ROW_H),
            preview: None,
        });
    }
    // 不全放得下时从 0 起放不下全部，所以 `max_first` ≥ 1。
    let scroll_thumb = (!all).then(|| {
        let h = (avail * tabs.len() as f64 / n as f64).max(SCROLL_THUMB_MIN_H);
        BoxF {
            x: width - (PADDING + SCROLL_THUMB_W) / 2.0,
            y: top + (avail - h) * first as f64 / max_first as f64,
            w: SCROLL_THUMB_W,
            h,
        }
    });
    PanelLayout {
        width,
        height: top + content_h + b.footer + PADDING,
        items,
        rows: vec![1; n],
        first_row: first,
        visible_rows: tabs.len(),
        preview_h: 0.0,
        preview_w: Vec::new(),
        footer_y: (b.footer > 0.0).then_some(top + content_h + FOOTER_GAP),
        sections: heads
            .into_iter()
            .map(|(li, y, h)| (li, row(y, h)))
            .collect(),
        scroll_thumb,
        rails,
    }
}

/// 按模型的样式排布；应用图标样式不在 core 排布，返回 None。
pub fn style_layout(
    m: &OverlayModel,
    first_row: usize,
    follow: Option<usize>,
) -> Option<PanelLayout> {
    match m.style {
        Style::Icons => None,
        Style::Thumbnails => Some(thumbnail_layout(m, first_row, follow)),
        Style::List => Some(list_layout(m, first_row, follow)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Rect;
    use crate::switcher::Style;
    use crate::switcher::overlay::{OverlayModel, TabLine, TabsView, Tile};

    /// 按宽高比构造模型：屏幕 w×h（物理单位）、缩放 scale；hint 为真时带底部提示行。
    fn model(aspects: &[f64], w: i32, h: i32, scale: f64, hint: bool) -> OverlayModel {
        OverlayModel {
            lang: crate::i18n::Lang::Zh,
            tiles: aspects
                .iter()
                .map(|a| Tile {
                    app: "a".into(),
                    app_name: "A".into(),
                    badge: None,
                    dimmed: false,
                    title: String::new(),
                    window: None,
                    aspect: *a,
                    other_desktop: false,
                    windows: 1,
                })
                .collect(),
            selected: 0,
            columns: 1,
            title: String::new(),
            hint: hint.then_some("提示"),
            prompt: None,
            screen: Rect { x: 0, y: 0, w, h },
            scale,
            style: Style::Thumbnails,
            layout: None,
            capture: false,
            tabs: None,
            arrows: false,
            window_hint: None,
            top: None,
        }
    }

    fn b(x: f64, y: f64, w: f64, h: f64) -> BoxF {
        BoxF { x, y, w, h }
    }

    fn card(l: &PanelLayout, i: usize) -> (BoxF, BoxF) {
        let it = l.items[i].as_ref().expect("可见");
        (it.frame, it.preview.expect("缩略图有预览框"))
    }

    #[test]
    fn thumbnails_wrap_and_center() {
        let l = thumbnail_layout(&model(&[1.6; 5], 1440, 900, 1.0, true), 0, None);
        assert_eq!(l.preview_h, 136.0);
        assert_eq!(l.rows, vec![4, 1]);
        assert_eq!(l.visible_rows, 2);
        assert_eq!((l.width, l.height), (1042.0, 518.0));
        assert_eq!(l.footer_y, Some(472.0));
        // 卡片顶边在标题行之下（28 + 22 + 12 = 62），预览在卡片顶部（62 + 12 = 74）。
        assert_eq!(
            card(&l, 0),
            (b(28.0, 62.0, 242.0, 196.0), b(40.0, 74.0, 218.0, 136.0))
        );
        assert_eq!(
            card(&l, 4),
            (b(400.0, 264.0, 242.0, 196.0), b(412.0, 276.0, 218.0, 136.0))
        );

        let l = thumbnail_layout(&model(&[1.6; 6], 1440, 900, 1.0, true), 0, None);
        assert_eq!(l.rows, vec![4, 2]);
        assert_eq!(
            card(&l, 5),
            (b(524.0, 264.0, 242.0, 196.0), b(536.0, 276.0, 218.0, 136.0))
        );
    }

    #[test]
    fn thumbnails_clamp_aspect() {
        let l = thumbnail_layout(&model(&[0.3, 5.0], 1440, 900, 1.0, true), 0, None);
        assert_eq!(
            card(&l, 0),
            (b(28.0, 62.0, 184.0, 196.0), b(79.0, 74.0, 82.0, 136.0))
        );
        assert_eq!(
            card(&l, 1),
            (b(218.0, 62.0, 323.0, 196.0), b(230.0, 74.0, 299.0, 136.0))
        );
        assert_eq!((l.width, l.height), (569.0, 316.0));
    }

    #[test]
    fn thumbnails_round_half_away() {
        // 预览宽 137 × 1.5 = 205.5 → 206（.5 远离零），卡片 230；4 张连间距 938 > 内容最大宽 936。
        let l = thumbnail_layout(&model(&[1.5; 4], 1240, 905, 1.0, true), 0, None);
        assert_eq!(card(&l, 0).1.w, 206.0);
        assert_eq!(l.rows, vec![3, 1]);
        assert_eq!(l.width, 758.0);
    }

    #[test]
    fn thumbnails_without_footer() {
        let l = thumbnail_layout(&model(&[1.6; 2], 1440, 900, 1.0, false), 0, None);
        assert_eq!(l.preview_h, 146.0);
        assert_eq!((l.width, l.height), (578.0, 296.0));
        assert_eq!(l.footer_y, None);
    }

    #[test]
    fn thumbnails_scroll_rows() {
        // 缩到最小预览高仍放不下 30 个：保持最小尺寸，按行滚动。
        let l = thumbnail_layout(&model(&[1.6; 30], 1440, 900, 1.0, true), 0, None);
        assert_eq!(l.preview_h, THUMB_FIT_MIN_H);
        assert_eq!(l.rows, vec![4, 4, 4, 4, 4, 4, 4, 2]);
        assert_eq!(l.visible_rows, 3);
        assert_eq!((l.width, l.height), (938.0, 672.0));
        let hi = thumbnail_layout(&model(&[1.6; 30], 2880, 1800, 2.0, true), 0, None);
        assert_eq!(hi, l);

        let m = model(&[1.6; 80], 1440, 900, 1.0, true);
        let l = thumbnail_layout(&m, 0, Some(79));
        assert_eq!(l.rows, vec![4; 20]);
        assert_eq!(l.first_row, 17);
        assert!(l.items[63].is_none());
        assert!(l.items[68].is_some() && l.items[79].is_some());
        assert_eq!(thumbnail_layout(&m, 3, None).first_row, 3);
        assert_eq!(thumbnail_layout(&m, 99, None).first_row, 17);
    }

    #[test]
    fn thumbnails_preview_w_covers_offscreen() {
        let m = model(
            &[
                1.0, 1.6, 3.0, 0.4, 1.6, 1.0, 2.0, 1.6, 1.2, 1.6, 1.6, 1.6, 1.6, 1.6, 1.6, 1.6,
            ],
            1440,
            900,
            1.0,
            true,
        );
        let top = thumbnail_layout(&m, 0, None);
        let bottom = thumbnail_layout(&m, 0, Some(15));
        assert_eq!(top.preview_w.len(), 16);
        assert!(top.items[15].is_none() && bottom.items[0].is_none());
        // 离屏项的预览宽等于它滚入可视区时的预览框宽。
        for i in 0..16 {
            let shown = [&top, &bottom]
                .iter()
                .find_map(|l| l.items[i].as_ref().and_then(|b| b.preview));
            if let Some(pv) = shown {
                assert_eq!(
                    (top.preview_w[i], bottom.preview_w[i]),
                    (pv.w, pv.w),
                    "第 {i} 项"
                );
            }
        }
        assert!(list_layout(&m, 0, None).preview_w.is_empty());
    }

    #[test]
    fn thumbnails_shrink_to_fit_all() {
        // 用户主屏 2560×1440（逻辑）上 19 个 16:9 窗口：最大尺寸每行 3 个、只能显示 3 行；缩小到全部放下。
        let l = thumbnail_layout(&model(&[1.78; 19], 2560, 1440, 1.0, true), 0, None);
        assert_eq!(l.preview_h, 193.0);
        assert_eq!(l.rows, vec![5, 5, 5, 4]);
        assert_eq!(l.visible_rows, 4);
        assert!(l.items.iter().all(Option::is_some));
        assert_eq!((l.width, l.height), (1920.0, 1150.0));
    }

    #[test]
    fn thumbnails_keep_max_size_when_fit() {
        let l = thumbnail_layout(&model(&[1.6; 5], 1440, 900, 1.0, true), 0, None);
        assert_eq!(l.preview_h, 136.0);
        assert_eq!(l.rows, vec![4, 1]);
    }

    #[test]
    fn thumbnails_small_and_portrait() {
        let l = thumbnail_layout(&model(&[1.6; 3], 400, 300, 1.0, true), 0, None);
        assert_eq!((l.width, l.height), (320.0, 240.0));
        assert_eq!(l.preview_h, 60.0);
        assert_eq!(l.visible_rows, 1);
        assert_eq!(
            card(&l, 0),
            (b(68.0, 62.0, 184.0, 120.0), b(112.0, 74.0, 96.0, 60.0))
        );

        let l = thumbnail_layout(&model(&[1.6; 4], 900, 1440, 1.0, true), 0, None);
        assert_eq!(l.preview_h, 107.0);
        assert_eq!(l.rows, vec![3, 1]);
        assert_eq!((l.width, l.height), (653.0, 460.0));
    }

    #[test]
    fn list_rows_and_size() {
        let mut m = model(&[1.6; 10], 1440, 900, 1.0, true);
        m.style = Style::List;
        let l = list_layout(&m, 0, None);
        assert_eq!(l.visible_rows, 10);
        assert_eq!((l.width, l.height), (691.0, 624.0));
        assert_eq!(
            l.items[0].as_ref().unwrap().frame,
            b(28.0, 28.0, 635.0, 52.0)
        );
        assert_eq!(
            l.items[9].as_ref().unwrap().frame,
            b(28.0, 514.0, 635.0, 52.0)
        );
        assert!(l.items[0].as_ref().unwrap().preview.is_none());
        assert_eq!(l.footer_y, Some(578.0));
        assert_eq!(l.rows, vec![1; 10]);

        let l = list_layout(&model(&[1.6; 5], 400, 300, 1.0, true), 0, None);
        assert_eq!((l.width, l.height), (320.0, 192.0));
        assert_eq!(l.visible_rows, 2);
    }

    #[test]
    fn list_follow() {
        let m = model(&[1.6; 30], 1440, 900, 1.0, true);
        let l = list_layout(&m, 0, Some(20));
        assert_eq!(l.visible_rows, 11);
        assert_eq!(l.first_row, 10);
        assert_eq!(l.height, 678.0);
        assert_eq!(
            l.items[20].as_ref().unwrap().frame,
            b(28.0, 568.0, 635.0, 52.0)
        );
        assert_eq!(list_layout(&m, 2, None).first_row, 2);
    }

    #[test]
    fn style_layout_by_style() {
        let mut m = model(&[1.6; 3], 1440, 900, 1.0, true);
        m.style = Style::Icons;
        assert_eq!(style_layout(&m, 0, None), None);
        m.style = Style::List;
        assert_eq!(style_layout(&m, 0, None), Some(list_layout(&m, 0, None)));
        m.style = Style::Thumbnails;
        assert_eq!(
            style_layout(&m, 0, None),
            Some(thumbnail_layout(&m, 0, None))
        );
    }

    /// 标签列表模型：屏幕 w×h（缩放 1），各窗口的标签数 `windows`；多于一个窗口时每段前有段头；`hint` 为真时带提示行。
    fn tabs_model(windows: &[usize], w: i32, h: i32, hint: bool) -> OverlayModel {
        let mut m = model(&vec![DEFAULT_ASPECT; windows.iter().sum()], w, h, 1.0, hint);
        m.style = Style::List;
        m.arrows = true;
        let mut lines = Vec::new();
        let mut tile = 0;
        for &n in windows {
            if windows.len() > 1 {
                lines.push(TabLine::Section {
                    label: "窗口".into(),
                    count: format!("{n}"),
                });
            }
            for k in 0..n {
                lines.push(TabLine::Tab {
                    tile,
                    number: Some(k + 1),
                    active: k == 0,
                    indent: false,
                });
                tile += 1;
            }
        }
        m.tabs = Some(TabsView {
            heading: "标签页".into(),
            position: String::new(),
            lines,
        });
        m
    }

    /// 内容区顶边。
    const TOP: f64 = PADDING + TABS_HEAD_H + TABS_HEAD_GAP;

    fn frame(l: &PanelLayout, i: usize) -> BoxF {
        l.items[i].as_ref().expect("可见").frame
    }

    #[test]
    fn tabs_layout_two_windows_of_four_is_516_high() {
        let m = tabs_model(&[4, 4], 2560, 1600, true);
        let l = tabs_layout(&m, 0, None);
        assert_eq!(l.height, 516.0);
        assert_eq!(l.width, list_layout(&m, 0, None).width);
        assert_eq!(l.footer_y, Some(516.0 - PADDING - LINE_H));
    }

    #[test]
    fn tabs_layout_items_and_sections_boxes() {
        let l = tabs_layout(&tabs_model(&[4, 4], 2560, 1600, true), 0, None);
        assert!(
            l.items
                .iter()
                .all(|i| i.as_ref().is_some_and(|b| b.frame.h == TAB_ROW_H))
        );
        assert_eq!(
            (l.rows.clone(), l.first_row, l.visible_rows),
            (vec![1; 8], 0, 8)
        );
        assert_eq!(l.sections.len(), 2);
        assert!(l.sections.iter().all(|(_, b)| b.h == SECTION_H));
        assert_eq!((l.sections[0].0, l.sections[1].0), (0, 5));
        assert_eq!(l.sections[0].1.y, TOP);
        assert_eq!(frame(&l, 0).y, TOP + SECTION_H);
        assert_eq!(frame(&l, 1).y, frame(&l, 0).y + TAB_ROW_H + TAB_ROW_GAP);
        assert_eq!(l.sections[1].1.y, frame(&l, 3).y + TAB_ROW_H + SECTION_GAP);
        assert_eq!(frame(&l, 4).y, l.sections[1].1.y + SECTION_H);
        assert_eq!(frame(&l, 0).x, PADDING);
        assert_eq!(frame(&l, 0).w, l.width - 2.0 * PADDING);
        assert_eq!(l.scroll_thumb, None);
        let one = tabs_layout(&tabs_model(&[3], 2560, 1600, false), 0, None);
        assert!(one.sections.is_empty());
        assert_eq!(frame(&one, 0).y, TOP);
        assert_eq!(
            one.height,
            TOP + 3.0 * TAB_ROW_H + 2.0 * TAB_ROW_GAP + PADDING
        );
        assert_eq!(one.footer_y, None);
    }

    #[test]
    fn tabs_layout_scrolls_by_tab_with_sticky_header() {
        let m = tabs_model(&[24, 24, 24], 1600, 1000, true);
        let l = tabs_layout(&m, 0, Some(39));
        assert_eq!(l.height, 800.0);
        assert!(l.items[39].is_some());
        assert_eq!(l.first_row, 24);
        assert_eq!(l.sections[0].0, 25);
        let last_tab = l
            .items
            .iter()
            .flatten()
            .map(|b| b.frame.y)
            .fold(f64::MIN, f64::max);
        let last_head = l.sections.iter().map(|(_, b)| b.y).fold(f64::MIN, f64::max);
        assert!(last_tab > last_head);
        let mid = tabs_layout(&m, 30, None);
        assert_eq!(mid.first_row, 30);
        assert_eq!((mid.sections[0].0, mid.sections[0].1.y), (25, TOP));
        assert_eq!(frame(&mid, 30).y, TOP + SECTION_H);
        assert!(mid.items[29].is_none());
        let end = tabs_layout(&m, 71, None);
        assert_eq!(end.first_row, 56);
        assert!(end.items[71].is_some());
        assert_eq!(end.visible_rows, 16);
        let back = tabs_layout(&m, 56, Some(10));
        assert_eq!(back.first_row, 10);
    }

    /// 组名行放在组内第一个标签之上（高 `GROUP_H`，与段头一起放进 `sections`）；首个可见标签在组中间时不补组名行。
    #[test]
    fn tabs_layout_group_row_before_first_tab() {
        let group = || TabLine::Group {
            label: "Work".into(),
            count: "2".into(),
        };
        let mut m = tabs_model(&[4], 2560, 1600, false);
        m.tabs.as_mut().unwrap().lines.insert(1, group());
        let l = tabs_layout(&m, 0, None);
        assert_eq!(l.sections.len(), 1);
        let (li, b) = l.sections[0];
        assert_eq!((li, b.h, b.x), (1, GROUP_H, PADDING));
        assert_eq!(b.y, frame(&l, 0).y + TAB_ROW_H + TAB_ROW_GAP);
        assert_eq!(frame(&l, 1).y, b.y + GROUP_H);
        assert_eq!(frame(&l, 2).y, frame(&l, 1).y + TAB_ROW_H + TAB_ROW_GAP);
        assert_eq!(
            l.height,
            TOP + 4.0 * TAB_ROW_H + 3.0 * TAB_ROW_GAP + GROUP_H + PADDING
        );
        // 40 个标签放不下：组从第 11 个标签起。
        let mut m = tabs_model(&[40], 1600, 1000, false);
        m.tabs.as_mut().unwrap().lines.insert(10, group());
        let at = tabs_layout(&m, 10, None);
        assert_eq!(at.first_row, 10);
        assert_eq!((at.sections[0].0, at.sections[0].1.y), (10, TOP));
        assert_eq!(frame(&at, 10).y, TOP + GROUP_H);
        let mid = tabs_layout(&m, 11, None);
        assert_eq!(mid.first_row, 11);
        assert!(mid.sections.is_empty());
        assert_eq!(frame(&mid, 11).y, TOP);
    }

    /// 组内标签左侧的竖线（`rails`）：按组内第一个标签记，从组名胶囊底边连到组内最后一个可见标签底边之上
    /// `GROUP_RAIL_INSET`；组名行不在可视区（从组中间起排）时从首个可见的组内标签顶边起；不缩进的标签不画。
    #[test]
    fn tabs_layout_rails_span_grouped_tabs() {
        let group = || TabLine::Group {
            label: "G".into(),
            count: "2".into(),
        };
        let indent_tiles = |m: &mut OverlayModel, grouped: &dyn Fn(usize) -> bool| {
            for line in &mut m.tabs.as_mut().unwrap().lines {
                if let TabLine::Tab { tile, indent, .. } = line {
                    *indent = grouped(*tile);
                }
            }
        };
        assert!(
            tabs_layout(&tabs_model(&[4], 2560, 1600, false), 0, None)
                .rails
                .is_empty()
        );
        // 5 个标签：0 不分组，1、2 为一组，3 不分组，4 单独一组；组名行在 lines 的 1 与 5。
        let mut m = tabs_model(&[5], 2560, 1600, false);
        indent_tiles(&mut m, &|t| matches!(t, 1 | 2 | 4));
        let lines = &mut m.tabs.as_mut().unwrap().lines;
        lines.insert(4, group());
        lines.insert(1, group());
        let l = tabs_layout(&m, 0, None);
        let chip_bottom = |l: &PanelLayout, li: usize| {
            let (_, b) = l.sections.iter().find(|s| s.0 == li).expect("组名行可见");
            b.y + (GROUP_H + GROUP_CHIP_H) / 2.0
        };
        let end = |l: &PanelLayout, i: usize| frame(l, i).y + TAB_ROW_H - GROUP_RAIL_INSET;
        assert_eq!(
            l.rails,
            vec![
                (1, chip_bottom(&l, 1), end(&l, 2)),
                (4, chip_bottom(&l, 5), end(&l, 4))
            ]
        );
        // 40 个标签每 5 个一组、从第 13 个起排：第一段从标签 12 的顶边起、到标签 14；第二段从组名胶囊起。
        let mut m = tabs_model(&[40], 1600, 1000, false);
        indent_tiles(&mut m, &|_| true);
        let lines = &mut m.tabs.as_mut().unwrap().lines;
        for k in (0..40).step_by(5).rev() {
            lines.insert(k, group());
        }
        let l = tabs_layout(&m, 12, None);
        assert_eq!(l.first_row, 12);
        assert_eq!(l.rails[0], (10, frame(&l, 12).y, end(&l, 14)));
        assert_eq!(l.rails[1], (15, chip_bottom(&l, 18), end(&l, 19)));
    }

    /// 40 个标签每 5 个一组、放不下时：从每个首行起排，以及跟随最后一个、某组中间一个与第一个，选中行都可见，标签
    /// 与组名行都在内容区内，组名行紧挨在组内第一个标签之上，滚动条不越出内容区。
    #[test]
    fn tabs_layout_groups_scroll_keeps_selection_visible() {
        let mut m = tabs_model(&[40], 1600, 1000, true);
        let lines = &mut m.tabs.as_mut().unwrap().lines;
        for k in (0..40).step_by(5).rev() {
            lines.insert(
                k,
                TabLine::Group {
                    label: "G".into(),
                    count: "5".into(),
                },
            );
        }
        let avail = 800.0 - 2.0 * PADDING - (TABS_HEAD_H + TABS_HEAD_GAP) - (FOOTER_GAP + LINE_H);
        let cases = (0..40)
            .map(|f| (f, None))
            .chain([(0, Some(39)), (0, Some(22)), (30, Some(0))]);
        for (first, follow) in cases {
            let l = tabs_layout(&m, first, follow);
            if let Some(i) = follow {
                assert!(l.items[i].is_some(), "follow={i}");
            }
            let rows = l.items.iter().flatten().map(|b| b.frame);
            for b in rows.chain(l.sections.iter().map(|(_, b)| *b)) {
                assert!(
                    b.y >= TOP && b.y + b.h <= TOP + avail,
                    "first={first} follow={follow:?} {b:?}"
                );
            }
            for &(li, b) in &l.sections {
                let tile = li / 6 * 5;
                assert_eq!((li % 6, b.h), (0, GROUP_H), "first={first}");
                assert_eq!(frame(&l, tile).y, b.y + GROUP_H, "first={first}");
            }
            let t = l.scroll_thumb.expect("放不下时有滚动条");
            assert!(
                t.y >= TOP && t.y + t.h <= TOP + avail + 1e-9,
                "first={first} follow={follow:?}"
            );
        }
    }

    #[test]
    fn tabs_layout_scroll_thumb_only_when_overflowing() {
        let m = tabs_model(&[24, 24, 24], 1600, 1000, true);
        let avail = 800.0 - 2.0 * PADDING - (TABS_HEAD_H + TABS_HEAD_GAP) - (FOOTER_GAP + LINE_H);
        let l = tabs_layout(&m, 0, None);
        let t = l.scroll_thumb.expect("溢出时有滚动条");
        assert_eq!(t.w, 3.0);
        assert!(t.h >= 16.0);
        assert!(t.x >= l.width - PADDING && t.x + t.w <= l.width);
        assert_eq!(t.y, TOP);
        let end = tabs_layout(&m, 56, None).scroll_thumb.unwrap();
        assert_eq!(end.y + end.h, TOP + avail);
        assert_eq!(
            tabs_layout(&tabs_model(&[4, 4], 2560, 1600, true), 0, None).scroll_thumb,
            None
        );
        let list = list_layout(&m, 0, None);
        assert!(list.sections.is_empty() && list.scroll_thumb.is_none());
    }
}
