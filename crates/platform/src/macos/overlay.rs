//! macOS 切换器浮层（应用图标、标题列表与缩略图三种样式）：不抢焦点的 NSPanel，内容用 CALayer 绘制。
//!
//! 面板只建一次，之后每次显示只更新内容。面板内的鼠标事件由自定义视图（始终生效的跟踪区域）接收，
//! 面板外任意屏幕的点击由显示期间才安装的全局鼠标监听接收。

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::Arc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath, NSColor, NSEvent,
    NSEventMask, NSFont, NSFontWeightMedium, NSFontWeightSemibold, NSGlassEffectView,
    NSGlassEffectViewStyle, NSImage, NSImageResizingMode, NSPanel, NSPopUpMenuWindowLevel,
    NSScreen, NSTrackingArea, NSTrackingAreaOptions, NSView, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CFString, CFType, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGBitmapContextGetData, CGColor,
    CGColorSpace, CGImage, CGImageAlphaInfo, CGMutablePath, CGPath,
};
use objc2_foundation::{NSArray, NSEdgeInsets, NSPoint, NSProcessInfo, NSRect, NSSize, NSString};
use objc2_quartz_core::{
    CAGradientLayer, CALayer, CAShapeLayer, CATextLayer, CATransaction, kCAAlignmentCenter,
    kCAAlignmentLeft, kCAAlignmentRight, kCAGravityResizeAspect, kCALineCapRound, kCALineJoinRound,
    kCATruncationEnd,
};
use tabtile_core::switcher::{
    BADGE_H, BADGE_RADIUS, BoxF, CARD_HEAD, CARD_HEAD_GAP, CARD_PAD, FOOTER_GAP, GAP, GROUP_CHIP_H,
    GROUP_INDENT, ICON_BADGE_INSET, ICON_BADGE_MAX_W, ICON_INSET, LINE_H, LIST_ICON, NAME_H,
    NAME_MIN_W, OverlayTheme, PADDING, PanelLayout, RING_INSET, RING_RADIUS, RING_WIDTH, ROW_GAP,
    ROW_H, Rgba, Style, TAB_ROW_GAP, TAB_ROW_H, TABS_HEAD_H, TILE, TITLE_H, TabLine, icons_height,
    icons_row_y, icons_view, middle_ellipsis, overlay_theme, pill_width,
};

use super::event_loop;
use super::thumbs::{self, Target, pixels};
use crate::{Bitmap, Event, OverlayModel, OverlayMouse, PreviewKind, Rect};

/// 面板圆角（点）。
const PANEL_RADIUS: f64 = 28.0;
/// 液态玻璃与毛玻璃上叠的主题色薄纱的不透明度（在四种桌面背景下实测后取值）。
const MATERIAL_VEIL: f64 = 0.3;
/// 面板最小宽度：放得下按键提示一行。
const MIN_WIDTH: f64 = 380.0;
/// 底部按键提示前的上下箭头：各宽、高、线宽，两箭头间距，与文字的间距。
const ARROW_W: f64 = 7.0;
const ARROW_H: f64 = 10.0;
const ARROW_LINE: f64 = 1.5;
const ARROW_GAP: f64 = 2.0;
const ARROW_TEXT_GAP: f64 = 4.0;
/// 多窗口标签列表的按键提示里，“选择”与后面左右箭头之间的间距。
const HINT_SEGMENT_GAP: f64 = 8.0;

define_class!(
    // SAFETY: NSView 子类只重写下面这些方法，不实现 Drop。
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[name = "TabTileOverlayView"]
    struct OverlayView;

    impl OverlayView {
        /// 左上原点，与布局计算一致。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        /// 应用不在前台时第一次点击也交给本视图。
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            on_mouse(self, event, false);
        }

        /// 光标从面板外一步移入时系统只发进入事件，按移动处理。
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            on_mouse(self, event, false);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            on_mouse(self, event, true);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            on_scroll(event);
        }
    }
);

/// 浮层的运行状态。
struct Overlay {
    panel: Retained<NSPanel>,
    view: Retained<OverlayView>,
    /// 当前背景；视图直接作为面板内容时为实底。
    backdrop: Backdrop,
    /// 各项在视图里的位置（左上原点）；不在可视区的为 None。
    tiles: Vec<Option<CGRect>>,
    /// 当前样式（样式切换时清零滚动余数）与滚轮的一行高度（应用图标样式不滚动，为 None）。
    style: Option<Style>,
    scroll_step: Option<f64>,
    /// 精确滚动累计的、不足一行的余量（点，正数表示向后）。
    scroll_rem: f64,
    /// 缩略图样式各项的预览框（下标同 `tiles`，不在可视区的为 None）及其在视图里的位置。
    slots: Vec<Option<Slot>>,
    preview_frames: Vec<Option<CGRect>>,
    /// 各项当前显示的预览类型（诊断）；应用图标样式为空。
    kinds: Vec<Option<PreviewKind>>,
    /// 各项画出的角标底板在视图里的位置，先状态后窗口数（诊断）；不可见的项为空。
    badges: Vec<Vec<CGRect>>,
    /// 面板左上角的全局坐标（左上原点）。
    origin: (f64, f64),
    hover: Option<usize>,
    moved: bool,
    /// 本次显示时的光标位置：面板出现在静止光标下时系统也会发进入与移动事件，位置没变的不算移动。
    cursor_at_show: Option<(f64, f64)>,
    /// 标签列表最近一次重排时的光标位置：重排会让静止光标下换成别的行，光标移开之前的移动类事件不发悬停。
    still_at: Option<(f64, f64)>,
    monitor: Option<Retained<AnyObject>>,
    /// 本进程内的鼠标按下监听（全局监听收不到本进程的事件，例如点本程序的菜单栏图标）。
    local: Option<Retained<AnyObject>>,
}

thread_local! {
    static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

/// 面板内的鼠标事件：第一次移动发 `Moved`，所在项变化时发 `Hover`，按下时发 `Click`。
/// 面板已隐藏时忽略：隐藏后仍可能有排队的移动事件送到视图，若记为“已移动”，下次在静止光标下显示就会误发悬停。
fn on_mouse(view: &OverlayView, event: &NSEvent, down: bool) {
    let p = view.convertPoint_fromView(event.locationInWindow(), None);
    let mut out = Vec::new();
    OVERLAY.with_borrow_mut(|o| {
        let Some(o) = o.as_mut().filter(|o| o.panel.isVisible()) else {
            return;
        };
        let at = NSEvent::mouseLocation();
        if !down && !o.moved && o.cursor_at_show == Some((at.x, at.y)) {
            return;
        }
        if !down {
            if o.still_at == Some((at.x, at.y)) {
                return;
            }
            o.still_at = None;
        }
        let hit = o.tiles.iter().position(|r| {
            r.is_some_and(|r| {
                p.x >= r.origin.x
                    && p.x < r.origin.x + r.size.width
                    && p.y >= r.origin.y
                    && p.y < r.origin.y + r.size.height
            })
        });
        if !o.moved {
            o.moved = true;
            out.push(OverlayMouse::Moved);
        }
        if down {
            if let Some(i) = hit {
                out.push(OverlayMouse::Click(i));
            }
        } else if hit.is_some() && hit != o.hover {
            out.push(OverlayMouse::Hover(hit.expect("已判断")));
        }
        o.hover = hit;
    });
    for m in out {
        event_loop::dispatch(Event::Overlay(m));
    }
}

/// 缩略图样式一项的预览框：截到的图与拿不到画面时的大号图标，二者只显示其一。
struct Slot {
    image: Retained<CALayer>,
    icon: Retained<CALayer>,
}

/// 滚轮（只在新样式下）：精确滚动（触控板）累计 `scrollingDeltaY`，每满一行发一次 `Scroll(±1)`、余数保留；
/// 普通滚轮每个事件发一次。`scrollingDeltaY < 0` 表示显示更靠后的内容（与系统滚动视图一致，已含“自然滚动”设置），记为正。
fn on_scroll(event: &NSEvent) {
    let dy = event.scrollingDeltaY();
    let precise = event.hasPreciseScrollingDeltas();
    let mut rows = Vec::new();
    OVERLAY.with_borrow_mut(|o| {
        let Some(o) = o.as_mut().filter(|o| o.panel.isVisible()) else {
            return;
        };
        let Some(step) = o.scroll_step else { return };
        if precise {
            o.scroll_rem -= dy;
            while o.scroll_rem >= step {
                o.scroll_rem -= step;
                rows.push(1);
            }
            while o.scroll_rem <= -step {
                o.scroll_rem += step;
                rows.push(-1);
            }
        } else if dy != 0.0 {
            rows.push(if dy < 0.0 { 1 } else { -1 });
        }
    });
    for r in rows {
        event_loop::dispatch(Event::Overlay(OverlayMouse::Scroll(r)));
    }
}

/// 浮层背景。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backdrop {
    /// macOS 26 起的液态玻璃（常规样式）。
    Glass,
    /// 上一代毛玻璃（popover 材质，混合窗口后方的内容）。
    Blur,
    /// 不透明的渐变实底（系统开了“减少透明度”时）。
    Solid,
}

