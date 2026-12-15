//! TabTile 集成测试驱动：在真实窗口上验证平台层与布局流水线。
//!
//! 用法：`tabtile-itest <子命令> [--log <文件>]`。每个用例输出一行 `case: …`，最后一行为 `exit: ok|fail`。
//! Windows 上为 GUI 子系统（避免为测试打开控制台窗口），结果通过 `--log` 文件读回。
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Mutex;

mod apps;
mod drag;
mod harness;
mod hotkeys;
mod hover;
mod layout;
mod login;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
mod mac_switcher;
mod numbers;
mod record;
mod settings;
mod switcher;
mod switcher_tabs;
mod tab_smoke;
mod timer;
#[cfg(windows)]
mod win;
#[cfg(windows)]
mod win_switcher;

/// 结果日志文件（`--log` 指定时）。
static LOG: Mutex<Option<File>> = Mutex::new(None);

/// `--log` 文件所在的目录（指定时）。
#[cfg(windows)]
static LOG_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Windows 截图的存放目录：与 `--log` 文件放在一起，没指定 `--log` 时为临时目录。
#[cfg(windows)]
pub fn shot_dir() -> std::path::PathBuf {
    LOG_DIR.get().cloned().unwrap_or_else(std::env::temp_dir)
}

/// 输出一行：写标准输出（忽略错误：GUI 程序的管道可能已关闭）并追加到日志文件。
pub fn line(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
    if let Some(f) = LOG.lock().expect("日志锁").as_mut() {
        let _ = writeln!(f, "{text}");
        let _ = f.flush();
    }
}

/// 平台层日志的留存（`log` 行的正文），供用例检查。
static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 把平台层日志输出为 `log: <级别> <正文>` 行并留存。
struct Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Debug
    }

    fn log(&self, record: &log::Record) {
        let text = record.args().to_string();
        line(&format!("log: {} {text}", record.level()));
        LOGGED.lock().unwrap_or_else(|e| e.into_inner()).push(text);
    }

    fn flush(&self) {}
}

static LOGGER: Logger = Logger;

