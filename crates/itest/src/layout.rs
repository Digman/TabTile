//! `layout` 子命令：在真实窗口上用 `tabtile::pipeline::apply` 执行布局动作，核对回读结果。
//!
//! 期望值多数由 `tabtile_core::layout::compute` 按相同输入算出；缩放、间隙、连按与恢复另用独立数值核对。

use tabtile::pipeline::{RealOps, Session, apply};
use tabtile_core::action::{Action, Command};
use tabtile_core::config::Config;
use tabtile_core::custom::CustomSize;
use tabtile_core::geometry::{Frac, display_for, split};
use tabtile_core::layout::{LayoutInput, Outcome, compute, fit_min_size, place_unresizable};
use tabtile_platform::{Display, Rect, Window};

#[cfg(target_os = "macos")]
use crate::mac as sys;
#[cfg(windows)]
use crate::win as sys;
use crate::{Cases, diff, out};

/// 测试配置：间隙 `gap`，自定义尺寸 0 为居中 800×600。
fn config(gap: f64) -> Config {
    let mut cfg = Config {
        language: tabtile_core::config::Language::ZhHans,
        ..Config::default()
    };
    cfg.layout.gap = gap;
    cfg.custom_sizes = vec![CustomSize {
        name: "800x600".into(),
        width: Some(800.0),
        height: Some(600.0),
        ..Default::default()
    }];
    cfg
}

/// 把窗口放到显示器 `d` 的起始矩形（可用区域偏移 (200,150)、800×600 原生单位），返回回读外框。
fn place(w: &Window, d: &Display) -> Option<Rect> {
    if tabtile_platform::window_info(w).is_ok_and(|i| i.maximized) {
        let _ = tabtile_platform::set_maximized(w, false);
        sys::wait(400);
    }
    tabtile_platform::set_frame(
        w,
        Rect {
            x: d.work.x + 200,
            y: d.work.y + 150,
            w: 800,
            h: 600,
        },
    )
    .ok()
}

/// 与 `apply` 相同的输入（当前显示器、连按次数 `step`）下 `compute` 的目标矩形；不移动时为 `None`。
pub(crate) fn expected(cmd: Command, cfg: &Config, step: u32, frame: Option<Rect>) -> Option<Rect> {
    let frame = frame?;
    let displays = tabtile_platform::displays();
    let current = display_for(&frame, &displays)?;
    match compute(&LayoutInput {
        command: cmd,
        step,
        window: frame,
        displays: &displays,
        current,
        settings: &cfg.layout,
        custom: &cfg.custom_sizes,
    }) {
        Outcome::Move { rect, .. } => Some(rect),
        _ => None,
    }
}

/// 执行一次 `apply`，与期望比较并打印用例行；返回回读外框。
fn check(
    c: &mut Cases,
    name: &str,
    w: &Window,
    cmd: Command,
    cfg: &Config,
    s: &mut Session,
    want: Option<Rect>,
) -> Option<Rect> {
    let after = apply(&RealOps, w, cmd, cfg, s).map(|r| r.after);
    match (want, &after) {
        (Some(e), Ok(Some(a))) => c.check(
            name,
            sys::rect_ok(e, *a),
            format!("expected={e:?} actual={a:?} diff={}", diff(e, *a)),
        ),
        _ => c.check(name, false, format!("expected={want:?} result={after:?}")),
    }
    after.ok().flatten()
}

/// 逐动作检查：37 个动作与自定义 800×600，各从起始矩形执行一次。
fn each_action(c: &mut Cases, label: &str, w: &Window, d0: &Display) {
    let cfg = config(0.0);
    let skip = [
        Action::Restore,
        Action::NextDisplay,
        Action::PreviousDisplay,
    ];
    let cmds = Action::ALL
        .iter()
        .filter(|a| !skip.contains(a))
        .map(|a| Command::Action(*a))
        .chain([Command::Custom(0)]);
    for cmd in cmds {
        let start = place(w, d0);
        check(
            c,
            &format!("{label}/{cmd:?}"),
            w,
            cmd,
            &cfg,
            &mut Session::new(),
            expected(cmd, &cfg, 0, start),
        );
    }
}