/// 按系统主版本与“减少透明度”设置选背景：液态玻璃只在 macOS 26 起可用。
fn backdrop(macos_major: isize, reduce_transparency: bool) -> Backdrop {
    if reduce_transparency {
        Backdrop::Solid
    } else if macos_major >= 26 {
        Backdrop::Glass
    } else {
        Backdrop::Blur
    }
}

/// 按当前系统设置换面板的背景容器，只在与上次不同时重建；浮层视图本身及其图层不变。
/// 每次排布前调用，用户中途开关“减少透明度”后下一次显示生效。
fn use_backdrop(o: &mut Overlay, mtm: MainThreadMarker) {
    let major = NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion;
    let reduce = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency();
    let b = backdrop(major, reduce);
    if b == o.backdrop {
        return;
    }
    o.backdrop = b;
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), o.panel.frame().size);
    match b {
        Backdrop::Glass => {
            let glass = NSGlassEffectView::initWithFrame(NSGlassEffectView::alloc(mtm), frame);
            glass.setStyle(NSGlassEffectViewStyle::Regular);
            glass.setCornerRadius(PANEL_RADIUS);
            o.panel.setContentView(Some(&glass));
            o.view.removeFromSuperview();
            glass.setContentView(Some(&o.view));
        }
        Backdrop::Blur => {
            let blur = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
            blur.setMaterial(NSVisualEffectMaterial::Popover);
            blur.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            blur.setState(NSVisualEffectState::Active);
            blur.setMaskImage(Some(&rounded_mask()));
            o.panel.setContentView(Some(&blur));
            o.view.removeFromSuperview();
            o.view.setFrame(frame);
            blur.addSubview(&o.view);
        }
        Backdrop::Solid => {
            o.view.removeFromSuperview();
            o.panel.setContentView(Some(&o.view));
        }
    }
}

/// 毛玻璃背景的遮罩：四角为面板圆角、中间可拉伸的黑色圆角矩形。
fn rounded_mask() -> Retained<NSImage> {
    let edge = 2.0 * PANEL_RADIUS + 1.0;
    let draw = RcBlock::new(|rect: NSRect| -> Bool {
        NSColor::blackColor().set();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect, PANEL_RADIUS, PANEL_RADIUS)
            .fill();
        Bool::YES
    });
    let image =
        NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(edge, edge), false, &draw);
    image.setCapInsets(NSEdgeInsets {
        top: PANEL_RADIUS,
        left: PANEL_RADIUS,
        bottom: PANEL_RADIUS,
        right: PANEL_RADIUS,
    });
    image.setResizingMode(NSImageResizingMode::Stretch);
    image
}

/// 把 `width`×`height` 点的面板放到模型屏幕上，返回文字图层的像素缩放。水平居中；模型带 `top`（标签列表）时上沿为
/// `screen.y + top`，否则垂直方向按 `anchor_h` 居中定顶边：新样式传面板自身的高度；应用图标样式传带底部一行时的高度，
/// 底部一行出现或消失时面板只在下方伸缩，图标格在屏幕上的位置不变（否则指针不动时格子会换行，原地点击切到别的项）。
fn place(
    o: &mut Overlay,
    model: &OverlayModel,
    width: f64,
    (height, anchor_h): (f64, f64),
    mtm: MainThreadMarker,
) -> f64 {
    let screen = model.screen;
    let left = f64::from(screen.x) + (f64::from(screen.w) - width) / 2.0;
    let top = f64::from(screen.y) + model.top.unwrap_or((f64::from(screen.h) - anchor_h) / 2.0);
    o.origin = (left, top);
    let screens = NSScreen::screens(mtm);
    let primary_h = screens.iter().next().map_or(0.0, |s| s.frame().size.height);
    // 倍率取浮层所在屏（模型屏幕为左上原点的全局坐标），找不到时取主屏。
    let near = |a: f64, b: i32| (a - f64::from(b)).abs() < 1.0;
    let scale = screens
        .iter()
        .find(|s| {
            let f = s.frame();
            near(f.origin.x, screen.x)
                && near(primary_h - f.origin.y - f.size.height, screen.y)
                && near(f.size.width, screen.w)
        })
        .or_else(|| screens.iter().next())
        .map_or(2.0, |s| s.backingScaleFactor());
    let frame = NSRect::new(
        NSPoint::new(left, primary_h - top - height),
        NSSize::new(width, height),
    );
    o.panel.setFrame_display(frame, false);
    scale
}

/// 清空根图层并设置圆角（调用方已开始 CATransaction）：实底时画纵向渐变与 1 物理像素外轮廓；
/// 液态玻璃与毛玻璃时根图层透明，材质由背景容器提供。
fn reset_root(root: &CALayer, backdrop: Backdrop, theme: &OverlayTheme, scale: CGFloat) {
    // SAFETY: 清空根图层的子图层；sublayers 属性接受 nil。
    unsafe { root.setSublayers(None) };
    root.setCornerRadius(PANEL_RADIUS);
    root.setMasksToBounds(true);
    if backdrop != Backdrop::Solid {
        // 材质深浅随身后内容变化（浅色外观叠在深色内容上变中灰，深色外观叠在白色内容上变浅灰），
        // 固定颜色的文字在最差情况下低于对比度下限；叠一层主题色薄纱把底色限制在可读范围内。
        root.setBackgroundColor(Some(&cg(Rgba {
            a: MATERIAL_VEIL,
            ..theme.panel_top
        })));
        root.setBorderWidth(0.0);
        return;
    }
    root.setBackgroundColor(None);
    let (top, bottom) = (cg(theme.panel_top), cg(theme.panel_bottom));
    let gradient = CAGradientLayer::new();
    gradient.setFrame(root.bounds());
    // SAFETY: CGColor 是 CF 对象，可作为 id 放进 NSArray；CAGradientLayer.colors 接受 CGColor 数组，
    // 按图层坐标自上而下（视图翻转，第一个颜色在上端）。
    unsafe {
        let colors = NSArray::from_slice(&[
            &*(&*top as *const CGColor as *const AnyObject),
            &*(&*bottom as *const CGColor as *const AnyObject),
        ]);
        gradient.setColors(Some(&colors));
    }
    root.addSublayer(&gradient);
    root.setBorderWidth(1.0 / scale);
    root.setBorderColor(Some(&cg(theme.outline)));
}

/// 应用图标图层：有位图时显示位图，否则显示应用名首字（`font` 为首字字号）。
fn icon_layer(
    bm: Option<&Bitmap>,
    app_name: &str,
    frame: CGRect,
    font: CGFloat,
    fg: &CGColor,
    scale: CGFloat,
) -> Retained<CALayer> {
    match bm.and_then(cg_image) {
        Some(image) => {
            let icon = CALayer::new();
            icon.setFrame(frame);
            // SAFETY: CGImage 与 id 免费桥接，CALayer.contents 接受 CGImage。
            unsafe { icon.setContents(Some(&*(&*image as *const CGImage as *const AnyObject))) };
            icon
        }
        None => {
            let initial: String = app_name.chars().take(1).collect();
            let placeholder = text_layer(&initial, font, fg, frame, scale);
            placeholder.setBackgroundColor(Some(&rgba(0.5, 0.5, 0.5, 0.25)));
            // 圆角取边长的 2/15：应用图标样式 150 点时为 20。
            placeholder.setCornerRadius(frame.size.width * 2.0 / 15.0);
            Retained::into_super(placeholder)
        }
    }
}

/// 角标底板的宽度（点）：按 11 号字实测字宽算 `pill_width`，`digits` 为窗口数。
fn badge_width(text: &str, digits: bool, scale: CGFloat) -> f64 {
    let probe = text_layer(text, 11.0, &rgba(1.0, 1.0, 1.0, 1.0), CGRect::ZERO, scale);
    pill_width(probe.preferredFrameSize().width, digits)
}

/// 状态角标（也用于窗口数）：`bg` 圆角底上的 11 号白字，宽 `w`（放不下时文字末尾省略）；`right`、`top` 为角标右上角在父图层里的位置。
fn badge_layer(
    text: &str,
    w: f64,
    right: f64,
    top: f64,
    bg: &CGColor,
    scale: CGFloat,
) -> Retained<CATextLayer> {
    let label = text_layer(
        text,
        11.0,
        &rgba(1.0, 1.0, 1.0, 1.0),
        CGRect::new(CGPoint::new(right - w, top), CGSize::new(w, BADGE_H)),
        scale,
    );
    label.setBackgroundColor(Some(bg));
    label.setCornerRadius(BADGE_RADIUS);
    label
}

/// 没有窗口的应用淡显：只降低图标、角标这类图形的透明度，文字与选中描边保持正常，以免看不清。
fn dim(layer: &CALayer, dimmed: bool) {
    if dimmed {
        layer.setOpacity(0.5);
    }
}

