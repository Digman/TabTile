//! 布局计算：根据动作、当前窗口与显示器算出目标矩形。
//!
//! 输入输出都是平台原生单位；用户配置的逻辑值（间隙、自定义尺寸）在这里按目标显示器的缩放系数换算。

use serde::{Deserialize, Serialize};

use crate::action::{Action, Command};
use crate::custom::{CustomSize, Position, TargetDisplay};
use crate::geometry::{Display, Frac, Rect, apply_gap, split};

/// 连按同一快捷键时的行为（全局设置）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    None,
    #[default]
    CycleSize,
    AcrossDisplays,
}

/// 布局相关的全局设置；`gap` 为逻辑单位。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutSettings {
    pub gap: f64,
    pub gap_outer: bool,
    pub repeat_mode: RepeatMode,
}

/// 一次布局计算的输入。`step` 为连按次数（第一次为 0），`current` 为窗口当前所在显示器在 `displays` 中的序号。
pub struct LayoutInput<'a> {
    pub command: Command,
    pub step: u32,
    pub window: Rect,
    pub displays: &'a [Display],
    pub current: usize,
    pub settings: &'a LayoutSettings,
    pub custom: &'a [CustomSize],
}

/// 布局结果：移动到某块显示器上的目标矩形、执行“恢复”，或不动作。
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Move { display: usize, rect: Rect },
    Restore,
    NoOp,
}

const ZERO: Frac = Frac(0, 1);
const FULL: Frac = Frac(1, 1);

/// 网格区域：x、y 两个方向的比例区间。
type Region = ((Frac, Frac), (Frac, Frac));

/// 网格动作在横屏/竖屏下的比例区间；不是网格动作时返回 `None`。
fn grid_region(action: Action, portrait: bool) -> Option<Region> {
    use Action::*;
    let all = (ZERO, FULL);
    // 沿屏幕长边分割的区间：横屏沿 x，竖屏沿 y。
    let along = |a: Frac, b: Frac| {
        if portrait {
            (all, (a, b))
        } else {
            ((a, b), all)
        }
    };
    let half_lo = (Frac(0, 2), Frac(1, 2));
    let half_hi = (Frac(1, 2), Frac(2, 2));
    // 六分：横屏 3 列 × 2 行；竖屏 2 列 × 3 行，按行优先依次排列。
    let sixth = |k: i64| -> Region {
        if portrait {
            let (col, row) = (k % 2, k / 2);
            (
                (Frac(col, 2), Frac(col + 1, 2)),
                (Frac(row, 3), Frac(row + 1, 3)),
            )
        } else {
            let (col, row) = (k % 3, k / 3);
            (
                (Frac(col, 3), Frac(col + 1, 3)),
                (Frac(row, 2), Frac(row + 1, 2)),
            )
        }
    };
    Some(match action {
        LeftHalf => (half_lo, all),
        RightHalf => (half_hi, all),
        TopHalf => (all, half_lo),
        BottomHalf => (all, half_hi),
        CenterHalf => along(Frac(1, 4), Frac(3, 4)),
        TopLeft => (half_lo, half_lo),
        TopRight => (half_hi, half_lo),
        BottomLeft => (half_lo, half_hi),
        BottomRight => (half_hi, half_hi),
        FirstThird => along(Frac(0, 3), Frac(1, 3)),
        CenterThird => along(Frac(1, 3), Frac(2, 3)),
        LastThird => along(Frac(2, 3), Frac(3, 3)),
        FirstTwoThirds => along(Frac(0, 3), Frac(2, 3)),
        CenterTwoThirds => along(Frac(1, 6), Frac(5, 6)),
        LastTwoThirds => along(Frac(1, 3), Frac(3, 3)),
        FirstFourth => along(Frac(0, 4), Frac(1, 4)),
        SecondFourth => along(Frac(1, 4), Frac(2, 4)),
        ThirdFourth => along(Frac(2, 4), Frac(3, 4)),
        LastFourth => along(Frac(3, 4), Frac(4, 4)),
        FirstThreeFourths => along(Frac(0, 4), Frac(3, 4)),
        LastThreeFourths => along(Frac(1, 4), Frac(4, 4)),
        TopLeftSixth => sixth(0),
        TopCenterSixth => sixth(1),
        TopRightSixth => sixth(2),
        BottomLeftSixth => sixth(3),
        BottomCenterSixth => sixth(4),
        BottomRightSixth => sixth(5),
        Maximize => (all, all),
        _ => return None,
    })
}

/// 循环尺寸的比例序列 ½ → ⅔ → ⅓。
const CYCLE: [Frac; 3] = [Frac(1, 2), Frac(2, 3), Frac(1, 3)];

