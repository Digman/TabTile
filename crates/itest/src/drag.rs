//! `drag` 子命令：按住修饰键、只移动鼠标来移动 / 调整窗口的端到端用例（悬停模式）。
//!
//! 宿主起始外框为主显示器可用区域左上角偏移 (200, 150) 的 800×600。按住修饰键后等过稳定期，第一次移动的位置是起点；
//! 期望外框用核心 `Drag` 按同样的起点与终点计算。Windows 注入坐标要归一化到 0..=65535，有舍入误差，比较允许 `TOL` 像素。
//! “点击传给宿主”看宿主 `--log-mouse` 日志是否新增 `mousedown` / `mouseup`。

use std::path::{Path, PathBuf};
use std::time::Duration;

use tabtile_core::config::Config;
use tabtile_core::drag::{DRAG_SETTLE_MS, Drag, DragKind, parse_mods};
use tabtile_platform::Rect;

#[cfg(target_os = "macos")]
use crate::mac as sys;
#[cfg(target_os = "macos")]
use crate::mac_switcher as input;
use crate::record::{Mod, hold};
use crate::settings::{case_app, other_app_front};
use crate::switcher::{App, base_config, plat};
#[cfg(windows)]
use crate::win as sys;
#[cfg(windows)]
use crate::win_switcher as input;
use crate::{Cases, harness, out};

/// 两个平台的默认修饰键（与 `default_drag` 一致）与用例用到的其他组合。
#[cfg(target_os = "macos")]
mod mods {
    use crate::record::Mod;
    pub const MOVE: &[Mod] = &[Mod::Ctrl, Mod::Cmd];
    pub const RESIZE: &[Mod] = &[Mod::Ctrl, Mod::Shift, Mod::Cmd];
    /// 比移动组多按一个修饰键。
    pub const MOVE_PLUS: &[Mod] = &[Mod::Ctrl, Mod::Alt, Mod::Cmd];
    /// 自定义的两组：移动组包含调整组。
    pub const CUSTOM: (&str, &str) = ("ctrl+alt+cmd", "alt+cmd");
    pub const CUSTOM_MOVE: &[Mod] = &[Mod::Ctrl, Mod::Alt, Mod::Cmd];
    pub const CUSTOM_RESIZE: &[Mod] = &[Mod::Alt, Mod::Cmd];
    /// 移动组比调整组多出的修饰键。
    pub const CUSTOM_EXTRA: &[Mod] = &[Mod::Ctrl];
    /// 布局快捷键“左半屏”的主键（←）；默认绑定的修饰键正好是调整大小组。
    pub const LEFT: u16 = 123;
}
#[cfg(windows)]
mod mods {
    use crate::record::Mod;
    pub const MOVE: &[Mod] = &[Mod::Alt];
    pub const RESIZE: &[Mod] = &[Mod::Ctrl, Mod::Alt];
    /// 比移动、调整两组都多（不用 Alt+Shift：它在中文系统上是切换输入语言的热键）。
    pub const MOVE_PLUS: &[Mod] = &[Mod::Ctrl, Mod::Alt, Mod::Shift];
    /// 自定义的两组：移动组包含调整组。
    pub const CUSTOM: (&str, &str) = ("ctrl+alt+shift", "ctrl+alt");
    pub const CUSTOM_MOVE: &[Mod] = &[Mod::Ctrl, Mod::Alt, Mod::Shift];
    pub const CUSTOM_RESIZE: &[Mod] = &[Mod::Ctrl, Mod::Alt];
    /// 移动组比调整组多出的修饰键。
    pub const CUSTOM_EXTRA: &[Mod] = &[Mod::Shift];
    /// 布局快捷键“左半屏”的主键（`VK_LEFT`）；默认绑定的修饰键正好是调整大小组。
    pub const LEFT: u16 = 0x25;
}
use mods::*;

/// 等待常驻进程日志出现某行的上限。
const WAIT: Duration = Duration::from_secs(2);
/// 外框比较允许的误差（像素或点）。
const TOL: i32 = 2;
/// 测试宿主标题。
const TITLE: &str = "tabtile-drag-A";

/// 一个用例的环境：被测实例、宿主起始外框与宿主的鼠标日志。
struct Env<'a> {
    app: &'a App,
    start: Rect,
    log: &'a Path,
}

impl Env<'_> {
    /// 宿主中心点。
    fn center(&self) -> (i32, i32) {
        (
            self.start.x + self.start.w / 2,
            self.start.y + self.start.h / 2,
        )
    }

    /// 把宿主放回起始外框并置前，返回此刻宿主收到的左键按下与松开次数。
    fn reset(&self) -> (usize, usize) {
        let start = self.start;
        harness::on_main(move |_| {
            if let Some(w) = tabtile_platform::find_window(TITLE) {
                let _ = tabtile_platform::set_frame(&w, start);
            }
            sys::activate(TITLE);
        });
        std::thread::sleep(Duration::from_millis(300));
        (mousedowns(self.log), mouseups(self.log))
    }
}

/// 主显示器可用区域左上角偏移 (200, 150) 的 800×600。
fn start_frame() -> Option<Rect> {
    harness::on_main(|_| {
        tabtile_platform::displays().first().map(|d| Rect {
            x: d.work.x + 200,
            y: d.work.y + 150,
            w: 800,
            h: 600,
        })
    })
}

/// 宿主窗口当前外框。
fn frame() -> Option<Rect> {
    harness::on_main(|_| {
        tabtile_platform::find_window(TITLE)
            .and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| i.frame)
    })
}

/// 打开标题为 `title`、带左键日志的宿主（`extra` 为其他参数），返回日志路径。
fn open_host(root: &Path, title: &'static str, extra: &[&str]) -> Option<PathBuf> {
    let log = root.join(format!("{title}-mouse.log"));
    let mut args = vec!["--log-mouse".to_owned(), log.to_string_lossy().into_owned()];
    args.extend(extra.iter().map(|a| (*a).to_owned()));
    harness::on_main(move |_| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        sys::open_host(title, &args).is_some()
    })
    .then_some(log)
}

/// 宿主按 `--min-size 500x400` 声明的最小可见外框，由宿主 `--frame-log` 记录的初始外框换算，与被测拖动无关：
/// macOS 声明的是内容区最小尺寸（宿主初始内容区为 640×420，记录的是含标题栏的外框），加上标题栏高度；
/// Windows 声明的是含透明边框的窗口矩形（记录为“可见宽 可见高 窗口宽 窗口高”），减去边框。
fn declared_min(frame_log: &Path) -> Option<(i32, i32)> {
    let text = std::fs::read_to_string(frame_log).ok()?;
    let v: Vec<i32> = text
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse().ok())
        .collect();
    #[cfg(target_os = "macos")]
    return Some((500, 400 + v.get(1)? - 420));
    #[cfg(windows)]
    return Some((
        500 - (v.get(2)? - v.first()?),
        400 - (v.get(3)? - v.get(1)?),
    ));
}

