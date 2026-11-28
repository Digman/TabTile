//! 窗口分类与不可见边框补偿（纯函数）。

use crate::Rect;

/// 不作为布局目标的窗口类：桌面、任务栏、菜单、开始菜单等系统界面。
const SHELL_CLASSES: [&str; 6] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "#32768",
    "Windows.UI.Core.CoreWindow",
];

/// 前台窗口能否作为布局目标：不是系统界面、不属于本进程、可见且未最小化。
pub fn is_layout_target(class: &str, own_process: bool, visible: bool, iconic: bool) -> bool {
    !SHELL_CLASSES.contains(&class) && !own_process && visible && !iconic
}

/// 由目标可见外框算出 `SetWindowPos` 要用的窗口矩形：补上窗口矩形与可见外框（DWM）之间的不可见边框。
pub fn compensate(target: Rect, window_rect: Rect, frame_bounds: Rect) -> Rect {
    let left = frame_bounds.x - window_rect.x;
    let top = frame_bounds.y - window_rect.y;
    let right = window_rect.right() - frame_bounds.right();
    let bottom = window_rect.bottom() - frame_bounds.bottom();
    Rect {
        x: target.x - left,
        y: target.y - top,
        w: target.w + left + right,
        h: target.h + top + bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rect;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn skips_shell_windows() {
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "#32768",
            "Windows.UI.Core.CoreWindow",
        ] {
            assert!(!is_layout_target(class, false, true, false), "{class}");
        }
        assert!(!is_layout_target("Notepad", true, true, false));
        assert!(!is_layout_target("Notepad", false, false, false));
        assert!(!is_layout_target("Notepad", false, true, true));
        assert!(is_layout_target("Notepad", false, true, false));
    }

    #[test]
    fn win11_invisible_borders() {
        // 窗口矩形 (100,100)-(900,700)，可见外框左右下各少 7px；目标 (0,0)-(960,1040)
        let got = compensate(
            r(0, 0, 960, 1040),
            r(100, 100, 800, 600),
            r(107, 100, 786, 593),
        );
        assert_eq!(got, r(-7, 0, 974, 1047));
    }

    #[test]
    fn no_borders_is_identity() {
        let window = r(100, 100, 800, 600);
        assert_eq!(
            compensate(r(0, 0, 960, 1040), window, window),
            r(0, 0, 960, 1040)
        );
    }
}