/// 子图层里的矩形平移到父图层坐标（`dx`、`dy` 为子图层原点在父图层里的位置）。
fn offset(r: CGRect, dx: f64, dy: f64) -> CGRect {
    CGRect::new(CGPoint::new(r.origin.x + dx, r.origin.y + dy), r.size)
}

/// 排布里的矩形转为图层坐标。
fn cg_rect(b: BoxF) -> CGRect {
    CGRect::new(CGPoint::new(b.x, b.y), CGSize::new(b.w, b.h))
}

/// 面板顶部的标题行：16 号中等字重、主文字色、居中，超宽时末尾省略（应用图标与缩略图样式共用）。
fn title_layer(text: &str, width: f64, fg: &CGColor, scale: CGFloat) -> Retained<CATextLayer> {
    let title = text_layer(
        text,
        16.0,
        fg,
        CGRect::new(
            CGPoint::new(PADDING, PADDING),
            CGSize::new(width - 2.0 * PADDING, TITLE_H),
        ),
        scale,
    );
    // SAFETY: 读取系统字重常量。
    weighted(&title, 16.0, unsafe { NSFontWeightMedium });
    title
}

/// 文字图层改用 `size` 号、`weight` 字重的系统字体。
fn weighted(layer: &CATextLayer, size: CGFloat, weight: CGFloat) {
    let font = NSFont::systemFontOfSize_weight(size, weight);
    // SAFETY: NSFont 与 CTFont 免费桥接，CATextLayer.font 接受 CTFont。
    unsafe { layer.setFont(Some(&*(Retained::as_ptr(&font) as *const CFType))) };
}

/// 由若干折线（每条一串点，图层内坐标，左上原点）组成的路径。
fn polyline(strokes: &[&[(f64, f64)]]) -> CFRetained<CGMutablePath> {
    let path = CGMutablePath::new();
    for points in strokes {
        for (k, &(x, y)) in points.iter().enumerate() {
            // SAFETY: 不带变换（空指针）向本路径加点。
            unsafe {
                if k == 0 {
                    CGMutablePath::move_to_point(Some(&path), std::ptr::null(), x, y);
                } else {
                    CGMutablePath::add_line_to_point(Some(&path), std::ptr::null(), x, y);
                }
            }
        }
    }
    path
}

/// 描边形状图层：在 `frame` 内按 `path` 画 `width` 宽、`color` 色的圆头圆角线，不填充。
fn shape_layer(
    frame: CGRect,
    path: &CGPath,
    width: f64,
    color: &CGColor,
) -> Retained<CAShapeLayer> {
    let shape = CAShapeLayer::new();
    shape.setFrame(frame);
    shape.setPath(Some(path));
    shape.setFillColor(None);
    shape.setStrokeColor(Some(color));
    shape.setLineWidth(width);
    // SAFETY: 线头与转角样式为系统常量。
    unsafe {
        shape.setLineCap(kCALineCapRound);
        shape.setLineJoin(kCALineJoinRound);
    }
    shape
}

/// 图层的部件名（诊断，见 `overlay_parts`）。
fn name(layer: &CALayer, part: &str) {
    layer.setName(Some(&NSString::from_str(part)));
}

/// 面板底部一行（三种样式共用）：Q 的确认提示优先，否则按键提示（模型要求时前面画上下箭头，有 `window_hint` 时
/// 后面再接左右箭头与第二段文字）；`y` 为这一行的顶边，None 时不画。
fn footer(
    root: &CALayer,
    model: &OverlayModel,
    y: Option<f64>,
    width: f64,
    t: &OverlayTheme,
    scale: CGFloat,
) {
    let Some(y) = y else { return };
    let (text, size, color, part) = match (&model.prompt, model.hint) {
        (Some(prompt), _) => (prompt.as_str(), 13.0, t.fg, "prompt"),
        (None, Some(hint)) => (hint, 12.0, t.fg2, "hint"),
        (None, None) => return,
    };
    let color = cg(color);
    let line = text_layer(
        text,
        size,
        &color,
        CGRect::new(
            CGPoint::new(PADDING, y),
            CGSize::new(width - 2.0 * PADDING, LINE_H),
        ),
        scale,
    );
    name(&line, part);
    if part == "hint" && model.arrows {
        // 箭头与文字作为一组居中：组宽 = 上下箭头 + 与文字的间距 + 实测字宽；有 `window_hint` 时再接段间距、
        // 左右箭头、与文字的间距和第二段字宽。放不下时截短最后一段文字。
        let arrows_w = 2.0 * ARROW_W + ARROW_GAP;
        let side_w = 2.0 * ARROW_H + ARROW_GAP;
        let side = model.window_hint.map(|text| {
            text_layer(
                text,
                size,
                &color,
                CGRect::new(
                    CGPoint::new(PADDING, y),
                    CGSize::new(width - 2.0 * PADDING, LINE_H),
                ),
                scale,
            )
        });
        let extra = side
            .as_ref()
            .map_or(0.0, |_| HINT_SEGMENT_GAP + side_w + ARROW_TEXT_GAP);
        let room = width - 2.0 * PADDING - arrows_w - ARROW_TEXT_GAP - extra;
        let tw = line.preferredFrameSize().width.ceil();
        let (tw, sw) = match &side {
            None => (tw.min(room), 0.0),
            Some(l) => (
                tw,
                l.preferredFrameSize()
                    .width
                    .ceil()
                    .min((room - tw).max(0.0)),
            ),
        };
        let x = (width - (arrows_w + ARROW_TEXT_GAP + tw + extra + sw)) / 2.0;
        let (w, h, d) = (ARROW_W, ARROW_H, ARROW_W + ARROW_GAP);
        let m = ARROW_LINE / 2.0;
        let path = polyline(&[
            &[(w / 2.0, h - m), (w / 2.0, m)],
            &[(m, w / 2.0), (w / 2.0, m), (w - m, w / 2.0)],
            &[(d + w / 2.0, m), (d + w / 2.0, h - m)],
            &[
                (d + m, h - w / 2.0),
                (d + w / 2.0, h - m),
                (d + w - m, h - w / 2.0),
            ],
        ]);
        let arrows = shape_layer(
            CGRect::new(
                CGPoint::new(x, y + (LINE_H - h) / 2.0),
                CGSize::new(arrows_w, h),
            ),
            &path,
            ARROW_LINE,
            &color,
        );
        name(&arrows, "arrows");
        root.addSublayer(&arrows);
        line.setFrame(CGRect::new(
            CGPoint::new(x + arrows_w + ARROW_TEXT_GAP, y),
            CGSize::new(tw, LINE_H),
        ));
        // SAFETY: 对齐方式为系统常量。
        unsafe { line.setAlignmentMode(kCAAlignmentLeft) };
        if let Some(second) = side {
            // 左右箭头：横放的两支，组宽 side_w、高 ARROW_W，左支箭头朝左、右支朝右。
            let sx = x + arrows_w + ARROW_TEXT_GAP + tw + HINT_SEGMENT_GAP;
            let d = h + ARROW_GAP;
            let path = polyline(&[
                &[(h - m, w / 2.0), (m, w / 2.0)],
                &[(w / 2.0, m), (m, w / 2.0), (w / 2.0, w - m)],
                &[(d + m, w / 2.0), (d + h - m, w / 2.0)],
                &[
                    (d + h - w / 2.0, m),
                    (d + h - m, w / 2.0),
                    (d + h - w / 2.0, w - m),
                ],
            ]);
            let pair = shape_layer(
                CGRect::new(
                    CGPoint::new(sx, y + (LINE_H - w) / 2.0),
                    CGSize::new(side_w, w),
                ),
                &path,
                ARROW_LINE,
                &color,
            );
            name(&pair, "window-arrows");
            root.addSublayer(&pair);
            second.setFrame(CGRect::new(
                CGPoint::new(sx + side_w + ARROW_TEXT_GAP, y),
                CGSize::new(sw, LINE_H),
            ));
            // SAFETY: 对齐方式为系统常量。
            unsafe { second.setAlignmentMode(kCAAlignmentLeft) };
            name(&second, "window-hint");
            root.addSublayer(&second);
        }
    }
    root.addSublayer(&line);
}

/// sRGB 颜色。
fn rgba(r: f64, g: f64, b: f64, a: f64) -> CFRetained<CGColor> {
    CGColor::new_srgb(r, g, b, a)
}

/// 配色转 CGColor。
fn cg(c: Rgba) -> CFRetained<CGColor> {
    rgba(c.r, c.g, c.b, c.a)
}

/// 当前外观是否为深色。
fn dark(mtm: MainThreadMarker) -> bool {
    NSApplication::sharedApplication(mtm)
        .effectiveAppearance()
        .name()
        .to_string()
        .contains("Dark")
}