/// 标题为 `title` 的窗口当前外框。
fn frame_of(title: &'static str) -> Option<Rect> {
    harness::on_main(move |_| {
        tabtile_platform::find_window(title)
            .and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| i.frame)
    })
}

/// 把标题为 `title` 的窗口放到 `r`（尺寸受宿主限制时只移动）并置前。
fn place(title: &'static str, r: Rect) {
    harness::on_main(move |_| {
        if let Some(w) = tabtile_platform::find_window(title) {
            let _ = tabtile_platform::set_frame(&w, r);
        }
        sys::activate(title);
    });
    std::thread::sleep(Duration::from_millis(300));
}

/// 结束刚打开的、标题为 `title` 的宿主（macOS 为最近启动的宿主进程）。
fn close_host(title: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = title;
        if let Some(pid) = newest_host_pid() {
            input::signal(pid as i32, "KILL");
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    #[cfg(windows)]
    kill_host(title);
}

/// 调整大小碰到应用的最小尺寸。先从右下角往里缩过下限，得到应用实际夹到的尺寸（这条路径左上角不动，不涉及靠边）；
/// 再从左边、左上角缩过下限：宽高都要夹到同一尺寸，右边、下边不动。
fn min_size(c: &mut Cases, root: &Path, e: &Env) {
    const MIN: &str = "tabtile-drag-S";
    let frame_log = root.join("tabtile-drag-S-frame.log");
    let frame_arg = frame_log.to_string_lossy().into_owned();
    if open_host(
        root,
        MIN,
        &["--min-size", "500x400", "--frame-log", &frame_arg],
    )
    .is_none()
    {
        c.check(
            "resize_min_size_keeps_edge",
            false,
            "打不开带最小尺寸的宿主",
        );
        return;
    }
    let s = e.start;
    place(MIN, s);
    let corner = (s.right() - 20, s.bottom() - 20);
    hover(RESIZE, corner, offset(corner, -450, -350));
    // 右下角缩小必须正好夹在宿主声明的最小外框，左上角不动。
    let declared = declared_min(&frame_log);
    let floor = frame_of(MIN).filter(|g| {
        near(
            Rect {
                w: g.w,
                h: g.h,
                ..s
            },
            *g,
        ) && declared.is_some_and(|(w, h)| (g.w - w).abs() <= TOL && (g.h - h).abs() <= TOL)
    });
    let Some(floor) = floor else {
        c.check(
            "resize_min_size_keeps_edge",
            false,
            format!(
                "右下角缩小没有夹在宿主声明的最小外框：start={s:?} declared={declared:?} got={:?}",
                frame_of(MIN)
            ),
        );
        close_host(MIN);
        return;
    };
    let clamped = |g: Rect, full_height: bool| {
        (g.right() - s.right()).abs() <= TOL
            && (g.bottom() - s.bottom()).abs() <= TOL
            && (g.w - floor.w).abs() <= TOL
            && (g.h - if full_height { s.h } else { floor.h }).abs() <= TOL
    };
    place(MIN, s);
    let from = (s.x + 20, s.y + s.h / 2);
    hover(RESIZE, from, offset(from, 450, 0));
    let got = frame_of(MIN);
    c.check(
        "resize_min_size_keeps_edge",
        got.is_some_and(|g| clamped(g, true)),
        format!("start={s:?} floor={floor:?} got={got:?}"),
    );
    place(MIN, s);
    let from = (s.x + 20, s.y + 20);
    hover(RESIZE, from, offset(from, 450, 350));
    let got = frame_of(MIN);
    c.check(
        "resize_min_size_top_left",
        got.is_some_and(|g| clamped(g, false)),
        format!("start={s:?} floor={floor:?} got={got:?}"),
    );
    close_host(MIN);
}

/// 调整大小碰到应用的最大尺寸（macOS）：贴住最大宽度的窗口从上边往外放大到超过最大高度，应用只接受到上限，
/// 这时“腾出空间再重试”不起作用（见 `apply_resize`）；拖动中途与结束时都必须夹在上限，下边、左右两边不动。
/// 上限外框 = 宿主声明的内容区最大尺寸加标题栏高度（由 `--frame-log` 记录的初始外框换算，同 `declared_min`）。
#[cfg(target_os = "macos")]
fn max_size(c: &mut Cases, root: &Path, e: &Env) {
    const MAX: &str = "tabtile-drag-M";
    let frame_log = root.join("tabtile-drag-M-frame.log");
    let frame_arg = frame_log.to_string_lossy().into_owned();
    let s = e.start;
    let max_arg = format!("{}x{}", s.w, s.h);
    if open_host(
        root,
        MAX,
        &["--max-size", &max_arg, "--frame-log", &frame_arg],
    )
    .is_none()
    {
        c.check(
            "resize_max_size_keeps_edge",
            false,
            "打不开带最大尺寸的宿主",
        );
        return;
    }
    let ceiling = std::fs::read_to_string(&frame_log)
        .ok()
        .and_then(|t| {
            t.split_whitespace()
                .nth(2)
                .and_then(|h| h.parse::<i32>().ok())
        })
        .map(|h| s.h + h - 420);
    place(MAX, s);
    let placed = frame_of(MAX);
    let from = (s.x + s.w / 2, s.y + 3);
    let to = offset(from, 0, -200);
    hold_mods(RESIZE, true);
    input::mouse_hover(from.0, from.1, RESIZE);
    steps(RESIZE, from, to);
    std::thread::sleep(Duration::from_millis(150));
    let mid = frame_of(MAX);
    hold_mods(RESIZE, false);
    std::thread::sleep(Duration::from_millis(300));
    let got = frame_of(MAX);
    let clamped = |g: Option<Rect>| {
        g.zip(placed).zip(ceiling).is_some_and(|((g, p), h)| {
            (g.bottom() - p.bottom()).abs() <= TOL
                && (g.x - p.x).abs() <= TOL
                && (g.w - p.w).abs() <= TOL
                && (g.h - h).abs() <= TOL
        })
    };
    c.check(
        "resize_max_size_keeps_edge",
        clamped(mid) && clamped(got),
        format!("placed={placed:?} ceiling_h={ceiling:?} mid={mid:?} got={got:?}"),
    );
    close_host(MAX);
}

/// 不能调整大小的窗口用调整组合移动：不触发（`drag: skip fixed`），窗口不动。
fn fixed(c: &mut Cases, root: &Path, e: &Env) {
    const FIXED: &str = "tabtile-drag-X";
    if open_host(root, FIXED, &["--fixed"]).is_none() {
        c.check("resize_fixed_passes", false, "打不开不可调整大小的宿主");
        return;
    };
    place(FIXED, e.start);
    let before = frame_of(FIXED);
    let mark = e.app.mark();
    let Some(b) = before else {
        c.check("resize_fixed_passes", false, "取不到宿主外框");
        close_host(FIXED);
        return;
    };
    let corner = (b.x + b.w - 20, b.y + b.h - 20);
    hover(RESIZE, corner, offset(corner, -80, -60));
    let got = frame_of(FIXED);
    let skipped = e.app.wait(mark, "drag: skip fixed", WAIT).is_some();
    c.check(
        "resize_fixed_passes",
        got.is_some_and(|g| near(g, b)) && skipped,
        format!("before={b:?} got={got:?} skipped={skipped}"),
    );
    close_host(FIXED);
}

/// 宿主收到的左键按下次数。
fn mousedowns(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .map(|s| s.lines().filter(|l| *l == "mousedown").count())
        .unwrap_or(0)
}

/// 录制快捷键期间按住移动组合，从设置窗口取消录制后（其间没有新的按键）立即移动鼠标：要能开始拖动。
fn record_cancel_then_drag(c: &mut Cases, e: &Env) {
    use tabtile_core::action::Action;
    use tabtile_core::binding::BindingTarget;
    use tabtile_ipc::ClientMsg;
    let Some((mut tx, rx)) = crate::settings::connect_settings(&e.app.config) else {
        c.check("record_cancel_then_drag", false, "连不上常驻进程");
        return;
    };
    let _ = crate::settings::wait_state(&rx, None);
    e.reset();
    let mark = e.app.mark();
    let target = BindingTarget::Action(Action::MoveDown);
    let started = tx.send(&ClientMsg::Record { seq: 1, target }).is_ok()
        && e.app
            .wait(mark, "ipc: record start", Duration::from_secs(3))
            .is_some();
    hold_mods(MOVE, true);
    let mark = e.app.mark();
    let cancelled = tx.send(&ClientMsg::CancelRecord).is_ok()
        && e.app
            .wait(mark, "ipc: record cancelled", Duration::from_secs(3))
            .is_some();
    let from = e.center();
    let to = offset(from, 80, 60);
    input::mouse_hover(from.0, from.1, MOVE);
    steps(MOVE, from, to);
    std::thread::sleep(Duration::from_millis(150));
    hold_mods(MOVE, false);
    std::thread::sleep(Duration::from_millis(300));
    let want = Drag::begin(DragKind::Move, e.start, from.0, from.1).frame_at(to.0, to.1);
    let got = frame();
    c.check(
        "record_cancel_then_drag",
        started && cancelled && got.is_some_and(|g| near(g, want)),
        format!("started={started} cancelled={cancelled} want={want:?} got={got:?}"),
    );
    drop(rx);
}

/// 宿主收到的左键松开次数。
fn mouseups(log: &Path) -> usize {
    std::fs::read_to_string(log)
        .map(|s| s.lines().filter(|l| *l == "mouseup").count())
        .unwrap_or(0)
}

/// 两个外框在 `TOL` 之内相同。
fn near(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() <= TOL
        && (a.y - b.y).abs() <= TOL
        && (a.w - b.w).abs() <= TOL
        && (a.h - b.h).abs() <= TOL
}

/// 按住或松开修饰键；没有修饰键时什么也不做。等待时长超过稳定期 `DRAG_SETTLE_MS`。
fn hold_mods(mods: &[Mod], down: bool) {
    if !mods.is_empty() {
        hold(mods, down);
        std::thread::sleep(Duration::from_millis(DRAG_SETTLE_MS + 50));
    }
}

/// 不按鼠标键、带 `mods` 分 5 步从 `from` 移到 `to`（不含 `from` 本身）。
fn steps(mods: &[Mod], from: (i32, i32), to: (i32, i32)) {
    for i in 1..=5 {
        input::mouse_hover(
            from.0 + (to.0 - from.0) * i / 5,
            from.1 + (to.1 - from.1) * i / 5,
            mods,
        );
    }
}

/// 按住 `mods`（已过稳定期），在 `from` 移动一次作为起点，再分 5 步移到 `to`，然后松开修饰键。
/// 返回松开之前主宿主的外框（检查实时跟随）。
fn hover(mods: &[Mod], from: (i32, i32), to: (i32, i32)) -> Option<Rect> {
    hold_mods(mods, true);
    input::mouse_hover(from.0, from.1, mods);
    steps(mods, from, to);
    std::thread::sleep(Duration::from_millis(150));
    let mid = frame();
    hold_mods(mods, false);
    std::thread::sleep(Duration::from_millis(300));
    mid
}

/// 按放一次非修饰键（macOS 键码 `mac`，Windows 虚拟键码 `win`），事件带上 `mods` 的标志。
fn tap_key(mac: u16, win: u16, mods: &[Mod]) {
    #[cfg(target_os = "macos")]
    {
        use objc2_core_graphics::CGEventFlags;
        let _ = win;
        // 方向键的真实按键事件带数字键盘与 Fn 标志，热键匹配会比对它们（见 `mac::post_ctrl_alt`）。
        let arrow = if (0x7B..=0x7E).contains(&mac) {
            CGEventFlags::MaskNumericPad | CGEventFlags::MaskSecondaryFn
        } else {
            CGEventFlags::empty()
        };
        let flags = (crate::record::flags(mods) | arrow).0;
        input::key(mac, true, flags, false);
        input::key(mac, false, flags, false);
    }
    #[cfg(windows)]
    {
        let _ = (mac, mods);
        input::keys(&[(win, true), (win, false)]);
    }
    std::thread::sleep(Duration::from_millis(100));
}

/// F18：没有绑定任何功能的非修饰键（macOS 键码 79，Windows `VK_F18`）。
const F18: (u16, u16) = (79, 0x81);

/// 加 (dx, dy)。
fn offset(p: (i32, i32), dx: i32, dy: i32) -> (i32, i32) {
    (p.0 + dx, p.1 + dy)
}

/// 应当触发：按住 `mods` 从起点 `from` 移到 `to`，外框按核心规则变化，并且松开修饰键之前已到位（实时跟随）。
fn moved(
    c: &mut Cases,
    e: &Env,
    name: &str,
    mods: &[Mod],
    kind: DragKind,
    from: (i32, i32),
    to: (i32, i32),
) {
    e.reset();
    let mid = hover(mods, from, to);
    let want = Drag::begin(kind, e.start, from.0, from.1).frame_at(to.0, to.1);
    let got = frame();
    c.check(
        name,
        mid.is_some_and(|m| near(m, want)) && got.is_some_and(|g| near(g, want)),
        format!("want={want:?} mid={mid:?} got={got:?}"),
    );
}

/// 不应触发：按住 `mods` 移动鼠标后外框不变。
fn passed(c: &mut Cases, e: &Env, name: &str, mods: &[Mod]) {
    e.reset();
    let from = e.center();
    hover(mods, from, offset(from, 120, 90));
    let got = frame();
    c.check(
        name,
        got.is_some_and(|g| near(g, e.start)),
        format!("got={got:?}"),
    );
}

/// 默认配置下的用例。
fn default_cases(c: &mut Cases, e: &Env) {
    let (s, center) = (e.start, e.center());
    moved(
        c,
        e,
        "move_follows_cursor",
        MOVE,
        DragKind::Move,
        center,
        offset(center, 150, 100),
    );
    let corner = (s.x + s.w - 20, s.y + s.h - 20);
    moved(
        c,
        e,
        "resize_bottom_right",
        RESIZE,
        DragKind::Resize,
        corner,
        offset(corner, 100, 80),
    );
    let left = (s.x + 20, s.y + s.h / 2);
    moved(
        c,
        e,
        "resize_left_edge",
        RESIZE,
        DragKind::Resize,
        left,
        offset(left, -60, 40),
    );
    let middle = offset(center, 10, 10);
    moved(
        c,
        e,
        "resize_center_quadrant",
        RESIZE,
        DragKind::Resize,
        middle,
        offset(middle, 50, 50),
    );
    // 九宫格的其余格子：四角、四边中段各一次独立的外框断言。
    for (name, fx, fy, dx, dy) in [
        ("resize_top_left", 20, 20, 60, 40),
        ("resize_top_edge", s.w / 2, 20, 30, 50),
        ("resize_top_right", s.w - 20, 20, -60, 40),
        ("resize_right_edge", s.w - 20, s.h / 2, 80, 30),
        ("resize_bottom_edge", s.w / 2, s.h - 20, 30, 70),
        ("resize_bottom_left", 20, s.h - 20, 50, 60),
    ] {
        let from = (s.x + fx, s.y + fy);
        moved(
            c,
            e,
            name,
            RESIZE,
            DragKind::Resize,
            from,
            offset(from, dx, dy),
        );
    }
    passed(c, e, "no_mods_hover_passes", &[]);
    passed(c, e, "extra_modifier_passes", MOVE_PLUS);

    // 离起点不到阈值：不抓窗口。
    e.reset();
    hold_mods(MOVE, true);
    input::mouse_hover(center.0, center.1, MOVE);
    input::mouse_hover(center.0 + 3, center.1 + 2, MOVE);
    std::thread::sleep(Duration::from_millis(150));
    hold_mods(MOVE, false);
    let got = frame();
    c.check(
        "below_threshold_passes",
        got.is_some_and(|g| near(g, s)),
        format!("got={got:?}"),
    );

    // 稳定期内的移动不算起点：按住后立即移动的两次不算，稳定之后的第一次移动才是起点。
    e.reset();
    let mid = offset(center, 60, 0);
    let end = offset(mid, 80, 60);
    hold(MOVE, true);
    input::mouse_hover(center.0, center.1, MOVE);
    input::mouse_hover(mid.0, mid.1, MOVE);
    std::thread::sleep(Duration::from_millis(DRAG_SETTLE_MS * 2));
    input::mouse_hover(mid.0, mid.1, MOVE);
    steps(MOVE, mid, end);
    std::thread::sleep(Duration::from_millis(150));
    hold_mods(MOVE, false);
    let want = Drag::begin(DragKind::Move, s, mid.0, mid.1).frame_at(end.0, end.1);
    let got = frame();
    c.check(
        "settle_ignores_early_moves",
        got.is_some_and(|g| near(g, want)),
        format!("want={want:?} got={got:?}"),
    );

    // 记下起点后按了其他键：这次按住内不再抓。
    e.reset();
    hold_mods(MOVE, true);
    input::mouse_hover(center.0, center.1, MOVE);
    tap_key(F18.0, F18.1, MOVE);
    steps(MOVE, center, offset(center, 120, 90));
    std::thread::sleep(Duration::from_millis(150));
    hold_mods(MOVE, false);
    let got = frame();
    c.check(
        "key_abandons",
        got.is_some_and(|g| near(g, s)),
        format!("got={got:?}"),
    );

    // 抓住后按了其他键：窗口停在当时的位置。
    e.reset();
    let mid = offset(center, 60, 40);
    let end = offset(center, 150, 100);
    hold_mods(MOVE, true);
    input::mouse_hover(center.0, center.1, MOVE);
    steps(MOVE, center, mid);
    std::thread::sleep(Duration::from_millis(150));
    tap_key(F18.0, F18.1, MOVE);
    steps(MOVE, mid, end);
    std::thread::sleep(Duration::from_millis(150));
    hold_mods(MOVE, false);
    let want = Drag::begin(DragKind::Move, s, center.0, center.1).frame_at(mid.0, mid.1);
    let got = frame();
    c.check(
        "key_after_grab_stops",
        got.is_some_and(|g| near(g, want)),
        format!("want={want:?} got={got:?}"),
    );

    // 按住期间点一下左键：点击照常传给宿主，这次按住内不再抓。
    let (n, u) = e.reset();
    hold_mods(MOVE, true);
    input::mouse_hover(center.0, center.1, MOVE);
    input::mouse_button(center.0, center.1, true, MOVE);
    input::mouse_button(center.0, center.1, false, MOVE);
    steps(MOVE, center, offset(center, 120, 90));
    std::thread::sleep(Duration::from_millis(150));
    hold_mods(MOVE, false);
    let got = frame();
    let (downs, ups) = (mousedowns(e.log) - n, mouseups(e.log) - u);
    c.check(
        "button_abandons",
        got.is_some_and(|g| near(g, s)) && downs == 1 && ups == 1,
        format!("got={got:?} downs={downs} ups={ups}"),
    );

    // 先按下左键（如拖文件）、再按住修饰键移动：按着鼠标键时不抓窗口；松开左键后继续按住修饰键移动，
    // 这次按住也已放弃，窗口不动。点击照常传给宿主，按放成对。
    let (n, u) = e.reset();
    let mid = offset(center, 60, 40);
    let end = offset(center, 150, 100);
    input::mouse_button(center.0, center.1, true, &[]);
    hold_mods(MOVE, true);
    for i in 1..=5 {
        input::mouse_drag(
            center.0 + (mid.0 - center.0) * i / 5,
            center.1 + (mid.1 - center.1) * i / 5,
            MOVE,
        );
    }
    input::mouse_button(mid.0, mid.1, false, MOVE);
    steps(MOVE, mid, end);
    std::thread::sleep(Duration::from_millis(150));
    hold_mods(MOVE, false);
    let got = frame();
    let (downs, ups) = (mousedowns(e.log) - n, mouseups(e.log) - u);
    c.check(
        "button_held_passes",
        got.is_some_and(|g| near(g, s)) && downs == 1 && ups == 1,
        format!("got={got:?} downs={downs} ups={ups}"),
    );

    // 漏掉修饰键松开（只 macOS 能构造）：抓住后来一个不带修饰键标志的移动，按事件复核结束拖动；
    // 之后再带移动组标志的移动属于新的按住，还在稳定期，窗口不再动。
    #[cfg(target_os = "macos")]
    {
        e.reset();
        let mark = e.app.mark();
        let mid = offset(center, 60, 40);
        let end = offset(center, 120, 80);
        hold_mods(MOVE, true);
        input::mouse_hover(center.0, center.1, MOVE);
        steps(MOVE, center, mid);
        std::thread::sleep(Duration::from_millis(150));
        input::mouse_hover(end.0, end.1, &[]);
        input::mouse_hover(end.0 + 50, end.1 + 50, MOVE);
        std::thread::sleep(Duration::from_millis(150));
        let got = frame();
        hold_mods(MOVE, false);
        let want = Drag::begin(DragKind::Move, s, center.0, center.1).frame_at(mid.0, mid.1);
        let ended = e.app.wait(mark, "drag: end", WAIT).is_some();
        c.check(
            "lost_release_recovers",
            got.is_some_and(|g| near(g, want)) && ended,
            format!("want={want:?} got={got:?} ended={ended}"),
        );
    }

    record_cancel_then_drag(c, e);

    // 连续两次按住：第二次从窗口的新位置算起。
    e.reset();
    let mid = offset(center, 50, 40);
    let end = offset(center, 100, 80);
    hover(MOVE, center, mid);
    hover(MOVE, mid, end);
    let want = Rect {
        x: s.x + 100,
        y: s.y + 80,
        ..s
    };
    let got = frame();
    c.check(
        "consecutive_holds",
        got.is_some_and(|g| near(g, want)),
        format!("want={want:?} got={got:?}"),
    );

    // 移动中松开修饰键：拖动结束，之后不带修饰键的移动不再带动窗口。
    e.reset();
    let mid = offset(center, 60, 30);
    let end = offset(center, 150, 100);
    hold_mods(MOVE, true);
    input::mouse_hover(center.0, center.1, MOVE);
    steps(MOVE, center, mid);
    std::thread::sleep(Duration::from_millis(150));
    hold_mods(MOVE, false);
    steps(&[], mid, end);
    std::thread::sleep(Duration::from_millis(300));
    let want = Rect {
        x: s.x + 60,
        y: s.y + 30,
        ..s
    };
    let got = frame();
    c.check(
        "release_ends_drag",
        got.is_some_and(|g| near(g, want)),
        format!("want={want:?} got={got:?}"),
    );
}

/// 目标应用无响应：拖它不能卡住输入，紧接着拖另一个正常窗口照常生效；拦截没有被系统停用。
#[cfg(target_os = "macos")]
fn hung_target(c: &mut Cases, root: &Path, e: &Env) {
    const HUNG: &str = "tabtile-drag-H";
    if open_host(root, HUNG, &["--signals"]).is_none() {
        c.check("hung_target_keeps_input", false, "打不开无响应宿主");
        return;
    }
    let frame_h = Rect {
        x: e.start.x + 850,
        y: e.start.y,
        w: 600,
        h: 400,
    };
    harness::on_main(move |_| {
        if let Some(w) = tabtile_platform::find_window(HUNG) {
            let _ = tabtile_platform::set_frame(&w, frame_h);
        }
    });
    let mark = e.app.mark();
    if let Some(pid) = newest_host_pid() {
        // SIGUSR2：宿主主线程停住 20 秒。
        input::signal(pid as i32, "USR2");
        std::thread::sleep(Duration::from_millis(300));
        let hc = (frame_h.x + 300, frame_h.y + 200);
        hover(MOVE, hc, offset(hc, 80, 60));
        let center = e.center();
        moved(
            c,
            e,
            "hung_target_keeps_input",
            MOVE,
            DragKind::Move,
            center,
            offset(center, 120, 90),
        );
        input::signal(pid as i32, "KILL");
    } else {
        c.check("hung_target_keeps_input", false, "取不到无响应宿主的进程号");
    }
    let disabled = e.app.since(mark, "drag: 鼠标拦截被系统停用");
    c.check(
        "hung_target_tap_kept",
        disabled.is_empty(),
        format!("{disabled:?}"),
    );
}

/// 全屏窗口不触发：常驻日志有 `drag: skip fullscreen`。最后运行：原生全屏会切到它自己的桌面。
#[cfg(target_os = "macos")]
fn fullscreen(c: &mut Cases, root: &Path, e: &Env) {
    const FULL: &str = "tabtile-drag-F";
    if open_host(root, FULL, &["--fullscreen"]).is_none() {
        c.check("fullscreen_passes", false, "打不开全屏宿主");
        return;
    }
    std::thread::sleep(Duration::from_secs(2));
    let mark = e.app.mark();
    let p = harness::on_main(|_| {
        tabtile_platform::displays()
            .first()
            .map(|d| (d.frame.x + d.frame.w / 2, d.frame.y + d.frame.h / 2))
    })
    .unwrap_or((800, 500));
    hover(MOVE, p, offset(p, 100, 80));
    let skipped = e.app.wait(mark, "drag: skip fullscreen", WAIT).is_some();
    c.check("fullscreen_passes", skipped, format!("skipped={skipped}"));
    if let Some(pid) = newest_host_pid() {
        input::signal(pid as i32, "KILL");
    }
    std::thread::sleep(Duration::from_secs(2));
}

/// 最近启动的测试宿主进程号（宿主共用同一个 bundle，按标题从窗口快照里区分不了）。
#[cfg(target_os = "macos")]
fn newest_host_pid() -> Option<u32> {
    let out = std::process::Command::new("/usr/bin/pgrep")
        .args(["-n", "-x", "TabTileTestHost"])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// 各平台专有的用例。
#[cfg(target_os = "macos")]
fn platform_cases(c: &mut Cases, root: &Path, e: &Env) {
    hung_target(c, root, e);
    fullscreen(c, root, e);
}

/// 标题为 `title` 的顶层窗口句柄。
#[cfg(windows)]
fn hwnd_of(title: &str) -> Option<windows::Win32::Foundation::HWND> {
    // SAFETY: 只读查找顶层窗口。
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowW(
            None,
            &windows::core::HSTRING::from(title),
        )
    }
    .ok()
}

/// 结束标题为 `title` 的宿主进程（包括无响应的），等它的窗口消失（最多 5 秒）。
#[cfg(windows)]
fn kill_host(title: &str) {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if let Some(h) = hwnd_of(title) {
        let mut pid = 0u32;
        // SAFETY: 只读查询窗口所属进程。
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        let _ = std::process::Command::new("taskkill")
            .args(["/f", "/pid", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    harness::wait_until(Duration::from_secs(5), || hwnd_of(title).is_none());
}

/// `title` 窗口的界面线程是否处于菜单模式。
#[cfg(windows)]
fn in_menu(title: &str) -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GUI_INMENUMODE, GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId,
    };
    let h = hwnd_of(title)?;
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 只读查询宿主界面线程的状态。
    unsafe {
        let tid = GetWindowThreadProcessId(h, None);
        GetGUIThreadInfo(tid, &mut info).ok()?;
    }
    Some(info.flags.0 & GUI_INMENUMODE.0 != 0)
}

/// 用 Alt 移动完、松开 Alt 后，目标窗口不能进入菜单模式（松开单独按下的 Alt 会激活菜单栏）。
/// 先单独按放一次 Alt 确认这一检测有效（应进入菜单模式），再按 Esc 退出后移动。
/// 屏蔽菜单时注入的无操作键不能被当作“按了其他键”：窗口要一直跟随到终点。
#[cfg(windows)]
fn alt_release(c: &mut Cases, root: &Path) {
    const MENU: &str = "tabtile-drag-M";
    if open_host(root, MENU, &["--menu"]).is_none() {
        c.check("alt_release_no_menu", false, "打不开带菜单栏的宿主");
        return;
    }
    let Some(f) = harness::on_main(|_| {
        sys::activate(MENU);
        tabtile_platform::find_window(MENU)
            .and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| i.frame)
    }) else {
        c.check("alt_release_no_menu", false, "取不到宿主外框");
        return;
    };
    std::thread::sleep(Duration::from_millis(300));
    hold_mods(MOVE, true);
    hold_mods(MOVE, false);
    std::thread::sleep(Duration::from_millis(300));
    let control = in_menu(MENU);
    c.check(
        "alt_release_detects_menu",
        control == Some(true),
        format!("in_menu={control:?}"),
    );
    crate::record::chord(&[], Some(0x1B));
    std::thread::sleep(Duration::from_millis(300));
    let p = (f.x + f.w / 2, f.y + f.h / 2);
    hover(MOVE, p, offset(p, 60, 40));
    let after = in_menu(MENU);
    // 这次 Alt 手势确实移动了窗口（不是因为没触发才没进菜单模式）；查询失败按失败处理。
    let moved_to = frame_of(MENU);
    let want = Rect {
        x: f.x + 60,
        y: f.y + 40,
        ..f
    };
    c.check(
        "alt_release_no_menu",
        after == Some(false) && moved_to.is_some_and(|g| near(g, want)),
        format!("in_menu={after:?} want={want:?} got={moved_to:?}"),
    );
    if after == Some(true) {
        // 退出菜单模式，不影响后续用例。
        crate::record::chord(&[], Some(0x1B));
    }
    kill_host(MENU);
}

/// 目标无响应：不触发（`drag: skip hung`），紧接着移动另一个正常窗口照常生效。
/// Windows 要窗口超过 5 秒不取消息才判为无响应；宿主默认位置与主宿主中心重叠，第二次拖动取主宿主右下部分。
/// 无响应宿主在锁定前台切换的状态下打开：它的“幽灵窗口”若在前台，虚拟机里注入的输入连普通点击都送不到其他窗口
/// （实测，与拖动无关），用例就测不到要测的东西。
#[cfg(windows)]
fn hung_target(c: &mut Cases, root: &Path, e: &Env) {
    use windows::Win32::UI::WindowsAndMessaging::{
        LSFW_LOCK, LSFW_UNLOCK, LockSetForegroundWindow,
    };
    const HUNG: &str = "tabtile-drag-H";
    e.reset();
    // SAFETY: 锁定前台切换，打开宿主后解锁。
    let _ = unsafe { LockSetForegroundWindow(LSFW_LOCK) };
    let opened = open_host(root, HUNG, &["--hang"]).is_some();
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: 解除上面的锁定。
    let _ = unsafe { LockSetForegroundWindow(LSFW_UNLOCK) };
    if !opened {
        c.check("hung_target_keeps_input", false, "打不开无响应宿主");
        return;
    }
    std::thread::sleep(Duration::from_secs(6));
    let Some(f) = harness::on_main(|_| {
        tabtile_platform::find_window(HUNG)
            .and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| i.frame)
    }) else {
        c.check("hung_target_keeps_input", false, "取不到无响应宿主外框");
        kill_host(HUNG);
        return;
    };
    let mark = e.app.mark();
    let hc = (f.x + f.w / 2, f.y + f.h / 2);
    hover(MOVE, hc, offset(hc, 80, 60));
    let skipped = e.app.wait(mark, "drag: skip hung", WAIT).is_some();
    c.check("hung_target_skipped", skipped, format!("skipped={skipped}"));
    // H 的幽灵窗口可能在前台；此时虚拟机里注入的输入连普通点击都送不到其他窗口（实测，与拖动无关），
    // 先结束 H，再立即移动主宿主：钩子线程、主线程与拖动状态都不能卡住。
    kill_host(HUNG);
    let s = e.start;
    let p = (s.x + s.w - 80, s.y + s.h - 80);
    moved(
        c,
        e,
        "hung_target_keeps_input",
        MOVE,
        DragKind::Move,
        p,
        offset(p, -120, -90),
    );
}

