//! 按住修饰键用鼠标移动 / 调整窗口（悬停模式：按住修饰键移动鼠标即拖动）的平台无关规则：
//! 修饰键配置的解析与校验、一次按住的判定（稳定期、起点、阈值、放弃、复核）、调整大小时抓的是哪条边或哪个角、
//! 按位移算出新外框。

use std::sync::atomic::{AtomicU32, Ordering};

use crate::geometry::Rect;
use crate::shortcut::Mods;

/// 调整大小时窗口的下限（平台原生单位：macOS 为 pt，Windows 为物理像素）；起始外框更小时以起始尺寸为下限。
pub const DRAG_MIN: (i32, i32) = (100, 60);
/// 拖动中两次写入窗口外框的最短间隔（毫秒）；结束时另写一次最终值。
pub const DRAG_APPLY_MS: u64 = 16;
/// 修饰键组合要保持不变这么久（毫秒），之后的移动才算数：组成 ⌃⌥⌘ 时中间短暂出现的 ⌥⌘ 不会触发调整大小。
pub const DRAG_SETTLE_MS: u64 = 100;
/// 光标离起点至少这么远（平台原生单位：macOS 为 pt，Windows 为物理像素）才判定起点下的窗口，挡住按快捷键时手轻碰鼠标。
pub const DRAG_THRESHOLD: i32 = 5;

/// 鼠标拖动窗口的设置：是否启用，移动与调整大小各用哪一组修饰键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragSettings {
    pub enabled: bool,
    pub move_mods: Mods,
    pub resize_mods: Mods,
}

/// 平台默认值：macOS 移动 ⌃⌘、调整大小 ⌃⌘⇧；Windows 移动 Alt、调整大小 Ctrl+Alt
/// （不用 Alt+Shift：它在不少 Windows 系统上是切换输入语言的系统热键）。默认开启。
pub fn default_drag(windows: bool) -> DragSettings {
    let m = |ctrl, alt, shift, cmd| Mods {
        ctrl,
        alt,
        shift,
        cmd,
    };
    if windows {
        DragSettings {
            enabled: true,
            move_mods: m(false, true, false, false),
            resize_mods: m(true, true, false, false),
        }
    } else {
        DragSettings {
            enabled: true,
            move_mods: m(true, false, false, true),
            resize_mods: m(true, false, true, true),
        }
    }
}

/// 解析只含修饰键的组合，如 `ctrl+cmd`；`win` 视为 `cmd`。
///
/// # Errors
/// 为空、含主键或未知名称、重复同一修饰键时返回说明。
pub fn parse_mods(text: &str) -> Result<Mods, String> {
    let mut mods = Mods::default();
    for part in text.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        let flag = match part.as_str() {
            "ctrl" => &mut mods.ctrl,
            "alt" => &mut mods.alt,
            "shift" => &mut mods.shift,
            "cmd" | "win" => &mut mods.cmd,
            other => return Err(crate::i18n::Lang::Zh.non_modifier(text, other)),
        };
        if std::mem::replace(flag, true) {
            return Err(crate::i18n::Lang::Zh.duplicate_mod(text, &part));
        }
    }
    Ok(mods)
}

/// 修饰键组合的规范写法：按 ctrl、alt、shift、cmd 的顺序用 `+` 连接（与快捷键的写法一致）。
pub fn mods_text(m: Mods) -> String {
    [
        (m.ctrl, "ctrl"),
        (m.alt, "alt"),
        (m.shift, "shift"),
        (m.cmd, "cmd"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, name)| *name)
    .collect::<Vec<_>>()
    .join("+")
}

/// 设置是否可用。
///
/// # Errors
/// 任一组没有修饰键，或两组相同时，返回给用户看的说明。
pub fn validate_drag(s: &DragSettings) -> Result<(), &'static str> {
    validate_drag_modifiers(s).map_err(|e| e.zh)
}

/// 校验拖动修饰键，供配置诊断及设置编辑器选择错误语言。
pub fn validate_drag_modifiers(s: &DragSettings) -> Result<(), crate::i18n::Label> {
    if s.move_mods == Mods::default() || s.resize_mods == Mods::default() {
        return Err(crate::i18n::NO_MODS);
    }
    if s.move_mods == s.resize_mods {
        return Err(crate::i18n::SAME_MODS);
    }
    Ok(())
}

