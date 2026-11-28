//! `hotkeys` 子命令：启动常驻程序，用真实的全局快捷键驱动布局，核对热键生效、焦点变化重置连按、
//! 忽略应用交还按键，以及（Windows）全屏应用经热键退出。所有等待都有上限：就绪 5 秒，动作 1 秒。

use std::path::Path;
use std::time::{Duration, Instant};

use tabtile_core::action::{Action, Command};
use tabtile_core::config::{Config, save_atomic};
use tabtile_platform::{Rect, Window};

use crate::layout::expected;
#[cfg(target_os = "macos")]
use crate::mac as sys;
#[cfg(windows)]
use crate::win as sys;
use crate::{Cases, out};

/// 常驻程序就绪的等待上限。
const READY: Duration = Duration::from_secs(5);
/// 单个动作生效的等待上限。
const ACTION: Duration = Duration::from_secs(1);

/// 写受控配置：只绑定 `left_half: ctrl+alt+left`，其余动作不绑定。
fn write_config(path: &Path, ignored: &[&str]) -> bool {
    let mut cfg = Config {
        language: tabtile_core::config::Language::ZhHans,
        ..Config::default()
    };
    for v in cfg.bindings.values_mut() {
        *v = None;
    }
    cfg.bindings.insert(
        Action::LeftHalf,
        Some("ctrl+alt+left".parse().expect("快捷键合法")),
    );
    cfg.ignored_apps = ignored.iter().map(|s| (*s).to_owned()).collect();
    save_atomic(path, &cfg).is_ok()
}

/// 文件的全部行（不存在时为空）。
fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|s| s.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// 等待日志从第 `from` 行起出现包含 `pat` 的行。
fn wait_log(log: &Path, from: usize, pat: &str) -> bool {
    let deadline = Instant::now() + READY;
    while Instant::now() < deadline {
        if lines(log).iter().skip(from).any(|l| l.contains(pat)) {
            return true;
        }
        sys::wait(100);
    }
    false
}

/// 打印日志尾部，便于判断失败原因。
fn tail(log: &Path) {
    let all = lines(log);
    for l in &all[all.len().saturating_sub(15)..] {
        out!("diag: log {l}");
    }
}

/// 等待窗口外框符合期望，最多 `ACTION`。
pub(crate) fn wait_rect(w: &Window, want: Option<Rect>) -> (bool, Option<Rect>) {
    let frame = || tabtile_platform::window_info(w).ok().map(|i| i.frame);
    let deadline = Instant::now() + ACTION;
    loop {
        let f = frame();
        if want.zip(f).is_some_and(|(e, a)| sys::rect_ok(e, a)) {
            return (true, f);
        }
        if Instant::now() >= deadline {
            return (false, f);
        }
        sys::wait(50);
    }
}

/// 写受控配置、启动常驻程序并等待日志中出现就绪行；任一步失败都记为失败用例并打印原因。
fn start(
    c: &mut Cases,
    name: &str,
    config: &Path,
    ignored: &[&str],
    log: &Path,
    ready: &str,
) -> bool {
    if !write_config(config, ignored) {
        c.check(name, false, format!("写测试配置失败：{}", config.display()));
        return false;
    }
    let from = lines(log).len();
    sys::start_app(config);
    let ok = wait_log(log, from, ready);
    if !ok {
        let conflict = lines(log)
            .iter()
            .skip(from)
            .any(|l| l.contains("conflicts=1"));
        c.check(
            name,
            false,
            if conflict {
                "快捷键被测试机上的其他程序占用"
            } else {
                "等不到就绪日志"
            },
        );
        tail(log);
    }
    ok
}

