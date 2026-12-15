//! 切换器浮层两平台共用的配色。

/// sRGB 颜色，各分量 0–1，透明度为直通 alpha（未预乘）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

/// 浮层在一种外观（浅色或深色）下的全部颜色。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayTheme {
    /// 实底面板纵向渐变的上端；macOS 用液态玻璃或毛玻璃时不画实底。
    pub panel_top: Rgba,
    /// 实底面板纵向渐变的下端。
    pub panel_bottom: Rgba,
    /// 实底面板的外轮廓（1 物理像素）。
    pub outline: Rgba,
    /// 图标样式的选中环，以及标题列表、缩略图选中行或卡的描边。
    pub ring: Rgba,
    /// 选中环内，以及选中行或卡的填充。
    pub ring_fill: Rgba,
    /// 主文字（标题）。
    pub fg: Rgba,
    /// 次文字（应用名、按键提示）。
    pub fg2: Rgba,
    /// 角标（窗口数与状态）底板，上面是白字。
    pub badge: Rgba,
}

/// `0xRRGGBB` 加透明度。
fn rgb(v: u32, a: f64) -> Rgba {
    let c = |shift: u32| f64::from((v >> shift) & 0xFF) / 255.0;
    Rgba {
        r: c(16),
        g: c(8),
        b: c(0),
        a,
    }
}

/// 按外观取浮层颜色；`dark` 为系统当前是否深色。
pub fn overlay_theme(dark: bool) -> OverlayTheme {
    if dark {
        OverlayTheme {
            panel_top: rgb(0x30343A, 1.0),
            panel_bottom: rgb(0x24272D, 1.0),
            outline: rgb(0xFFFFFF, 0.20),
            ring: rgb(0x85B8FF, 1.0),
            ring_fill: rgb(0x85B8FF, 0.12),
            fg: rgb(0xF4F6F8, 1.0),
            fg2: rgb(0xC2C9D1, 1.0),
            badge: rgb(0x4A5059, 1.0),
        }
    } else {
        OverlayTheme {
            panel_top: rgb(0xF4F5F7, 1.0),
            panel_bottom: rgb(0xE8EBEF, 1.0),
            outline: rgb(0x000000, 0.14),
            ring: rgb(0x1763BF, 1.0),
            ring_fill: rgb(0x1763BF, 0.08),
            fg: rgb(0x20252C, 1.0),
            fg2: rgb(0x48515D, 1.0),
            badge: rgb(0x333338, 0.9),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::switcher::{RING_INSET, TILE};

    /// 把 `0xRRGGBB` 与透明度换算成 [`Rgba`]。
    fn hex(v: u32, a: f64) -> Rgba {
        let c = |s: u32| f64::from((v >> s) & 0xFF) / 255.0;
        Rgba {
            r: c(16),
            g: c(8),
            b: c(0),
            a,
        }
    }

    #[test]
    fn badge_colors_match_spec() {
        assert_eq!(overlay_theme(false).badge, hex(0x333338, 0.9));
        assert_eq!(overlay_theme(true).badge, hex(0x4A5059, 1.0));
    }

    #[test]
    fn light_theme_matches_spec() {
        let t = overlay_theme(false);
        assert_eq!(t.panel_top, hex(0xF4F5F7, 1.0));
        assert_eq!(t.panel_bottom, hex(0xE8EBEF, 1.0));
        assert_eq!(t.outline, hex(0x000000, 0.14));
        assert_eq!(t.ring, hex(0x1763BF, 1.0));
        assert_eq!(t.ring_fill, hex(0x1763BF, 0.08));
        assert_eq!(t.fg, hex(0x20252C, 1.0));
        assert_eq!(t.fg2, hex(0x48515D, 1.0));
    }

    #[test]
    fn dark_theme_matches_spec() {
        let t = overlay_theme(true);
        assert_eq!(t.panel_top, hex(0x30343A, 1.0));
        assert_eq!(t.panel_bottom, hex(0x24272D, 1.0));
        assert_eq!(t.outline, hex(0xFFFFFF, 0.20));
        assert_eq!(t.ring, hex(0x85B8FF, 1.0));
        assert_eq!(t.ring_fill, hex(0x85B8FF, 0.12));
        assert_eq!(t.fg, hex(0xF4F6F8, 1.0));
        assert_eq!(t.fg2, hex(0xC2C9D1, 1.0));
    }

    #[test]
    fn ring_is_156_inside_tile() {
        assert_eq!(TILE - 2.0 * RING_INSET, 156.0);
    }
}