/// 与 compute 无关的数值核对：每块屏上自定义 800×600 的回读尺寸，以及间隙 10 时左右半屏之间的间距。
fn numeric(c: &mut Cases, label: &str, w: &Window) {
    let displays = tabtile_platform::displays();
    let cfg = config(0.0);
    for (i, d) in displays.iter().enumerate() {
        place(w, d);
        let got = apply(&RealOps, w, Command::Custom(0), &cfg, &mut Session::new())
            .ok()
            .and_then(|r| r.after)
            .map(|a| (a.w, a.h));
        let want = (
            (800.0 * d.scale).round() as i32,
            (600.0 * d.scale).round() as i32,
        );
        c.check(
            &format!("{label}/custom_size_d{i}"),
            got == Some(want),
            format!("scale={} want={want:?} got={got:?}", d.scale),
        );
    }
    let cfg = config(10.0);
    let half = |a: Action| {
        place(w, &displays[0]);
        apply(&RealOps, w, Command::Action(a), &cfg, &mut Session::new())
            .ok()
            .and_then(|r| r.after)
    };
    let (l, r) = (half(Action::LeftHalf), half(Action::RightHalf));
    let gap = l.zip(r).map(|(l, r)| r.x - l.right());
    let want = (10.0 * displays[0].scale).round() as i32;
    c.check(
        &format!("{label}/gap_10"),
        gap == Some(want),
        format!("left={l:?} right={r:?} gap={gap:?} want={want}"),
    );
}

/// 连按：左半 ½→⅔→⅓，居中半屏 ½→⅔，第一个三分之一依次换位置。
fn repeats(c: &mut Cases, w: &Window, d0: &Display) {
    let cfg = config(0.0);
    let span = |a: Frac, b: Frac| {
        let (x0, x1) = split(d0.work.x, d0.work.w, a, b);
        (x0, x1 - x0)
    };
    let f = Frac;
    let cases = [
        (
            "repeat_left_half",
            Action::LeftHalf,
            vec![
                span(f(0, 2), f(1, 2)),
                span(f(0, 3), f(2, 3)),
                span(f(0, 3), f(1, 3)),
            ],
        ),
        (
            "repeat_center_half",
            Action::CenterHalf,
            vec![span(f(1, 4), f(3, 4)), span(f(1, 6), f(5, 6))],
        ),
        (
            "repeat_first_third",
            Action::FirstThird,
            vec![
                span(f(0, 3), f(1, 3)),
                span(f(1, 3), f(2, 3)),
                span(f(2, 3), f(3, 3)),
            ],
        ),
    ];
    for (name, a, want) in cases {
        place(w, d0);
        let mut s = Session::new();
        let got: Vec<(i32, i32)> = want
            .iter()
            .filter_map(|_| {
                apply(&RealOps, w, Command::Action(a), &cfg, &mut s)
                    .ok()?
                    .after
                    .map(|r| (r.x, r.w))
            })
            .collect();
        c.check(name, got == want, format!("want={want:?} got={got:?}"));
    }
}

