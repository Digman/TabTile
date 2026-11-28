//! 布局动作清单与分类、中文名称。

use crate::i18n;

use serde::{Deserialize, Serialize};

/// 一个布局动作。serde 名为 snake_case，用作配置文件 `bindings` 的键。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    LeftHalf,
    RightHalf,
    TopHalf,
    BottomHalf,
    CenterHalf,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    FirstThird,
    CenterThird,
    LastThird,
    FirstTwoThirds,
    CenterTwoThirds,
    LastTwoThirds,
    FirstFourth,
    SecondFourth,
    ThirdFourth,
    LastFourth,
    FirstThreeFourths,
    LastThreeFourths,
    TopLeftSixth,
    TopCenterSixth,
    TopRightSixth,
    BottomLeftSixth,
    BottomCenterSixth,
    BottomRightSixth,
    Maximize,
    AlmostMaximize,
    MaximizeHeight,
    Center,
    Restore,
    Larger,
    Smaller,
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    NextDisplay,
    PreviousDisplay,
}

/// 菜单中的动作分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Halves,
    Corners,
    Thirds,
    Fourths,
    Sixths,
    Maximize,
    CenterRestore,
    Size,
    Edges,
    Displays,
}

/// 要执行的命令：内置动作、配置中第 i 个自定义尺寸，或“移到第 i 块显示器”（i 为 0 基，按 `sort_displays` 的顺序）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Command {
    Action(Action),
    Custom(usize),
    Display(usize),
}

impl Action {
    /// 全部动作，按菜单与默认注册顺序排列。
    pub const ALL: [Action; 40] = {
        use Action::*;
        [
            LeftHalf,
            RightHalf,
            TopHalf,
            BottomHalf,
            CenterHalf,
            TopLeft,
            TopRight,
            BottomLeft,
            BottomRight,
            FirstThird,
            CenterThird,
            LastThird,
            FirstTwoThirds,
            CenterTwoThirds,
            LastTwoThirds,
            FirstFourth,
            SecondFourth,
            ThirdFourth,
            LastFourth,
            FirstThreeFourths,
            LastThreeFourths,
            TopLeftSixth,
            TopCenterSixth,
            TopRightSixth,
            BottomLeftSixth,
            BottomCenterSixth,
            BottomRightSixth,
            Maximize,
            AlmostMaximize,
            MaximizeHeight,
            Center,
            Restore,
            Larger,
            Smaller,
            MoveLeft,
            MoveRight,
            MoveUp,
            MoveDown,
            NextDisplay,
            PreviousDisplay,
        ]
    };

    /// 动作所属分类。
    pub fn category(self) -> Category {
        use Action::*;
        match self {
            LeftHalf | RightHalf | TopHalf | BottomHalf | CenterHalf => Category::Halves,
            TopLeft | TopRight | BottomLeft | BottomRight => Category::Corners,
            FirstThird | CenterThird | LastThird | FirstTwoThirds | CenterTwoThirds
            | LastTwoThirds => Category::Thirds,
            FirstFourth | SecondFourth | ThirdFourth | LastFourth | FirstThreeFourths
            | LastThreeFourths => Category::Fourths,
            TopLeftSixth | TopCenterSixth | TopRightSixth | BottomLeftSixth | BottomCenterSixth
            | BottomRightSixth => Category::Sixths,
            Maximize | AlmostMaximize | MaximizeHeight => Category::Maximize,
            Center | Restore => Category::CenterRestore,
            Larger | Smaller => Category::Size,
            MoveLeft | MoveRight | MoveUp | MoveDown => Category::Edges,
            NextDisplay | PreviousDisplay => Category::Displays,
        }
    }

