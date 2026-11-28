//! Windows 切换器列表的纯判定：哪些顶层窗口可切换、窗口属于哪个虚拟桌面。

/// 判断窗口是否可切换所需的属性。
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowFlags {
    pub visible: bool,
    /// 扩展样式含 `WS_EX_TOOLWINDOW`。
    pub tool: bool,
    /// 扩展样式含 `WS_EX_APPWINDOW`。
    pub app_window: bool,
    /// 有所有者且所有者可见。
    pub owner_visible: bool,
    /// 标题非空。
    pub titled: bool,
}

/// 按系统 Alt+Tab 的规则判断：可见、有标题；工具窗口只在同时带 `WS_EX_APPWINDOW` 时列出；被可见所有者拥有的窗口不列。
pub fn is_switchable(f: &WindowFlags) -> bool {
    f.visible && f.titled && (!f.tool || f.app_window) && !f.owner_visible
}

/// 窗口的桌面归属。`Hidden` 的窗口不列出（被应用自身隐藏，或在当前桌面却被系统隐藏，例如挂起的 UWP 窗口）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopClass {
    Current,
    Other,
    Unknown,
    Hidden,
}

/// DWM 的 cloak 原因位。
pub const CLOAKED_APP: u32 = 1;
pub const CLOAKED_SHELL: u32 = 2;
pub const CLOAKED_INHERITED: u32 = 4;

/// 由 `DWMWA_CLOAKED` 与 `IsWindowOnCurrentVirtualDesktop`（接口出错时为 None）判断桌面归属。
pub fn desktop_class(cloak: u32, on_current: Option<bool>) -> DesktopClass {
    if cloak & (CLOAKED_APP | CLOAKED_INHERITED) != 0 {
        return DesktopClass::Hidden;
    }
    match (cloak & CLOAKED_SHELL != 0, on_current) {
        (_, Some(false)) => DesktopClass::Other,
        (true, Some(true)) => DesktopClass::Hidden,
        (_, None) => DesktopClass::Unknown,
        (false, Some(true)) => DesktopClass::Current,
    }
}

/// 桌面归属对应的 `on_current_desktop`：Current 为 `Some(true)`，Other 为 `Some(false)`，其余为 None。
pub fn on_current_desktop(c: DesktopClass) -> Option<bool> {
    match c {
        DesktopClass::Current => Some(true),
        DesktopClass::Other => Some(false),
        DesktopClass::Unknown | DesktopClass::Hidden => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normal() -> WindowFlags {
        WindowFlags {
            visible: true,
            titled: true,
            ..Default::default()
        }
    }

    #[test]
    fn switchable_flags_table() {
        let cases = [
            (normal(), true),
            (
                WindowFlags {
                    visible: false,
                    ..normal()
                },
                false,
            ),
            (
                WindowFlags {
                    titled: false,
                    ..normal()
                },
                false,
            ),
            (
                WindowFlags {
                    tool: true,
                    ..normal()
                },
                false,
            ),
            (
                WindowFlags {
                    tool: true,
                    app_window: true,
                    ..normal()
                },
                true,
            ),
            (
                WindowFlags {
                    owner_visible: true,
                    ..normal()
                },
                false,
            ),
            (
                WindowFlags {
                    owner_visible: true,
                    app_window: true,
                    ..normal()
                },
                false,
            ),
        ];
        for (f, want) in cases {
            assert_eq!(is_switchable(&f), want, "{f:?}");
        }
    }

    #[test]
    fn desktop_class_rules() {
        use DesktopClass::*;
        let cases = [
            (CLOAKED_APP, Some(true), Hidden),
            (CLOAKED_APP, Some(false), Hidden),
            (CLOAKED_INHERITED, None, Hidden),
            (CLOAKED_SHELL, Some(false), Other),
            (CLOAKED_SHELL, Some(true), Hidden),
            (CLOAKED_SHELL, None, Unknown),
            (0, Some(false), Other),
            (0, None, Unknown),
            (0, Some(true), Current),
        ];
        for (cloak, on, want) in cases {
            assert_eq!(desktop_class(cloak, on), want, "cloak={cloak} on={on:?}");
        }
        assert_eq!(on_current_desktop(Current), Some(true));
        assert_eq!(on_current_desktop(Other), Some(false));
        assert_eq!(on_current_desktop(Unknown), None);
    }
}