/// 允许保存但值得提醒的组合：只用 Shift 时，按住 Shift 移动鼠标（如按住 Shift 选择多项）就会拖动窗口；
/// Windows 上只用 Win 松开时会弹出开始菜单。
pub fn drag_warning(m: Mods, windows: bool) -> Option<&'static str> {
    drag_warning_label(m, windows).map(|label| label.zh)
}

/// 返回当前组合的双语提醒；普通组合没有提示。
pub fn drag_warning_label(m: Mods, windows: bool) -> Option<crate::i18n::Label> {
    let only = |ctrl, alt, shift, cmd| {
        m == Mods {
            ctrl,
            alt,
            shift,
            cmd,
        }
    };
    if only(false, false, true, false) {
        Some(crate::i18n::SHIFT_DRAG)
    } else if windows && only(false, false, false, true) {
        Some(crate::i18n::WIN_DRAG)
    } else {
        None
    }
}

/// 拖动的种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragKind {
    Move,
    Resize,
}

/// 正好按住的修饰键对应哪种拖动；功能关闭或多按、少按修饰键时为 `None`。
pub fn drag_kind(pressed: Mods, s: &DragSettings) -> Option<DragKind> {
    if !s.enabled {
        None
    } else if pressed == s.move_mods {
        Some(DragKind::Move)
    } else if pressed == s.resize_mods {
        Some(DragKind::Resize)
    } else {
        None
    }
}

/// 调整大小时跟着光标动的边。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grip {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

/// 起点在窗口九宫格中的位置决定抓哪里：四角抓两条边，四边中段只抓那条边，
/// 正中一格按相对窗口中心落在哪个象限，抓最近的角。
pub fn grip_at(frame: Rect, x: i32, y: i32) -> Grip {
    // 0、1、2 分别为靠前、中段、靠后三分之一。
    let third = |pos: i32, start: i32, len: i32| {
        if pos < start + len / 3 {
            0
        } else if pos >= start + len * 2 / 3 {
            2
        } else {
            1
        }
    };
    let (col, row) = (third(x, frame.x, frame.w), third(y, frame.y, frame.h));
    if (col, row) == (1, 1) {
        let (cx, cy) = frame.center();
        return Grip {
            left: x < cx,
            right: x >= cx,
            top: y < cy,
            bottom: y >= cy,
        };
    }
    Grip {
        left: col == 0,
        right: col == 2,
        top: row == 0,
        bottom: row == 2,
    }
}

/// 一次进行中的拖动：起始外框、起点与抓取方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drag {
    kind: DragKind,
    grip: Grip,
    start: Rect,
    x0: i32,
    y0: i32,
    /// 调整大小时的宽高下限。
    min: (i32, i32),
}

impl Drag {
    /// 以 (x, y) 为起点，开始拖动外框为 `frame` 的窗口。
    pub fn begin(kind: DragKind, frame: Rect, x: i32, y: i32) -> Drag {
        Drag {
            kind,
            grip: grip_at(frame, x, y),
            start: frame,
            x0: x,
            y0: y,
            min: (DRAG_MIN.0.min(frame.w), DRAG_MIN.1.min(frame.h)),
        }
    }

    /// 应用自己声明的最小尺寸（与外框同一单位）：只会抬高下限，不会低于默认下限。
    pub fn with_min(mut self, w: i32, h: i32) -> Drag {
        self.min = (self.min.0.max(w), self.min.1.max(h));
        self
    }

    /// 抓取方式（调整大小时哪几条边跟着光标动）。
    pub fn grip(&self) -> Grip {
        self.grip
    }

