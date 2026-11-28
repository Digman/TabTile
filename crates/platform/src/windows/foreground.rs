//! 前台窗口历史：托盘菜单的目标只从这里取。
//!
//! 点托盘图标时任务栏会先成为前台，所以记录“托盘之前”的前台窗口；桌面、开始菜单等非布局目标会清掉资格。

/// 托盘与本程序相关的窗口类：它们成为前台时不更新记录。
const TRAY_CLASSES: [&str; 5] = [
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "TabTileMain",
];

/// 最近一次（非托盘）前台窗口及其是否为布局目标。
#[derive(Debug, Default)]
pub struct ForegroundHistory {
    last: Option<(u64, bool)>,
}

impl ForegroundHistory {
    /// 新建空记录。
    pub fn new() -> Self {
        Self::default()
    }

    /// 前台窗口变化；托盘相关窗口类不更新记录。
    pub fn on_foreground(&mut self, key: u64, class: &str, is_target: bool) {
        if !TRAY_CLASSES.contains(&class) {
            self.last = Some((key, is_target));
        }
    }

    /// 菜单目标：最近前台是布局目标且 `alive` 确认仍存在时返回其 key。
    pub fn menu_target(&self, alive: impl Fn(u64) -> bool) -> Option<u64> {
        match self.last {
            Some((k, true)) if alive(k) => Some(k),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_target_after_desktop_is_none() {
        let mut h = ForegroundHistory::new();
        h.on_foreground(1, "Notepad", true);
        h.on_foreground(2, "Progman", false);
        h.on_foreground(3, "Shell_TrayWnd", false);
        assert_eq!(h.menu_target(|_| true), None);
    }

    #[test]
    fn tray_target_is_previous_window() {
        let mut h = ForegroundHistory::new();
        h.on_foreground(1, "Notepad", true);
        h.on_foreground(3, "Shell_TrayWnd", false);
        assert_eq!(h.menu_target(|_| true), Some(1));
        assert_eq!(h.menu_target(|_| false), None);
    }
}
