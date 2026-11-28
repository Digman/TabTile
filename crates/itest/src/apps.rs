//! `apps-smoke` 子命令：运行中应用列表、按应用文件识别标识、按标识取显示名，以及跨线程唤醒主线程。

use std::time::Duration;

use crate::harness::{self, on_main};
use crate::{Cases, out};

/// 测试宿主的标识与可执行文件（或应用包）路径。
#[cfg(target_os = "macos")]
fn host() -> (String, std::path::PathBuf) {
    (
        "io.github.jason213.tabtile.testhost".into(),
        crate::mac::host_app(),
    )
}

#[cfg(windows)]
fn host() -> (String, std::path::PathBuf) {
    (
        "tabtile-itest.exe".into(),
        std::env::current_exe().expect("取得自身路径"),
    )
}

/// 启动测试宿主，返回进程号。
#[cfg(target_os = "macos")]
fn launch() -> Option<u32> {
    crate::mac_switcher::launch(&["--title", "tabtile-apps-smoke"]).map(|p| p as u32)
}

#[cfg(windows)]
fn launch() -> Option<u32> {
    crate::win_switcher::launch("tabtile-apps-smoke", &[]).map(|(_, pid)| pid)
}

/// 三个系统自带应用的路径（设置页示例图用的那三个）。
#[cfg(target_os = "macos")]
fn builtin_apps() -> Vec<String> {
    // Safari 在 /Applications 下是替身，取真实路径。
    let safari = std::fs::canonicalize("/Applications/Safari.app").map_or_else(
        |_| "/Applications/Safari.app".into(),
        |p| p.to_string_lossy().into_owned(),
    );
    vec![
        "/System/Library/CoreServices/Finder.app".into(),
        "/System/Applications/Notes.app".into(),
        safari,
    ]
}

#[cfg(windows)]
fn builtin_apps() -> Vec<String> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let pf86 =
        std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    vec![
        format!(r"{windir}\explorer.exe"),
        format!(r"{windir}\System32\notepad.exe"),
        format!(r"{pf86}\Microsoft\Edge\Application\msedge.exe"),
    ]
}

/// 结束测试宿主。
fn kill(pid: u32) {
    #[cfg(target_os = "macos")]
    // SAFETY: 向本测试启动的宿主进程发送结束信号。
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    #[cfg(windows)]
    crate::win_switcher::kill(pid);
}

pub fn apps_smoke() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        let (id, path) = host();
        let pid = launch();
        c.check("apps-host", pid.is_some(), format!("{pid:?}"));
        let (listed, from_path, missing, name) = on_main(move |_| {
            let listed = tabtile_platform::running_apps().iter().any(|a| a.id == id);
            let from_path = tabtile_platform::app_from_path(&path).map(|a| a.id);
            let missing = tabtile_platform::app_from_path(std::path::Path::new("/no/such/app"));
            let name = tabtile_platform::app_name(&id);
            (listed, from_path, missing.is_none(), name)
        });
        let (want, _) = host();
        c.check("apps-running", listed, &want);
        c.check(
            "apps-from-path",
            from_path.as_deref() == Some(want.as_str()),
            format!("{from_path:?}"),
        );
        c.check("apps-missing-path", missing, "");
        c.check("apps-name", name.is_some(), format!("{name:?}"));
        let from = harness::mark();
        std::thread::spawn(|| {
            for _ in 0..3 {
                tabtile_platform::wake_ipc();
            }
        })
        .join()
        .expect("唤醒线程");
        let woke = harness::wait_event(from, "IpcWake", Duration::from_secs(1)).is_some();
        std::thread::sleep(Duration::from_millis(300));
        let n = harness::events_since(from)
            .iter()
            .filter(|e| e.contains("IpcWake"))
            .count();
        out!("apps-smoke: wakes={n}");
        c.check("apps-wake", woke && (1..=3).contains(&n), format!("n={n}"));
        if let Some(pid) = pid {
            kill(pid);
        }
        // load-icons：按路径读一组图标（阻塞调用，放在后台线程）。三个系统自带应用各读到 256×256、含不透明像素的位图；
        // 不存在的路径对应 None，结果与传入的路径等长、顺序一致。
        let mut paths = builtin_apps();
        paths.push("/no/such/app".into());
        let icons = std::thread::spawn(move || tabtile_platform::load_icons(&paths))
            .join()
            .unwrap_or_default();
        let solid = |b: &tabtile_platform::Bitmap| {
            b.width == 256
                && b.height == 256
                && b.rgba.as_chunks::<4>().0.iter().any(|p| p[3] == 255)
        };
        let good = icons.len() == 4
            && icons[..3].iter().all(|i| i.as_ref().is_some_and(solid))
            && icons[3].is_none();
        let sizes: Vec<_> = icons
            .iter()
            .map(|i| i.as_ref().map(|b| (b.width, b.height)))
            .collect();
        c.check("load-icons", good, format!("{sizes:?}"));
        c.passed()
    })
}