/// 无边框全屏窗口不触发：常驻日志有 `drag: skip fullscreen`。
#[cfg(windows)]
fn fullscreen(c: &mut Cases, root: &Path, e: &Env) {
    const FULL: &str = "tabtile-drag-F";
    if open_host(root, FULL, &["--borderless-fullscreen"]).is_none() {
        c.check("fullscreen_passes", false, "打不开全屏宿主");
        return;
    }
    let mark = e.app.mark();
    let p = harness::on_main(|_| {
        tabtile_platform::displays()
            .first()
            .map(|d| (d.frame.x + d.frame.w / 2, d.frame.y + d.frame.h / 2))
    })
    .unwrap_or((800, 500));
    let at = hwnd_of(FULL).map(|h| h.0 as usize);
    hover(MOVE, p, offset(p, 100, 80));
    let skipped = e.app.wait(mark, "drag: skip fullscreen", WAIT).is_some();
    c.check(
        "fullscreen_passes",
        skipped,
        format!("skipped={skipped} hwnd={at:?} point={p:?}"),
    );
    kill_host(FULL);
}

/// 按住左 Ctrl 与 Alt，再按放一次右 Ctrl：仍按住的是 Ctrl+Alt（调整大小组合），从右下角移动应调整大小，
/// 不能因为右 Ctrl 松开就把 Ctrl 当作已松开，也不能把右 Ctrl 当作“按了其他键”而放弃。
#[cfg(windows)]
fn one_side_ctrl(c: &mut Cases, e: &Env) {
    const RCTRL: u16 = 0xA3;
    let s = e.start;
    let corner = (s.x + s.w - 20, s.y + s.h - 20);
    let end = offset(corner, 60, 40);
    e.reset();
    hold_mods(RESIZE, true);
    crate::win_switcher::keys(&[(RCTRL, true)]);
    crate::win_switcher::keys(&[(RCTRL, false)]);
    std::thread::sleep(Duration::from_millis(150));
    input::mouse_hover(corner.0, corner.1, RESIZE);
    steps(RESIZE, corner, end);
    std::thread::sleep(Duration::from_millis(150));
    hold_mods(RESIZE, false);
    let want = Drag::begin(DragKind::Resize, s, corner.0, corner.1).frame_at(end.0, end.1);
    let got = frame();
    c.check(
        "one_side_ctrl_uses_held_mods",
        got.is_some_and(|g| near(g, want)),
        format!("want={want:?} got={got:?}"),
    );
}