/// `CycleSize` 模式下连按（`step` 大于 0）的区间；不参与循环的动作返回 `None`，按首次按下计算。
fn cycle_region(action: Action, step: u32, portrait: bool) -> Option<Region> {
    use Action::*;
    let f = CYCLE[(step % 3) as usize];
    let lo = (Frac(0, f.1), f);
    let hi = (Frac(f.1 - f.0, f.1), Frac(f.1, f.1));
    let all = (ZERO, FULL);
    let half_lo = (Frac(0, 2), Frac(1, 2));
    let half_hi = (Frac(1, 2), Frac(2, 2));
    let positions = |seq: &[Action]| grid_region(seq[step as usize % seq.len()], portrait);
    match action {
        LeftHalf => Some((lo, all)),
        RightHalf => Some((hi, all)),
        TopHalf => Some((all, lo)),
        BottomHalf => Some((all, hi)),
        CenterHalf => {
            let mid = (Frac(f.1 - f.0, 2 * f.1), Frac(f.1 + f.0, 2 * f.1));
            Some(if portrait { (all, mid) } else { (mid, all) })
        }
        TopLeft => Some((lo, half_lo)),
        TopRight => Some((hi, half_lo)),
        BottomLeft => Some((lo, half_hi)),
        BottomRight => Some((hi, half_hi)),
        FirstThird => positions(&[FirstThird, CenterThird, LastThird]),
        LastThird => positions(&[LastThird, CenterThird, FirstThird]),
        FirstFourth => positions(&[FirstFourth, SecondFourth, ThirdFourth, LastFourth]),
        LastFourth => positions(&[LastFourth, ThirdFourth, SecondFourth, FirstFourth]),
        _ => None,
    }
}

/// `AcrossDisplays` 模式下连按左半或右半：移到相邻显示器的另一半；没有相邻显示器时不动作。
fn across_displays(action: Action, input: &LayoutInput) -> Outcome {
    let current = input.current;
    let (target, half) = if action == Action::LeftHalf {
        (current.checked_sub(1), Action::RightHalf)
    } else {
        (
            Some(current + 1).filter(|&t| t < input.displays.len()),
            Action::LeftHalf,
        )
    };
    let Some(t) = target else {
        return Outcome::NoOp;
    };
    let td = &input.displays[t];
    let region = grid_region(half, td.is_portrait()).expect("半屏是网格动作");
    Outcome::Move {
        display: t,
        rect: region_rect(region, td, input.settings),
    }
}

/// 把比例区间换算为 `work` 中的矩形，再按间隙规则内缩。
fn region_rect(region: Region, d: &Display, s: &LayoutSettings) -> Rect {
    let ((x0, x1), (y0, y1)) = region;
    let (left, right) = split(d.work.x, d.work.w, x0, x1);
    let (top, bottom) = split(d.work.y, d.work.h, y0, y1);
    let r = Rect {
        x: left,
        y: top,
        w: right - left,
        h: bottom - top,
    };
    apply_gap(r, &d.work, d.to_native(s.gap), s.gap_outer)
}

/// 居中：尺寸不变；窗口比可用区域宽（高）时该轴贴可用区域起点，保证标题栏可见。
fn centered(window: Rect, work: &Rect) -> Rect {
    let axis = |start: i32, len: i32, size: i32| {
        if size > len {
            start
        } else {
            start + (len - size) / 2
        }
    };
    Rect {
        x: axis(work.x, work.w, window.w),
        y: axis(work.y, work.h, window.h),
        ..window
    }
}

/// 把一个轴上的起点平移进 `[start, start + len)`；尺寸比区间大时贴区间起点。
fn clamp_axis(v: i32, start: i32, len: i32, size: i32) -> i32 {
    start.max(v.min(start + len - size))
}

/// 放大或缩小一个轴：尺寸加 `delta`（放大时不超过区间长度），保持中心，再平移进区间。
fn resize_axis(v: i32, size: i32, start: i32, len: i32, delta: i32) -> (i32, i32) {
    let new_size = if delta > 0 {
        (size + delta).min(len)
    } else {
        size + delta
    };
    let new_v = v - (new_size - size).div_euclid(2);
    (clamp_axis(new_v, start, len, new_size), new_size)
}

/// 放大、缩小：以窗口中心为基准，步长 30 逻辑单位；缩小到低于可用区域 1/4 时不动作。
fn change_size(window: Rect, d: &Display, larger: bool) -> Outcome {
    let step = d.to_native(30.0);
    let delta = if larger { step } else { -step };
    let work = d.work;
    let (x, w) = resize_axis(window.x, window.w, work.x, work.w, delta);
    let (y, h) = resize_axis(window.y, window.h, work.y, work.h, delta);
    if !larger
        && (f64::from(w) < f64::from(work.w) * 0.25 || f64::from(h) < f64::from(work.h) * 0.25)
    {
        return Outcome::NoOp;
    }
    Outcome::Move {
        display: 0,
        rect: Rect { x, y, w, h },
    }
}