/// 恢复：左半后恢复回到起始矩形；Windows 上从最大化开始，恢复后重新最大化。
fn restore(c: &mut Cases, w: &Window, d0: &Display) {
    let cfg = config(0.0);
    let start = place(w, d0);
    let mut s = Session::new();
    let _ = apply(&RealOps, w, Command::Action(Action::LeftHalf), &cfg, &mut s);
    let back = apply(&RealOps, w, Command::Action(Action::Restore), &cfg, &mut s)
        .ok()
        .and_then(|r| r.after);
    let pass = start.zip(back).is_some_and(|(a, b)| diff(a, b) == 0);
    c.check("restore", pass, format!("start={start:?} back={back:?}"));
    #[cfg(windows)]
    {
        place(w, d0);
        let _ = tabtile_platform::set_maximized(w, true);
        sys::wait(400);
        let mut s = Session::new();
        let half =
            apply(&RealOps, w, Command::Action(Action::LeftHalf), &cfg, &mut s).map(|r| r.outcome);
        let back =
            apply(&RealOps, w, Command::Action(Action::Restore), &cfg, &mut s).map(|r| r.outcome);
        sys::wait(400);
        let zoomed = tabtile_platform::window_info(w).is_ok_and(|i| i.maximized);
        c.check(
            "restore_maximized",
            zoomed,
            format!("left_half={half:?} restore={back:?} zoomed={zoomed}"),
        );
        let _ = tabtile_platform::set_maximized(w, false);
        sys::wait(400);
    }
}

/// 特殊窗口：限制最小尺寸的窗口按 fit_min_size 落位；不可缩放的窗口尺寸不变、按 place_unresizable 居中。
fn special(c: &mut Cases) {
    let cfg = config(0.0);
    let frame = |w: &Window| tabtile_platform::window_info(w).ok().map(|i| i.frame);
    match sys::open_host("tabtile-itest-min", &["--min-size", "900x700"]) {
        Some(m) => {
            let t = expected(Command::Action(Action::FirstThird), &cfg, 0, frame(&m));
            let a = apply(
                &RealOps,
                &m,
                Command::Action(Action::FirstThird),
                &cfg,
                &mut Session::new(),
            )
            .ok()
            .and_then(|r| r.after);
            let displays = tabtile_platform::displays();
            let pass = t.zip(a).is_some_and(|(t, a)| {
                let work = display_for(&t, &displays).map(|i| displays[i].work);
                a.w > t.w && work.is_some_and(|work| a == fit_min_size(t, (a.w, a.h), &work))
            });
            c.check("min_size_fit", pass, format!("target={t:?} actual={a:?}"));
        }
        None => c.check("min_size_fit", false, "等不到 tabtile-itest-min"),
    }
    match sys::open_host("tabtile-itest-fixed", &["--fixed"]) {
        Some(f) => {
            let before = frame(&f);
            let t = expected(Command::Action(Action::LeftHalf), &cfg, 0, before);
            let a = apply(
                &RealOps,
                &f,
                Command::Action(Action::LeftHalf),
                &cfg,
                &mut Session::new(),
            )
            .ok()
            .and_then(|r| r.after);
            let want = t.zip(before).map(|(t, b)| place_unresizable(t, (b.w, b.h)));
            let pass = want.zip(a).is_some_and(|(e, a)| sys::rect_ok(e, a));
            c.check(
                "unresizable_centered",
                pass,
                format!("want={want:?} actual={a:?}"),
            );
        }
        None => c.check("unresizable_centered", false, "等不到 tabtile-itest-fixed"),
    }
}

/// Windows：对系统已判定无响应的窗口执行动作，应在 1 秒内返回错误，不能卡住调用方（等待对方恢复）。
#[cfg(windows)]
fn hung_window(c: &mut Cases) {
    let cfg = config(0.0);
    let Some(h) = sys::open_host("tabtile-itest-hang", &["--hang"]) else {
        c.check(
            "hung_window_not_blocking",
            false,
            "等不到 tabtile-itest-hang",
        );
        return;
    };
    // 宿主 0.5 秒后停住；系统约 5 秒后判定无响应
    let hung = (0..100).any(|_| {
        sys::wait(100);
        sys::is_hung(&h)
    });
    let started = std::time::Instant::now();
    let r = apply(
        &RealOps,
        &h,
        Command::Action(Action::LeftHalf),
        &cfg,
        &mut Session::new(),
    );
    let ms = started.elapsed().as_millis();
    c.check(
        "hung_window_not_blocking",
        hung && r.is_err() && ms < 1000,
        format!("hung={hung} elapsed_ms={ms} result={r:?}"),
    );
}