/// 按住左右两个 Alt，再松开右 Alt：仍按住的是 Alt（移动组合），这时移动要能开始（鼠标钩子不能因右 Alt 松开而卸载）。
#[cfg(windows)]
fn one_side_alt(c: &mut Cases, e: &Env) {
    const LALT: u16 = 0xA4;
    const RALT: u16 = 0xA5;
    let s = e.start;
    let from = e.center();
    let to = offset(from, 90, 70);
    e.reset();
    crate::win_switcher::keys(&[(LALT, true), (RALT, true)]);
    crate::win_switcher::keys(&[(RALT, false)]);
    std::thread::sleep(Duration::from_millis(DRAG_SETTLE_MS + 50));
    input::mouse_hover(from.0, from.1, MOVE);
    steps(MOVE, from, to);
    std::thread::sleep(Duration::from_millis(150));
    let mid = frame();
    crate::win_switcher::keys(&[(LALT, false)]);
    std::thread::sleep(Duration::from_millis(300));
    let want = Drag::begin(DragKind::Move, s, from.0, from.1).frame_at(to.0, to.1);
    let got = frame();
    c.check(
        "one_side_alt_still_drags",
        mid.is_some_and(|m| near(m, want)) && got.is_some_and(|g| near(g, want)),
        format!("want={want:?} mid={mid:?} got={got:?}"),
    );
}