/// 贴边：只移动不改尺寸；另一个轴平移进可用区域，过大的窗口贴可用区域起点。
fn move_to_edge(action: Action, window: Rect, d: &Display, s: &LayoutSettings) -> Rect {
    let work = d.work;
    let og = if s.gap_outer {
        i64::from(d.to_native(s.gap))
    } else {
        0
    };
    // 与 apply_gap 同一规则：间隙过大、窗口在该方向放不下时不加间隙（用 i64 判断，避免溢出）
    let fit = |len: i32, size: i32| {
        if og + i64::from(size) > i64::from(len) {
            0
        } else {
            og as i32
        }
    };
    let (ogx, ogy) = (fit(work.w, window.w), fit(work.h, window.h));
    let x = clamp_axis(window.x, work.x, work.w, window.w);
    let y = clamp_axis(window.y, work.y, work.h, window.h);
    let (x, y) = match action {
        Action::MoveLeft => (work.x + ogx, y),
        Action::MoveRight => (work.x.max(work.right() - ogx - window.w), y),
        Action::MoveUp => (x, work.y + ogy),
        _ => (x, work.y.max(work.bottom() - ogy - window.h)),
    };
    Rect { x, y, ..window }
}

/// 把矩形从源显示器的可用区域等比映射到目标显示器的可用区域。
fn map_between(r: Rect, src: &Rect, dst: &Rect) -> Rect {
    let sx = f64::from(dst.w) / f64::from(src.w);
    let sy = f64::from(dst.h) / f64::from(src.h);
    Rect {
        x: dst.x + (f64::from(r.x - src.x) * sx).round() as i32,
        y: dst.y + (f64::from(r.y - src.y) * sy).round() as i32,
        w: (f64::from(r.w) * sx).round() as i32,
        h: (f64::from(r.h) * sy).round() as i32,
    }
}

/// 自定义尺寸的计算；序号越界时不动作。
fn custom_rect(c: &CustomSize, input: &LayoutInput) -> Outcome {
    let n = input.displays.len();
    let cur = input.current;
    let target = match c.display {
        TargetDisplay::Same => cur,
        TargetDisplay::Next => (cur + 1) % n,
        TargetDisplay::Previous => (cur + n - 1) % n,
        TargetDisplay::Index(i) if i < n => i,
        TargetDisplay::Index(_) => cur,
    };
    let src = &input.displays[cur];
    let dst = &input.displays[target];
    let work = dst.work;
    let size = |v: Option<f64>, current: i32, len: i32| -> i32 {
        let native = match v {
            None => (f64::from(current) / src.scale * dst.scale).round() as i32,
            Some(f) if f <= 1.0 => (f * f64::from(len)).round() as i32,
            Some(l) => dst.to_native(l),
        };
        native.min(len)
    };
    let w = size(c.width, input.window.w, work.w);
    let h = size(c.height, input.window.h, work.h);
    let cx = work.x + (work.w - w) / 2;
    let cy = work.y + (work.h - h) / 2;
    let (x, y) = match c.position {
        Position::Center => (cx, cy),
        Position::Top => (cx, work.y),
        Position::Bottom => (cx, work.bottom() - h),
        Position::Left => (work.x, cy),
        Position::Right => (work.right() - w, cy),
        Position::TopLeft => (work.x, work.y),
        Position::TopRight => (work.right() - w, work.y),
        Position::BottomLeft => (work.x, work.bottom() - h),
        Position::BottomRight => (work.right() - w, work.bottom() - h),
        Position::Origin { x, y } => (
            // 原点来自用户输入，可能极大：饱和相加后再夹进可用区域，避免溢出。
            clamp_axis(work.x.saturating_add(dst.to_native(x)), work.x, work.w, w),
            clamp_axis(work.y.saturating_add(dst.to_native(y)), work.y, work.h, h),
        ),
    };
    Outcome::Move {
        display: target,
        rect: Rect { x, y, w, h },
    }
}

/// 应用限制了最小尺寸时的落位：保持实际尺寸，起点取 target 的起点，再平移进可用区域，
/// 窗口比可用区域高时贴可用区域顶部，保证标题栏可见。
pub fn fit_min_size(target: Rect, actual: (i32, i32), work: &Rect) -> Rect {
    let (w, h) = actual;
    Rect {
        x: clamp_axis(target.x, work.x, work.w, w),
        y: clamp_axis(target.y, work.y, work.h, h),
        w,
        h,
    }
}

/// 不能调整大小的窗口：尺寸不变，放在 target 中央；比 target 宽（高）时贴 target 起点。
pub fn place_unresizable(target: Rect, size: (i32, i32)) -> Rect {
    let (w, h) = size;
    let axis = |start: i32, len: i32, s: i32| {
        if s > len {
            start
        } else {
            start + (len - s) / 2
        }
    };
    Rect {
        x: axis(target.x, target.w, w),
        y: axis(target.y, target.h, h),
        w,
        h,
    }
}