    /// 光标移到 (x, y) 时窗口应有的外框。移动时整体平移；调整大小时只移动抓住的边，
    /// 对边不动，宽高不小于下限：默认为 `DRAG_MIN`（起始尺寸更小时以起始尺寸为下限，避免一抓就变大），
    /// 可由 `with_min` 抬高到应用声明的最小尺寸。
    pub fn frame_at(&self, x: i32, y: i32) -> Rect {
        let (dx, dy) = (x - self.x0, y - self.y0);
        let s = self.start;
        if self.kind == DragKind::Move {
            return Rect {
                x: s.x + dx,
                y: s.y + dy,
                ..s
            };
        }
        let (min_w, min_h) = self.min;
        let mut r = s;
        if self.grip.right {
            r.w = (s.w + dx).max(min_w);
        }
        if self.grip.left {
            r.w = (s.w - dx).max(min_w);
            r.x = s.right() - r.w;
        }
        if self.grip.bottom {
            r.h = (s.h + dy).max(min_h);
        }
        if self.grip.top {
            r.h = (s.h - dy).max(min_h);
            r.y = s.bottom() - r.h;
        }
        r
    }
}

/// `Hover` 每次输入后平台要做的事。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverStep {
    /// 什么也不做。
    Idle,
    /// 判定起点 (x, y) 下的窗口；平台判定后用同一 `id` 调用 `Hover::grabbed`，通过时以起点开始 `Drag`。
    Grab {
        id: u32,
        kind: DragKind,
        x: i32,
        y: i32,
    },
    /// 已抓住：按当前光标更新外框。
    Follow,
    /// 已抓住的拖动结束：按最后的光标位置写最终外框。
    End,
}

/// 一次按住所处的阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// 等稳定期过去、等起点或等光标离开起点。
    Waiting,
    /// 已请求平台判定起点下的窗口，等结果。
    Looking,
    /// 已抓住窗口。
    Grabbed,
    /// 已结束（放弃、判定不通过、已抓住后放弃）：这次按住内不再判定。
    Done,
}

/// 一次按住：从正好按住某组修饰键开始，到修饰键变化为止。
#[derive(Clone, Copy, Debug)]
struct Hold {
    id: u32,
    kind: DragKind,
    since_ms: u64,
    anchor: Option<(i32, i32)>,
    phase: Phase,
}

/// 悬停模式的按住状态机：输入修饰键变化、鼠标移动与放弃，输出平台要做的事。
/// 时间为平台的单调毫秒数，同一实例的各次输入要用同一时钟。
#[derive(Debug)]
pub struct Hover {
    settings: DragSettings,
    /// 最近一次记录的、实际按住的修饰键。
    pressed: Mods,
    /// 松开过某个修饰键、还没有全部松开：这期间不开始新的按住。
    locked: bool,
    hold: Option<Hold>,
}

/// 按住编号的来源，进程内唯一：策略变化时平台会新建 `Hover`，旧实例在途的判定结果不能按编号被新实例收下。
static NEXT_HOLD_ID: AtomicU32 = AtomicU32::new(1);

impl Hover {
    /// 按 `settings` 新建；初始时没有按住任何修饰键。
    pub fn new(settings: DragSettings) -> Hover {
        Hover {
            settings,
            pressed: Mods::default(),
            locked: false,
            hold: None,
        }
    }

    /// 修饰键变为 `pressed`。与上次相同（如 Windows 的自动重复）时不改变任何状态。
    /// 否则结束当前按住（已抓住时返回 `End`）；松开了任一修饰键时锁定到全部松开为止；
    /// 未锁定且正好是某一组时，以 `now_ms` 开始新的按住。
    pub fn mods(&mut self, pressed: Mods, now_ms: u64) -> HoverStep {
        if pressed == self.pressed {
            return HoverStep::Idle;
        }
        let old = self.pressed;
        let released = (old.ctrl && !pressed.ctrl)
            || (old.alt && !pressed.alt)
            || (old.shift && !pressed.shift)
            || (old.cmd && !pressed.cmd);
        self.pressed = pressed;
        if pressed == Mods::default() {
            self.locked = false;
        } else if released {
            self.locked = true;
        }
        let step = match self.hold.take() {
            Some(h) if h.phase == Phase::Grabbed => HoverStep::End,
            _ => HoverStep::Idle,
        };
        if !self.locked
            && let Some(kind) = drag_kind(pressed, &self.settings)
        {
            self.hold = Some(Hold {
                id: NEXT_HOLD_ID.fetch_add(1, Ordering::Relaxed),
                kind,
                since_ms: now_ms,
                anchor: None,
                phase: Phase::Waiting,
            });
        }
        step
    }