/// 目标窗口处理 `WM_GETMINMAXINFO` 很慢（未被判为无响应）时，移动不能因为查询最小尺寸而停顿：松开修饰键前已跟随到位。
#[cfg(windows)]
fn slow_minmax(c: &mut Cases, root: &Path, e: &Env) {
    const SLOW: &str = "tabtile-drag-L";
    if open_host(root, SLOW, &["--slow-minmax"]).is_none() {
        c.check("move_slow_minmax_follows", false, "打不开慢宿主");
        return;
    }
    let s = e.start;
    place(SLOW, s);
    let from = (s.x + s.w / 2, s.y + s.h / 2);
    let to = offset(from, 100, 80);
    hold_mods(MOVE, true);
    input::mouse_hover(from.0, from.1, MOVE);
    steps(MOVE, from, to);
    std::thread::sleep(Duration::from_millis(150));
    let mid = frame_of(SLOW);
    hold_mods(MOVE, false);
    let want = Drag::begin(DragKind::Move, s, from.0, from.1).frame_at(to.0, to.1);
    c.check(
        "move_slow_minmax_follows",
        mid.is_some_and(|m| near(m, want)),
        format!("want={want:?} mid={mid:?}"),
    );
    // 宿主可能仍在处理慢消息，等它处理完再结束，不影响后续用例。
    std::thread::sleep(Duration::from_secs(3));
    kill_host(SLOW);
}

