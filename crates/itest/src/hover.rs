//! `hover` 子命令：鼠标悬停聚焦的端到端用例。
//!
//! 启动两个测试宿主 A、B，分别放在主显示器可用区域的左半与右半。每个用例先把 A 切到前台、光标放在 A 中心，
//! 再按用例移动光标，看前台进程是否切到 B。光标移动用会产生鼠标事件的注入（`input::mouse_hover`）：
//! 悬停聚焦只响应真实的鼠标移动，`SetCursorPos` 之类不产生鼠标事件的移动不会触发它。

use std::time::{Duration, Instant};

use tabtile_core::config::Config;
use tabtile_core::hover_focus::HoverFocusSettings;
use tabtile_platform::Rect;

#[cfg(target_os = "macos")]
use crate::mac as sys;
#[cfg(target_os = "macos")]
use crate::mac_switcher as input;
use crate::record::{Mod, hold};
use crate::settings::case_app;
use crate::switcher::{App, Host, base_config, plat};
#[cfg(windows)]
use crate::win as sys;
#[cfg(windows)]
use crate::win_switcher as input;
use crate::{Cases, harness, out};

const TITLE_A: &str = "HF-A";
const TITLE_B: &str = "HF-B";
const TITLE_C: &str = "HF-C";
/// “前台仍是 A”类用例的观察时间：远大于默认等待时间 50 毫秒。
const QUIET: Duration = Duration::from_millis(600);
/// 期望切到 B 时的等待上限。
const SWITCH: Duration = Duration::from_millis(1500);

/// 三个宿主与它们放好后的外框：A、B 各占左右两半，C 是 A 左上角的小窗口（光标在 A、B 中心时不在 C 上）。
struct Env {
    a: Host,
    b: Host,
    c: Host,
    fa: Rect,
    fb: Rect,
}

/// 开启悬停聚焦、其余为默认值的受控配置。
fn hover_config(edit: impl FnOnce(&mut HoverFocusSettings)) -> Config {
    let mut cfg = base_config();
    cfg.hover_focus.enabled = true;
    edit(&mut cfg.hover_focus);
    cfg
}

