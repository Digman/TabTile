//! 几何类型与分割、间隙计算。
//!
//! 坐标为全局桌面坐标（原点在主显示器左上角，Y 向下），单位为平台原生单位：macOS 为 pt，Windows 为物理像素。

use serde::{Deserialize, Serialize};

/// 矩形：左上角 (x, y) 与宽高 (w, h)，单位为平台原生单位。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    /// 右边界（不含），即 `x + w`。
    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    /// 下边界（不含），即 `y + h`。
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    /// 与另一个矩形相交部分的面积；不相交时为 0。
    pub fn intersection_area(&self, other: &Rect) -> i64 {
        let w = self.right().min(other.right()) - self.x.max(other.x);
        let h = self.bottom().min(other.bottom()) - self.y.max(other.y);
        if w <= 0 || h <= 0 {
            0
        } else {
            i64::from(w) * i64::from(h)
        }
    }

    /// 中心点（向下取整）。
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

/// 一块显示器：`frame` 为整块屏幕，`work` 为可用区域（排除菜单栏、Dock、任务栏），
/// `scale` 为逻辑单位到原生单位的缩放系数（macOS 恒为 1，Windows 为 DPI ÷ 96）。
#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    pub id: u64,
    pub frame: Rect,
    pub work: Rect,
    pub scale: f64,
}

impl Display {
    /// 可用区域高大于宽时视为竖屏。
    pub fn is_portrait(&self) -> bool {
        self.work.h > self.work.w
    }

    /// 把逻辑单位换算为该显示器的原生单位（四舍五入）。
    pub fn to_native(&self, logical: f64) -> i32 {
        (logical * self.scale).round() as i32
    }
}

/// 分数：分子、分母（分母为正）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frac(pub i64, pub i64);

/// 按比例分割一段长度：返回 `[start + ⌊len × from⌋, start + ⌊len × to⌋)` 的两端。
/// 相邻区域共用同一条分割线，保证无缝、无重叠。
pub fn split(start: i32, len: i32, from: Frac, to: Frac) -> (i32, i32) {
    let at = |f: Frac| start + (i64::from(len) * f.0).div_euclid(f.1) as i32;
    (at(from), at(to))
}

/// 显示器排序：按 frame 左上角从左到右、再从上到下。
pub fn sort_displays(ds: &mut [Display]) {
    ds.sort_by_key(|d| (d.frame.x, d.frame.y));
}

/// 窗口所在的显示器序号。
///
/// 优先取与 frame 相交面积最大的显示器；都不相交时取窗口中心到 frame 矩形距离最近的，
/// 距离相同取序号小的。列表为空返回 `None`。
pub fn display_for(window: &Rect, ds: &[Display]) -> Option<usize> {
    let best_overlap = ds
        .iter()
        .enumerate()
        .map(|(i, d)| (i, window.intersection_area(&d.frame)))
        .filter(|&(_, area)| area > 0)
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)));
    if let Some((i, _)) = best_overlap {
        return Some(i);
    }
    let (cx, cy) = window.center();
    let dist2 = |r: &Rect| {
        let dx = i64::from((r.x - cx).max(0).max(cx - r.right()));
        let dy = i64::from((r.y - cy).max(0).max(cy - r.bottom()));
        dx * dx + dy * dy
    };
    ds.iter()
        .enumerate()
        .min_by_key(|(i, d)| (dist2(&d.frame), *i))
        .map(|(i, _)| i)
}