    /// 光标移到 (x, y)；`pressed` 为这次事件自带的修饰键，与记录的不同时按修饰键变化处理。
    /// 稳定期过后的第一次移动记为起点，离起点 `DRAG_THRESHOLD` 后返回 `Grab`；已抓住时返回 `Follow`。
    pub fn moved(&mut self, x: i32, y: i32, pressed: Mods, now_ms: u64) -> HoverStep {
        if pressed != self.pressed {
            return self.mods(pressed, now_ms);
        }
        let Some(h) = self.hold.as_mut() else {
            return HoverStep::Idle;
        };
        match h.phase {
            Phase::Grabbed => HoverStep::Follow,
            Phase::Looking | Phase::Done => HoverStep::Idle,
            Phase::Waiting if now_ms.saturating_sub(h.since_ms) < DRAG_SETTLE_MS => HoverStep::Idle,
            Phase::Waiting => {
                let Some((ax, ay)) = h.anchor else {
                    h.anchor = Some((x, y));
                    return HoverStep::Idle;
                };
                let (dx, dy) = (x - ax, y - ay);
                if dx * dx + dy * dy < DRAG_THRESHOLD * DRAG_THRESHOLD {
                    return HoverStep::Idle;
                }
                h.phase = Phase::Looking;
                HoverStep::Grab {
                    id: h.id,
                    kind: h.kind,
                    x: ax,
                    y: ay,
                }
            }
        }
    }

    /// 按住期间按了其他键或鼠标键、或 TabTile 自己的快捷键触发：这次按住内不再判定；已抓住时返回 `End`。
    pub fn abandon(&mut self) -> HoverStep {
        let Some(h) = self.hold.as_mut() else {
            return HoverStep::Idle;
        };
        let grabbed = h.phase == Phase::Grabbed;
        h.phase = Phase::Done;
        if grabbed {
            HoverStep::End
        } else {
            HoverStep::Idle
        }
    }

    /// 平台交回 `Grab { id, .. }` 的判定结果。`id` 仍是正在等结果的那次按住时，按 `ok` 转为已抓住或结束并返回 `true`；
    /// 否则返回 `false`：那次按住已结束或被放弃，调用方丢弃这个结果。
    pub fn grabbed(&mut self, id: u32, ok: bool) -> bool {
        match self.hold.as_mut() {
            Some(h) if h.id == id && h.phase == Phase::Looking => {
                h.phase = if ok { Phase::Grabbed } else { Phase::Done };
                true
            }
            _ => false,
        }
    }

    /// 是否需要观察鼠标（与按键）：有一次尚未结束的按住。
    pub fn listening(&self) -> bool {
        self.hold.is_some_and(|h| h.phase != Phase::Done)
    }

    /// 最近一次记录的、实际按住的修饰键。
    pub fn pressed(&self) -> Mods {
        self.pressed
    }
}

