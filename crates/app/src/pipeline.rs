//! 动作流水线：读取窗口与显示器、规范化窗口状态、计算并写入目标矩形、维护恢复记录与连按计数。

use tabtile_core::action::Command;
use tabtile_core::config::Config;
use tabtile_core::geometry::display_for;
use tabtile_core::layout::{LayoutInput, Outcome, compute, fit_min_size, place_unresizable};
use tabtile_core::repeat::RepeatTracker;
use tabtile_core::restore::{RestoreMemory, Saved};
use tabtile_platform::{Display, PlatformError, Rect, WindowInfo};

/// 流水线需要的窗口操作；测试中用替身记录调用序列。
pub trait WindowOps {
    type W: Clone;
    /// 读取窗口当前状态。
    fn info(&self, w: &Self::W) -> Result<WindowInfo, PlatformError>;
    /// 当前显示器列表（已排序）。
    fn displays(&self) -> Vec<Display>;
    /// 设置窗口外框，返回回读稳定后的实际外框。
    fn set_frame(&self, w: &Self::W, r: Rect) -> Result<Rect, PlatformError>;
    /// 退出全屏；无法处理时返回 `Unsupported`。
    fn exit_fullscreen(&self, w: &Self::W) -> Result<(), PlatformError>;
    /// 最大化或还原（macOS 上为空操作）。
    fn set_maximized(&self, w: &Self::W, on: bool) -> Result<(), PlatformError>;
}

/// 转调平台函数的真实窗口操作。
pub struct RealOps;

impl WindowOps for RealOps {
    type W = tabtile_platform::Window;

    fn info(&self, w: &Self::W) -> Result<WindowInfo, PlatformError> {
        tabtile_platform::window_info(w)
    }

    fn displays(&self) -> Vec<Display> {
        tabtile_platform::displays()
    }

    fn set_frame(&self, w: &Self::W, r: Rect) -> Result<Rect, PlatformError> {
        tabtile_platform::set_frame(w, r)
    }

    fn exit_fullscreen(&self, w: &Self::W) -> Result<(), PlatformError> {
        tabtile_platform::exit_fullscreen(w)
    }

    fn set_maximized(&self, w: &Self::W, on: bool) -> Result<(), PlatformError> {
        tabtile_platform::set_maximized(w, on)
    }
}

/// 跨动作保留的状态：连按计数与恢复记录。
#[derive(Default)]
pub struct Session {
    pub repeat: RepeatTracker,
    pub restore: RestoreMemory,
}

impl Session {
    /// 新建空状态。
    pub fn new() -> Self {
        Self::default()
    }
}

/// 一次动作的结果类别。规范化窗口状态（退出全屏、还原最大化）之前就能判定不动作的，记为 `NoOp`，不写窗口也不写恢复记录；
/// 规范化之后才得出不动作的，记为 `Normalized`：窗口保留规范化后的状态并写恢复记录，算一次有效动作。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ApplyOutcome {
    Moved,
    Restored,
    NoOp,
    Normalized,
}

/// 一次动作的报告：执行前外框、目标矩形与回读外框（没有写入时为 `None`）。
#[derive(Debug)]
pub struct ApplyReport {
    pub outcome: ApplyOutcome,
    pub before: Rect,
    pub target: Option<Rect>,
    pub after: Option<Rect>,
}