/// 把 RGBA8 预乘位图转为 CGImage（由 CoreGraphics 分配并持有像素）。
fn cg_image(bm: &Bitmap) -> Option<CFRetained<CGImage>> {
    let (w, h) = (bm.width as usize, bm.height as usize);
    if bm.rgba.len() != w * h * 4 {
        return None;
    }
    let space = CGColorSpace::new_device_rgb()?;
    // SAFETY: data 为空时由 CoreGraphics 分配；参数组合为 8 位 RGBA 预乘。
    let ctx = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            w,
            h,
            8,
            w * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    let data = CGBitmapContextGetData(Some(&ctx));
    if data.is_null() {
        return None;
    }
    // SAFETY: 上下文的缓冲区为 w×h×4 字节（每行 w×4，无填充），与 rgba 长度相同。
    unsafe { std::ptr::copy_nonoverlapping(bm.rgba.as_ptr(), data.cast::<u8>(), bm.rgba.len()) };
    CGBitmapContextCreateImage(Some(&ctx))
}

/// 一个文字图层。
fn text_layer(
    text: &str,
    size: CGFloat,
    color: &CGColor,
    frame: CGRect,
    scale: CGFloat,
) -> Retained<CATextLayer> {
    let layer = CATextLayer::new();
    // SAFETY: string 接受 NSString；font 接受字体名 CFString；对齐与截断方式为系统常量。
    unsafe {
        layer.setString(Some(&NSString::from_str(text)));
        layer.setFont(Some(&CFString::from_str(".AppleSystemUIFont")));
        layer.setAlignmentMode(kCAAlignmentCenter);
        layer.setTruncationMode(kCATruncationEnd);
    }
    layer.setFontSize(size);
    layer.setForegroundColor(Some(color));
    layer.setContentsScale(scale);
    layer.setFrame(frame);
    layer
}

/// 创建面板与视图（只做一次）。
fn create(mtm: MainThreadMarker) -> Overlay {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(MIN_WIDTH, 200.0));
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        rect,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setOpaque(false);
    panel.setHasShadow(true);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHidesOnDeactivate(false);
    panel.setAcceptsMouseMovedEvents(true);
    // SAFETY: 面板由 Overlay 持有，关闭时不释放。
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Transient,
    );
    // SAFETY: OverlayView 继承 NSView，initWithFrame: 为其指定初始化方法。
    let view: Retained<OverlayView> =
        unsafe { msg_send![OverlayView::alloc(mtm), initWithFrame: rect] };
    view.setWantsLayer(true);
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    let options = NSTrackingAreaOptions::MouseMoved
        | NSTrackingAreaOptions::MouseEnteredAndExited
        | NSTrackingAreaOptions::ActiveAlways
        | NSTrackingAreaOptions::InVisibleRect;
    // SAFETY: owner 为本视图，跟踪区域随视图存续。
    let area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(
            NSTrackingArea::alloc(),
            NSRect::ZERO,
            options,
            Some(&view),
            None,
        )
    };
    view.addTrackingArea(&area);
    panel.setContentView(Some(&view));
    Overlay {
        panel,
        view,
        backdrop: Backdrop::Solid,
        tiles: Vec::new(),
        style: None,
        scroll_step: None,
        scroll_rem: 0.0,
        slots: Vec::new(),
        preview_frames: Vec::new(),
        kinds: Vec::new(),
        badges: Vec::new(),
        origin: (0.0, 0.0),
        hover: None,
        moved: false,
        cursor_at_show: None,
        still_at: None,
        monitor: None,
        local: None,
    }
}

/// 显示或更新浮层；返回“已可见”时刻（`now_ms` 时钟），不在主线程时为 None。必须在主线程调用。
pub(crate) fn show(model: &OverlayModel, icons: &[Option<Arc<Bitmap>>]) -> Option<u64> {
    let Some(mtm) = MainThreadMarker::new() else {
        log::error!("show_overlay() 必须在主线程调用");
        return None;
    };
    OVERLAY.with_borrow_mut(|slot| {
        let o = slot.get_or_insert_with(|| create(mtm));
        layout(o, model, icons, mtm);
        if o.cursor_at_show.is_none() {
            let at = NSEvent::mouseLocation();
            o.cursor_at_show = Some((at.x, at.y));
        }
        o.panel.orderFrontRegardless();
        if o.monitor.is_none() {
            let block = RcBlock::new(|_e: NonNull<NSEvent>| {
                event_loop::dispatch(Event::Overlay(OverlayMouse::ClickOutside));
            });
            o.monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
                NSEventMask::LeftMouseDown
                    | NSEventMask::RightMouseDown
                    | NSEventMask::OtherMouseDown,
                &block,
            );
        }
        if o.local.is_none() {
            let panel = o.panel.windowNumber();
            let block = RcBlock::new(move |e: NonNull<NSEvent>| -> *mut NSEvent {
                // SAFETY: 系统传入的事件在回调期间有效。
                if unsafe { e.as_ref() }.windowNumber() != panel {
                    event_loop::dispatch(Event::Overlay(OverlayMouse::ClickOutside));
                }
                // 原样放行事件。
                e.as_ptr()
            });
            // SAFETY: 回调只读取事件并原样返回，不保留它。
            o.local = unsafe {
                NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                    NSEventMask::LeftMouseDown
                        | NSEventMask::RightMouseDown
                        | NSEventMask::OtherMouseDown,
                    &block,
                )
            };
        }
    });
    CATransaction::flush();
    Some(super::now_ms())
}

/// 按模型的样式排布面板与图层；样式变化时清零滚动余数。
fn layout(
    o: &mut Overlay,
    model: &OverlayModel,
    icons: &[Option<Arc<Bitmap>>],
    mtm: MainThreadMarker,
) {
    use_backdrop(o, mtm);
    if o.style != Some(model.style) {
        o.style = Some(model.style);
        o.scroll_rem = 0.0;
    }
    o.slots.clear();
    o.preview_frames.clear();
    o.kinds.clear();
    match (&model.layout, model.style) {
        (Some(l), Style::List) if model.tabs.is_some() => {
            o.scroll_step = Some(TAB_ROW_H + TAB_ROW_GAP);
            layout_tabs(o, model, l, icons, mtm);
        }
        (Some(l), Style::List) => {
            o.scroll_step = Some(ROW_H + ROW_GAP);
            o.kinds = l
                .items
                .iter()
                .map(|b| b.as_ref().map(|_| PreviewKind::Icon))
                .collect();
            layout_list(o, model, l, icons, mtm);
        }
        (Some(l), Style::Thumbnails) => {
            o.scroll_step = Some(l.preview_h + 2.0 * CARD_PAD + CARD_HEAD + CARD_HEAD_GAP + GAP);
            layout_thumbs(o, model, l, icons, mtm);
        }
        _ => {
            o.scroll_step = None;
            layout_icons(o, model, icons, mtm);
        }
    }
}

/// 标题列表样式：面板与各可见行的位置取排布；行内左侧小图标，标题（16）与应用名（13）两行，
/// 角标为右侧圆角标签，无窗口应用半透明；底部为 Q 提示或按键提示。只为可见行建图层。
fn layout_list(
    o: &mut Overlay,
    model: &OverlayModel,
    l: &PanelLayout,
    icons: &[Option<Arc<Bitmap>>],
    mtm: MainThreadMarker,
) {
    let scale = place(o, model, l.width, (l.height, l.height), mtm);
    let t = overlay_theme(dark(mtm));
    let (fg, fg2, ring, ring_fill) = (cg(t.fg), cg(t.fg2), cg(t.ring), cg(t.ring_fill));
    let badge_bg = cg(t.badge);
    o.tiles = l
        .items
        .iter()
        .map(|b| b.as_ref().map(|b| cg_rect(b.frame)))
        .collect();
    o.badges = vec![Vec::new(); l.items.len()];
    let Some(root) = o.view.layer() else { return };
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    reset_root(&root, o.backdrop, &t, scale);
    for (i, (tile, b)) in model.tiles.iter().zip(&l.items).enumerate() {
        let Some(b) = b else { continue };
        let (w, h) = (b.frame.w, b.frame.h);
        let row = CALayer::new();
        row.setFrame(cg_rect(b.frame));
        row.setCornerRadius(10.0);
        if i == model.selected {
            row.setBackgroundColor(Some(&ring_fill));
            row.setBorderWidth(2.0);
            row.setBorderColor(Some(&ring));
        }
        let pad = (h - LIST_ICON) / 2.0;
        let icon = icon_layer(
            icons.get(i).and_then(|b| b.as_deref()),
            &tile.app_name,
            CGRect::new(CGPoint::new(pad, pad), CGSize::new(LIST_ICON, LIST_ICON)),
            16.0,
            &fg,
            scale,
        );
        // 淡显只作用于图标与角标，文字与选中描边保持正常。
        dim(&icon, tile.dimmed);
        row.addSublayer(&icon);
        // 状态角标在最右，窗口数在它左边、间隔 6（没有角标时占角标的位置）；标题宽度扣到最左一个之前 8。
        let mut right = w - pad;
        let mut text_right = w - pad;
        let count = (tile.windows >= 2).then(|| tile.windows.to_string());
        let pills = tile
            .badge
            .map(|b| (b, false))
            .into_iter()
            .chain(count.as_deref().map(|c| (c, true)));
        for (text, digits) in pills {
            let bw = badge_width(text, digits, scale);
            let label = badge_layer(text, bw, right, (h - BADGE_H) / 2.0, &badge_bg, scale);
            right = label.frame().origin.x - 6.0;
            text_right = label.frame().origin.x - 8.0;
            o.badges[i].push(offset(label.frame(), b.frame.x, b.frame.y));
            dim(&label, tile.dimmed);
            row.addSublayer(&label);
        }
        let x = pad + LIST_ICON + 12.0;
        let tw = (text_right - x).max(0.0);
        let (first, second) = match (tile.title.is_empty(), tile.dimmed) {
            (false, _) => (tile.title.as_str(), tile.app_name.as_str()),
            (true, true) => (
                tile.app_name.as_str(),
                tabtile_core::i18n::NO_WINDOWS.text(model.lang),
            ),
            (true, false) => (tile.app_name.as_str(), tile.app_name.as_str()),
        };
        for (text, size, color, y, lh) in [
            (first, 16.0, &fg, 7.0, 21.0),
            (second, 13.0, &fg2, 28.0, 17.0),
        ] {
            let t = text_layer(
                text,
                size,
                color,
                CGRect::new(CGPoint::new(x, y), CGSize::new(tw, lh)),
                scale,
            );
            // SAFETY: 对齐方式为系统常量。
            unsafe { t.setAlignmentMode(kCAAlignmentLeft) };
            row.addSublayer(&t);
        }
        root.addSublayer(&row);
    }
    footer(&root, model, l.footer_y, l.width, &t, scale);
    CATransaction::commit();
}