/// 按边内缩间隙：与 `work` 对应边重合的边在 `outer` 为 true 时内缩 `gap`，否则不动；
/// 其余（与相邻窗口相接的）边，左/上内缩 ⌈gap/2⌉、右/下内缩 ⌊gap/2⌋，使两窗之间恰好相距 `gap`。
/// 间隙过大、内缩后宽或高不足 1 时，该区域不加间隙，原样返回。
pub fn apply_gap(r: Rect, work: &Rect, gap: i32, outer: bool) -> Rect {
    // 用 i64 计算，过大的间隙不会溢出
    let gap = i64::from(gap);
    let outer_gap = if outer { gap } else { 0 };
    let inset = |on_edge: bool, inner: i64| if on_edge { outer_gap } else { inner };
    let left = inset(r.x == work.x, (gap + 1) / 2);
    let top = inset(r.y == work.y, (gap + 1) / 2);
    let right = inset(r.right() == work.right(), gap / 2);
    let bottom = inset(r.bottom() == work.bottom(), gap / 2);
    let w = i64::from(r.w) - left - right;
    let h = i64::from(r.h) - top - bottom;
    if w < 1 || h < 1 {
        return r;
    }
    // w、h 为正时 left、top 都小于原宽高，可安全转回 i32
    Rect {
        x: r.x + left as i32,
        y: r.y + top as i32,
        w: w as i32,
        h: h as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    fn display(frame: Rect, scale: f64) -> Display {
        Display {
            id: 0,
            frame,
            work: frame,
            scale,
        }
    }

    #[test]
    fn split_odd_width() {
        assert_eq!(split(0, 1707, Frac(0, 2), Frac(1, 2)), (0, 853));
        assert_eq!(split(0, 1707, Frac(1, 2), Frac(2, 2)), (853, 1707));
    }

    #[test]
    fn split_with_offset() {
        assert_eq!(split(100, 1000, Frac(1, 3), Frac(2, 3)), (433, 766));
    }

    #[test]
    fn gap_inner_odd() {
        let w = rect(0, 0, 1707, 1000);
        assert_eq!(
            apply_gap(rect(0, 0, 853, 1000), &w, 15, false),
            rect(0, 0, 846, 1000)
        );
        assert_eq!(
            apply_gap(rect(853, 0, 854, 1000), &w, 15, false),
            rect(861, 0, 846, 1000)
        );
    }

    #[test]
    fn gap_too_large_keeps_region() {
        // 宽 800 的可用区域，第一个四分之一（宽 200），间隙 150：内缩后宽为 -25，改为不加间隙
        let w = rect(0, 0, 800, 600);
        assert_eq!(
            apply_gap(rect(0, 0, 200, 600), &w, 150, true),
            rect(0, 0, 200, 600)
        );
        assert_eq!(
            apply_gap(rect(0, 0, 800, 100), &w, 80, true),
            rect(0, 0, 800, 100)
        );
        // 极大的间隙不溢出
        assert_eq!(
            apply_gap(rect(0, 0, 200, 600), &w, i32::MAX, true),
            rect(0, 0, 200, 600)
        );
        // 内缩后仍有正面积时照常内缩
        assert_eq!(
            apply_gap(rect(0, 0, 200, 600), &w, 100, true),
            rect(100, 100, 50, 400)
        );
    }

    #[test]
    fn gap_outer() {
        let w = rect(0, 0, 1707, 1000);
        assert_eq!(
            apply_gap(rect(0, 0, 853, 1000), &w, 15, true),
            rect(15, 15, 831, 970)
        );
    }

    #[test]
    fn to_native_rounds() {
        assert_eq!(display(rect(0, 0, 10, 10), 1.5).to_native(800.0), 1200);
        assert_eq!(display(rect(0, 0, 10, 10), 1.0).to_native(800.0), 800);
        assert_eq!(display(rect(0, 0, 10, 10), 1.25).to_native(15.0), 19);
    }

    #[test]
    fn portrait() {
        assert!(display(rect(0, 0, 1080, 1920), 1.0).is_portrait());
        assert!(!display(rect(0, 0, 1707, 1000), 1.0).is_portrait());
    }

    #[test]
    fn sort_left_to_right_then_top() {
        let mut ds = vec![
            display(rect(1920, 0, 1920, 1080), 1.0),
            display(rect(0, 0, 1920, 1080), 1.0),
            display(rect(0, -1080, 1920, 1080), 1.0),
        ];
        sort_displays(&mut ds);
        let origins: Vec<(i32, i32)> = ds.iter().map(|d| (d.frame.x, d.frame.y)).collect();
        assert_eq!(origins, vec![(0, -1080), (0, 0), (1920, 0)]);
    }

    #[test]
    fn display_for_max_overlap() {
        let ds = vec![
            display(rect(0, 0, 1707, 1000), 1.0),
            display(rect(1707, 0, 2560, 1440), 1.0),
        ];
        assert_eq!(display_for(&rect(1500, 100, 800, 600), &ds), Some(1));
    }

    #[test]
    fn display_for_offscreen_window_picks_nearest() {
        let ds = vec![
            display(rect(0, 0, 1707, 1000), 1.0),
            display(rect(1707, 0, 2560, 1440), 1.0),
        ];
        assert_eq!(display_for(&rect(6000, 100, 800, 600), &ds), Some(1));
    }

    #[test]
    fn display_for_empty() {
        assert_eq!(display_for(&rect(0, 0, 10, 10), &[]), None);
    }
}