/// 等到前台进程为 `pid`，最多等 `timeout`。
pub(crate) fn wait_front(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if plat::front_pid() == Some(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 分三步把光标从当前位置附近移到 `to`，每步产生一次鼠标移动事件；`mods` 为事件自带的修饰键（macOS）。
fn glide(from: (i32, i32), to: (i32, i32), mods: &[Mod]) {
    for i in 1..=3 {
        let x = from.0 + (to.0 - from.0) * i / 3;
        let y = from.1 + (to.1 - from.1) * i / 3;
        input::mouse_hover(x, y, mods);
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// 光标放到 A 中心，等这次移动引起的检查与可能的切换结束，再把 A 切到前台并等过一次检查：
/// 测试自己的切换与悬停聚焦的切换不同时进行（Windows 上两者的前台锁回退会互相干扰）。
fn prepare(e: &Env) -> bool {
    input::mouse_hover(e.fa.center().0, e.fa.center().1, &[]);
    std::thread::sleep(QUIET);
    let ok = plat::make_front(e.a) && wait_front(e.a.pid, Duration::from_secs(2));
    std::thread::sleep(QUIET);
    ok && plat::front_pid() == Some(e.a.pid)
}

/// 前台是否仍是 A（等过 `QUIET` 后读取）；返回值与读到的前台进程号。
fn still_a(e: &Env) -> (bool, Option<u32>) {
    std::thread::sleep(QUIET);
    let front = plat::front_pid();
    (front == Some(e.a.pid), front)
}

/// 移到 B 上停下，前台在 `SWITCH` 内切到 B。
fn switches(c: &mut Cases, e: &Env, name: &str) {
    if !prepare(e) {
        c.check(name, false, "A 没能切到前台");
        return;
    }
    glide(e.fa.center(), e.fb.center(), &[]);
    let ok = wait_front(e.b.pid, SWITCH);
    c.check(
        name,
        ok,
        format!("front={:?} b={}", plat::front_pid(), e.b.pid),
    );
}

/// 移到 B 上停下，前台仍是 A。
fn stays(c: &mut Cases, e: &Env, name: &str) {
    if !prepare(e) {
        c.check(name, false, "A 没能切到前台");
        return;
    }
    glide(e.fa.center(), e.fb.center(), &[]);
    let (ok, front) = still_a(e);
    c.check(name, ok, format!("front={front:?} a={}", e.a.pid));
}

/// 用 A 切到前台、光标留在 B 上：鼠标不动时 B 不把焦点抢回去。
fn no_steal_without_move(c: &mut Cases, e: &Env) {
    let name = "no_steal_without_move";
    input::mouse_hover(e.fb.center().0, e.fb.center().1, &[]);
    std::thread::sleep(QUIET);
    let ok = plat::make_front(e.a) && wait_front(e.a.pid, Duration::from_secs(2));
    let (still, front) = still_a(e);
    c.check(name, ok && still, format!("front={front:?} a={}", e.a.pid));
}

/// 按住暂停键移到 B 不切换；松开暂停键后鼠标不动也不切换。
fn pause_key_blocks(c: &mut Cases, e: &Env) {
    let name = "pause_key_blocks";
    if !prepare(e) {
        c.check(name, false, "A 没能切到前台");
        return;
    }
    hold(&[Mod::Ctrl], true);
    glide(e.fa.center(), e.fb.center(), &[Mod::Ctrl]);
    let (held, front_held) = still_a(e);
    hold(&[Mod::Ctrl], false);
    let (released, front_released) = still_a(e);
    c.check(
        name,
        held && released,
        format!(
            "held={front_held:?} released={front_released:?} a={}",
            e.a.pid
        ),
    );
}

/// 按着鼠标键从 A 拖到 B 不切换；在 B 上松开后鼠标不动也不切换。
fn button_blocks(c: &mut Cases, e: &Env) {
    let name = "button_blocks";
    if !prepare(e) {
        c.check(name, false, "A 没能切到前台");
        return;
    }
    let (ax, ay) = e.fa.center();
    let (bx, by) = e.fb.center();
    input::mouse_button(ax, ay, true, &[]);
    for i in 1..=3 {
        input::mouse_drag(ax + (bx - ax) * i / 3, ay + (by - ay) * i / 3, &[]);
        std::thread::sleep(Duration::from_millis(30));
    }
    let (held, front_held) = still_a(e);
    input::mouse_button(bx, by, false, &[]);
    let (released, front_released) = still_a(e);
    c.check(
        name,
        held && released,
        format!(
            "held={front_held:?} released={front_released:?} a={}",
            e.a.pid
        ),
    );
}

/// A 的菜单打开时移到 B 不切换；日志里是否记下“skip menu”只作参考（菜单跟踪期间系统不一定送出移动事件）。
fn menu_blocks(c: &mut Cases, app: &App, e: &Env) {
    let name = "menu_blocks";
    if !prepare(e) {
        c.check(name, false, "A 没能切到前台");
        return;
    }
    let mark = app.mark();
    open_menu(e);
    std::thread::sleep(Duration::from_millis(300));
    glide(e.fa.center(), e.fb.center(), &[]);
    let (ok, front) = still_a(e);
    close_menu();
    let logged = !app.since(mark, "hover: skip menu").is_empty();
    c.check(
        name,
        ok,
        format!("front={front:?} a={} skip_menu_logged={logged}", e.a.pid),
    );
}

/// 打开前台宿主 A 的菜单：macOS 点菜单栏里的应用菜单。
#[cfg(target_os = "macos")]
fn open_menu(_e: &Env) {
    input::mouse_at(60, 10, true);
}

/// 打开前台宿主 A 的菜单：Windows 按 Alt+Space 打开窗口菜单。
#[cfg(windows)]
fn open_menu(_e: &Env) {
    input::keys(&[(0x12, true), (0x20, true), (0x20, false), (0x12, false)]);
}

/// 按 Esc 关闭打开的菜单。
#[cfg(target_os = "macos")]
fn close_menu() {
    input::key(53, true, 0, false);
    input::key(53, false, 0, false);
    std::thread::sleep(Duration::from_millis(200));
}

/// 按两次 Esc 关闭打开的菜单：第一次关掉窗口菜单，窗口仍处于菜单模式，第二次才退出菜单模式。
#[cfg(windows)]
fn close_menu() {
    for _ in 0..2 {
        input::keys(&[(0x1B, true), (0x1B, false)]);
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// 等待时间 800 毫秒：移到 B 后、到点之前用其他方式切到 C，到点后 C 仍在前台（手动切换作废待做的检查）。
fn manual_switch_cancels(c: &mut Cases, e: &Env) {
    let name = "manual_switch_cancels";
    if !prepare(e) {
        c.check(name, false, "A 没能切到前台");
        return;
    }
    glide(e.fa.center(), e.fb.center(), &[]);
    std::thread::sleep(Duration::from_millis(100));
    let switched = plat::make_front(e.c);
    std::thread::sleep(Duration::from_millis(1500));
    let front = plat::front_pid();
    c.check(
        name,
        switched && front == Some(e.c.pid),
        format!("switched={switched} front={front:?} c={}", e.c.pid),
    );
}

/// 等待时间 800 毫秒：按着鼠标键从 A 拖到 B 后立即松手，到点后前台仍是 A（松手作废拖动中排下的检查）。
fn quick_release_blocks(c: &mut Cases, e: &Env) {
    let name = "quick_release_blocks";
    if !prepare(e) {
        c.check(name, false, "A 没能切到前台");
        return;
    }
    let (ax, ay) = e.fa.center();
    let (bx, by) = e.fb.center();
    input::mouse_button(ax, ay, true, &[]);
    for i in 1..=3 {
        input::mouse_drag(ax + (bx - ax) * i / 3, ay + (by - ay) * i / 3, &[]);
    }
    input::mouse_button(bx, by, false, &[]);
    std::thread::sleep(Duration::from_millis(1500));
    let front = plat::front_pid();
    c.check(
        name,
        front == Some(e.a.pid),
        format!("front={front:?} a={}", e.a.pid),
    );
}

/// 等待时间 800 毫秒：300 毫秒时仍是 A，之后切到 B。
fn delay_respected(c: &mut Cases, e: &Env) {
    let name = "delay_respected";
    if !prepare(e) {
        c.check(name, false, "A 没能切到前台");
        return;
    }
    glide(e.fa.center(), e.fb.center(), &[]);
    std::thread::sleep(Duration::from_millis(300));
    let early = plat::front_pid();
    let ok = early == Some(e.a.pid) && wait_front(e.b.pid, Duration::from_secs(2));
    c.check(
        name,
        ok,
        format!(
            "early={early:?} front={:?} b={}",
            plat::front_pid(),
            e.b.pid
        ),
    );
}

/// 启动两个宿主并放到主显示器可用区域的左右两半。
fn open_hosts() -> Option<Env> {
    let work = harness::on_main(|_| tabtile_platform::displays().first().map(|d| d.work))?;
    let half = work.w / 2;
    let fa = Rect {
        x: work.x + 20,
        y: work.y + 40,
        w: half - 40,
        h: work.h - 80,
    };
    let fb = Rect {
        x: work.x + half + 20,
        ..fa
    };
    let fc = Rect {
        x: fa.x,
        y: fa.y,
        w: 300,
        h: 200,
    };
    let a = plat::launch(TITLE_A, &[])?;
    let b = plat::launch(TITLE_B, &[])?;
    let c = plat::launch(TITLE_C, &[])?;
    for (title, frame) in [(TITLE_A, fa), (TITLE_B, fb), (TITLE_C, fc)] {
        let placed = harness::on_main(move |_| {
            tabtile_platform::find_window(title)
                .and_then(|w| tabtile_platform::set_frame(&w, frame).ok())
        });
        if placed.is_none() {
            out!("diag: 放不好宿主 {title}");
            return None;
        }
    }
    Some(Env { a, b, c, fa, fb })
}

/// 运行全部用例。
pub fn hover_e2e() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        let root = std::env::temp_dir().join("tabtile-itest-hover");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(&root);
        harness::on_main(|_| sys::close_hosts());
        plat::kill_all();
        let Some(e) = open_hosts() else {
            c.check("hover_hosts", false, "打不开或放不好两个宿主");
            plat::kill_all();
            return false;
        };
        let mut app = case_app(&root, "app");
        if app.start(&mut c, "hover_start", &hover_config(|_| {}), &[]) {
            switches(&mut c, &e, "hover_switches");
            no_steal_without_move(&mut c, &e);
            pause_key_blocks(&mut c, &e);
            button_blocks(&mut c, &e);
            menu_blocks(&mut c, &app, &e);
        }
        let configs: [(&str, Config); 4] = [
            (
                "ignored_blocks",
                hover_config(|h| h.ignored_apps = vec![sys::HOST_APP_ID.into()]),
            ),
            (
                "same_display_blocks",
                hover_config(|h| h.require_display_change = true),
            ),
            (
                "single_display_blocks",
                hover_config(|h| h.require_multiple_displays = true),
            ),
            ("disabled_blocks", hover_config(|h| h.enabled = false)),
        ];
        for (name, cfg) in configs {
            let single = harness::on_main(|_| tabtile_platform::displays().len() == 1);
            if name == "single_display_blocks" && !single {
                out!("case: {name} skip 有多块显示器");
                continue;
            }
            if app.start(&mut c, name, &cfg, &[]) {
                stays(&mut c, &e, name);
            }
        }
        if app.start(
            &mut c,
            "delay_start",
            &hover_config(|h| h.delay_ms = 800),
            &[],
        ) {
            delay_respected(&mut c, &e);
            manual_switch_cancels(&mut c, &e);
            quick_release_blocks(&mut c, &e);
        }
        plat::stop_app();
        plat::kill_all();
        harness::on_main(|_| sys::close_hosts());
        out!("hover: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// `metrics-wiggle <秒数>`（资源测量用）：让光标在主显示器可用区域中央绕半径 100 的圆连续移动给定秒数，
/// 每步产生一次真实的鼠标移动事件，步间隔 16 毫秒（另加注入本身的等待）；结束时输出步数。
pub fn metrics_wiggle(args: &[String]) -> bool {
    let Some(secs) = args.first().and_then(|s| s.parse::<u64>().ok()) else {
        out!("用法：metrics-wiggle <秒数>");
        return false;
    };
    harness::run(move || {
        let Some(work) = harness::on_main(|_| tabtile_platform::displays().first().map(|d| d.work))
        else {
            out!("metrics-wiggle: 取不到显示器");
            return false;
        };
        let (cx, cy) = work.center();
        let end = Instant::now() + Duration::from_secs(secs);
        let mut steps = 0u64;
        while Instant::now() < end {
            let a = steps as f64 * 0.1;
            input::mouse_hover(
                cx + (100.0 * a.cos()) as i32,
                cy + (100.0 * a.sin()) as i32,
                &[],
            );
            steps += 1;
            std::thread::sleep(Duration::from_millis(16));
        }
        out!("metrics-wiggle: steps={steps}");
        true
    })
}

/// `metrics-hover <on|off> <秒数> <频率>`（资源测量用）：以悬停聚焦开启或关闭启动被测常驻程序，
/// 按给定频率（次/秒，用忙等控制节奏）让光标在主显示器可用区域中央绕圆连续移动给定秒数，
/// 输出实际注入次数与被测进程这段时间的 CPU 时间（毫秒）。
pub fn metrics_hover(args: &[String]) -> bool {
    let (Some(on), Some(secs), Some(hz)) = (
        args.first().map(|a| a == "on"),
        args.get(1).and_then(|v| v.parse::<u64>().ok()),
        args.get(2).and_then(|v| v.parse::<u64>().ok()),
    ) else {
        out!("用法：metrics-hover <on|off> <秒数> <频率>");
        return false;
    };
    harness::run(move || {
        let mut c = Cases::new();
        let root = std::env::temp_dir().join("tabtile-itest-hover-metrics");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(&root);
        let mut app = case_app(&root, "app");
        if !app.start(
            &mut c,
            "metrics_start",
            &hover_config(|h| h.enabled = on),
            &[],
        ) {
            return false;
        }
        let (Some(pid), Some(work)) = (
            app.pid,
            harness::on_main(|_| tabtile_platform::displays().first().map(|d| d.work)),
        ) else {
            out!("metrics-hover: 取不到被测进程或显示器");
            plat::stop_app();
            return false;
        };
        std::thread::sleep(Duration::from_secs(2));
        let before = cpu_ms(pid);
        let (cx, cy) = work.center();
        let step = Duration::from_nanos(1_000_000_000 / hz.max(1));
        let start = Instant::now();
        let mut next = start;
        let mut steps = 0u64;
        while start.elapsed() < Duration::from_secs(secs) {
            let a = steps as f64 * 0.05;
            input::mouse_move_now(cx + (150.0 * a.cos()) as i32, cy + (150.0 * a.sin()) as i32);
            steps += 1;
            next += step;
            while Instant::now() < next {
                std::hint::spin_loop();
            }
        }
        let after = cpu_ms(pid);
        let label = if on { "on" } else { "off" };
        out!(
            "metrics-hover: hover={label} hz={hz} secs={secs} steps={steps} rate={} cpu_ms={:?}",
            steps / secs.max(1),
            before.zip(after).map(|(b, a)| a.saturating_sub(b))
        );
        plat::stop_app();
        true
    })
}

/// 进程累计 CPU 时间（毫秒）：`ps` 的 `[[dd-]hh:]mm:ss.cc`。
#[cfg(target_os = "macos")]
fn cpu_ms(pid: u32) -> Option<u64> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "cputime=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut ms = 0f64;
    for (i, part) in text.trim().rsplit(':').enumerate() {
        let v: f64 = part.split('-').next_back()?.parse().ok()?;
        ms += v * [1000.0, 60_000.0, 3_600_000.0][i.min(2)];
    }
    Some(ms as u64)
}

/// 进程累计 CPU 时间（毫秒）：`GetProcessTimes` 的内核与用户时间之和。
#[cfg(windows)]
fn cpu_ms(pid: u32) -> Option<u64> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let ticks = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    // SAFETY: 以只读查询权限打开进程，读完关闭句柄；输出结构均有效。
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = Default::default();
        let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| (ticks(k) + ticks(u)) / 10_000)
    }
}
