//! `login-item` 子命令：用测试程序调用登录项接口，开启、关闭各读一次，最后把原状态逐项恢复。
//! macOS 另有 `reopen-smoke`：已运行的 TabTile.app 再被打开一次时，常驻进程收到“重新打开”事件。
//!
//! 测试程序与产品用同一证书签名、同一代码路径，只作接口的早期信号；产品本身的登录项另行实测。

use tabtile_platform::LoginItem;

use crate::{Cases, out};

/// 开启、关闭登录项各读一次，并恢复原状态。
pub fn login_item() -> bool {
    let mut c = Cases::new();
    let before = tabtile_platform::login_item();
    let saved = saved_state();
    out!("login-item: before={before:?} saved={saved:?}");
    let on_result = tabtile_platform::set_login_item(true);
    let on = tabtile_platform::login_item();
    let off_result = tabtile_platform::set_login_item(false);
    let off = tabtile_platform::login_item();
    let restored = restore(&saved) && saved_state() == saved;
    out!(
        "login-item: before={before:?} on={on:?} off={off:?} restored={restored} on_result={on_result:?} off_result={off_result:?}"
    );
    c.check(
        "login-on",
        matches!(on, Ok(LoginItem::On | LoginItem::NeedsApproval)),
        format!("{on:?}"),
    );
    c.check(
        "login-off",
        matches!(off, Ok(LoginItem::Off)),
        format!("{off:?}"),
    );
    c.check("login-restored", restored, format!("{saved:?}"));
    c.passed()
}

/// 开始前的状态：macOS 为登录项状态；Windows 为 Run 键下 `TabTile` 值的原始数据（可能指向产品）。
#[cfg(target_os = "macos")]
fn saved_state() -> Option<LoginItem> {
    tabtile_platform::login_item().ok()
}

/// 恢复开始前的状态：原为开（或待批准）则重新登记。
#[cfg(target_os = "macos")]
fn restore(saved: &Option<LoginItem>) -> bool {
    match saved {
        Some(LoginItem::On | LoginItem::NeedsApproval) => {
            tabtile_platform::set_login_item(true).is_ok()
        }
        _ => true,
    }
}

#[cfg(windows)]
const RUN_KEY: windows::core::PCWSTR =
    windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
#[cfg(windows)]
const VALUE: windows::core::PCWSTR = windows::core::w!("TabTile");

/// 读出 Run 键下 `TabTile` 值的原始字节；不存在为 `None`。
#[cfg(windows)]
fn saved_state() -> Option<Vec<u8>> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let mut len = 0u32;
    // SAFETY: 只查询长度，输出指针为本地变量。
    let first = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut len),
        )
    };
    if first.is_err() {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: 缓冲区长度为上一步返回的字节数。
    let second = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    second.is_ok().then(|| {
        buf.truncate(len as usize);
        buf
    })
}

/// 把 `TabTile` 值恢复为原始字节；原本不存在则保持删除。
#[cfg(windows)]
fn restore(saved: &Option<Vec<u8>>) -> bool {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    match saved {
        // SAFETY: 数据为先前读出的同类型原始字节。
        Some(raw) => unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                VALUE,
                REG_SZ.0,
                Some(raw.as_ptr().cast()),
                raw.len() as u32,
            )
        }
        .is_ok(),
        // SAFETY: 删除一个可能不存在的值；不存在时同样视为已恢复。
        None => {
            let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE) };
            true
        }
    }
}

/// 已运行的 TabTile.app 再被打开一次（不带 `-n`）：2 秒内常驻日志出现 `app: reopen`。
#[cfg(target_os = "macos")]
pub fn reopen_smoke() -> bool {
    use std::time::{Duration, Instant};
    let mut c = Cases::new();
    let dir = std::env::temp_dir().join(format!("tabtile-itest-reopen-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let config = dir.join("config.json");
    let log = dir.join("logs").join("tabtile.log");
    let read = || std::fs::read_to_string(&log).unwrap_or_default();
    let wait = |pat: &str, from: usize, secs: u64| {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if read().lines().skip(from).any(|l| l.contains(pat)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    };
    let cfg = tabtile_core::config::Config {
        language: tabtile_core::config::Language::ZhHans,
        ..Default::default()
    };
    if let Err(e) = tabtile_core::config::save_atomic(&config, &cfg) {
        c.check("reopen-started", false, e.to_string());
        return false;
    }
    crate::mac::start_app(&config);
    let started = wait("hotkeys: active=", 0, 5);
    c.check("reopen-started", started, log.display());
    let from = read().lines().count();
    let app = crate::mac::host_app().with_file_name("TabTile.app");
    let opened = std::process::Command::new("/usr/bin/open")
        .arg(&app)
        .status()
        .is_ok_and(|s| s.success());
    let reopened = opened && wait("app: reopen", from, 2);
    c.check("reopen-event", reopened, format!("open={opened}"));
    crate::mac::stop_app();
    c.passed()
}