/// 各平台专有的用例。
#[cfg(windows)]
fn platform_cases(c: &mut Cases, root: &Path, e: &Env) {
    one_side_ctrl(c, e);
    one_side_alt(c, e);
    slow_minmax(c, root, e);
    alt_release(c, root);
    hung_target(c, root, e);
    fullscreen(c, root, e);
}

/// 用 `cfg` 重启被测实例；失败时记一条失败用例并返回 `false`。
fn restart(c: &mut Cases, app: &mut App, name: &str, cfg: &Config) -> bool {
    app.start(c, name, cfg, &[])
}

/// 需要改配置的用例。
fn config_cases(c: &mut Cases, app: &mut App, start: Rect, log: &Path) {
    let mut cfg = base_config();
    cfg.ignored_apps = vec![sys::HOST_APP_ID.into()];
    // 启动就绪要求布局快捷键已启用：宿主被忽略，启动时先让另一个应用在前台。
    let close_other = other_app_front();
    let ready = restart(c, app, "ignored_app_passes", &cfg);
    close_other();
    if ready {
        passed(c, &Env { app, start, log }, "ignored_app_passes", MOVE);
    }

    let mut cfg = base_config();
    cfg.mouse_drag.enabled = false;
    if restart(c, app, "disabled_passes", &cfg) {
        passed(c, &Env { app, start, log }, "disabled_passes", MOVE);
    }

    let mut cfg = base_config();
    let (m, r) = CUSTOM;
    cfg.mouse_drag.move_mods = parse_mods(m).expect("合法的移动组");
    cfg.mouse_drag.resize_mods = parse_mods(r).expect("合法的调整组");
    if restart(c, app, "custom_nested_mods", &cfg) {
        let e = Env { app, start, log };
        let center = e.center();
        let mut sub = Cases::new();
        moved(
            &mut sub,
            &e,
            "custom_move",
            CUSTOM_MOVE,
            DragKind::Move,
            center,
            offset(center, 80, 60),
        );
        let corner = (start.x + start.w - 20, start.y + start.h - 20);
        moved(
            &mut sub,
            &e,
            "custom_resize",
            CUSTOM_RESIZE,
            DragKind::Resize,
            corner,
            offset(corner, 60, 40),
        );
        c.check(
            "custom_nested_mods",
            sub.passed(),
            "见 custom_move、custom_resize",
        );
        release_one_mod(c, &e);
        add_mod_switches_kind(c, &e);
    }

    // 布局快捷键与调整大小组共用修饰键：恢复默认的“左半屏”绑定。
    let mut cfg = base_config();
    let left = Config::default()
        .bindings
        .get(&tabtile_core::action::Action::LeftHalf)
        .cloned()
        .flatten();
    cfg.bindings
        .insert(tabtile_core::action::Action::LeftHalf, left);
    if restart(c, app, "layout_hotkey_abandons", &cfg) {
        layout_hotkey_abandons(c, &Env { app, start, log });
    }

    // 移动组含切换器的按住键（默认切换器为 ⌥Tab / Alt+Tab）：切换器显示中凑成移动组时不抓窗口。
    let mut cfg = base_config();
    cfg.mouse_drag.move_mods = parse_mods("ctrl+alt").expect("合法的移动组");
    cfg.mouse_drag.resize_mods = parse_mods("ctrl+alt+shift").expect("合法的调整组");
    if restart(c, app, "switcher_session_passes", &cfg) {
        switcher_session_passes(c, &Env { app, start, log });
    }
}

