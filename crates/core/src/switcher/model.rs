//! 切换器的数据模型：平台给出的窗口快照，以及过滤排序后交给会话的列表项。

use crate::repeat::WindowKey;

/// 应用标识：macOS 为 bundle id（没有时为 `pid:<pid>`），Windows 为 exe 完整路径的小写形式。
pub type AppId = String;

/// 快照里的一个可切换窗口。
#[derive(Clone, Debug, PartialEq)]
pub struct WindowRecord {
    pub key: WindowKey,
    pub pid: u32,
    pub app: AppId,
    pub app_name: String,
    /// 取图标用的路径：macOS 为 bundle 路径，Windows 为 exe 路径。
    pub icon_path: String,
    pub title: String,
    pub minimized: bool,
    pub fullscreen: bool,
    pub app_hidden: bool,
    /// 是否在当前桌面；None 表示未知。
    pub on_current_desktop: Option<bool>,
    /// 窗口所在显示器的下标；None 表示未知。
    pub display: Option<usize>,
    /// 窗口外框宽高，只用于缩略图的宽高比：macOS 为点，Windows 为物理像素（最小化时为还原后的窗口矩形）；取不到为 (0, 0)。
    pub size: (i32, i32),
}

/// 没有可切换窗口的应用（只在 macOS 上出现），每个进程一项。
#[derive(Clone, Debug, PartialEq)]
pub struct AppRecord {
    pub pid: u32,
    pub app: AppId,
    pub app_name: String,
    pub icon_path: String,
}

/// 一次快照。`windows` 按前后顺序（最前的在前）；`focused_window` 为取快照时的前台窗口（不在 `windows` 里时为 None）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub windows: Vec<WindowRecord>,
    pub windowless_apps: Vec<AppRecord>,
    pub frontmost_app: Option<AppId>,
    pub focused_window: Option<WindowKey>,
}

/// 列表项的标识：窗口按窗口号，无窗口应用按进程号。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ItemId {
    Window(WindowKey),
    App(u32),
}

/// 列表项的角标；同时满足多个时只显示优先级最高的一个。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    Fullscreen,
    Minimized,
    Hidden,
    OtherDesktop,
}

/// 交给会话的列表项。
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: ItemId,
    pub app: AppId,
    pub app_name: String,
    pub icon_path: String,
    /// 窗口标题；无窗口应用为空。
    pub title: String,
    pub badge: Option<Badge>,
    pub windowless: bool,
    /// 窗口外框宽高（见 `WindowRecord::size`）；无窗口应用为 None。
    pub size: Option<(i32, i32)>,
    /// 能否取缩略图：有窗口、未最小化、所属应用未隐藏。
    pub capturable: bool,
    /// 窗口在其他桌面上（按桌面归属，与角标的优先级无关）。
    pub other_desktop: bool,
    /// 这一项代表的窗口数：普通窗口项 1，合并项为该应用参与合并的窗口数，无窗口应用 0。
    pub windows: usize,
    /// 这一项代表整个应用（本套开启合并时、应用标识非空的窗口项）；会话刷新时按应用认同一项。
    pub by_app: bool,
    /// 切换到这一项后要排在它之后的同应用窗口，按快照前后顺序；不合并时为空。
    pub raise_also: Vec<WindowKey>,
}