/// 标签列表：面板与各可见行、段头、滚动条的位置取排布。顶部条左侧为浏览器图标与“… 标签页”（16 半粗），
/// 右侧为位置（13 号次文字色，右对齐）；段头为窗口轮廓、名称（13 中等）、细线与标签数（12 号次文字色）；
/// 标签行左右各留 12，依次为序号（13 号右对齐，列宽按全部行中最长序号实测、不小于 22，选中行用选中色）、
/// 间距 14、标题（15 号，放不下时中间省略）、已知当前标签的行尾对勾与“当前”（12 号次文字色）；
/// 选中行 2 宽描边加浅填充；溢出时右内边距里有滚动条；底部为提示行。只为可见行建图层，图层的 `name` 为部件名
/// （见 `overlay_parts`）。每次重排后清空悬停项并记下光标位置，光标移开之前不发悬停。
fn layout_tabs(
    o: &mut Overlay,
    model: &OverlayModel,
    l: &PanelLayout,
    icons: &[Option<Arc<Bitmap>>],
    mtm: MainThreadMarker,
) {
    let Some(view) = model.tabs.as_ref() else {
        return;
    };
    let scale = place(o, model, l.width, (l.height, l.height), mtm);
    let t = overlay_theme(dark(mtm));
    let (fg, fg2, ring, ring_fill) = (cg(t.fg), cg(t.fg2), cg(t.ring), cg(t.ring_fill));
    let rule = cg(t.outline);
    o.tiles = l
        .items
        .iter()
        .map(|b| b.as_ref().map(|b| cg_rect(b.frame)))
        .collect();
    o.badges = vec![Vec::new(); l.items.len()];
    o.hover = None;
    let at = NSEvent::mouseLocation();
    o.still_at = Some((at.x, at.y));
    let Some(root) = o.view.layer() else { return };
    // 一段文字按 `size` 号常规字重排出的宽高（点）。
    let measure = |text: &str, size: f64| {
        text_layer(text, size, &fg, CGRect::ZERO, scale).preferredFrameSize()
    };
    // 左上角在 (x, y) 的单行文字，宽 `w`，按实测行高在 `box_h` 高的格子里垂直居中。
    let line = |text: &str, size: f64, color: &CGColor, (x, y, w, box_h): (f64, f64, f64, f64)| {
        let h = measure(text, size).height.ceil();
        let layer = text_layer(
            text,
            size,
            color,
            CGRect::new(
                CGPoint::new(x, y + (box_h - h) / 2.0),
                CGSize::new(w.max(0.0), h),
            ),
            scale,
        );
        // SAFETY: 对齐方式为系统常量。
        unsafe { layer.setAlignmentMode(kCAAlignmentLeft) };
        layer
    };
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    reset_root(&root, o.backdrop, &t, scale);

    // 顶部条：图标 30、间距 10、标题；位置右对齐，标题宽度扣到位置之前 12。
    let icon = icon_layer(
        icons.first().and_then(|b| b.as_deref()),
        model.tiles.first().map_or("", |x| x.app_name.as_str()),
        CGRect::new(
            CGPoint::new(PADDING, PADDING),
            CGSize::new(TABS_HEAD_H, TABS_HEAD_H),
        ),
        16.0,
        &fg,
        scale,
    );
    root.addSublayer(&icon);
    let pos_w = measure(&view.position, 13.0).width.ceil();
    let right = l.width - PADDING;
    let position = line(
        &view.position,
        13.0,
        &fg2,
        (right - pos_w, PADDING, pos_w, TABS_HEAD_H),
    );
    // SAFETY: 对齐方式为系统常量。
    unsafe { position.setAlignmentMode(kCAAlignmentRight) };
    name(&position, "position");
    root.addSublayer(&position);
    let head_x = PADDING + TABS_HEAD_H + 10.0;
    let heading = line(
        &view.heading,
        16.0,
        &fg,
        (head_x, PADDING, right - pos_w - 12.0 - head_x, TABS_HEAD_H),
    );
    // SAFETY: 读取系统字重常量。
    weighted(&heading, 16.0, unsafe { NSFontWeightSemibold });
    name(&heading, "heading");
    root.addSublayer(&heading);

    // 序号列按全部行中最长的序号定宽；组名行与标签标题都从序号列之后起。
    let mut info = vec![(None, false, false); model.tiles.len()];
    for line in &view.lines {
        if let TabLine::Tab {
            tile,
            number,
            active,
            indent,
        } = line
            && let Some(slot) = info.get_mut(*tile)
        {
            *slot = (*number, *active, *indent);
        }
    }
    let longest = info.iter().filter_map(|(n, _, _)| *n).max().unwrap_or(1);
    let num_w = measure(&longest.to_string(), 13.0).width.ceil().max(22.0);
    let active_text = tabtile_core::i18n::TAB_ACTIVE.text(model.lang);
    let active_w = measure(active_text, 12.0).width.ceil();

    // 段头：窗口轮廓 16、间距 8、名称；标签数右对齐；名称与标签数之间是细线（两侧各留 10）。
    // 组名行：组名（主文字色加粗）与标签数（次要色）放进中性浅底胶囊（高 `GROUP_CHIP_H`、左右内边距 8、两者间隔 6），
    // 胶囊内文字与未分组标签的标题左对齐；与普通标签的区别只靠底色与字重，不用强调色（强调色只给选中框）。
    let title_col = 12.0 + num_w + 14.0;
    let chip_fill = cg(Rgba { a: 0.10, ..t.fg });
    for &(li, b) in &l.sections {
        if let Some(TabLine::Group { label, count }) = view.lines.get(li) {
            let (y, h) = (b.y, b.h);
            let x0 = b.x + title_col;
            let count_w = measure(count, 12.0).width.ceil();
            let group = line(label, 12.0, &fg, (x0, y, 0.0, h));
            // SAFETY: 读取系统字重常量。
            weighted(&group, 12.0, unsafe { NSFontWeightSemibold });
            let label_w = group
                .preferredFrameSize()
                .width
                .ceil()
                .min(b.x + b.w - 12.0 - 8.0 - count_w - 6.0 - x0)
                .max(0.0);
            let mut frame = group.frame();
            frame.size.width = label_w;
            group.setFrame(frame);
            let chip = CALayer::new();
            chip.setFrame(CGRect::new(
                CGPoint::new(x0 - 8.0, y + (h - GROUP_CHIP_H) / 2.0),
                CGSize::new(8.0 + label_w + 6.0 + count_w + 8.0, GROUP_CHIP_H),
            ));
            chip.setCornerRadius(GROUP_CHIP_H / 2.0);
            chip.setBackgroundColor(Some(&chip_fill));
            root.addSublayer(&chip);
            name(&group, &format!("group:{li}"));
            root.addSublayer(&group);
            let c = line(count, 12.0, &fg2, (x0 + label_w + 6.0, y, count_w, h));
            name(&c, &format!("count:{li}"));
            root.addSublayer(&c);
            continue;
        }
        let Some(TabLine::Section { label, count }) = view.lines.get(li) else {
            continue;
        };
        let (x, y, w, h) = (b.x, b.y, b.w, b.h);
        let outline = polyline(&[&[(0.5, 4.5), (15.5, 4.5)]]);
        // SAFETY: 不带变换（空指针）向本路径加圆角矩形。
        unsafe {
            CGMutablePath::add_rounded_rect(
                Some(&outline),
                std::ptr::null(),
                CGRect::new(CGPoint::new(0.5, 0.5), CGSize::new(15.0, 13.0)),
                2.5,
                2.5,
            );
        }
        let glyph = shape_layer(
            CGRect::new(
                CGPoint::new(x + 12.0, y + (h - 14.0) / 2.0),
                CGSize::new(16.0, 14.0),
            ),
            &outline,
            1.2,
            &fg2,
        );
        root.addSublayer(&glyph);
        let label_x = x + 12.0 + 16.0 + 8.0;
        let count_w = if count.is_empty() {
            0.0
        } else {
            measure(count, 12.0).width.ceil()
        };
        let count_x = x + w - 12.0 - count_w;
        // 名称用中等字重，按画出的图层实测宽度，放不下时截到标签数之前留 20。
        let title = line(label, 13.0, &fg, (label_x, y, 0.0, h));
        // SAFETY: 读取系统字重常量。
        weighted(&title, 13.0, unsafe { NSFontWeightMedium });
        let label_w = title
            .preferredFrameSize()
            .width
            .ceil()
            .min(count_x - 20.0 - label_x)
            .max(0.0);
        let mut frame = title.frame();
        frame.size.width = label_w;
        title.setFrame(frame);
        name(&title, &format!("section:{li}"));
        root.addSublayer(&title);
        if !count.is_empty() {
            let c = line(count, 12.0, &fg2, (count_x, y, count_w, h));
            name(&c, &format!("count:{li}"));
            root.addSublayer(&c);
        }
        let (rx0, rx1) = (
            label_x + label_w + 10.0,
            if count.is_empty() {
                x + w - 12.0
            } else {
                count_x - 10.0
            },
        );
        if rx1 > rx0 {
            let hair = CALayer::new();
            hair.setFrame(CGRect::new(
                CGPoint::new(rx0, y + h / 2.0),
                CGSize::new(rx1 - rx0, 1.0 / scale),
            ));
            hair.setBackgroundColor(Some(&rule));
            root.addSublayer(&hair);
        }
    }

    // 组内竖线：宽 2，中心对准胶囊左端圆弧的切点（标题列右侧 2），画在标签行之下，选中框盖在它上面。
    let rail_fill = cg(Rgba { a: 0.45, ..t.fg2 });
    for &(start, top, bottom) in &l.rails {
        let rail = CALayer::new();
        rail.setFrame(CGRect::new(
            CGPoint::new(PADDING + title_col + 1.0, top),
            CGSize::new(2.0, bottom - top),
        ));
        rail.setCornerRadius(1.0);
        rail.setBackgroundColor(Some(&rail_fill));
        name(&rail, &format!("rail:{start}"));
        root.addSublayer(&rail);
    }

    for (i, (tile, b)) in model.tiles.iter().zip(&l.items).enumerate() {
        let Some(b) = b else { continue };
        let (w, h) = (b.frame.w, b.frame.h);
        let selected = i == model.selected;
        let row = CALayer::new();
        row.setFrame(cg_rect(b.frame));
        row.setCornerRadius(10.0);
        if selected {
            row.setBackgroundColor(Some(&ring_fill));
            row.setBorderWidth(2.0);
            row.setBorderColor(Some(&ring));
        }
        name(&row, &format!("tab:{i}"));
        let (number, active, indent) = info[i];
        if let Some(n) = number {
            let num = line(
                &n.to_string(),
                13.0,
                if selected { &ring } else { &fg2 },
                (12.0, 0.0, num_w, h),
            );
            // SAFETY: 对齐方式为系统常量。
            unsafe { num.setAlignmentMode(kCAAlignmentRight) };
            name(&num, &format!("number:{i}"));
            row.addSublayer(&num);
        }
        let mut text_right = w - 12.0;
        if active {
            let label_x = w - 12.0 - active_w;
            row.addSublayer(&line(active_text, 12.0, &fg2, (label_x, 0.0, active_w, h)));
            let check = shape_layer(
                CGRect::new(
                    CGPoint::new(label_x - 4.0 - 14.0, (h - 14.0) / 2.0),
                    CGSize::new(14.0, 14.0),
                ),
                &polyline(&[&[(2.5, 7.5), (5.5, 10.5), (11.5, 3.5)]]),
                1.5,
                &fg2,
            );
            name(&check, &format!("check:{i}"));
            row.addSublayer(&check);
            text_right = label_x - 4.0 - 14.0 - 12.0;
        }
        let title_x = title_col + if indent { GROUP_INDENT } else { 0.0 };
        let title_w = (text_right - title_x).max(0.0);
        let title = middle_ellipsis(&tile.title, title_w, |s| measure(s, 15.0).width);
        row.addSublayer(&line(&title, 15.0, &fg, (title_x, 0.0, title_w, h)));
        root.addSublayer(&row);
    }

    if let Some(b) = l.scroll_thumb {
        let thumb = CALayer::new();
        thumb.setFrame(cg_rect(b));
        thumb.setCornerRadius(b.w / 2.0);
        thumb.setBackgroundColor(Some(&cg(Rgba { a: 0.45, ..t.fg2 })));
        name(&thumb, "thumb");
        root.addSublayer(&thumb);
    }
    footer(&root, model, l.footer_y, l.width, &t, scale);
    CATransaction::commit();
}