/// 按住 ⌥（Alt）按 Tab 打开切换器，再加按 ⌃（Ctrl）凑成移动组并移动鼠标：切换器显示中不抓窗口
/// （`drag: skip session`）。最后按 Esc 取消切换器，再松开修饰键。
fn switcher_session_passes(c: &mut Cases, e: &Env) {
    const ALT: &[Mod] = &[Mod::Alt];
    const CTRL: &[Mod] = &[Mod::Ctrl];
    const BOTH: &[Mod] = &[Mod::Ctrl, Mod::Alt];
    let center = e.center();
    e.reset();
    let mark = e.app.mark();
    hold_mods(ALT, true);
    tap_key(0x30, 0x09, ALT);
    std::thread::sleep(Duration::from_millis(300));
    crate::record::hold_over(ALT, CTRL, true);
    std::thread::sleep(Duration::from_millis(DRAG_SETTLE_MS * 2));
    input::mouse_hover(center.0, center.1, BOTH);
    steps(BOTH, center, offset(center, 120, 90));
    std::thread::sleep(Duration::from_millis(300));
    let got = frame();
    let skipped = e.app.wait(mark, "drag: skip session", WAIT).is_some();
    tap_key(0x35, 0x1B, BOTH);
    crate::record::hold_over(ALT, CTRL, false);
    hold_mods(ALT, false);
    std::thread::sleep(Duration::from_millis(300));
    c.check(
        "switcher_session_passes",
        got.is_some_and(|g| near(g, e.start)) && skipped,
        format!("start={:?} got={got:?} skipped={skipped}", e.start),
    );
}

