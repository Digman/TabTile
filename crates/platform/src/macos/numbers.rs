//! macOS 屏幕编号角标：设置窗口停在“显示器”页时，在每块屏可用区域的左上角显示大号编号。
//!
//! 每块屏一个无边框、不激活、鼠标穿透的 NSPanel（层级在普通窗口之上、低于弹出菜单与切换器浮层，所有桌面可见），
//! 内容为深色圆角底上的白色粗体数字。面板建好后保留复用，隐藏时只移出屏幕。

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSFont, NSFontWeightBold, NSPanel, NSScreen, NSStatusWindowLevel,
    NSView, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CFType, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGColor;
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CALayer, CATextLayer, kCAAlignmentCenter};

use crate::{Display, Rect};

/// 角标边长（点）。
const SIZE: f64 = 96.0;
/// 角标距可用区域左上角的内缩（点）。
const INSET: f64 = 24.0;
/// 数字字号（点）与其行高（CATextLayer 从图层顶边排字，行高等于图层高时数字垂直居中）。
const FONT: f64 = 60.0;
const LINE: f64 = 72.0;

thread_local! {
    /// 已创建的角标面板（主线程）；多于当前显示器数的移出屏幕备用。
    static PANELS: RefCell<Vec<Retained<NSPanel>>> = const { RefCell::new(Vec::new()) };
}

/// 显示或更新角标：`displays` 的第 i 块（可用区域为左上原点的全局坐标，点）显示 i + 1。必须在主线程调用。
pub(crate) fn show(displays: &[Display]) {
    let Some(mtm) = MainThreadMarker::new() else {
        log::error!("show_display_numbers() 必须在主线程调用");
        return;
    };
    let screens = NSScreen::screens(mtm);
    let primary_h = screens.iter().next().map_or(0.0, |s| s.frame().size.height);
    // 文字图层的倍率取角标所在屏，找不到时取 2。
    let scale_at = |x: f64, y: f64| {
        screens
            .iter()
            .find(|s| {
                let f = s.frame();
                let top = primary_h - f.origin.y - f.size.height;
                x >= f.origin.x
                    && x < f.origin.x + f.size.width
                    && y >= top
                    && y < top + f.size.height
            })
            .map_or(2.0, |s| s.backingScaleFactor())
    };
    PANELS.with_borrow_mut(|panels| {
        while panels.len() < displays.len() {
            panels.push(create(mtm));
        }
        for (i, panel) in panels.iter().enumerate() {
            let Some(work) = displays.get(i).map(|d| d.work) else {
                panel.orderOut(None);
                continue;
            };
            let (left, top) = (f64::from(work.x) + INSET, f64::from(work.y) + INSET);
            panel.setFrame_display(
                NSRect::new(
                    NSPoint::new(left, primary_h - top - SIZE),
                    NSSize::new(SIZE, SIZE),
                ),
                false,
            );
            draw(panel, i + 1, scale_at(left, top));
            panel.orderFrontRegardless();
        }
    });
}

/// 隐藏全部角标。
pub(crate) fn hide() {
    PANELS.with_borrow(|panels| {
        for panel in panels {
            panel.orderOut(None);
        }
    });
}

/// 创建一个角标面板（透明、无阴影、不激活、鼠标穿透、所有桌面可见、不进窗口循环）。
fn create(mtm: MainThreadMarker) -> Retained<NSPanel> {
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIZE, SIZE));
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        rect,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    panel.setLevel(NSStatusWindowLevel);
    panel.setOpaque(false);
    panel.setHasShadow(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHidesOnDeactivate(false);
    panel.setIgnoresMouseEvents(true);
    // SAFETY: 面板由 PANELS 持有，关闭时不释放。
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    let view = NSView::initWithFrame(NSView::alloc(mtm), rect);
    view.setWantsLayer(true);
    panel.setContentView(Some(&view));
    panel
}

/// 重画面板内容：深色圆角底上居中的白色粗体编号。
fn draw(panel: &NSPanel, number: usize, scale: CGFloat) {
    let Some(root) = panel.contentView().and_then(|v| v.layer()) else {
        return;
    };
    // SAFETY: 清空本面板根图层的子图层；传 None 不涉及数组元素类型。
    unsafe { root.setSublayers(None) };
    let plate = CALayer::new();
    plate.setFrame(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(SIZE, SIZE)));
    plate.setBackgroundColor(Some(&CGColor::new_srgb(0.1, 0.1, 0.12, 0.78)));
    plate.setCornerRadius(20.0);
    let text = CATextLayer::new();
    let font = NSFont::systemFontOfSize_weight(FONT, unsafe { NSFontWeightBold });
    // SAFETY: string 接受 NSString；NSFont 与 CTFont 免费桥接，font 属性接受 CTFont；对齐方式为系统常量。
    unsafe {
        text.setString(Some(&NSString::from_str(&number.to_string())));
        text.setFont(Some(&*Retained::as_ptr(&font).cast::<CFType>()));
        text.setAlignmentMode(kCAAlignmentCenter);
    }
    text.setFontSize(FONT);
    text.setForegroundColor(Some(&CGColor::new_srgb(1.0, 1.0, 1.0, 1.0)));
    text.setContentsScale(scale);
    text.setFrame(CGRect::new(
        CGPoint::new(0.0, (SIZE - LINE) / 2.0),
        CGSize::new(SIZE, LINE),
    ));
    plate.addSublayer(&text);
    root.addSublayer(&plate);
}

/// 测试与诊断用：当前可见角标的实际位置（左上原点的全局坐标，点）；不在主线程时为空。
pub fn display_number_frames() -> Vec<Rect> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Vec::new();
    };
    let primary_h = NSScreen::screens(mtm)
        .iter()
        .next()
        .map_or(0.0, |s| s.frame().size.height);
    PANELS.with_borrow(|panels| {
        panels
            .iter()
            .filter(|p| p.isVisible())
            .map(|p| {
                let f = p.frame();
                Rect {
                    x: f.origin.x.round() as i32,
                    y: (primary_h - f.origin.y - f.size.height).round() as i32,
                    w: f.size.width.round() as i32,
                    h: f.size.height.round() as i32,
                }
            })
            .collect()
    })
}