/// 缩略图样式：面板、卡片与预览框的位置取排布。面板顶部为选中窗口的标题；卡片上方是预览框，
/// 下方一行只有选中项居中显示应用图标、应用名与角标，未选中项只在有状态时显示角标。
/// 预览框里是窗口截图，拿不到画面时为居中的大号应用图标（边长取预览宽高较小者的 0.6）。只为可见项建图层，
/// 可见且可截取的项交给 `thumbs::update`，按它给出的当前状态挂图。
fn layout_thumbs(
    o: &mut Overlay,
    model: &OverlayModel,
    l: &PanelLayout,
    icons: &[Option<Arc<Bitmap>>],
    mtm: MainThreadMarker,
) {
    let scale = place(o, model, l.width, (l.height, l.height), mtm);
    let t = overlay_theme(dark(mtm));
    let (fg, ring, ring_fill) = (cg(t.fg), cg(t.ring), cg(t.ring_fill));
    let badge_bg = cg(t.badge);
    let n = model.tiles.len();
    o.tiles = l
        .items
        .iter()
        .map(|b| b.as_ref().map(|b| cg_rect(b.frame)))
        .collect();
    o.preview_frames = l
        .items
        .iter()
        .map(|b| b.as_ref().and_then(|b| b.preview).map(cg_rect))
        .collect();
    o.slots = (0..n).map(|_| None).collect();
    o.kinds = vec![None; n];
    o.badges = vec![Vec::new(); n];
    let Some(root) = o.view.layer() else { return };
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    reset_root(&root, o.backdrop, &t, scale);
    root.addSublayer(&title_layer(&model.title, l.width, &fg, scale));
    let mut targets = Vec::new();
    for (i, (tile, b)) in model.tiles.iter().zip(&l.items).enumerate() {
        let Some((b, pv)) = b.as_ref().and_then(|b| b.preview.map(|pv| (b, pv))) else {
            continue;
        };
        let card = CALayer::new();
        card.setFrame(cg_rect(b.frame));
        card.setCornerRadius(20.0);
        if i == model.selected {
            card.setBackgroundColor(Some(&ring_fill));
            card.setBorderWidth(3.0);
            card.setBorderColor(Some(&ring));
        }
        let bm = icons.get(i).and_then(|b| b.as_deref());
        // 预览下方一行（卡片内坐标）：整组按自身宽度在卡片内居中；应用名放不下时末尾省略，图标与角标留在行内。
        let line_y = pv.y - b.frame.y + pv.h + CARD_HEAD_GAP;
        // 窗口数排在应用名之后、状态角标之前（间隔 6），底板按实测字宽。一行放不下时先省略应用名，
        // 名称剩余宽度不足 NAME_MIN_W 时连同名称间距一起收起，再把状态文字截断到剩余宽度；窗口数始终完整。
        let count = (tile.windows >= 2).then(|| tile.windows.to_string());
        let avail = b.frame.w - 2.0 * CARD_PAD;
        if i == model.selected {
            let name = text_layer(&tile.app_name, 13.0, &fg, CGRect::ZERO, scale);
            let count_w = count
                .as_deref()
                .map_or(0.0, |c| 6.0 + badge_width(c, true, scale));
            let lead = CARD_HEAD + count_w;
            let badge_w = tile.badge.map_or(0.0, |t| {
                (6.0 + badge_width(t, false, scale)).min((avail - lead).max(0.0))
            });
            let room = avail - lead - badge_w - 8.0;
            let (nw, name_gap) = if room < NAME_MIN_W {
                (0.0, 0.0)
            } else {
                (name.preferredFrameSize().width.ceil().min(room), 8.0)
            };
            let group = CARD_HEAD + name_gap + nw + count_w + badge_w;
            let x = (b.frame.w - group) / 2.0;
            let head_icon = icon_layer(
                bm,
                &tile.app_name,
                CGRect::new(CGPoint::new(x, line_y), CGSize::new(CARD_HEAD, CARD_HEAD)),
                14.0,
                &fg,
                scale,
            );
            dim(&head_icon, tile.dimmed);
            card.addSublayer(&head_icon);
            name.setFrame(CGRect::new(
                CGPoint::new(x + CARD_HEAD + name_gap, line_y + 6.0),
                CGSize::new(nw, LINE_H),
            ));
            card.addSublayer(&name);
            if let Some(c) = &count {
                let right = x + CARD_HEAD + name_gap + nw + count_w;
                let label = badge_layer(c, count_w - 6.0, right, line_y + 5.0, &badge_bg, scale);
                o.badges[i].push(offset(label.frame(), b.frame.x, b.frame.y));
                dim(&label, tile.dimmed);
                card.addSublayer(&label);
            }
            if let Some(badge) = tile.badge {
                let w = (badge_w - 6.0).max(0.0);
                let label = badge_layer(badge, w, x + group, line_y + 5.0, &badge_bg, scale);
                o.badges[i].insert(0, offset(label.frame(), b.frame.x, b.frame.y));
                dim(&label, tile.dimmed);
                card.addSublayer(&label);
            }
        } else {
            // 未选中卡：窗口数与状态角标并排居中。
            let cw = count
                .as_deref()
                .map_or(0.0, |c| badge_width(c, true, scale));
            let gap = if count.is_some() && tile.badge.is_some() {
                6.0
            } else {
                0.0
            };
            let bw = tile.badge.map_or(0.0, |t| {
                badge_width(t, false, scale).min((avail - cw - gap).max(0.0))
            });
            let x0 = (b.frame.w - (cw + gap + bw)) / 2.0;
            if let Some(c) = &count {
                let label = badge_layer(c, cw, x0 + cw, line_y + 5.0, &badge_bg, scale);
                o.badges[i].push(offset(label.frame(), b.frame.x, b.frame.y));
                dim(&label, tile.dimmed);
                card.addSublayer(&label);
            }
            if let Some(badge) = tile.badge {
                let label = badge_layer(
                    badge,
                    bw,
                    x0 + cw + gap + bw,
                    line_y + 5.0,
                    &badge_bg,
                    scale,
                );
                o.badges[i].insert(0, offset(label.frame(), b.frame.x, b.frame.y));
                dim(&label, tile.dimmed);
                card.addSublayer(&label);
            }
        }
        let frame = CGRect::new(
            CGPoint::new(pv.x - b.frame.x, pv.y - b.frame.y),
            CGSize::new(pv.w, pv.h),
        );
        let preview = CALayer::new();
        preview.setFrame(frame);
        preview.setCornerRadius(10.0);
        preview.setMasksToBounds(true);
        preview.setBackgroundColor(Some(&rgba(0.5, 0.5, 0.5, 0.12)));
        let side = pv.w.min(pv.h) * 0.6;
        let icon = icon_layer(
            bm,
            &tile.app_name,
            CGRect::new(
                CGPoint::new((pv.w - side) / 2.0, (pv.h - side) / 2.0),
                CGSize::new(side, side),
            ),
            side * 0.5,
            &fg,
            scale,
        );
        let image = CALayer::new();
        image.setFrame(CGRect::new(CGPoint::ZERO, CGSize::new(pv.w, pv.h)));
        // SAFETY: 填充方式为系统常量。
        unsafe { image.setContentsGravity(kCAGravityResizeAspect) };
        image.setHidden(true);
        dim(&icon, tile.dimmed);
        preview.addSublayer(&icon);
        preview.addSublayer(&image);
        card.addSublayer(&preview);
        root.addSublayer(&card);
        o.slots[i] = Some(Slot { image, icon });
        o.kinds[i] = Some(PreviewKind::Icon);
        if let Some(k) = tile.window {
            targets.push(Target {
                index: i,
                wid: k as u32,
                px: pixels(pv.w, pv.h, scale),
            });
        }
    }
    // 列表里全部可截取的窗口与它们当前的预览像素尺寸（含离屏的）：截图结果按它核对尺寸。
    let capturable: std::collections::HashMap<u32, thumbs::Px> = model
        .tiles
        .iter()
        .zip(&l.preview_w)
        .filter_map(|(t, &w)| t.window.map(|k| (k as u32, pixels(w, l.preview_h, scale))))
        .collect();
    for (i, img) in thumbs::update(&targets, &capturable) {
        show_slot(o, i, img.as_ref());
    }
    footer(&root, model, l.footer_y, l.width, &t, scale);
    CATransaction::commit();
}