/// 自定义两组（移动组包含调整组）：移动中只松开多出的那个修饰键，剩下的正好是调整组，但不能开始调整大小，
/// 要全部松开才重新判定。窗口停在松开时的位置，尺寸不变。
fn release_one_mod(c: &mut Cases, e: &Env) {
    let (s, center) = (e.start, e.center());
    let mid = offset(center, 60, 40);
    let end = offset(mid, 100, 80);
    e.reset();
    hold_mods(CUSTOM_MOVE, true);
    input::mouse_hover(center.0, center.1, CUSTOM_MOVE);
    steps(CUSTOM_MOVE, center, mid);
    std::thread::sleep(Duration::from_millis(150));
    crate::record::hold_over(CUSTOM_RESIZE, CUSTOM_EXTRA, false);
    std::thread::sleep(Duration::from_millis(DRAG_SETTLE_MS * 2));
    input::mouse_hover(mid.0, mid.1, CUSTOM_RESIZE);
    steps(CUSTOM_RESIZE, mid, end);
    std::thread::sleep(Duration::from_millis(150));
    let got = frame();
    hold_mods(CUSTOM_RESIZE, false);
    let want = Drag::begin(DragKind::Move, s, center.0, center.1).frame_at(mid.0, mid.1);
    c.check(
        "release_one_mod_no_resize",
        got.is_some_and(|g| near(g, want)),
        format!("want={want:?} got={got:?}"),
    );
}

/// 自定义两组：用调整组从右下角调整后加按多出的修饰键，换成移动组重新开始一次按住，从新起点移动。
fn add_mod_switches_kind(c: &mut Cases, e: &Env) {
    let s = e.start;
    let corner = (s.x + s.w - 20, s.y + s.h - 20);
    let a = offset(corner, 60, 40);
    let b = offset(a, -150, -100);
    e.reset();
    hold_mods(CUSTOM_RESIZE, true);
    input::mouse_hover(corner.0, corner.1, CUSTOM_RESIZE);
    steps(CUSTOM_RESIZE, corner, a);
    std::thread::sleep(Duration::from_millis(150));
    crate::record::hold_over(CUSTOM_RESIZE, CUSTOM_EXTRA, true);
    std::thread::sleep(Duration::from_millis(DRAG_SETTLE_MS * 2));
    input::mouse_hover(a.0, a.1, CUSTOM_MOVE);
    steps(CUSTOM_MOVE, a, b);
    std::thread::sleep(Duration::from_millis(150));
    let got = frame();
    hold_mods(CUSTOM_MOVE, false);
    let resized = Drag::begin(DragKind::Resize, s, corner.0, corner.1).frame_at(a.0, a.1);
    let want = Drag::begin(DragKind::Move, resized, a.0, a.1).frame_at(b.0, b.1);
    c.check(
        "add_mod_switches_kind",
        got.is_some_and(|g| near(g, want)),
        format!("resized={resized:?} want={want:?} got={got:?}"),
    );
}

/// 按住调整大小组（也是“左半屏”快捷键的修饰键），记下起点后按 ←：布局生效，这次按住内不再抓，
/// 之后再移动鼠标，窗口保持布局后的外框。
fn layout_hotkey_abandons(c: &mut Cases, e: &Env) {
    let center = e.center();
    e.reset();
    hold_mods(RESIZE, true);
    input::mouse_hover(center.0, center.1, RESIZE);
    input::mouse_hover(center.0 + 2, center.1 + 1, RESIZE);
    tap_key(LEFT, LEFT, RESIZE);
    std::thread::sleep(Duration::from_millis(500));
    let laid = frame();
    steps(RESIZE, offset(center, 2, 1), offset(center, 100, 80));
    std::thread::sleep(Duration::from_millis(150));
    let got = frame();
    hold_mods(RESIZE, false);
    c.check(
        "layout_hotkey_abandons",
        laid.is_some_and(|l| !near(l, e.start)) && got.zip(laid).is_some_and(|(g, l)| near(g, l)),
        format!("start={:?} laid={laid:?} got={got:?}", e.start),
    );
}

/// `drag` 子命令入口。
pub fn drag_e2e() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        let root = std::env::temp_dir().join("tabtile-itest-drag");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(&root);
        harness::on_main(|_| sys::close_hosts());
        plat::kill_all();
        let (Some(start), Some(log)) = (start_frame(), open_host(&root, TITLE, &[])) else {
            c.check("drag_host", false, "取不到显示器或打不开宿主");
            return false;
        };
        let mut app = case_app(&root, "app");
        if app.start(&mut c, "drag_start", &base_config(), &[]) {
            let env = Env {
                app: &app,
                start,
                log: &log,
            };
            #[cfg(target_os = "macos")]
            let mark = app.mark();
            default_cases(&mut c, &env);
            platform_cases(&mut c, &root, &env);
            min_size(&mut c, &root, &env);
            #[cfg(target_os = "macos")]
            max_size(&mut c, &root, &env);
            fixed(&mut c, &root, &env);
            // 拦截只应由本模块按需启停，不应被系统停用（停用通知处理不当会形成停用循环、占满主线程）。只有 macOS 有这一日志。
            #[cfg(target_os = "macos")]
            {
                let disabled = app.since(mark, "drag: 鼠标拦截被系统停用").len();
                c.check(
                    "tap_never_disabled",
                    disabled == 0,
                    format!("count={disabled}"),
                );
            }
            config_cases(&mut c, &mut app, start, &log);
        }
        plat::stop_app();
        harness::on_main(|_| sys::close_hosts());
        plat::kill_all();
        out!("drag: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}
