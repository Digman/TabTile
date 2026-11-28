//! 连按计数：同一窗口、同一命令、窗口仍停在上次结果时，计数加一。
//!
//! 计数归零的时机：窗口被手动移动或缩放（当前矩形与上次结果不同）、执行了其他命令、
//! 焦点换到其他窗口（`focus_changed`），或调用方在不动作、“恢复”之后 `clear`。

use crate::action::Command;
use crate::geometry::Rect;

/// 窗口的稳定标识：macOS 为窗口号，Windows 为 HWND 的值。
pub type WindowKey = u64;

/// 上一次执行的记录。
#[derive(Clone, Copy, Debug)]
struct LastRun {
    window: WindowKey,
    cmd: Command,
    result: Rect,
    step: u32,
}

/// 连按计数器。
#[derive(Debug, Default)]
pub struct RepeatTracker {
    last: Option<LastRun>,
}

impl RepeatTracker {
    /// 新建空的计数器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 本次执行的连按次数：窗口、命令相同且 `current` 等于上次结果时为上次次数加一，否则为 0。
    pub fn step(&self, window: WindowKey, cmd: Command, current: Rect) -> u32 {
        match self.last {
            Some(l) if l.window == window && l.cmd == cmd && l.result == current => l.step + 1,
            _ => 0,
        }
    }

    /// 记录一次执行结果（`result` 为回读得到的窗口矩形）。
    pub fn record(&mut self, window: WindowKey, cmd: Command, result: Rect, step: u32) {
        self.last = Some(LastRun {
            window,
            cmd,
            result,
            step,
        });
    }

    /// 焦点窗口变化：新焦点不是上次执行的窗口时清空记录，因此程序自身操作引起的焦点事件不影响计数。
    pub fn focus_changed(&mut self, focused: Option<WindowKey>) {
        if self.last.is_some_and(|l| Some(l.window) != focused) {
            self.last = None;
        }
    }

    /// 清空记录。
    pub fn clear(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Action, Command};
    use crate::geometry::Rect;

    const R: Rect = Rect {
        x: 0,
        y: 0,
        w: 853,
        h: 1000,
    };
    const LEFT: Command = Command::Action(Action::LeftHalf);

    #[test]
    fn tracker_counts_same_window_action_rect() {
        let mut t = RepeatTracker::new();
        t.record(1, LEFT, R, 0);
        assert_eq!(t.step(1, LEFT, R), 1);
        assert_eq!(t.step(1, LEFT, Rect { x: 5, ..R }), 0);
        assert_eq!(t.step(1, Command::Action(Action::RightHalf), R), 0);
        assert_eq!(t.step(2, LEFT, R), 0);
    }

    #[test]
    fn focus_change_resets() {
        let mut t = RepeatTracker::new();
        t.record(1, LEFT, R, 0);
        t.focus_changed(Some(2));
        t.focus_changed(Some(1));
        assert_eq!(t.step(1, LEFT, R), 0);
    }

    #[test]
    fn focus_on_same_window_keeps_count() {
        let mut t = RepeatTracker::new();
        t.record(1, LEFT, R, 0);
        t.focus_changed(Some(1));
        assert_eq!(t.step(1, LEFT, R), 1);
    }

    #[test]
    fn clear_resets() {
        let mut t = RepeatTracker::new();
        t.record(1, LEFT, R, 0);
        t.clear();
        assert_eq!(t.step(1, LEFT, R), 0);
    }
}