/// 计算一次布局的结果。
pub fn compute(input: &LayoutInput) -> Outcome {
    let action = match input.command {
        Command::Action(a) => a,
        Command::Custom(i) => {
            return match input.custom.get(i) {
                Some(c) => custom_rect(c, input),
                None => Outcome::NoOp,
            };
        }
        // 与“移到下一块”同一算法；目标就是当前屏或不存在时不动作。
        Command::Display(i) => {
            if i >= input.displays.len() || i == input.current {
                return Outcome::NoOp;
            }
            let src = &input.displays[input.current].work;
            return Outcome::Move {
                display: i,
                rect: map_between(input.window, src, &input.displays[i].work),
            };
        }
    };
    let current = input.current;
    let d = &input.displays[current];
    let s = input.settings;
    let work = d.work;
    if input.step > 0 {
        match s.repeat_mode {
            RepeatMode::CycleSize => {
                if let Some(region) = cycle_region(action, input.step, d.is_portrait()) {
                    return Outcome::Move {
                        display: current,
                        rect: region_rect(region, d, s),
                    };
                }
            }
            RepeatMode::AcrossDisplays
                if matches!(action, Action::LeftHalf | Action::RightHalf) =>
            {
                return across_displays(action, input);
            }
            _ => {}
        }
    }
    if let Some(region) = grid_region(action, d.is_portrait()) {
        return Outcome::Move {
            display: current,
            rect: region_rect(region, d, s),
        };
    }
    let rect = match action {
        Action::AlmostMaximize => {
            let w = (f64::from(work.w) * 0.9).round() as i32;
            let h = (f64::from(work.h) * 0.9).round() as i32;
            let x = work.x + (f64::from(work.w - w) / 2.0).round() as i32;
            let y = work.y + (f64::from(work.h - h) / 2.0).round() as i32;
            Rect { x, y, w, h }
        }
        Action::MaximizeHeight => {
            // 与 apply_gap 同一规则：间隙过大、内缩后高度不足 1 时不加间隙
            let g = if s.gap_outer {
                i64::from(d.to_native(s.gap))
            } else {
                0
            };
            let g = if i64::from(work.h) - 2 * g < 1 {
                0
            } else {
                g as i32
            };
            Rect {
                x: input.window.x,
                y: work.y + g,
                w: input.window.w,
                h: work.h - 2 * g,
            }
        }
        Action::Center => centered(input.window, &work),
        Action::Restore => return Outcome::Restore,
        Action::Larger | Action::Smaller => {
            return match change_size(input.window, d, action == Action::Larger) {
                Outcome::Move { rect, .. } => Outcome::Move {
                    display: current,
                    rect,
                },
                other => other,
            };
        }
        Action::MoveLeft | Action::MoveRight | Action::MoveUp | Action::MoveDown => {
            move_to_edge(action, input.window, d, s)
        }
        Action::NextDisplay | Action::PreviousDisplay => {
            let n = input.displays.len();
            if n < 2 {
                return Outcome::NoOp;
            }
            let target = if action == Action::NextDisplay {
                (current + 1) % n
            } else {
                (current + n - 1) % n
            };
            let rect = map_between(input.window, &work, &input.displays[target].work);
            return Outcome::Move {
                display: target,
                rect,
            };
        }
        _ => return Outcome::NoOp,
    };
    Outcome::Move {
        display: current,
        rect,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::custom::{CustomSize, Position};
    use crate::geometry::{Display, Rect};

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    fn screen(work: Rect, scale: f64) -> Display {
        Display {
            id: 0,
            frame: work,
            work,
            scale,
        }
    }

    fn settings(gap: f64, gap_outer: bool) -> LayoutSettings {
        LayoutSettings {
            gap,
            gap_outer,
            repeat_mode: RepeatMode::CycleSize,
        }
    }

    /// 测试助手：在 displays[0] 上对 window 执行 action（首次按下），返回目标矩形；不是 Move 时 panic。
    fn run(action: Action, window: Rect, displays: &[Display], s: &LayoutSettings) -> Rect {
        let input = LayoutInput {
            command: Command::Action(action),
            step: 0,
            window,
            displays,
            current: 0,
            settings: s,
            custom: &[],
        };
        match compute(&input) {
            Outcome::Move { rect, .. } => rect,
            other => panic!("{action:?} 期望 Move，得到 {other:?}"),
        }
    }

    const W: Rect = Rect {
        x: 0,
        y: 0,
        w: 1707,
        h: 1000,
    };
    const P: Rect = Rect {
        x: 1707,
        y: 0,
        w: 1080,
        h: 1920,
    };

    #[test]
    fn maximize_height_with_oversize_gap_uses_full_height() {
        // 可用高度 600、外侧间隙 320：内缩后高度为 -40，改为不加间隙
        let work = rect(0, 0, 800, 600);
        let d = [screen(work, 1.0)];
        let win = rect(100, 100, 300, 200);
        assert_eq!(
            run(Action::MaximizeHeight, win, &d, &settings(320.0, true)),
            rect(100, 0, 300, 600)
        );
        assert_eq!(
            run(Action::MaximizeHeight, win, &d, &settings(20.0, true)),
            rect(100, 20, 300, 560)
        );
    }

    #[test]
    fn move_to_edge_with_oversize_gap_stays_inside() {
        // 宽 800、高 600 的可用区域，窗口 300×200：间隙 600 时放不下，改为不加间隙；极大间隙不溢出
        let work = rect(0, 0, 800, 600);
        let d = [screen(work, 1.0)];
        let win = rect(100, 100, 300, 200);
        for gap in [600.0, 1e12] {
            let s = settings(gap, true);
            assert_eq!(
                run(Action::MoveLeft, win, &d, &s),
                rect(0, 100, 300, 200),
                "{gap}"
            );
            assert_eq!(
                run(Action::MoveRight, win, &d, &s),
                rect(500, 100, 300, 200),
                "{gap}"
            );
            assert_eq!(
                run(Action::MoveUp, win, &d, &s),
                rect(100, 0, 300, 200),
                "{gap}"
            );
            assert_eq!(
                run(Action::MoveDown, win, &d, &s),
                rect(100, 400, 300, 200),
                "{gap}"
            );
        }
        assert_eq!(
            run(Action::MoveLeft, win, &d, &settings(20.0, true)),
            rect(20, 100, 300, 200)
        );
    }

    #[test]
    fn halves_landscape() {
        let d = [screen(W, 1.0)];
        let s = settings(0.0, true);
        let win = rect(100, 100, 400, 300);
        assert_eq!(run(Action::LeftHalf, win, &d, &s), rect(0, 0, 853, 1000));
        assert_eq!(run(Action::RightHalf, win, &d, &s), rect(853, 0, 854, 1000));
    }

    #[test]
    fn thirds_landscape() {
        let d = [screen(W, 1.0)];
        let s = settings(0.0, true);
        let win = rect(100, 100, 400, 300);
        assert_eq!(run(Action::FirstThird, win, &d, &s), rect(0, 0, 569, 1000));
        assert_eq!(
            run(Action::CenterThird, win, &d, &s),
            rect(569, 0, 569, 1000)
        );
        assert_eq!(
            run(Action::LastThird, win, &d, &s),
            rect(1138, 0, 569, 1000)
        );
    }

    #[test]
    fn thirds_portrait() {
        let d = [screen(P, 1.0)];
        let s = settings(0.0, true);
        assert_eq!(
            run(Action::FirstThird, rect(1800, 100, 400, 300), &d, &s),
            rect(1707, 0, 1080, 640)
        );
    }

    #[test]
    fn families_tile_without_gaps() {
        let s = settings(0.0, true);
        let families: [&[Action]; 4] = [
            &[Action::FirstThird, Action::CenterThird, Action::LastThird],
            &[
                Action::FirstFourth,
                Action::SecondFourth,
                Action::ThirdFourth,
                Action::LastFourth,
            ],
            &[
                Action::TopLeftSixth,
                Action::TopCenterSixth,
                Action::TopRightSixth,
            ],
            &[
                Action::BottomLeftSixth,
                Action::BottomCenterSixth,
                Action::BottomRightSixth,
            ],
        ];
        // 横屏：每族沿 x 首尾相接，宽度之和等于 work.w
        let d = [screen(W, 1.0)];
        for fam in families {
            let rs: Vec<Rect> = fam
                .iter()
                .map(|&a| run(a, rect(10, 10, 100, 100), &d, &s))
                .collect();
            assert_eq!(rs[0].x, W.x, "{fam:?}");
            for pair in rs.windows(2) {
                assert_eq!(pair[0].right(), pair[1].x, "{fam:?}");
            }
            assert_eq!(rs.iter().map(|r| r.w).sum::<i32>(), W.w, "{fam:?}");
        }
        // 竖屏：三分、四分沿 y 首尾相接
        let d = [screen(P, 1.0)];
        for fam in &families[..2] {
            let rs: Vec<Rect> = fam
                .iter()
                .map(|&a| run(a, rect(1800, 10, 100, 100), &d, &s))
                .collect();
            assert_eq!(rs[0].y, P.y, "{fam:?}");
            for pair in rs.windows(2) {
                assert_eq!(pair[0].bottom(), pair[1].y, "{fam:?}");
            }
            assert_eq!(rs.iter().map(|r| r.h).sum::<i32>(), P.h, "{fam:?}");
        }
        // 竖屏六分：2 列 × 3 行，按行优先
        let six: Vec<Rect> = [
            Action::TopLeftSixth,
            Action::TopCenterSixth,
            Action::TopRightSixth,
            Action::BottomLeftSixth,
            Action::BottomCenterSixth,
            Action::BottomRightSixth,
        ]
        .iter()
        .map(|&a| run(a, rect(1800, 10, 100, 100), &d, &s))
        .collect();
        assert_eq!(six[0], rect(1707, 0, 540, 640));
        assert_eq!(six[1], rect(2247, 0, 540, 640));
        assert_eq!(six[2], rect(1707, 640, 540, 640));
        assert_eq!(six[5], rect(2247, 1280, 540, 640));
    }

    #[test]
    fn almost_maximize() {
        let d = [screen(W, 1.0)];
        assert_eq!(
            run(
                Action::AlmostMaximize,
                rect(1, 1, 10, 10),
                &d,
                &settings(0.0, true)
            ),
            rect(86, 50, 1536, 900)
        );
    }

    #[test]
    fn maximize_with_gap_scale() {
        let d = [screen(W, 1.5)];
        assert_eq!(
            run(
                Action::Maximize,
                rect(1, 1, 10, 10),
                &d,
                &settings(10.0, true)
            ),
            rect(15, 15, 1677, 970)
        );
    }

    #[test]
    fn maximize_height_keeps_x() {
        let d = [screen(W, 1.0)];
        assert_eq!(
            run(
                Action::MaximizeHeight,
                rect(100, 100, 800, 600),
                &d,
                &settings(0.0, true)
            ),
            rect(100, 0, 800, 1000)
        );
    }

    #[test]
    fn center_keeps_size() {
        let d = [screen(W, 1.0)];
        let s = settings(0.0, true);
        assert_eq!(
            run(Action::Center, rect(5, 5, 800, 600), &d, &s),
            rect(453, 200, 800, 600)
        );
        assert_eq!(
            run(Action::Center, rect(5, 5, 2000, 1200), &d, &s),
            rect(0, 0, 2000, 1200)
        );
    }

    #[test]
    fn restore_is_restore() {
        let d = [screen(W, 1.0)];
        let s = settings(0.0, true);
        let input = LayoutInput {
            command: Command::Action(Action::Restore),
            step: 0,
            window: rect(1, 1, 10, 10),
            displays: &d,
            current: 0,
            settings: &s,
            custom: &[],
        };
        assert_eq!(compute(&input), Outcome::Restore);
    }

    #[test]
    fn labels_complete() {
        assert_eq!(Action::ALL.len(), 40);
        let mut labels: Vec<&str> = Action::ALL
            .iter()
            .map(|a| a.label(crate::i18n::Lang::Zh))
            .collect();
        assert!(labels.iter().all(|l| !l.is_empty()));
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), 40);
        assert_eq!(
            serde_json::to_string(&Action::FirstThird).unwrap(),
            "\"first_third\""
        );
    }

    // ---- 布局动作与自定义尺寸的命令 ----

    fn run_cmd(
        cmd: Command,
        window: Rect,
        displays: &[Display],
        current: usize,
        custom: &[CustomSize],
    ) -> Outcome {
        let s = settings(0.0, true);
        compute(&LayoutInput {
            command: cmd,
            step: 0,
            window,
            displays,
            current,
            settings: &s,
            custom,
        })
    }

    fn mv(r: Rect) -> Outcome {
        Outcome::Move {
            display: 0,
            rect: r,
        }
    }

    #[test]
    fn larger_smaller_keep_center() {
        let d = [screen(W, 1.0)];
        let win = rect(400, 300, 800, 600);
        assert_eq!(
            run_cmd(Command::Action(Action::Larger), win, &d, 0, &[]),
            mv(rect(385, 285, 830, 630))
        );
        assert_eq!(
            run_cmd(Command::Action(Action::Smaller), win, &d, 0, &[]),
            mv(rect(415, 315, 770, 570))
        );
    }

    #[test]
    fn smaller_at_left_edge_keeps_center() {
        let d = [screen(W, 1.0)];
        assert_eq!(
            run_cmd(
                Command::Action(Action::Smaller),
                rect(0, 300, 800, 600),
                &d,
                0,
                &[]
            ),
            mv(rect(15, 315, 770, 570))
        );
    }

    #[test]
    fn larger_clamped_into_work() {
        let d = [screen(W, 1.0)];
        assert_eq!(
            run_cmd(
                Command::Action(Action::Larger),
                rect(0, 300, 800, 600),
                &d,
                0,
                &[]
            ),
            mv(rect(0, 285, 830, 630))
        );
        assert_eq!(
            run_cmd(Command::Action(Action::Larger), W, &d, 0, &[]),
            mv(W)
        );
    }

    #[test]
    fn smaller_below_quarter_is_noop() {
        let d = [screen(W, 1.0)];
        assert_eq!(
            run_cmd(
                Command::Action(Action::Smaller),
                rect(0, 0, 450, 300),
                &d,
                0,
                &[]
            ),
            Outcome::NoOp
        );
    }

    #[test]
    fn move_edges() {
        let d = [screen(W, 1.0)];
        let win = rect(400, 300, 800, 600);
        let go = |a| run_cmd(Command::Action(a), win, &d, 0, &[]);
        assert_eq!(go(Action::MoveLeft), mv(rect(0, 300, 800, 600)));
        assert_eq!(go(Action::MoveRight), mv(rect(907, 300, 800, 600)));
        assert_eq!(go(Action::MoveUp), mv(rect(400, 0, 800, 600)));
        assert_eq!(go(Action::MoveDown), mv(rect(400, 400, 800, 600)));
    }

    #[test]
    fn move_edges_keep_oversized_size() {
        let d = [screen(W, 1.0)];
        assert_eq!(
            run_cmd(
                Command::Action(Action::MoveRight),
                rect(0, 0, 2000, 600),
                &d,
                0,
                &[]
            ),
            mv(rect(0, 0, 2000, 600))
        );
        assert_eq!(
            run_cmd(
                Command::Action(Action::MoveDown),
                rect(100, 0, 800, 1200),
                &d,
                0,
                &[]
            ),
            mv(rect(100, 0, 800, 1200))
        );
    }

    /// 移到第 N 块与“移到下一块”同一算法：两块屏时移到第 2 块的结果与下一块相同。
    #[test]
    fn display_command_moves_like_next_display() {
        let two = [screen(W, 1.0), screen(rect(1707, 0, 2560, 1440), 1.0)];
        let win = rect(0, 0, 853, 1000);
        let to_second = run_cmd(Command::Display(1), win, &two, 0, &[]);
        assert!(matches!(to_second, Outcome::Move { display: 1, .. }));
        assert_eq!(
            to_second,
            run_cmd(Command::Action(Action::NextDisplay), win, &two, 0, &[])
        );
    }

    /// 目标就是当前屏、目标序号不存在、只有一块屏时都不动作。
    #[test]
    fn display_command_noop_when_same_or_missing() {
        let three = [
            screen(W, 1.0),
            screen(rect(1707, 0, 2560, 1440), 1.0),
            screen(rect(4267, 0, 1920, 1080), 1.0),
        ];
        let win = rect(0, 0, 853, 1000);
        assert_eq!(
            run_cmd(Command::Display(0), win, &three, 0, &[]),
            Outcome::NoOp
        );
        assert_eq!(
            run_cmd(Command::Display(5), win, &three, 0, &[]),
            Outcome::NoOp
        );
        assert_eq!(
            run_cmd(Command::Display(1), win, &three[..1], 0, &[]),
            Outcome::NoOp
        );
    }

    #[test]
    fn next_display_proportional() {
        let two = [screen(W, 1.0), screen(rect(1707, 0, 2560, 1440), 1.0)];
        assert_eq!(
            run_cmd(
                Command::Action(Action::NextDisplay),
                rect(0, 0, 853, 1000),
                &two,
                0,
                &[]
            ),
            Outcome::Move {
                display: 1,
                rect: rect(1707, 0, 1279, 1440)
            }
        );
        let one = [screen(W, 1.0)];
        assert_eq!(
            run_cmd(
                Command::Action(Action::NextDisplay),
                rect(0, 0, 853, 1000),
                &one,
                0,
                &[]
            ),
            Outcome::NoOp
        );
    }

    #[test]
    fn custom_logical_units_scale() {
        let c = [CustomSize {
            width: Some(800.0),
            height: Some(600.0),
            ..Default::default()
        }];
        let win = rect(10, 10, 300, 200);
        let hi = [screen(rect(0, 0, 2560, 1392), 1.5)];
        assert_eq!(
            run_cmd(Command::Custom(0), win, &hi, 0, &c),
            mv(rect(680, 246, 1200, 900))
        );
        let mac = [screen(rect(0, 25, 1512, 944), 1.0)];
        assert_eq!(
            run_cmd(Command::Custom(0), rect(10, 40, 300, 200), &mac, 0, &c),
            mv(rect(356, 197, 800, 600))
        );
    }

    #[test]
    fn custom_fraction_and_origin() {
        let d = [screen(rect(0, 0, 2560, 1392), 1.5)];
        let win = rect(10, 10, 300, 200);
        let half = [CustomSize {
            width: Some(0.5),
            height: Some(0.5),
            position: Position::TopLeft,
            ..Default::default()
        }];
        assert_eq!(
            run_cmd(Command::Custom(0), win, &d, 0, &half),
            mv(rect(0, 0, 1280, 696))
        );
        let origin = [CustomSize {
            width: Some(400.0),
            height: Some(300.0),
            position: Position::Origin { x: 100.0, y: 50.0 },
            ..Default::default()
        }];
        assert_eq!(
            run_cmd(Command::Custom(0), win, &d, 0, &origin),
            mv(rect(150, 75, 600, 450))
        );
        assert_eq!(
            run_cmd(Command::Custom(3), win, &d, 0, &origin),
            Outcome::NoOp
        );
    }

    #[test]
    fn custom_huge_origin_snaps_to_edge() {
        // 右侧显示器（可用区域起点不为零）上填超大原点：贴到对应的边，不溢出。
        let d = [screen(rect(2560, 0, 1920, 1080), 1.0)];
        let win = rect(2600, 10, 300, 200);
        let at = |x: f64, y: f64| {
            [CustomSize {
                width: Some(400.0),
                height: Some(300.0),
                position: Position::Origin { x, y },
                ..Default::default()
            }]
        };
        assert_eq!(
            run_cmd(Command::Custom(0), win, &d, 0, &at(3.0e9, 3.0e9)),
            mv(rect(2560 + 1920 - 400, 1080 - 300, 400, 300))
        );
        assert_eq!(
            run_cmd(Command::Custom(0), win, &d, 0, &at(-3.0e9, -3.0e9)),
            mv(rect(2560, 0, 400, 300))
        );
    }

    #[test]
    fn fit_min_size_keeps_actual() {
        assert_eq!(
            fit_min_size(rect(0, 0, 569, 1000), (900, 700), &W),
            rect(0, 0, 900, 700)
        );
        assert_eq!(
            fit_min_size(rect(0, 0, 569, 1000), (2000, 1200), &W),
            rect(0, 0, 2000, 1200)
        );
    }

    #[test]
    fn place_unresizable_centers() {
        assert_eq!(
            place_unresizable(rect(0, 0, 853, 1000), (400, 300)),
            rect(226, 350, 400, 300)
        );
    }

    // ---- 连按同一快捷键 ----

    fn run_step(
        action: Action,
        step: u32,
        window: Rect,
        displays: &[Display],
        current: usize,
        mode: RepeatMode,
    ) -> Outcome {
        let s = LayoutSettings {
            gap: 0.0,
            gap_outer: true,
            repeat_mode: mode,
        };
        compute(&LayoutInput {
            command: Command::Action(action),
            step,
            window,
            displays,
            current,
            settings: &s,
            custom: &[],
        })
    }

    fn width_of(o: Outcome) -> i32 {
        match o {
            Outcome::Move { rect, .. } => rect.w,
            other => panic!("期望 Move，得到 {other:?}"),
        }
    }

    #[test]
    fn half_cycles_sizes() {
        let d = [screen(W, 1.0)];
        let win = rect(10, 10, 100, 100);
        let widths: Vec<i32> = (0..4)
            .map(|k| {
                width_of(run_step(
                    Action::LeftHalf,
                    k,
                    win,
                    &d,
                    0,
                    RepeatMode::CycleSize,
                ))
            })
            .collect();
        assert_eq!(widths, vec![853, 1138, 569, 853]);
        assert_eq!(
            run_step(Action::RightHalf, 1, win, &d, 0, RepeatMode::CycleSize),
            mv(rect(569, 0, 1138, 1000))
        );
    }

    #[test]
    fn center_half_cycles() {
        let d = [screen(W, 1.0)];
        let win = rect(10, 10, 100, 100);
        assert_eq!(
            run_step(Action::CenterHalf, 1, win, &d, 0, RepeatMode::CycleSize),
            mv(rect(284, 0, 1138, 1000))
        );
        assert_eq!(
            run_step(Action::CenterHalf, 2, win, &d, 0, RepeatMode::CycleSize),
            mv(rect(569, 0, 569, 1000))
        );
    }

    #[test]
    fn thirds_and_fourths_cycle_positions() {
        let d = [screen(W, 1.0)];
        let win = rect(10, 10, 100, 100);
        let at = |a, k| run_step(a, k, win, &d, 0, RepeatMode::CycleSize);
        assert_eq!(at(Action::FirstThird, 1), at(Action::CenterThird, 0));
        assert_eq!(at(Action::FirstThird, 2), at(Action::LastThird, 0));
        assert_eq!(at(Action::FirstThird, 3), at(Action::FirstThird, 0));
        assert_eq!(at(Action::LastThird, 2), at(Action::FirstThird, 0));
        assert_eq!(at(Action::LastFourth, 1), at(Action::ThirdFourth, 0));
        assert_eq!(at(Action::FirstFourth, 3), at(Action::LastFourth, 0));
    }

    #[test]
    fn corners_cycle_width() {
        let d = [screen(W, 1.0)];
        let win = rect(10, 10, 100, 100);
        assert_eq!(
            run_step(Action::TopLeft, 1, win, &d, 0, RepeatMode::CycleSize),
            mv(rect(0, 0, 1138, 500))
        );
        assert_eq!(
            run_step(Action::BottomRight, 2, win, &d, 0, RepeatMode::CycleSize),
            mv(rect(1138, 500, 569, 500))
        );
    }

    #[test]
    fn repeat_mode_none_ignores_step() {
        let d = [screen(W, 1.0)];
        let win = rect(10, 10, 100, 100);
        assert_eq!(
            run_step(Action::LeftHalf, 1, win, &d, 0, RepeatMode::None),
            mv(rect(0, 0, 853, 1000))
        );
    }

    #[test]
    fn across_displays() {
        let two = [screen(W, 1.0), screen(rect(1707, 0, 2560, 1440), 1.0)];
        let on_b = rect(1800, 10, 100, 100);
        assert_eq!(
            run_step(
                Action::LeftHalf,
                1,
                on_b,
                &two,
                1,
                RepeatMode::AcrossDisplays
            ),
            Outcome::Move {
                display: 0,
                rect: rect(853, 0, 854, 1000)
            }
        );
        assert_eq!(
            run_step(
                Action::LeftHalf,
                1,
                rect(10, 10, 100, 100),
                &two,
                0,
                RepeatMode::AcrossDisplays
            ),
            Outcome::NoOp
        );
        assert_eq!(
            run_step(
                Action::RightHalf,
                1,
                rect(10, 10, 100, 100),
                &two,
                0,
                RepeatMode::AcrossDisplays
            ),
            Outcome::Move {
                display: 1,
                rect: rect(1707, 0, 1280, 1440)
            }
        );
    }
}