/// 全屏：macOS 原生全屏窗口先退出全屏再布局；Windows 无边框全屏（非白名单应用）返回 Unsupported 且窗口不变。
fn fullscreen(c: &mut Cases) {
    let cfg = config(0.0);
    let cmd = Command::Action(Action::LeftHalf);
    #[cfg(target_os = "macos")]
    match sys::open_host("tabtile-itest-full", &["--fullscreen"]) {
        Some(w) => {
            let mut entered = false;
            for _ in 0..80 {
                entered = tabtile_platform::window_info(&w).is_ok_and(|i| i.fullscreen);
                if entered {
                    break;
                }
                sys::wait(100);
            }
            let t = expected(
                cmd,
                &cfg,
                0,
                tabtile_platform::window_info(&w).ok().map(|i| i.frame),
            );
            let r = apply(&RealOps, &w, cmd, &cfg, &mut Session::new());
            let info = tabtile_platform::window_info(&w);
            let pass = entered
                && t.zip(info.as_ref().ok())
                    .is_some_and(|(t, i)| !i.fullscreen && sys::rect_ok(t, i.frame));
            c.check(
                "fullscreen_then_layout",
                pass,
                format!("entered={entered} target={t:?} result={r:?} info={info:?}"),
            );
        }
        None => c.check("fullscreen_then_layout", false, "等不到 tabtile-itest-full"),
    }
    #[cfg(windows)]
    match sys::open_host("tabtile-itest-fs", &["--borderless-fullscreen"]) {
        Some(w) => {
            sys::wait(500);
            let before = tabtile_platform::window_info(&w).map(|i| i.frame).ok();
            let r = apply(&RealOps, &w, cmd, &cfg, &mut Session::new());
            let after = tabtile_platform::window_info(&w).map(|i| i.frame).ok();
            let pass = matches!(r, Err(tabtile_platform::PlatformError::Unsupported(_)))
                && before.is_some()
                && before == after;
            c.check(
                "borderless_fullscreen_unsupported",
                pass,
                format!("result={r:?} before={before:?} after={after:?}"),
            );
        }
        None => c.check(
            "borderless_fullscreen_unsupported",
            false,
            "等不到 tabtile-itest-fs",
        ),
    }
}

/// 多显示器：0→1 下一块、1→0 上一块、0→1 与 1→0 移到第 N 块、display 1 上左半与自定义尺寸、
/// display 1 上从最大化开始左半；窗口已在第 N 块时“移到第 N 块”不动作。
fn multi(c: &mut Cases, label: &str, w: &Window) {
    let ds = tabtile_platform::displays();
    if ds.len() < 2 {
        out!("skipped: single display ({label})");
        return;
    }
    let cfg = config(0.0);
    let cases = [
        ("next_display", 0, Command::Action(Action::NextDisplay)),
        (
            "previous_display",
            1,
            Command::Action(Action::PreviousDisplay),
        ),
        ("to_display_2", 0, Command::Display(1)),
        ("to_display_1", 1, Command::Display(0)),
        ("d1_left_half", 1, Command::Action(Action::LeftHalf)),
        ("d1_custom_800x600", 1, Command::Custom(0)),
    ];
    for (name, from, cmd) in cases {
        let start = place(w, &ds[from]);
        check(
            c,
            &format!("{label}/{name}"),
            w,
            cmd,
            &cfg,
            &mut Session::new(),
            expected(cmd, &cfg, 0, start),
        );
    }
    let start = place(w, &ds[1]);
    let r = apply(&RealOps, w, Command::Display(1), &cfg, &mut Session::new());
    let after = tabtile_platform::window_info(w).map(|i| i.frame).ok();
    c.check(
        &format!("{label}/to_same_display_noop"),
        matches!(&r, Ok(rep) if rep.outcome == tabtile::pipeline::ApplyOutcome::NoOp)
            && start.is_some()
            && after == start,
        format!("result={r:?} start={start:?} after={after:?}"),
    );
    let start = place(w, &ds[1]);
    let _ = tabtile_platform::set_maximized(w, true);
    sys::wait(400);
    let cmd = Command::Action(Action::LeftHalf);
    check(
        c,
        &format!("{label}/d1_from_maximized"),
        w,
        cmd,
        &cfg,
        &mut Session::new(),
        expected(cmd, &cfg, 0, start),
    );
}