    /// 返回动作在指定界面语言中的名称。
    pub fn label(self, lang: i18n::Lang) -> &'static str {
        use Action::*;
        match self {
            LeftHalf => i18n::ACTION_LEFT_HALF.text(lang),
            RightHalf => i18n::ACTION_RIGHT_HALF.text(lang),
            TopHalf => i18n::ACTION_TOP_HALF.text(lang),
            BottomHalf => i18n::ACTION_BOTTOM_HALF.text(lang),
            CenterHalf => i18n::ACTION_CENTER_HALF.text(lang),
            TopLeft => i18n::ACTION_TOP_LEFT.text(lang),
            TopRight => i18n::ACTION_TOP_RIGHT.text(lang),
            BottomLeft => i18n::ACTION_BOTTOM_LEFT.text(lang),
            BottomRight => i18n::ACTION_BOTTOM_RIGHT.text(lang),
            FirstThird => i18n::ACTION_FIRST_THIRD.text(lang),
            CenterThird => i18n::ACTION_CENTER_THIRD.text(lang),
            LastThird => i18n::ACTION_LAST_THIRD.text(lang),
            FirstTwoThirds => i18n::ACTION_FIRST_TWO_THIRDS.text(lang),
            CenterTwoThirds => i18n::ACTION_CENTER_TWO_THIRDS.text(lang),
            LastTwoThirds => i18n::ACTION_LAST_TWO_THIRDS.text(lang),
            FirstFourth => i18n::ACTION_FIRST_FOURTH.text(lang),
            SecondFourth => i18n::ACTION_SECOND_FOURTH.text(lang),
            ThirdFourth => i18n::ACTION_THIRD_FOURTH.text(lang),
            LastFourth => i18n::ACTION_LAST_FOURTH.text(lang),
            FirstThreeFourths => i18n::ACTION_FIRST_THREE_FOURTHS.text(lang),
            LastThreeFourths => i18n::ACTION_LAST_THREE_FOURTHS.text(lang),
            TopLeftSixth => i18n::ACTION_TOP_LEFT_SIXTH.text(lang),
            TopCenterSixth => i18n::ACTION_TOP_CENTER_SIXTH.text(lang),
            TopRightSixth => i18n::ACTION_TOP_RIGHT_SIXTH.text(lang),
            BottomLeftSixth => i18n::ACTION_BOTTOM_LEFT_SIXTH.text(lang),
            BottomCenterSixth => i18n::ACTION_BOTTOM_CENTER_SIXTH.text(lang),
            BottomRightSixth => i18n::ACTION_BOTTOM_RIGHT_SIXTH.text(lang),
            Maximize => i18n::ACTION_MAXIMIZE.text(lang),
            AlmostMaximize => i18n::ACTION_ALMOST_MAXIMIZE.text(lang),
            MaximizeHeight => i18n::ACTION_MAXIMIZE_HEIGHT.text(lang),
            Center => i18n::ACTION_CENTER.text(lang),
            Restore => i18n::ACTION_RESTORE.text(lang),
            Larger => i18n::ACTION_LARGER.text(lang),
            Smaller => i18n::ACTION_SMALLER.text(lang),
            MoveLeft => i18n::ACTION_MOVE_LEFT.text(lang),
            MoveRight => i18n::ACTION_MOVE_RIGHT.text(lang),
            MoveUp => i18n::ACTION_MOVE_UP.text(lang),
            MoveDown => i18n::ACTION_MOVE_DOWN.text(lang),
            NextDisplay => i18n::ACTION_NEXT_DISPLAY.text(lang),
            PreviousDisplay => i18n::ACTION_PREVIOUS_DISPLAY.text(lang),
        }
    }
}

impl Category {
    /// 返回指定界面语言的子菜单标题。
    pub fn label(self, lang: i18n::Lang) -> &'static str {
        match self {
            Category::Halves => i18n::CATEGORY_HALVES.text(lang),
            Category::Corners => i18n::CATEGORY_CORNERS.text(lang),
            Category::Thirds => i18n::CATEGORY_THIRDS.text(lang),
            Category::Fourths => i18n::CATEGORY_FOURTHS.text(lang),
            Category::Sixths => i18n::CATEGORY_SIXTHS.text(lang),
            Category::Maximize => i18n::CATEGORY_MAXIMIZE.text(lang),
            Category::CenterRestore => i18n::CATEGORY_CENTER_RESTORE.text(lang),
            Category::Size => i18n::CATEGORY_SIZE.text(lang),
            Category::Edges => i18n::CATEGORY_EDGES.text(lang),
            Category::Displays => i18n::CATEGORY_DISPLAYS.text(lang),
        }
    }
}
