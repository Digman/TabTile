//! 自定义尺寸的数据类型（计算见 `layout`，配置读写见 `config`）。

use crate::shortcut::Shortcut;

/// 一条自定义尺寸。宽高 `≤ 1` 表示占可用区域的比例，`> 1` 表示逻辑单位，`None` 表示保持当前值。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomSize {
    pub name: String,
    pub shortcut: Option<Shortcut>,
    pub position: Position,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub display: TargetDisplay,
}

/// 自定义尺寸在目标可用区域中的位置；`Origin` 为相对可用区域左上角的逻辑单位偏移。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Position {
    #[default]
    Center,
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Origin {
        x: f64,
        y: f64,
    },
}

/// 自定义尺寸的目标显示器。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TargetDisplay {
    #[default]
    Same,
    Next,
    Previous,
    Index(usize),
}