/// 应用按自己的尺寸限制改写了请求的尺寸后，窗口应写入的外框。`actual` 为应用实际接受的宽高，读不到时为 None。
/// 抓住左边（上边）时右边（下边）保持在请求时的位置，其余不变；请求外框由 `Drag::frame_at` 算出，对边已在固定位置。
/// 读不到实际尺寸时：位置取决于尺寸（抓左边或上边）的返回 None，表示这一帧不写位置；否则照请求外框。
pub fn anchored(requested: Rect, grip: Grip, actual: Option<(i32, i32)>) -> Option<Rect> {
    let Some((w, h)) = actual else {
        return (!grip.left && !grip.top).then_some(requested);
    };
    let mut r = Rect { w, h, ..requested };
    if grip.left {
        r.x = requested.right() - w;
    }
    if grip.top {
        r.y = requested.bottom() - h;
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mods_accepts_modifier_only() {
        assert_eq!(
            parse_mods("ctrl+cmd"),
            Ok(Mods {
                ctrl: true,
                cmd: true,
                ..Mods::default()
            })
        );
        assert_eq!(
            parse_mods("win+alt"),
            Ok(Mods {
                alt: true,
                cmd: true,
                ..Mods::default()
            })
        );
        assert!(parse_mods("").is_err());
        assert!(parse_mods("ctrl+a").is_err());
        assert!(parse_mods("ctrl+ctrl").is_err());
        assert_eq!(
            mods_text(parse_mods("cmd+shift+ctrl").unwrap()),
            "ctrl+shift+cmd"
        );
    }

    #[test]
    fn defaults_per_platform() {
        let mac = default_drag(false);
        assert!(mac.enabled);
        assert_eq!(mods_text(mac.move_mods), "ctrl+cmd");
        assert_eq!(mods_text(mac.resize_mods), "ctrl+shift+cmd");
        let win = default_drag(true);
        assert!(win.enabled);
        assert_eq!(mods_text(win.move_mods), "alt");
        assert_eq!(mods_text(win.resize_mods), "ctrl+alt");
    }

    #[test]
    fn drag_kind_exact_match_with_nested_sets() {
        // 一组修饰键包含另一组：⌃⌥⌘ 移动、⌥⌘ 调整大小。
        let s = DragSettings {
            enabled: true,
            move_mods: parse_mods("ctrl+alt+cmd").unwrap(),
            resize_mods: parse_mods("alt+cmd").unwrap(),
        };
        let m = |t: &str| parse_mods(t).unwrap();
        assert_eq!(drag_kind(m("ctrl+alt+cmd"), &s), Some(DragKind::Move));
        assert_eq!(drag_kind(m("alt+cmd"), &s), Some(DragKind::Resize));
        assert_eq!(drag_kind(m("ctrl+cmd"), &s), None);
        assert_eq!(drag_kind(m("alt+shift+cmd"), &s), None);
        assert_eq!(drag_kind(Mods::default(), &s), None);
        let off = DragSettings {
            enabled: false,
            ..s
        };
        assert_eq!(drag_kind(m("alt+cmd"), &off), None);
    }

    #[test]
    fn validate_and_warnings() {
        let mut s = default_drag(false);
        assert_eq!(validate_drag(&s), Ok(()));
        s.resize_mods = s.move_mods;
        assert_eq!(validate_drag(&s), Err("移动与调整大小的修饰键不能相同。"));
        s.move_mods = Mods::default();
        assert_eq!(validate_drag(&s), Err("至少选择一个修饰键。"));
        assert_eq!(
            drag_warning(parse_mods("shift").unwrap(), false),
            Some("只用 Shift 时，按住 Shift 移动鼠标就会拖动窗口。")
        );
        assert_eq!(
            drag_warning(parse_mods("cmd").unwrap(), true),
            Some("只用 Win 时，松开会弹出开始菜单。")
        );
        assert_eq!(drag_warning(parse_mods("cmd").unwrap(), false), None);
    }

    #[test]
    fn grip_nine_cells() {
        let f = Rect {
            x: 100,
            y: 100,
            w: 300,
            h: 300,
        };
        let g = |x, y| {
            let g = grip_at(f, x, y);
            (g.left, g.right, g.top, g.bottom)
        };
        assert_eq!(g(150, 150), (true, false, true, false)); // 左上角
        assert_eq!(g(250, 150), (false, false, true, false)); // 上边中段
        assert_eq!(g(350, 350), (false, true, false, true)); // 右下角
        assert_eq!(g(150, 250), (true, false, false, false)); // 左边中段
        assert_eq!(g(240, 240), (true, false, true, false)); // 正中、左上象限
        assert_eq!(g(260, 260), (false, true, false, true)); // 正中、右下象限
    }

    #[test]
    fn drag_frames() {
        let f = Rect {
            x: 100,
            y: 100,
            w: 300,
            h: 200,
        };
        assert_eq!(
            Drag::begin(DragKind::Move, f, 150, 150).frame_at(400, 50),
            Rect {
                x: 350,
                y: 0,
                w: 300,
                h: 200
            }
        );
        // 右下角：两边跟随。
        assert_eq!(
            Drag::begin(DragKind::Resize, f, 390, 290).frame_at(490, 370),
            Rect {
                x: 100,
                y: 100,
                w: 400,
                h: 280
            }
        );
        // 左边中段：只动左边，竖直位移忽略。
        assert_eq!(
            Drag::begin(DragKind::Resize, f, 110, 200).frame_at(50, 260),
            Rect {
                x: 40,
                y: 100,
                w: 360,
                h: 200
            }
        );
        // 左上角拉过头：按下限收住，右边与下边不动。
        assert_eq!(
            Drag::begin(DragKind::Resize, f, 110, 110).frame_at(2000, 2000),
            Rect {
                x: 300,
                y: 240,
                w: 100,
                h: 60
            }
        );
    }

    #[test]
    fn anchored_keeps_fixed_edges() {
        let f = Rect {
            x: 100,
            y: 100,
            w: 800,
            h: 600,
        };
        // 拖左边：请求宽 350，应用实际下限 500：右边保持 900。
        let d = Drag::begin(DragKind::Resize, f, 110, 400);
        let r = d.frame_at(560, 400);
        assert_eq!(
            r,
            Rect {
                x: 550,
                y: 100,
                w: 350,
                h: 600
            }
        );
        assert_eq!(
            anchored(r, d.grip(), Some((500, 600))),
            Some(Rect {
                x: 400,
                y: 100,
                w: 500,
                h: 600
            })
        );
        // 拖左上角：按实际尺寸靠住右边与下边。
        let d = Drag::begin(DragKind::Resize, f, 110, 110);
        let r = d.frame_at(700, 500);
        assert_eq!(
            anchored(r, d.grip(), Some((500, 400))),
            Some(Rect {
                x: 400,
                y: 300,
                w: 500,
                h: 400
            })
        );
        // 拖右下角：左上角本来就不动。
        let d = Drag::begin(DragKind::Resize, f, 890, 690);
        let r = d.frame_at(500, 400);
        assert_eq!(
            anchored(r, d.grip(), Some((500, 400))),
            Some(Rect {
                x: 100,
                y: 100,
                w: 500,
                h: 400
            })
        );
    }

    #[test]
    fn anchored_without_size_keeps_position_only_when_independent() {
        let f = Rect {
            x: 100,
            y: 100,
            w: 800,
            h: 600,
        };
        // 抓左边：位置取决于实际宽度，读不到尺寸时不给位置。
        let d = Drag::begin(DragKind::Resize, f, 110, 400);
        assert_eq!(anchored(d.frame_at(560, 400), d.grip(), None), None);
        // 抓上边：同理。
        let d = Drag::begin(DragKind::Resize, f, 450, 110);
        assert_eq!(anchored(d.frame_at(450, 300), d.grip(), None), None);
        // 抓右下角：位置与尺寸无关，照请求外框给出。
        let d = Drag::begin(DragKind::Resize, f, 890, 690);
        let r = d.frame_at(700, 500);
        assert_eq!(anchored(r, d.grip(), None), Some(r));
    }

    #[test]
    fn with_min_raises_floor_and_keeps_edge() {
        let f = Rect {
            x: 100,
            y: 100,
            w: 800,
            h: 600,
        };
        // 应用最小宽 500：从左边缩过了也停在 500，右边保持 900。
        let d = Drag::begin(DragKind::Resize, f, 110, 400).with_min(500, 400);
        assert_eq!(
            d.frame_at(560, 400),
            Rect {
                x: 400,
                y: 100,
                w: 500,
                h: 600
            }
        );
        // 下限小于默认下限时不降低默认下限。
        let d = Drag::begin(DragKind::Resize, f, 110, 110).with_min(50, 30);
        assert_eq!(
            d.frame_at(2000, 2000),
            Rect {
                x: 800,
                y: 640,
                w: 100,
                h: 60
            }
        );
        // 移动不受影响。
        let d = Drag::begin(DragKind::Move, f, 150, 150).with_min(900, 900);
        assert_eq!(
            d.frame_at(250, 250),
            Rect {
                x: 200,
                y: 200,
                w: 800,
                h: 600
            }
        );
    }

    /// macOS 默认的移动组 ⌃⌘。
    fn mv() -> Mods {
        parse_mods("ctrl+cmd").unwrap()
    }

    /// 一组包含另一组的两组修饰键：⌃⌥⌘ 移动、⌥⌘ 调整大小。
    fn custom() -> DragSettings {
        DragSettings {
            enabled: true,
            move_mods: parse_mods("ctrl+alt+cmd").unwrap(),
            resize_mods: parse_mods("alt+cmd").unwrap(),
        }
    }

    /// 从 `t0` 开始按住 `m`，过稳定期在 (0, 0) 记起点，再移到 (10, 0) 触发判定，返回判定的 id 与种类。
    fn grab_at(h: &mut Hover, m: Mods, t0: u64) -> (u32, DragKind) {
        assert_eq!(h.mods(m, t0), HoverStep::Idle);
        assert_eq!(h.moved(0, 0, m, t0 + DRAG_SETTLE_MS), HoverStep::Idle);
        let HoverStep::Grab { id, kind, x, y } = h.moved(10, 0, m, t0 + DRAG_SETTLE_MS + 10) else {
            panic!("应当开始判定");
        };
        assert_eq!((x, y), (0, 0));
        (id, kind)
    }

    #[test]
    fn hover_grabs_after_settle_and_threshold() {
        let mv = mv();
        let mut h = Hover::new(default_drag(false));
        assert_eq!(h.mods(mv, 0), HoverStep::Idle);
        assert!(h.listening());
        assert_eq!(h.moved(100, 100, mv, 99), HoverStep::Idle);
        assert_eq!(h.moved(100, 100, mv, 100), HoverStep::Idle);
        assert_eq!(h.moved(103, 103, mv, 110), HoverStep::Idle);
        let HoverStep::Grab { id, kind, x, y } = h.moved(104, 103, mv, 120) else {
            panic!("离起点 5 像素应当开始判定");
        };
        assert_eq!((kind, x, y), (DragKind::Move, 100, 100));
        assert_eq!(h.moved(110, 110, mv, 130), HoverStep::Idle);
        assert!(h.grabbed(id, true));
        assert_eq!(h.moved(120, 120, mv, 140), HoverStep::Follow);
        assert_eq!(h.mods(Mods::default(), 150), HoverStep::End);
        assert!(!h.listening());
    }

    #[test]
    fn hover_settle_restarts_on_change() {
        let mut h = Hover::new(default_drag(false));
        let ctrl = parse_mods("ctrl").unwrap();
        assert_eq!(h.mods(ctrl, 0), HoverStep::Idle);
        assert!(!h.listening());
        assert_eq!(h.mods(mv(), 60), HoverStep::Idle);
        assert_eq!(h.moved(0, 0, mv(), 150), HoverStep::Idle);
        assert_eq!(h.moved(50, 0, mv(), 155), HoverStep::Idle);
        // 160ms 才记为起点：之前的移动不算，离 (50, 0) 不足阈值。
        assert_eq!(h.moved(50, 0, mv(), 160), HoverStep::Idle);
        assert_eq!(h.moved(53, 0, mv(), 170), HoverStep::Idle);
        assert!(matches!(
            h.moved(55, 0, mv(), 180),
            HoverStep::Grab { x: 50, y: 0, .. }
        ));
    }

    #[test]
    fn hover_key_abandons_before_grab() {
        let mut h = Hover::new(default_drag(false));
        assert_eq!(h.mods(mv(), 0), HoverStep::Idle);
        assert_eq!(h.moved(0, 0, mv(), 100), HoverStep::Idle);
        assert_eq!(h.abandon(), HoverStep::Idle);
        assert!(!h.listening());
        assert_eq!(h.moved(300, 300, mv(), 200), HoverStep::Idle);
    }

    #[test]
    fn hover_abandon_after_grab_ends() {
        let mut h = Hover::new(default_drag(false));
        let (id, _) = grab_at(&mut h, mv(), 0);
        assert!(h.grabbed(id, true));
        assert_eq!(h.abandon(), HoverStep::End);
        assert!(!h.listening());
        assert_eq!(h.moved(300, 300, mv(), 500), HoverStep::Idle);
    }

    #[test]
    fn hover_release_one_locks_until_all_up() {
        let s = custom();
        let mut h = Hover::new(s);
        let (id, kind) = grab_at(&mut h, s.move_mods, 0);
        assert_eq!(kind, DragKind::Move);
        assert!(h.grabbed(id, true));
        // 先抬起 ⌃：剩下的 ⌥⌘ 正好是调整大小，但不触发。
        assert_eq!(h.mods(s.resize_mods, 200), HoverStep::End);
        assert!(!h.listening());
        assert_eq!(h.moved(0, 0, s.resize_mods, 400), HoverStep::Idle);
        assert_eq!(h.moved(100, 0, s.resize_mods, 410), HoverStep::Idle);
        assert_eq!(h.mods(Mods::default(), 500), HoverStep::Idle);
        let (_, kind) = grab_at(&mut h, s.resize_mods, 600);
        assert_eq!(kind, DragKind::Resize);
    }

    #[test]
    fn hover_adding_modifier_starts_fresh() {
        let s = custom();
        let mut h = Hover::new(s);
        let (id, kind) = grab_at(&mut h, s.resize_mods, 0);
        assert_eq!(kind, DragKind::Resize);
        assert!(h.grabbed(id, true));
        assert_eq!(h.mods(s.move_mods, 200), HoverStep::End);
        assert!(h.listening());
        assert_eq!(h.moved(0, 0, s.move_mods, 250), HoverStep::Idle);
        assert_eq!(h.moved(100, 0, s.move_mods, 260), HoverStep::Idle);
        let (new_id, kind) = grab_at(&mut h, s.move_mods, 200);
        assert_eq!(kind, DragKind::Move);
        assert_ne!(new_id, id);
    }

    #[test]
    fn hover_event_mods_mismatch_ends() {
        let mut h = Hover::new(default_drag(false));
        let (id, _) = grab_at(&mut h, mv(), 0);
        assert!(h.grabbed(id, true));
        assert_eq!(h.moved(50, 50, Mods::default(), 300), HoverStep::End);
        assert!(!h.listening());
    }

    #[test]
    fn hover_stale_lookup_ignored() {
        let mut h = Hover::new(default_drag(false));
        let (id, _) = grab_at(&mut h, mv(), 0);
        assert_eq!(h.mods(Mods::default(), 200), HoverStep::Idle);
        assert!(!h.grabbed(id, true));
        assert_eq!(h.moved(50, 50, Mods::default(), 300), HoverStep::Idle);
    }

    #[test]
    fn hover_failed_lookup_done_for_hold() {
        let mut h = Hover::new(default_drag(false));
        let (id, _) = grab_at(&mut h, mv(), 0);
        assert!(h.grabbed(id, false));
        assert!(!h.listening());
        assert_eq!(h.moved(300, 300, mv(), 400), HoverStep::Idle);
        assert_eq!(h.mods(Mods::default(), 500), HoverStep::Idle);
        let (new_id, _) = grab_at(&mut h, mv(), 600);
        assert_ne!(new_id, id);
    }

    #[test]
    fn hover_unchanged_mods_keeps_hold() {
        let mut h = Hover::new(default_drag(false));
        assert_eq!(h.mods(mv(), 0), HoverStep::Idle);
        // Windows 按住修饰键时的自动重复：组合不变，稳定期不重新计时。
        assert_eq!(h.mods(mv(), 80), HoverStep::Idle);
        assert_eq!(h.moved(0, 0, mv(), 100), HoverStep::Idle);
        assert!(matches!(
            h.moved(10, 0, mv(), 110),
            HoverStep::Grab { x: 0, y: 0, .. }
        ));
        assert_eq!(h.pressed(), mv());
    }

    #[test]
    fn hover_ids_unique_across_instances() {
        // 策略变化时平台会新建实例，旧实例在途的判定结果不能被新实例按编号收下。
        let mut a = Hover::new(default_drag(false));
        let (old, _) = grab_at(&mut a, mv(), 0);
        let mut b = Hover::new(default_drag(false));
        let (new, _) = grab_at(&mut b, mv(), 0);
        assert_ne!(old, new);
        assert!(!b.grabbed(old, true));
        assert!(b.grabbed(new, true));
    }

    #[test]
    fn hover_disabled_never_holds() {
        let off = DragSettings {
            enabled: false,
            ..default_drag(false)
        };
        let mut h = Hover::new(off);
        assert_eq!(h.mods(mv(), 0), HoverStep::Idle);
        assert!(!h.listening());
        assert_eq!(h.moved(0, 0, mv(), 200), HoverStep::Idle);
        assert_eq!(h.moved(100, 0, mv(), 210), HoverStep::Idle);
    }
}