/// 第 `i` 项的预览框改画截到的图（Some）或大号图标（None）。
fn show_slot(o: &mut Overlay, i: usize, img: Option<&thumbs::Image>) {
    let Some(Some(slot)) = o.slots.get(i) else {
        return;
    };
    match img {
        Some(img) => {
            // SAFETY: CGImage 与 id 免费桥接，CALayer.contents 接受 CGImage。
            unsafe {
                slot.image
                    .setContents(Some(&*(&**img as *const CGImage as *const AnyObject)))
            };
            slot.image.setHidden(false);
            slot.icon.setHidden(true);
        }
        None => {
            // SAFETY: contents 接受 nil，释放图层对图像的引用。
            unsafe { slot.image.setContents(None) };
            slot.image.setHidden(true);
            slot.icon.setHidden(false);
        }
    }
    if let Some(k) = o.kinds.get_mut(i) {
        *k = Some(if img.is_some() {
            PreviewKind::Thumbnail
        } else {
            PreviewKind::Icon
        });
    }
}

/// 截图状态机的异步结果：按项改画预览框。浮层已隐藏或已换样式时没有对应的预览框，什么也不做。必须在主线程调用。
pub(crate) fn set_previews(draw: &[(usize, Option<thumbs::Image>)]) {
    if draw.is_empty() {
        return;
    }
    OVERLAY.with_borrow_mut(|slot| {
        let Some(o) = slot.as_mut() else { return };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        for (i, img) in draw {
            show_slot(o, *i, img.as_ref());
        }
        CATransaction::commit();
    });
}

/// 应用图标样式：面板顶部为选中窗口的标题；按列数排图标格，每行下方留一行名字位，只有选中项在这里显示应用名；
/// 底部为 Q 提示或按键提示。屏幕放不下全部行时只画 `icons_view` 给出的这一页，其余项不画也不参与命中。
fn layout_icons(
    o: &mut Overlay,
    model: &OverlayModel,
    icons: &[Option<Arc<Bitmap>>],
    mtm: MainThreadMarker,
) {
    let n = model.tiles.len().max(1);
    let cols = model.columns.clamp(1, n);
    let (first_row, rows) = icons_view(model);
    let tiles_w = cols as f64 * TILE + (cols - 1) as f64 * GAP;
    let width = (tiles_w + 2.0 * PADDING).max(MIN_WIDTH);
    let has_footer = model.hint.is_some() || model.prompt.is_some();
    let height = icons_height(rows, has_footer);
    let scale = place(o, model, width, (height, icons_height(rows, true)), mtm);
    let t = overlay_theme(dark(mtm));
    let (fg, ring, ring_fill) = (cg(t.fg), cg(t.ring), cg(t.ring_fill));
    let badge_bg = cg(t.badge);
    let Some(root) = o.view.layer() else { return };
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    reset_root(&root, o.backdrop, &t, scale);
    root.addSublayer(&title_layer(&model.title, width, &fg, scale));
    let x0 = (width - tiles_w) / 2.0;
    o.tiles.clear();
    o.badges = vec![Vec::new(); model.tiles.len()];
    for (i, tile) in model.tiles.iter().enumerate() {
        let (col, row) = (i % cols, i / cols);
        if row < first_row || row >= first_row + rows {
            o.tiles.push(None);
            continue;
        }
        let rect = CGRect::new(
            CGPoint::new(x0 + col as f64 * (TILE + GAP), icons_row_y(row - first_row)),
            CGSize::new(TILE, TILE),
        );
        // 命中范围含下方的名字位：点应用名与点图标等效。
        o.tiles.push(Some(CGRect::new(
            rect.origin,
            CGSize::new(TILE, TILE + NAME_H),
        )));
        if i == model.selected {
            // 选中环贴着图标、单独成层，淡显只作用于格内的图标与角标。
            let selection = CALayer::new();
            selection.setFrame(CGRect::new(
                CGPoint::new(rect.origin.x + RING_INSET, rect.origin.y + RING_INSET),
                CGSize::new(TILE - 2.0 * RING_INSET, TILE - 2.0 * RING_INSET),
            ));
            selection.setCornerRadius(RING_RADIUS);
            selection.setBackgroundColor(Some(&ring_fill));
            selection.setBorderWidth(RING_WIDTH);
            selection.setBorderColor(Some(&ring));
            root.addSublayer(&selection);
            // 应用名只跟着选中项：在该格正下方的名字位里居中，最宽一格，超出末尾省略。
            root.addSublayer(&text_layer(
                &tile.app_name,
                13.0,
                &fg,
                CGRect::new(
                    CGPoint::new(rect.origin.x, rect.origin.y + TILE),
                    CGSize::new(TILE, NAME_H),
                ),
                scale,
            ));
        }
        let cell = CALayer::new();
        cell.setFrame(rect);
        if tile.dimmed {
            cell.setOpacity(0.5);
        }
        let inner = CGRect::new(
            CGPoint::new(ICON_INSET, ICON_INSET),
            CGSize::new(TILE - 2.0 * ICON_INSET, TILE - 2.0 * ICON_INSET),
        );
        cell.addSublayer(&icon_layer(
            icons.get(i).and_then(|b| b.as_deref()),
            &tile.app_name,
            inner,
            64.0,
            &fg,
            scale,
        ));
        // 状态在格内右下角、窗口数在右上角，与格子边各隔 ICON_BADGE_INSET，落在选中描边的圆角以内；
        // 状态最宽 ICON_BADGE_MAX_W，超出时文字尾部省略。
        if let Some(badge) = tile.badge {
            let w = badge_width(badge, false, scale).min(ICON_BADGE_MAX_W);
            let (right, top) = (TILE - ICON_BADGE_INSET, TILE - ICON_BADGE_INSET - BADGE_H);
            let label = badge_layer(badge, w, right, top, &badge_bg, scale);
            o.badges[i].push(offset(label.frame(), rect.origin.x, rect.origin.y));
            cell.addSublayer(&label);
        }
        if tile.windows >= 2 {
            let n = tile.windows.to_string();
            let w = badge_width(&n, true, scale);
            let label = badge_layer(
                &n,
                w,
                TILE - ICON_BADGE_INSET,
                ICON_BADGE_INSET,
                &badge_bg,
                scale,
            );
            o.badges[i].push(offset(label.frame(), rect.origin.x, rect.origin.y));
            cell.addSublayer(&label);
        }
        root.addSublayer(&cell);
    }
    let footer_y = icons_row_y(rows - 1) + TILE + NAME_H + FOOTER_GAP;
    footer(
        &root,
        model,
        has_footer.then_some(footer_y),
        width,
        &t,
        scale,
    );
    CATransaction::commit();
}