/// `hotkeys` 子命令。
pub fn hotkeys() -> bool {
    let mut c = Cases::new();
    if !sys::prepare(&mut c) {
        return c.passed();
    }
    let dir = std::env::temp_dir().join("tabtile-itest-hotkeys");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let config = dir.join("config.json");
    let log = dir.join("logs").join("tabtile.log");
    let keys = dir.join("keys.log");
    let keys_arg = keys.to_string_lossy().into_owned();
    let cmd = Command::Action(Action::LeftHalf);
    let cfg = Config::default();

    let b = sys::open_host("tabtile-itest-B", &["--log-keys", &keys_arg]);
    let a = sys::open_host("tabtile-itest-A", &["--log-keys", &keys_arg]);
    let (Some(a), Some(_b)) = (a, b) else {
        c.check("hosts", false, "等不到测试宿主窗口");
        sys::close_hosts();
        return c.passed();
    };
    let displays = tabtile_platform::displays();
    let frame = || tabtile_platform::window_info(&a).ok().map(|i| i.frame);
    // A 放在起始矩形，B 放在右侧，两者互不重叠（A 变为 ⅔ 后也不重叠），点击切换时不会点到对方
    let w0 = displays[0].work;
    let start_rect = Rect {
        x: w0.x + 200,
        y: w0.y + 150,
        w: 800,
        h: 600,
    };
    let _ = tabtile_platform::set_frame(&a, start_rect);
    let _ = tabtile_platform::set_frame(
        &_b,
        Rect {
            x: w0.right() - 560,
            y: w0.y + 100,
            w: 500,
            h: 400,
        },
    );

    // 热键生效与连按
    if start(
        &mut c,
        "ready",
        &config,
        &[],
        &log,
        "hotkeys: active=true registered=1 conflicts=0",
    ) {
        let _ = tabtile_platform::set_frame(&a, start_rect);
        let activated = sys::activate("tabtile-itest-A");
        out!("diag: displays={:?}", tabtile_platform::displays());
        let half = expected(cmd, &cfg, 0, frame());
        let two_thirds = expected(cmd, &cfg, 1, half);
        sys::inject();
        let (ok, got) = wait_rect(&a, half);
        c.check(
            "hotkey_half",
            ok,
            format!("activated={activated} want={half:?} got={got:?}"),
        );
        sys::inject();
        let (ok, got) = wait_rect(&a, two_thirds);
        c.check(
            "hotkey_repeat_two_thirds",
            ok,
            format!("want={two_thirds:?} got={got:?}"),
        );

        // 焦点变化重置连按
        let switched = sys::activate("tabtile-itest-B") && sys::activate("tabtile-itest-A");
        sys::wait(300);
        sys::inject();
        let (ok, got) = wait_rect(&a, half);
        c.check(
            "focus_change_resets_repeat",
            ok,
            format!("switched={switched} want={half:?} got={got:?}"),
        );
        if !ok {
            tail(&log);
        }

        // 后台新开的窗口（创建时拿不到前台）不是焦点变化：连按应继续 ½→⅔→⅓（Windows 前台跟踪缺陷的回归用例）
        #[cfg(windows)]
        {
            sys::inject();
            let (first_press, _) = wait_rect(&a, two_thirds);
            let x = crate::win::open_host_in_background("tabtile-itest-X");
            sys::wait(1000);
            let third = expected(cmd, &cfg, 2, half);
            sys::inject();
            let (ok, got) = wait_rect(&a, third);
            let a_front = tabtile_platform::focused_window()
                .and_then(|w| tabtile_platform::window_info(&w).ok())
                .map(|i| i.key)
                == tabtile_platform::window_info(&a).ok().map(|i| i.key);
            c.check(
                "background_window_keeps_repeat",
                first_press && ok,
                format!(
                    "first_press={first_press} host_opened={} a_front={a_front} want={third:?} got={got:?}",
                    x.is_some()
                ),
            );
            if !ok {
                tail(&log);
            }
            // 关掉后台宿主：它按系统层叠位置打开，可能盖住 A 的中心，使后面点击 A 切前台的用例点到它上面。
            if let Some(x) = &x {
                crate::win::close(x);
                sys::wait(300);
            }
        }
    }
    sys::stop_app();

    // 忽略应用交还按键
    let activated = sys::activate("tabtile-itest-A");
    if start(
        &mut c,
        "ready_ignored",
        &config,
        &[sys::HOST_APP_ID],
        &log,
        "hotkeys: active=false registered=0",
    ) {
        let before = frame();
        let from = lines(&keys).len();
        sys::inject();
        sys::wait(1000);
        let new_keys: Vec<String> = lines(&keys).into_iter().skip(from).collect();
        let delivered = new_keys.iter().any(|l| l.contains(sys::KEY_PATTERN));
        let after = frame();
        c.check(
            "ignored_app_receives_key",
            delivered && before.is_some() && before == after,
            format!("activated={activated} keys={new_keys:?} before={before:?} after={after:?}"),
        );
    }
    sys::stop_app();

    // 全屏应用经热键退出（Edge 在可用 F11 退出全屏的名单中）
    #[cfg(windows)]
    {
        if start(
            &mut c,
            "ready_fullscreen",
            &config,
            &[],
            &log,
            "hotkeys: active=true registered=1",
        ) {
            crate::win::fullscreen_hotkey(&mut c);
        }
        // 等不到就绪时常驻程序也可能已经启动：无论结果如何都结束本测试启动的实例
        sys::stop_app();
    }
    #[cfg(target_os = "macos")]
    out!("skipped: fullscreen hotkey (Windows only)");

    sys::close_hosts();
    c.passed()
}
