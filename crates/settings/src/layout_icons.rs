//! 布局快捷键页每个动作前的窗口落点小图（28×20，固定双色：屏框为中性灰，目标区域为强调色）。

use tabtile_core::action::Action;

/// 动作对应的小图 SVG（编进程序）；文件名即枚举名，见 `ui/images/manifest.md`。
pub fn layout_icon_svg(a: Action) -> &'static [u8] {
    use Action::*;
    match a {
        LeftHalf => include_bytes!("../ui/images/layout/LeftHalf.svg"),
        RightHalf => include_bytes!("../ui/images/layout/RightHalf.svg"),
        TopHalf => include_bytes!("../ui/images/layout/TopHalf.svg"),
        BottomHalf => include_bytes!("../ui/images/layout/BottomHalf.svg"),
        CenterHalf => include_bytes!("../ui/images/layout/CenterHalf.svg"),
        TopLeft => include_bytes!("../ui/images/layout/TopLeft.svg"),
        TopRight => include_bytes!("../ui/images/layout/TopRight.svg"),
        BottomLeft => include_bytes!("../ui/images/layout/BottomLeft.svg"),
        BottomRight => include_bytes!("../ui/images/layout/BottomRight.svg"),
        FirstThird => include_bytes!("../ui/images/layout/FirstThird.svg"),
        CenterThird => include_bytes!("../ui/images/layout/CenterThird.svg"),
        LastThird => include_bytes!("../ui/images/layout/LastThird.svg"),
        FirstTwoThirds => include_bytes!("../ui/images/layout/FirstTwoThirds.svg"),
        CenterTwoThirds => include_bytes!("../ui/images/layout/CenterTwoThirds.svg"),
        LastTwoThirds => include_bytes!("../ui/images/layout/LastTwoThirds.svg"),
        FirstFourth => include_bytes!("../ui/images/layout/FirstFourth.svg"),
        SecondFourth => include_bytes!("../ui/images/layout/SecondFourth.svg"),
        ThirdFourth => include_bytes!("../ui/images/layout/ThirdFourth.svg"),
        LastFourth => include_bytes!("../ui/images/layout/LastFourth.svg"),
        FirstThreeFourths => include_bytes!("../ui/images/layout/FirstThreeFourths.svg"),
        LastThreeFourths => include_bytes!("../ui/images/layout/LastThreeFourths.svg"),
        TopLeftSixth => include_bytes!("../ui/images/layout/TopLeftSixth.svg"),
        TopCenterSixth => include_bytes!("../ui/images/layout/TopCenterSixth.svg"),
        TopRightSixth => include_bytes!("../ui/images/layout/TopRightSixth.svg"),
        BottomLeftSixth => include_bytes!("../ui/images/layout/BottomLeftSixth.svg"),
        BottomCenterSixth => include_bytes!("../ui/images/layout/BottomCenterSixth.svg"),
        BottomRightSixth => include_bytes!("../ui/images/layout/BottomRightSixth.svg"),
        Maximize => include_bytes!("../ui/images/layout/Maximize.svg"),
        AlmostMaximize => include_bytes!("../ui/images/layout/AlmostMaximize.svg"),
        MaximizeHeight => include_bytes!("../ui/images/layout/MaximizeHeight.svg"),
        Center => include_bytes!("../ui/images/layout/Center.svg"),
        Restore => include_bytes!("../ui/images/layout/Restore.svg"),
        Larger => include_bytes!("../ui/images/layout/Larger.svg"),
        Smaller => include_bytes!("../ui/images/layout/Smaller.svg"),
        MoveLeft => include_bytes!("../ui/images/layout/MoveLeft.svg"),
        MoveRight => include_bytes!("../ui/images/layout/MoveRight.svg"),
        MoveUp => include_bytes!("../ui/images/layout/MoveUp.svg"),
        MoveDown => include_bytes!("../ui/images/layout/MoveDown.svg"),
        NextDisplay => include_bytes!("../ui/images/layout/NextDisplay.svg"),
        PreviousDisplay => include_bytes!("../ui/images/layout/PreviousDisplay.svg"),
    }
}

thread_local! {
    /// 40 张小图（每个布局动作一张；移到下一块/上一块显示器在显示器页，那两张不显示）只在进程内解析一次，
    /// 按 `Action::ALL` 的下标存放（`slint::Image` 只能在界面线程使用）；
    /// 每张都能解析由单元测试保证。
    static ICONS: Vec<slint::Image> = Action::ALL
        .iter()
        .map(|a| slint::Image::load_from_svg_data(layout_icon_svg(*a)).unwrap_or_default())
        .collect();
}

/// 动作的小图（共享已解析的图像，克隆只增加引用计数）。
pub fn layout_icon(a: Action) -> slint::Image {
    let i = Action::ALL
        .iter()
        .position(|x| *x == a)
        .expect("Action::ALL 含全部动作");
    ICONS.with(|icons| icons[i].clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_has_its_own_icon() {
        let set: std::collections::HashSet<&[u8]> =
            Action::ALL.iter().map(|a| layout_icon_svg(*a)).collect();
        assert_eq!(set.len(), 40);
    }

    /// 小图用固定双色：屏框与参考线为中性灰，目标区域为强调色，深浅色共用，不再依赖界面着色。
    #[test]
    fn layout_icons_use_fixed_palette() {
        for a in Action::ALL {
            let svg = std::str::from_utf8(layout_icon_svg(a)).unwrap();
            assert!(!svg.contains("\"#000\""), "{a:?}");
            assert!(svg.contains("#2F7CF6"), "{a:?}");
        }
    }

    #[test]
    fn icons_load_at_28_by_20() {
        for a in Action::ALL {
            let img = slint::Image::load_from_svg_data(layout_icon_svg(a)).expect("SVG 可解析");
            assert_eq!((img.size().width, img.size().height), (28, 20), "{a:?}");
        }
    }
}