/// 预热：事件循环启动时建好面板，并以透明状态在屏外渲染一次示例内容（加载字体与图层渲染路径），
/// 使常驻程序启动后的第一次打开也满足首帧耗时。必须在主线程调用。
pub(crate) fn prewarm() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let sample = OverlayModel {
        lang: tabtile_core::i18n::Lang::Zh,
        tiles: vec![tabtile_core::switcher::Tile {
            app: String::new(),
            app_name: "预".into(),
            badge: Some("全屏"),
            dimmed: false,
            title: String::new(),
            window: None,
            aspect: tabtile_core::switcher::DEFAULT_ASPECT,
            other_desktop: false,
            windows: 1,
        }],
        selected: 0,
        columns: 1,
        title: "预热 Aa 😀".into(),
        hint: Some(tabtile_core::switcher::hint_text(
            false,
            tabtile_core::i18n::Lang::Zh,
        )),
        prompt: None,
        screen: Rect {
            x: -10000,
            y: -10000,
            w: 1000,
            h: 1000,
        },
        scale: 1.0,
        style: tabtile_core::switcher::Style::Icons,
        layout: None,
        capture: false,
        tabs: None,
        arrows: false,
        window_hint: None,
        top: None,
    };
    let solid = Bitmap {
        width: 4,
        height: 4,
        rgba: vec![255; 64],
    };
    OVERLAY.with_borrow_mut(|slot| {
        let o = slot.get_or_insert_with(|| create(mtm));
        o.panel.setAlphaValue(0.0);
        layout(o, &sample, &[Some(Arc::new(solid))], mtm);
        o.panel.orderFrontRegardless();
        CATransaction::flush();
        o.panel.orderOut(None);
        o.panel.setAlphaValue(1.0);
        if let Some(root) = o.view.layer() {
            // SAFETY: 清空根图层的子图层；sublayers 属性接受 nil。
            unsafe { root.setSublayers(None) };
        }
        o.tiles.clear();
        o.badges.clear();
    });
}

/// 隐藏浮层：移出屏幕、移除全局与本地鼠标监听、释放图层与位图。面板保留供下次显示。必须在主线程调用。
pub(crate) fn hide() {
    OVERLAY.with_borrow_mut(|slot| {
        let Some(o) = slot.as_mut() else { return };
        o.panel.orderOut(None);
        for m in [o.monitor.take(), o.local.take()].into_iter().flatten() {
            // SAFETY: m 为 addGlobalMonitor / addLocalMonitor 返回的监听对象。
            unsafe { NSEvent::removeMonitor(&m) };
        }
        if let Some(root) = o.view.layer() {
            // SAFETY: 清空根图层的子图层；sublayers 属性接受 nil。
            unsafe { root.setSublayers(None) };
        }
        o.tiles.clear();
        o.hover = None;
        o.moved = false;
        o.cursor_at_show = None;
        o.still_at = None;
        o.style = None;
        o.scroll_rem = 0.0;
        o.slots.clear();
        o.preview_frames.clear();
        o.kinds.clear();
        o.badges.clear();
    });
}

/// 测试与诊断用：最近一帧画出的部件名（各图层的 `name`，深度优先），如 `heading`、`position`、`section:{行}`、
/// `tab:{项}`、`check:{项}`、`number:{项}`、`count:{行}`、`thumb`、`arrows`、`prompt`、`hint`；浮层未显示时为空。
/// 必须在主线程调用。
pub fn overlay_parts() -> Vec<String> {
    fn walk(layer: &CALayer, out: &mut Vec<String>) {
        if let Some(name) = layer.name() {
            out.push(name.to_string());
        }
        // SAFETY: 只读子图层数组。
        if let Some(subs) = unsafe { layer.sublayers() } {
            for sub in &subs {
                walk(&sub, out);
            }
        }
    }
    OVERLAY.with_borrow(|slot| {
        let mut out = Vec::new();
        if let Some(root) = slot.as_ref().and_then(|o| o.view.layer()) {
            walk(&root, &mut out);
        }
        out
    })
}

/// 测试与诊断用：浮层第 `i` 项的全局位置（左上原点）；浮层未显示或该项不在可视区时为 None。
pub fn overlay_tile_frame(i: usize) -> Option<Rect> {
    OVERLAY.with_borrow(|slot| {
        let o = slot.as_ref()?;
        let r = o.tiles.get(i)?.as_ref()?;
        Some(Rect {
            x: (o.origin.0 + r.origin.x).round() as i32,
            y: (o.origin.1 + r.origin.y).round() as i32,
            w: r.size.width.round() as i32,
            h: r.size.height.round() as i32,
        })
    })
}

/// 测试与诊断用：浮层第 `i` 项当前画出的角标底板的全局位置（点，左上原点），先状态后窗口数；
/// 浮层未显示、该项不可见或没有角标时为空。
pub fn overlay_badge_frames(i: usize) -> Vec<Rect> {
    OVERLAY.with_borrow(|slot| {
        let Some(o) = slot.as_ref() else {
            return Vec::new();
        };
        o.badges.get(i).map_or_else(Vec::new, |frames| {
            frames
                .iter()
                .map(|r| Rect {
                    x: (o.origin.0 + r.origin.x).round() as i32,
                    y: (o.origin.1 + r.origin.y).round() as i32,
                    w: r.size.width.round() as i32,
                    h: r.size.height.round() as i32,
                })
                .collect()
        })
    })
}

/// 诊断：第 `i` 项可见且为新样式时当前显示的预览类型；标题列表样式恒为 `Icon`，应用图标样式为 None。
pub fn overlay_preview_kind(i: usize) -> Option<PreviewKind> {
    OVERLAY.with_borrow(|slot| slot.as_ref()?.kinds.get(i).copied().flatten())
}

/// 诊断：缩略图样式下第 `i` 项预览框的全局位置（点，左上原点）；不可见或非缩略图样式时为 None。
pub fn overlay_preview_frame(i: usize) -> Option<Rect> {
    OVERLAY.with_borrow(|slot| {
        let o = slot.as_ref()?;
        let r = o.preview_frames.get(i)?.as_ref()?;
        Some(Rect {
            x: (o.origin.0 + r.origin.x).round() as i32,
            y: (o.origin.1 + r.origin.y).round() as i32,
            w: r.size.width.round() as i32,
            h: r.size.height.round() as i32,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_by_version_and_reduce_transparency() {
        assert_eq!(backdrop(26, false), Backdrop::Glass);
        assert_eq!(backdrop(27, false), Backdrop::Glass);
        assert_eq!(backdrop(15, false), Backdrop::Blur);
        assert_eq!(backdrop(14, false), Backdrop::Blur);
        assert_eq!(backdrop(26, true), Backdrop::Solid);
        assert_eq!(backdrop(14, true), Backdrop::Solid);
    }
}