/// Windows：显示器缩放独立核对。DPI 感知宿主移到每块屏上，`scale × 96` 应等于 GetDpiForWindow；
/// 给了 `--expect-scales` 时，每块屏的 scale 还应等于用户在显示设置里配置的值。
#[cfg(windows)]
fn scales(c: &mut Cases, w: &Window, expect: Option<Vec<f64>>) {
    for (i, d) in tabtile_platform::displays().iter().enumerate() {
        place(w, d);
        sys::wait(300);
        let dpi = sys::window_dpi(w);
        let want = (d.scale * 96.0).round() as u32;
        c.check(
            &format!("dpi_d{i}"),
            dpi == want,
            format!("scale={} GetDpiForWindow={dpi}", d.scale),
        );
        if let Some(e) = &expect {
            let pass = e.get(i).is_some_and(|s| (s - d.scale).abs() < 0.01);
            c.check(
                &format!("expected_scale_d{i}"),
                pass,
                format!("scale={} expected={:?}", d.scale, e.get(i)),
            );
        }
    }
}

/// `layout` 子命令。参数：`[--expect-scales <s0,s1,…>]`（仅 Windows 使用）。
pub fn layout(args: &[String]) -> bool {
    let mut c = Cases::new();
    if !sys::prepare(&mut c) {
        return c.passed();
    }
    let expect_arg = args
        .iter()
        .position(|a| a == "--expect-scales")
        .and_then(|i| args.get(i + 1));
    let expect: Option<Vec<f64>> = match expect_arg {
        None => None,
        Some(v) => match v.split(',').map(|s| s.trim().parse::<f64>()).collect() {
            Ok(list) => Some(list),
            Err(_) => {
                c.check(
                    "expect_scales",
                    false,
                    format!("无法解析 --expect-scales {v}"),
                );
                return c.passed();
            }
        },
    };
    let displays = tabtile_platform::displays();
    out!("diag: displays={displays:?}");
    // 显式给了各屏缩放时，显示器数必须与之相同：缺屏不能当作单屏跳过
    if let Some(e) = &expect {
        c.check(
            "expected_display_count",
            e.len() == displays.len(),
            format!("expected={} actual={}", e.len(), displays.len()),
        );
    }
    let Some(d0) = displays.first() else {
        c.check("displays", false, "没有显示器");
        return c.passed();
    };
    #[cfg(target_os = "macos")]
    let hosts: [(&str, &str, &[&str]); 1] = [("A", "tabtile-itest-A", &[])];
    #[cfg(windows)]
    let hosts: [(&str, &str, &[&str]); 2] = [
        ("aware", "tabtile-itest-A", &[]),
        ("unaware", "tabtile-itest-U", &["--dpi-unaware"]),
    ];
    let mut first = None;
    for (label, title, extra) in hosts {
        let Some(w) = sys::open_host(title, extra) else {
            c.check(label, false, format!("等不到 {title}"));
            continue;
        };
        #[cfg(windows)]
        if first.is_none() {
            scales(&mut c, &w, expect.clone());
        }
        each_action(&mut c, label, &w, d0);
        numeric(&mut c, label, &w);
        multi(&mut c, label, &w);
        first.get_or_insert(w);
    }
    match &first {
        Some(w) => {
            repeats(&mut c, w, d0);
            restore(&mut c, w, d0);
        }
        None => c.check("host", false, "没有可用的测试宿主"),
    }
    special(&mut c);
    #[cfg(windows)]
    hung_window(&mut c);
    fullscreen(&mut c);
    sys::close_hosts();
    c.passed()
}