/// 对窗口 `w` 执行命令 `cmd`。
///
/// 步骤固定：读取 → 无副作用预判 → 规范化（退出全屏、还原最大化）→ 按规范化后的状态重算 → 写入。
/// 规范化之前判定为不动作时不写窗口；规范化之后才判定不动作时返回 `Normalized` 并写恢复记录。
///
/// # Errors
/// 平台读写失败时原样返回；`exit_fullscreen` 返回 `Unsupported` 时尚未写过窗口。
/// 恢复后回读外框与记录相差超过 1 个单位时返回 `Os`，恢复记录保留。
pub fn apply<O: WindowOps>(
    ops: &O,
    w: &O::W,
    cmd: Command,
    cfg: &Config,
    s: &mut Session,
) -> Result<ApplyReport, PlatformError> {
    let mut info = ops.info(w)?;
    let before = info.frame;
    let report = |outcome, target, after| ApplyReport {
        outcome,
        before,
        target,
        after,
    };
    let mut displays = ops.displays();
    let layout = |info: &WindowInfo, displays: &[Display], s: &Session| -> Outcome {
        let Some(current) = display_for(&info.frame, displays) else {
            return Outcome::NoOp;
        };
        compute(&LayoutInput {
            command: cmd,
            step: s.repeat.step(info.key, cmd, info.frame),
            window: info.frame,
            displays,
            current,
            settings: &cfg.layout,
            custom: &cfg.custom_sizes,
        })
    };

    let key = info.key;
    let saved = s.restore.get(key);
    let mut outcome = layout(&info, &displays, s);
    if outcome == Outcome::NoOp || (outcome == Outcome::Restore && saved.is_none()) {
        s.repeat.clear();
        return Ok(report(ApplyOutcome::NoOp, None, None));
    }

    let mut normalized = false;
    let mut was_max = false;
    if info.fullscreen {
        ops.exit_fullscreen(w)?;
        info = ops.info(w)?;
        normalized = true;
    }
    if info.maximized {
        ops.set_maximized(w, false)?;
        info = ops.info(w)?;
        normalized = true;
        was_max = true;
    }
    if normalized {
        // 还原后窗口可能落到另一块显示器，按新的外框重新选择显示器并重算
        displays = ops.displays();
        if outcome != Outcome::Restore {
            outcome = layout(&info, &displays, s);
        }
    }

    match outcome {
        Outcome::Restore => {
            s.repeat.clear();
            let saved = saved.expect("预判已确认存在恢复记录");
            let after = ops.set_frame(w, saved.rect)?;
            // 回读外框与记录相差超过 1 个单位（例如应用拒绝移动或改尺寸）时不算恢复成功，保留记录供下次再试；
            // 允许 1 个单位是为了 macOS 占满可用高度时少 1pt 等已知情况
            let off = [
                after.x - saved.rect.x,
                after.y - saved.rect.y,
                after.w - saved.rect.w,
                after.h - saved.rect.h,
            ];
            if off.iter().any(|d| d.abs() > 1) {
                return Err(PlatformError::Os(format!(
                    "恢复后窗口外框 {after:?} 与记录 {:?} 不符",
                    saved.rect
                )));
            }
            if saved.maximized {
                ops.set_maximized(w, true)?;
            }
            s.restore.remove(key);
            Ok(report(
                ApplyOutcome::Restored,
                Some(saved.rect),
                Some(after),
            ))
        }
        Outcome::NoOp => {
            s.restore.remember_if_absent(
                key,
                Saved {
                    rect: info.frame,
                    maximized: was_max,
                },
            );
            s.repeat.clear();
            Ok(report(ApplyOutcome::Normalized, None, None))
        }
        Outcome::Move { display, rect } => {
            let snapshot = Saved {
                rect: info.frame,
                maximized: was_max,
            };
            // 规范化已经改变了窗口状态：先记下调整前的状态
            if normalized {
                s.restore.remember_if_absent(key, snapshot);
            }
            let step = s.repeat.step(key, cmd, info.frame);
            let target = if info.resizable {
                rect
            } else {
                place_unresizable(rect, (info.frame.w, info.frame.h))
            };
            let mut after = match ops.set_frame(w, target) {
                Ok(a) => a,
                Err(e) => {
                    // 平台约定 AccessDenied、Unsupported 表示没有写入窗口（无响应、管理员窗口等）：不记录，
                    // 以免之后用户自行移动窗口再布局时恢复到过时的位置。其他错误时窗口可能已经移动，照常记录。
                    if !matches!(
                        e,
                        PlatformError::AccessDenied | PlatformError::Unsupported(_)
                    ) {
                        s.restore.remember_if_absent(key, snapshot);
                    }
                    return Err(e);
                }
            };
            s.restore.remember_if_absent(key, snapshot);
            if info.resizable && (after.w > target.w || after.h > target.h) {
                after = ops.set_frame(
                    w,
                    fit_min_size(target, (after.w, after.h), &displays[display].work),
                )?;
            }
            s.repeat.record(key, cmd, after, step);
            Ok(report(ApplyOutcome::Moved, Some(target), Some(after)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeOps, screen, win};
    use tabtile_core::action::Action;
    use tabtile_core::config::Config;
    use tabtile_core::layout::{fit_min_size, place_unresizable};
    use tabtile_core::restore::Saved;
    use tabtile_platform::{PlatformError, Rect};

    const W: Rect = Rect {
        x: 0,
        y: 0,
        w: 1000,
        h: 800,
    };
    const NORMAL: Rect = Rect {
        x: 100,
        y: 100,
        w: 400,
        h: 300,
    };
    const HALF: Rect = Rect {
        x: 0,
        y: 0,
        w: 500,
        h: 800,
    };

    fn run(ops: &FakeOps, a: Action, s: &mut Session) -> Result<ApplyReport, PlatformError> {
        apply(ops, &(), Command::Action(a), &Config::default(), s)
    }

    fn at(frame: Rect) -> tabtile_platform::WindowInfo {
        win(frame)
    }

    fn maxed(frame: Rect) -> tabtile_platform::WindowInfo {
        tabtile_platform::WindowInfo {
            maximized: true,
            ..win(frame)
        }
    }

    #[test]
    fn fullscreen_exits_before_layout() {
        let full = tabtile_platform::WindowInfo {
            fullscreen: true,
            ..win(W)
        };
        let ops = FakeOps::new(vec![full, at(NORMAL)], vec![vec![screen(W)]]);
        let r = run(&ops, Action::LeftHalf, &mut Session::new()).unwrap();
        assert_eq!(
            ops.names(),
            [
                "info",
                "displays",
                "exit_fullscreen",
                "info",
                "displays",
                "set_frame"
            ]
        );
        assert_eq!(r.outcome, ApplyOutcome::Moved);
    }

    #[test]
    fn unsupported_fullscreen_writes_nothing() {
        let full = tabtile_platform::WindowInfo {
            fullscreen: true,
            ..win(W)
        };
        let ops = FakeOps::new(vec![full], vec![vec![screen(W)]]);
        *ops.exit_result.borrow_mut() = Some(PlatformError::Unsupported(
            tabtile_core::i18n::CANNOT_EXIT_FULLSCREEN,
        ));
        let mut s = Session::new();
        assert!(matches!(
            run(&ops, Action::LeftHalf, &mut s),
            Err(PlatformError::Unsupported(
                tabtile_core::i18n::CANNOT_EXIT_FULLSCREEN
            ))
        ));
        assert!(
            !ops.names()
                .iter()
                .any(|n| n == "set_frame" || n == "set_maximized")
        );
        assert!(s.restore.is_empty());
    }

    /// “移到第 N 块显示器”的两种不动作：最大化窗口已在第 N 块（不还原最大化），以及拔屏后序号越界。
    /// 两者都不写窗口、不留恢复记录。
    #[test]
    fn display_command_noop_writes_nothing() {
        let right = Rect { x: W.w, ..W };
        let cases = [
            (maxed(W), Command::Display(0)),
            (maxed(right), Command::Display(1)),
            (at(NORMAL), Command::Display(2)),
        ];
        for (info, cmd) in cases {
            let ops = FakeOps::new(vec![info], vec![vec![screen(W), screen(right)]]);
            let mut s = Session::new();
            let r = apply(&ops, &(), cmd, &Config::default(), &mut s).unwrap();
            assert_eq!(r.outcome, ApplyOutcome::NoOp, "{cmd:?}");
            assert!(!ops.wrote(), "{cmd:?}: {:?}", ops.calls.borrow());
            assert!(s.restore.is_empty());
        }
    }

    #[test]
    fn noop_paths_have_no_side_effects() {
        let full = tabtile_platform::WindowInfo {
            fullscreen: true,
            ..win(W)
        };
        let cases: [(tabtile_platform::WindowInfo, Command); 3] = [
            (maxed(W), Command::Action(Action::NextDisplay)),
            (full, Command::Custom(9)),
            (at(NORMAL), Command::Action(Action::Restore)),
        ];
        for (info, cmd) in cases {
            let ops = FakeOps::new(vec![info], vec![vec![screen(W)]]);
            let mut s = Session::new();
            let r = apply(&ops, &(), cmd, &Config::default(), &mut s).unwrap();
            assert_eq!(r.outcome, ApplyOutcome::NoOp, "{cmd:?}");
            assert!(!ops.wrote(), "{cmd:?}: {:?}", ops.calls.borrow());
            assert!(s.restore.is_empty());
        }
    }

    #[test]
    fn normalized_when_noop_after_restore() {
        let work = Rect {
            x: 0,
            y: 0,
            w: 1707,
            h: 1000,
        };
        let small = Rect {
            x: 100,
            y: 100,
            w: 450,
            h: 300,
        };
        let ops = FakeOps::new(vec![maxed(work), at(small)], vec![vec![screen(work)]]);
        let mut s = Session::new();
        let r = run(&ops, Action::Smaller, &mut s).unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Normalized);
        assert_eq!(
            *ops.calls.borrow(),
            [
                "info",
                "displays",
                "set_maximized(false)",
                "info",
                "displays"
            ]
        );
        assert_eq!(
            s.restore.get(7),
            Some(Saved {
                rect: small,
                maximized: true
            })
        );
        ops.calls.borrow_mut().clear();
        assert_eq!(
            run(&ops, Action::Restore, &mut s).unwrap().outcome,
            ApplyOutcome::Restored
        );
        assert_eq!(
            *ops.calls.borrow(),
            [
                "info",
                "displays",
                "set_frame(100,100,450,300)",
                "set_maximized(true)"
            ]
        );
    }

    #[test]
    fn display_recomputed_after_normalize() {
        let d0 = screen(W);
        let d1 = tabtile_platform::Display {
            id: 1,
            ..screen(Rect {
                x: 1000,
                y: 0,
                w: 1000,
                h: 800,
            })
        };
        let ops = FakeOps::new(
            vec![
                maxed(W),
                at(Rect {
                    x: 1100,
                    y: 100,
                    w: 400,
                    h: 300,
                }),
            ],
            vec![vec![d0, d1]],
        );
        run(&ops, Action::LeftHalf, &mut Session::new()).unwrap();
        assert_eq!(
            ops.calls.borrow().last().unwrap(),
            "set_frame(1000,0,500,800)"
        );
    }

    #[test]
    fn maximized_restore_roundtrip() {
        let ops = FakeOps::new(vec![maxed(W), at(NORMAL)], vec![vec![screen(W)]]);
        let mut s = Session::new();
        run(&ops, Action::LeftHalf, &mut s).unwrap();
        assert_eq!(
            ops.names(),
            [
                "info",
                "displays",
                "set_maximized",
                "info",
                "displays",
                "set_frame"
            ]
        );
        assert_eq!(ops.calls.borrow()[2], "set_maximized(false)");
        ops.calls.borrow_mut().clear();
        run(&ops, Action::Restore, &mut s).unwrap();
        let calls = ops.calls.borrow();
        assert_eq!(
            calls[calls.len() - 2..],
            ["set_frame(100,100,400,300)", "set_maximized(true)"]
        );
        assert!(s.restore.is_empty());
    }

    #[test]
    fn restore_kept_when_set_frame_fails() {
        let mut s = Session::new();
        run(
            &FakeOps::new(vec![at(NORMAL)], vec![vec![screen(W)]]),
            Action::LeftHalf,
            &mut s,
        )
        .unwrap();
        let mut failing = FakeOps::new(vec![at(HALF)], vec![vec![screen(W)]]);
        failing.fail_set_frame = true;
        assert!(run(&failing, Action::Restore, &mut s).is_err());
        assert!(s.restore.get(7).is_some());
    }

    #[test]
    fn restore_kept_when_window_does_not_move() {
        let mut s = Session::new();
        run(
            &FakeOps::new(vec![at(NORMAL)], vec![vec![screen(W)]]),
            Action::LeftHalf,
            &mut s,
        )
        .unwrap();
        let mut stuck = FakeOps::new(vec![at(HALF)], vec![vec![screen(W)]]);
        stuck.stuck = Some(HALF);
        assert!(
            run(&stuck, Action::Restore, &mut s).is_err(),
            "回读位置不是记录的位置时不算恢复成功"
        );
        assert_eq!(s.restore.get(7).map(|r| r.rect), Some(NORMAL));
    }

    #[test]
    fn restore_kept_when_size_is_refused() {
        let mut s = Session::new();
        run(
            &FakeOps::new(vec![at(NORMAL)], vec![vec![screen(W)]]),
            Action::LeftHalf,
            &mut s,
        )
        .unwrap();
        // 位置恢复了，尺寸被拒：不算恢复成功
        let mut ops = FakeOps::new(vec![at(HALF)], vec![vec![screen(W)]]);
        ops.stuck = Some(Rect {
            w: 250,
            h: 150,
            ..NORMAL
        });
        assert!(run(&ops, Action::Restore, &mut s).is_err());
        assert_eq!(s.restore.get(7).map(|r| r.rect), Some(NORMAL));
        // 只差 1 个单位（例如 macOS 占满高度时少 1pt）算恢复成功
        let mut ops = FakeOps::new(vec![at(HALF)], vec![vec![screen(W)]]);
        ops.stuck = Some(Rect {
            h: NORMAL.h - 1,
            ..NORMAL
        });
        assert_eq!(
            run(&ops, Action::Restore, &mut s).unwrap().outcome,
            ApplyOutcome::Restored
        );
        assert!(s.restore.is_empty());
    }

    #[test]
    fn refused_first_write_leaves_no_record() {
        let mut s = Session::new();
        // 窗口在 A 时第一次布局被拒（尚未写窗口，例如无响应或管理员窗口）：不应留下 A 的恢复记录
        let mut refused = FakeOps::new(vec![at(NORMAL)], vec![vec![screen(W)]]);
        refused.fail_set_frame = true;
        assert!(run(&refused, Action::LeftHalf, &mut s).is_err());
        assert!(s.restore.is_empty());
        // 用户把窗口移到 B 后布局成功，恢复应回到 B
        let b = Rect {
            x: 300,
            y: 200,
            w: 500,
            h: 400,
        };
        run(
            &FakeOps::new(vec![at(b)], vec![vec![screen(W)]]),
            Action::LeftHalf,
            &mut s,
        )
        .unwrap();
        assert_eq!(s.restore.get(7).map(|r| r.rect), Some(b));
    }

    #[test]
    fn failed_after_write_keeps_record() {
        // 平台写入后回读失败等错误：窗口可能已经移动，恢复记录必须保留
        let mut s = Session::new();
        let ops = FakeOps::new(vec![at(NORMAL)], vec![vec![screen(W)]]);
        *ops.set_frame_error.borrow_mut() = Some(PlatformError::Os("回读失败".into()));
        assert!(run(&ops, Action::LeftHalf, &mut s).is_err());
        assert_eq!(s.restore.get(7).map(|r| r.rect), Some(NORMAL));
        // 无响应（Unsupported）同样表示没有写入，不留记录
        let mut s = Session::new();
        let ops = FakeOps::new(vec![at(NORMAL)], vec![vec![screen(W)]]);
        *ops.set_frame_error.borrow_mut() =
            Some(PlatformError::Unsupported(tabtile_core::i18n::UNRESPONSIVE));
        assert!(run(&ops, Action::LeftHalf, &mut s).is_err());
        assert!(s.restore.is_empty());
    }

    #[test]
    fn repeat_cleared_by_restore_and_noop() {
        for between in [Action::Restore, Action::NextDisplay] {
            let ops = FakeOps::new(vec![at(NORMAL), at(HALF), at(HALF)], vec![vec![screen(W)]]);
            let mut s = Session::new();
            run(&ops, Action::LeftHalf, &mut s).unwrap();
            run(&ops, between, &mut s).unwrap();
            run(&ops, Action::LeftHalf, &mut s).unwrap();
            assert_eq!(
                ops.calls.borrow().last().unwrap(),
                "set_frame(0,0,500,800)",
                "{between:?}"
            );
        }
    }

    #[test]
    fn min_size_second_pass() {
        let work = Rect {
            x: 0,
            y: 0,
            w: 1138,
            h: 800,
        };
        let mut ops = FakeOps::new(vec![at(NORMAL)], vec![vec![screen(work)]]);
        ops.min_w = 900;
        let r = run(&ops, Action::LeftHalf, &mut Session::new()).unwrap();
        let target = Rect {
            x: 0,
            y: 0,
            w: 569,
            h: 800,
        };
        let fit = fit_min_size(target, (900, 800), &work);
        let calls = ops.calls.borrow();
        assert_eq!(
            calls[calls.len() - 2..],
            [
                "set_frame(0,0,569,800)".to_owned(),
                format!("set_frame({},{},{},{})", fit.x, fit.y, fit.w, fit.h)
            ]
        );
        assert_eq!(r.after, Some(fit));
    }

    #[test]
    fn unresizable_is_centered() {
        let fixed = tabtile_platform::WindowInfo {
            resizable: false,
            ..win(Rect {
                x: 100,
                y: 100,
                w: 300,
                h: 200,
            })
        };
        let ops = FakeOps::new(vec![fixed], vec![vec![screen(W)]]);
        run(&ops, Action::LeftHalf, &mut Session::new()).unwrap();
        let p = place_unresizable(HALF, (300, 200));
        let sets: Vec<String> = ops
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("set_frame"))
            .cloned()
            .collect();
        assert_eq!(
            sets,
            [format!("set_frame({},{},{},{})", p.x, p.y, p.w, p.h)]
        );
    }

    #[test]
    fn no_display_is_noop() {
        let ops = FakeOps::new(vec![at(NORMAL)], vec![vec![]]);
        let r = run(&ops, Action::LeftHalf, &mut Session::new()).unwrap();
        assert_eq!((r.outcome, r.target), (ApplyOutcome::NoOp, None));
        assert!(!ops.wrote());
    }
}