/// 至今留存的平台层日志条数（作为 `logged_since` 的起点）。
pub fn log_mark() -> usize {
    LOGGED.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// 自 `from` 起留存的平台层日志正文。
pub fn logged_since(from: usize) -> Vec<String> {
    LOGGED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(from..)
        .unwrap_or_default()
        .to_vec()
}

/// 按 `format!` 语法输出一行。
#[macro_export]
macro_rules! out {
    ($($arg:tt)*) => { $crate::line(&format!($($arg)*)) };
}

/// 用例结果汇总。
pub struct Cases {
    ok: bool,
}

impl Default for Cases {
    fn default() -> Self {
        Self::new()
    }
}

impl Cases {
    /// 新建一个全部通过的汇总。
    pub fn new() -> Self {
        Cases { ok: true }
    }

    /// 记录一个用例：打印 `case: <名称> <细节> ok|FAIL`。
    pub fn check(&mut self, name: &str, pass: bool, detail: impl std::fmt::Display) {
        line(&format!(
            "case: {name} {detail} {}",
            if pass { "ok" } else { "FAIL" }
        ));
        self.ok &= pass;
    }

    /// 全部用例是否通过。
    pub fn passed(&self) -> bool {
        self.ok
    }
}

/// 两个矩形各分量差的最大绝对值。
pub fn diff(a: tabtile_core::geometry::Rect, b: tabtile_core::geometry::Rect) -> i32 {
    [a.x - b.x, a.y - b.y, a.w - b.w, a.h - b.h]
        .iter()
        .map(|d| d.abs())
        .max()
        .unwrap_or(0)
}

/// 入口：解析 `--log <文件>` 后按子命令分发。
fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--log") {
        if let Some(path) = args.get(i + 1) {
            *LOG.lock().expect("日志锁") =
                OpenOptions::new().create(true).append(true).open(path).ok();
            #[cfg(windows)]
            if let Some(dir) = std::path::Path::new(path).parent() {
                let _ = LOG_DIR.set(dir.to_path_buf());
            }
        }
        args.drain(i..(i + 2).min(args.len()));
    }
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    out!("arch: {}", std::env::consts::ARCH);
    // 测试接管 ⌘Tab 时的恢复记录放在临时目录，不碰本机常驻实例的记录。
    #[cfg(target_os = "macos")]
    tabtile_platform::set_cmdtab_record_dir(std::env::temp_dir().join("tabtile-itest-cmdtab"));
    let ok = match args.first().map(String::as_str) {
        Some("layout") => layout::layout(&args[1..]),
        Some("hotkeys") => hotkeys::hotkeys(),
        Some("timer-smoke") => timer::timer_smoke(),
        Some("login-item") => login::login_item(),
        Some("apps-smoke") => apps::apps_smoke(),
        Some("record-smoke") => record::record_smoke(),
        Some("product-login") => settings::product_login(&args[1..]),
        Some("settings") => settings::settings_e2e(),
        Some("drag") => drag::drag_e2e(),
        Some("numbers") => numbers::numbers_e2e(),
        Some("hover") => hover::hover_e2e(),
        Some("ipc-client") => settings::ipc_client(&args[1..]),
        Some("ui-click") => settings::ui_click(&args[1..]),
        Some("ui-chord") => settings::ui_chord(&args[1..]),
        Some("ui-wheel") => settings::ui_wheel(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("reopen-smoke") => login::reopen_smoke(),
        Some("switcher") => switcher::switcher(),
        Some("switcher-group") => switcher::switcher_group(&args[1..]),
        Some("switcher-tabs") => switcher_tabs::switcher_tabs(&args[1..]),
        Some("metrics-config") => switcher::metrics_config(&args[1..]),
        Some("metrics-drive") => switcher::metrics_drive(&args[1..]),
        Some("metrics-wiggle") => hover::metrics_wiggle(&args[1..]),
        Some("metrics-hover") => hover::metrics_hover(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("frames") => mac::frames(),
        #[cfg(target_os = "macos")]
        Some("hotkey-smoke") => mac::hotkey_smoke(),
        #[cfg(target_os = "macos")]
        Some("switcher-snapshot") => mac_switcher::switcher_snapshot(),
        #[cfg(target_os = "macos")]
        Some("switcher-dump") => mac_switcher::switcher_dump(),
        #[cfg(target_os = "macos")]
        Some("switcher-actions") => mac_switcher::switcher_actions(),
        #[cfg(target_os = "macos")]
        Some("icons") => mac_switcher::icons(),
        #[cfg(target_os = "macos")]
        Some("overlay-smoke") => mac_switcher::overlay_smoke(),
        #[cfg(target_os = "macos")]
        Some("thumbs-smoke") => mac_switcher::thumbs_smoke(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("tabs-smoke") => mac_switcher::tabs_smoke(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("thumbs-auth") => switcher::thumbs_auth(),
        #[cfg(target_os = "macos")]
        Some("switcher-keys") => mac_switcher::switcher_keys(),
        #[cfg(windows)]
        Some("host") => return win::host(&args[1..]),
        #[cfg(windows)]
        Some("frames") => win::frames(),
        #[cfg(windows)]
        Some("fullscreen-matrix") => win::fullscreen_matrix(),
        #[cfg(windows)]
        Some("hotkey-smoke") => win::hotkey_smoke(),
        #[cfg(windows)]
        Some("switcher-snapshot") => win_switcher::switcher_snapshot(),
        #[cfg(windows)]
        Some("switcher-actions") => win_switcher::switcher_actions(),
        #[cfg(windows)]
        Some("switcher-keys") => win_switcher::switcher_keys(),
        #[cfg(windows)]
        Some("hook-health") => win_switcher::hook_health(&args[1..]),
        #[cfg(windows)]
        Some("overlay-smoke") => win_switcher::overlay_smoke(),
        #[cfg(windows)]
        Some("dwm-gate") => win_switcher::dwm_gate(),
        #[cfg(windows)]
        Some("vdesk-cleanup") => win_switcher::vdesk_cleanup(),
        #[cfg(windows)]
        Some("tabs-smoke") => win_switcher::tabs_smoke(&args[1..]),
        other => {
            out!("未知子命令：{other:?}");
            false
        }
    };
    out!("exit: {}", if ok { "ok" } else { "fail" });
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
