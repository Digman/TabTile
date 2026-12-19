//! macOS 切换器平台层的集成测试：窗口快照、信息缓存与会话期间的变化跟踪（`switcher-snapshot`）。
//!
//! 测试逻辑在后台线程顺序执行，需要主线程的调用经 `harness::on_main` 交给事件循环。

use std::time::{Duration, Instant};

use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_foundation::NSString;
use tabtile_platform::{Snapshot, WindowRecord};

use crate::harness::{self, on_main};
use crate::mac::{HOST_APP_ID, launch_host, quit_hosts};
use crate::tab_smoke::{
    TAB_TOKEN, Tally, close_name, pages_dir, single_active, tab_list, tab_page, tab_summary,
    tab_target, tab_url, write_tab_pages,
};
use crate::{Cases, out};

/// 当前运行的测试宿主进程号。
pub(crate) fn host_pids() -> Vec<i32> {
    on_main(|_| {
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
            HOST_APP_ID,
        ))
        .iter()
        .map(|a| a.processIdentifier())
        .collect()
    })
}

/// 启动一个测试宿主实例，返回它的进程号（5 秒内没出现时为 None）。
pub(crate) fn launch(args: &[&str]) -> Option<i32> {
    let before = host_pids();
    launch_host(args);
    let mut pid = None;
    harness::wait_until(Duration::from_secs(5), || {
        pid = host_pids().into_iter().find(|p| !before.contains(p));
        pid.is_some()
    });
    if pid.is_none() {
        out!("diag: 宿主没有启动 {args:?}");
    }
    pid
}

/// 在主线程取快照，并返回快照本身的耗时。
fn snapshot() -> (Snapshot, Duration) {
    on_main(|_| {
        let start = Instant::now();
        let s = tabtile_platform::snapshot();
        (s, start.elapsed())
    })
}

/// 在主线程阻塞刷新这些进程的窗口信息，返回耗时。
fn refresh(pids: Vec<i32>) -> Duration {
    on_main(move |_| {
        let start = Instant::now();
        tabtile_platform::refresh_window_info_blocking(&pids);
        start.elapsed()
    })
}

/// 快照中属于 `pid` 的窗口。
fn windows_of(s: &Snapshot, pid: i32) -> Vec<&WindowRecord> {
    s.windows.iter().filter(|w| w.pid == pid as u32).collect()
}

/// 把进程切到前台（AXFrontmost）。
pub(crate) fn activate(pid: i32) {
    on_main(move |_| {
        use objc2_application_services::AXUIElement;
        use objc2_core_foundation::{CFBoolean, CFString};
        // SAFETY: 为有效进程号创建应用 AX 元素，并写入布尔属性 AXFrontmost。
        unsafe {
            AXUIElement::new_application(pid)
                .set_attribute_value(&CFString::from_str("AXFrontmost"), CFBoolean::new(true));
        }
    });
}

/// 诊断用：应用自己认为的主窗口与焦点窗口的标题（AXMainWindow、AXFocusedWindow）。
fn ax_main_focused(pid: i32) -> (Option<String>, Option<String>) {
    on_main(move |_| {
        use objc2_application_services::AXUIElement;
        use objc2_core_foundation::{CFRetained, CFString, CFType};
        // SAFETY: 为有效进程号创建应用元素，只读两个窗口属性及其标题。
        unsafe {
            let app = AXUIElement::new_application(pid);
            let read = |e: &AXUIElement, name: &str| -> Option<CFRetained<CFType>> {
                let mut v: *const CFType = std::ptr::null();
                let err = e.copy_attribute_value(
                    &CFString::from_str(name),
                    std::ptr::NonNull::from(&mut v),
                );
                (err == objc2_application_services::AXError::Success && !v.is_null()).then(|| {
                    CFRetained::from_raw(std::ptr::NonNull::new_unchecked(v as *mut CFType))
                })
            };
            let title = |name: &str| {
                let w = read(&app, name)?.downcast::<AXUIElement>().ok()?;
                read(&w, "AXTitle")?
                    .downcast::<CFString>()
                    .ok()
                    .map(|s| s.to_string())
            };
            (title("AXMainWindow"), title("AXFocusedWindow"))
        }
    })
}

/// 给进程发送信号（`kill -<sig> <pid>`）。
pub(crate) fn signal(pid: i32, sig: &str) {
    let _ = std::process::Command::new("/bin/kill")
        .arg(format!("-{sig}"))
        .arg(pid.to_string())
        .status();
}

/// `switcher-dump` 子命令（诊断用，只读）：补扫全部进程的窗口信息后，打印本机当前快照里的每个窗口与无窗口应用。
pub fn switcher_dump() -> bool {
    harness::run(|| {
        let (s, _) = snapshot();
        let mut pids: Vec<i32> = s.windows.iter().map(|w| w.pid as i32).collect();
        pids.sort_unstable();
        pids.dedup();
        // 一轮补扫的预算由该轮全部进程共用：逐个进程补扫，每个都有完整预算。
        for p in &pids {
            refresh(vec![*p]);
        }
        let (s, t) = snapshot();
        out!(
            "dump: windows={} windowless={} snapshot={t:?}",
            s.windows.len(),
            s.windowless_apps.len()
        );
        for w in &s.windows {
            out!(
                "dump: {} {} | {} | min={} hidden={} fs={} current_desktop={:?}",
                w.key,
                w.app_name,
                w.title,
                w.minimized,
                w.app_hidden,
                w.fullscreen,
                w.on_current_desktop
            );
        }
        for a in &s.windowless_apps {
            out!("dump: (无窗口) {}", a.app_name);
        }
        true
    })
}

/// `switcher-snapshot` 子命令。
pub fn switcher_snapshot() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        if !on_main(|_| tabtile_platform::accessibility_trusted(true)) {
            c.check("accessibility", false, "未获得辅助功能权限");
            return false;
        }
        on_main(|_| quit_hosts());
        let ok = run_cases(&mut c);
        on_main(|_| quit_hosts());
        ok && c.passed()
    })
}

fn run_cases(c: &mut Cases) -> bool {
    // 1. 启动宿主；A 最后启动，成为前台。
    let ids = [
        launch(&["--title", "tabtile-snap-B"]),
        launch(&["--title", "tabtile-snap-M", "--miniaturize"]),
        launch(&["--title", "tabtile-snap-F", "--fullscreen"]),
        launch(&["--title", "tabtile-snap-H", "--hide"]),
        launch(&["--title", "tabtile-snap-S", "--signals"]),
        launch(&["--no-window"]),
        launch(&["--no-window"]),
        launch(&["--title", "tabtile-snap-A"]),
    ];
    let Some([b, m, f, h, s, nw1, nw2, a]) = ids
        .iter()
        .copied()
        .collect::<Option<Vec<_>>>()
        .map(|v| <[i32; 8]>::try_from(v).expect("8 个进程号"))
    else {
        c.check("launch", false, format!("{ids:?}"));
        return false;
    };
    // 等全屏动画、最小化、隐藏完成，再把 A 切到前台（回到普通桌面）。
    std::thread::sleep(Duration::from_millis(2500));
    activate(a);
    std::thread::sleep(Duration::from_millis(1000));

    // 2. 冷缓存的快照：不做逐应用 AX 读取，应很快。
    let (_, cold) = snapshot();
    c.check(
        "cold-snapshot-fast",
        cold < Duration::from_millis(50),
        format!("{cold:?}"),
    );

    // 3. 阻塞刷新后核对各项。
    let all = vec![a, b, m, f, h, s, nw1, nw2];
    refresh(all.clone());
    let (snap, _) = snapshot();
    let one = |pid: i32| windows_of(&snap, pid).first().map(|w| (*w).clone());
    let (wa, wb, wm, wf, wh) = (one(a), one(b), one(m), one(f), one(h));
    let desk = |w: &Option<WindowRecord>| w.as_ref().map(|w| w.on_current_desktop);
    c.check(
        "desktops",
        [&wa, &wb, &wm, &wh]
            .iter()
            .all(|w| desk(w) == Some(Some(true)))
            && desk(&wf) == Some(Some(false)),
        format!(
            "A={:?} B={:?} M={:?} H={:?} F={:?}",
            desk(&wa),
            desk(&wb),
            desk(&wm),
            desk(&wh),
            desk(&wf)
        ),
    );
    c.check(
        "fullscreen-title",
        wf.as_ref()
            .is_some_and(|w| w.title == "tabtile-snap-F" && w.fullscreen),
        format!("{:?}", wf.as_ref().map(|w| (&w.title, w.fullscreen))),
    );
    c.check(
        "minimized-hidden",
        wm.as_ref().is_some_and(|w| w.minimized) && wh.as_ref().is_some_and(|w| w.app_hidden),
        format!(
            "M.min={:?} H.hidden={:?}",
            wm.as_ref().map(|w| w.minimized),
            wh.as_ref().map(|w| w.app_hidden)
        ),
    );
    let windowless: Vec<u32> = snap.windowless_apps.iter().map(|w| w.pid).collect();
    c.check(
        "windowless-per-pid",
        windowless.contains(&(nw1 as u32)) && windowless.contains(&(nw2 as u32)),
        format!("{windowless:?}"),
    );
    c.check(
        "focused-window",
        wa.as_ref()
            .is_some_and(|w| snap.focused_window == Some(w.key)),
        format!(
            "focused={:?} A={:?}",
            snap.focused_window,
            wa.as_ref().map(|w| w.key)
        ),
    );
    let own = std::process::id();
    c.check(
        "excludes-self",
        snap.windows.iter().all(|w| w.pid != own),
        "",
    );

    // 4. 桌面切换对照：切到 F 的全屏 Space。
    if let (Some(wa), Some(wf)) = (wa.clone(), wf.clone()) {
        activate(f);
        let desk_of = |s: &Snapshot, key: u64| {
            s.windows
                .iter()
                .find(|w| w.key == key)
                .map(|w| w.on_current_desktop)
        };
        let mut after = None;
        let invalidated = harness::wait_until(Duration::from_secs(3), || {
            let (s, _) = snapshot();
            let d = desk_of(&s, wa.key);
            after = Some((d, s.focused_window));
            d.is_some_and(|d| d != Some(true))
        });
        c.check(
            "space-change-invalidates",
            invalidated && after.is_some_and(|(_, focus)| focus != Some(wa.key)),
            format!("{after:?}"),
        );
        let settled = harness::wait_until(Duration::from_secs(1), || {
            let (s, _) = snapshot();
            desk_of(&s, wf.key) == Some(Some(true)) && desk_of(&s, wa.key) == Some(Some(false))
        });
        c.check("space-change-refreshed", settled, "F=当前 A=其他");
        activate(a);
        let back = harness::wait_until(Duration::from_secs(3), || {
            let (s, _) = snapshot();
            desk_of(&s, wf.key) == Some(Some(false)) && desk_of(&s, wa.key) == Some(Some(true))
        });
        c.check("space-change-back", back, "F=其他 A=当前");
    }

    // 5. 停住的宿主不拖慢刷新与快照。
    if let Some(g) = launch(&["--title", "tabtile-snap-G", "--hang"]) {
        std::thread::sleep(Duration::from_millis(1000));
        let t = refresh(vec![g]);
        let (_, snap_t) = snapshot();
        c.check(
            "hung-from-start",
            t < Duration::from_millis(400) && snap_t < Duration::from_millis(50),
            format!("refresh={t:?} snapshot={snap_t:?}"),
        );
    } else {
        c.check("hung-from-start", false, "宿主没有启动");
    }
    refresh(vec![s]);
    let (snap, _) = snapshot();
    let s_known = windows_of(&snap, s).first().map(|w| w.on_current_desktop);
    signal(s, "USR2");
    std::thread::sleep(Duration::from_millis(200));
    let t = refresh(vec![s]);
    let (_, snap_t) = snapshot();
    // 远程令牌创建的真实耗时：S 停住期间在后台线程直接创建 200 个令牌的元素，外部等待上限 2 秒。
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(tabtile_platform::remote_token_create_times(s, 200));
    });
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(times) => {
            let max = times.iter().max().copied().unwrap_or_default();
            let total: Duration = times.iter().sum();
            c.check(
                "remote-token-create-cost",
                max < Duration::from_millis(5) && total < Duration::from_millis(300),
                format!("n={} max={max:?} total={total:?}", times.len()),
            );
        }
        Err(_) => c.check("remote-token-create-cost", false, "2 秒内没有返回"),
    }
    c.check(
        "hung-after-known",
        s_known == Some(Some(true))
            && t < Duration::from_millis(400)
            && snap_t < Duration::from_millis(50),
        format!("before={s_known:?} refresh={t:?} snapshot={snap_t:?}"),
    );

    // 6. 会话期间的变化跟踪。
    if let Some(n) = launch(&["--title", "tabtile-snap-N", "--signals"]) {
        std::thread::sleep(Duration::from_millis(800));
        on_main(move |ctl| ctl.track_changes(&[n as u32]));
        let from = harness::mark();
        signal(n, "USR1");
        let got = harness::wait_event(from, "WindowsChanged", Duration::from_millis(200));
        c.check(
            "tracking-reports-new-window",
            got.is_some(),
            format!("{got:?}"),
        );
        // 显示器配置变化（只发通知，不真的改显示器）也要在会话中报告。
        std::thread::sleep(Duration::from_millis(100));
        let from = harness::mark();
        on_main(|_| {
            use objc2_app_kit::NSApplicationDidChangeScreenParametersNotification;
            use objc2_foundation::NSNotificationCenter;
            // SAFETY: 通知名为系统常量。
            unsafe {
                NSNotificationCenter::defaultCenter().postNotificationName_object(
                    NSApplicationDidChangeScreenParametersNotification,
                    None,
                )
            }
        });
        let display = harness::wait_event(from, "WindowsChanged", Duration::from_millis(200));
        c.check(
            "tracking-display-change",
            display.is_some(),
            format!("{display:?}"),
        );
        on_main(|ctl| ctl.end_session());
        std::thread::sleep(Duration::from_millis(300));
        let from = harness::mark();
        signal(n, "USR1");
        let quiet = harness::wait_event(from, "WindowsChanged", Duration::from_secs(1));
        c.check("tracking-stops", quiet.is_none(), format!("{quiet:?}"));
    } else {
        c.check("tracking-reports-new-window", false, "宿主没有启动");
    }

    // 6b. 同一应用两个窗口：刚切到另一个窗口、焦点通知还没处理就取快照，焦点窗口仍要是新的那个。
    if let Some(g) = launch(&["--title", "tabtile-snap-G1", "--title", "tabtile-snap-G2"]) {
        std::thread::sleep(Duration::from_millis(800));
        activate(g);
        refresh(vec![g]);
        std::thread::sleep(Duration::from_millis(500));
        let (s, _) = snapshot();
        let key_of = |t: &str| {
            windows_of(&s, g)
                .iter()
                .find(|w| w.title == t)
                .map(|w| w.key)
        };
        let (g1, g2) = (key_of("tabtile-snap-G1"), key_of("tabtile-snap-G2"));
        let before = s.focused_window;
        let ax_before = ax_main_focused(g);
        // 抬升 G1、等它到最前再取快照，全在同一次主线程调用里：期间焦点通知无法处理（模拟通知晚到）。
        // 已知偶发失败（虚拟机上偶尔出现，与切换器无关）：宿主启动后 G1 有时在最前；AXRaise 加 AXFrontmost
        // 有时只改了应用的主窗口与焦点、窗口没到最前。失败时下方诊断会打印两者，便于区分。
        let after_snap = g1.map(|k| {
            on_main(move |_| {
                let _ = tabtile_platform::activate(&tabtile_platform::ItemId::Window(k));
                std::thread::sleep(Duration::from_millis(400));
                tabtile_platform::snapshot()
            })
        });
        let after = after_snap.as_ref().map(|s| s.focused_window);
        let ok = g1.is_some() && before == g2 && after == Some(g1);
        if !ok {
            let titles = |s: &tabtile_platform::Snapshot| {
                windows_of(s, g)
                    .iter()
                    .map(|w| (w.key, w.title.clone()))
                    .collect::<Vec<_>>()
            };
            out!(
                "diag: late-notification before_windows={:?} after_windows={:?} front={:?} ax_before={:?} ax_after={:?}",
                titles(&s),
                after_snap.as_ref().map(titles),
                after_snap.as_ref().map(|s| s.frontmost_app.clone()),
                ax_before,
                ax_main_focused(g)
            );
        }
        c.check(
            "focused-window-late-notification",
            ok,
            format!("G1={g1:?} G2={g2:?} before={before:?} after={after:?}"),
        );
    } else {
        c.check("focused-window-late-notification", false, "宿主没有启动");
    }

    // 6c. 关掉但对象还在的窗口，切到全屏应用的桌面后取快照也不能列出。
    //     在全屏应用里打开切换器时，普通桌面上的这类窗口会被远程令牌找回，列表多出许多重复项。
    //     宿主启动后自己关掉 R2（窗口对象仍保留，与关掉主窗口后仍在后台的应用相同），且本程序之前从未见过 R2：
    //     先缓存过的元素关闭后读不到，会按已关闭排除，测不到远程令牌找回这条路径。
    if let Some(r) = launch(&[
        "--title",
        "tabtile-snap-R1",
        "--title",
        "tabtile-snap-R2",
        "--close",
        "tabtile-snap-R2",
    ]) {
        std::thread::sleep(Duration::from_millis(1200));
        // 切到全屏宿主 F 所在的桌面，普通桌面不再是当前桌面。
        activate(f);
        let front_pid = || {
            on_main(|_| {
                NSWorkspace::sharedWorkspace()
                    .frontmostApplication()
                    .map(|a| a.processIdentifier())
            })
        };
        let on_fs = harness::wait_until(Duration::from_secs(3), || front_pid() == Some(f));
        std::thread::sleep(Duration::from_millis(1500));
        refresh(vec![r]);
        let (s, _) = snapshot();
        let titles: Vec<String> = windows_of(&s, r).iter().map(|w| w.title.clone()).collect();
        // 只核对条数：R1 同在未显示的普通桌面上且从未缓存，远程令牌找不到它时标题为空（修复前后相同，另记为已知局限）；
        // 修复前 R2 也会列出，为 2 条。
        c.check(
            "retained-window-hidden-off-desktop",
            on_fs && titles.len() == 1,
            format!("on_fs={on_fs} titles={titles:?}"),
        );
        activate(a);
        std::thread::sleep(Duration::from_millis(1500));
    } else {
        c.check("retained-window-hidden-off-desktop", false, "宿主没有启动");
    }

    // 6d. 窗口尺寸（只用于缩略图宽高比）：与宿主在最小化之前记下的 NSWindow.frame 相差不超过 1 点，最小化后照样取得。
    let log_of = |t: &str| std::env::temp_dir().join(format!("{t}.frame"));
    let logged = |t: &str| -> Option<(i32, i32)> {
        let text = std::fs::read_to_string(log_of(t)).ok()?;
        let line = text.lines().find(|l| l.split(' ').next() == Some(t))?;
        let v: Vec<i32> = line
            .split(' ')
            .skip(1)
            .filter_map(|x| x.parse().ok())
            .collect();
        Some((*v.first()?, *v.get(1)?))
    };
    for t in ["tabtile-snap-Z", "tabtile-snap-ZM"] {
        let _ = std::fs::remove_file(log_of(t));
    }
    let (pz, pzm) = (log_of("tabtile-snap-Z"), log_of("tabtile-snap-ZM"));
    let z = launch(&[
        "--title",
        "tabtile-snap-Z",
        "--frame-log",
        &pz.to_string_lossy(),
    ]);
    let zm = launch(&[
        "--title",
        "tabtile-snap-ZM",
        "--miniaturize",
        "--frame-log",
        &pzm.to_string_lossy(),
    ]);
    match (z, zm) {
        (Some(z), Some(zm)) => {
            std::thread::sleep(Duration::from_millis(1500));
            refresh(vec![z, zm]);
            let (s, _) = snapshot();
            let size_of = |pid: i32| windows_of(&s, pid).first().map(|w| (w.size, w.minimized));
            let near = |a: (i32, i32), b: Option<(i32, i32)>| {
                b.is_some_and(|b| (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1)
            };
            let (got_z, got_zm) = (size_of(z), size_of(zm));
            c.check(
                "window-size",
                got_z.is_some_and(|(sz, _)| near(sz, logged("tabtile-snap-Z")))
                    && got_zm.is_some_and(|(sz, min)| min && near(sz, logged("tabtile-snap-ZM"))),
                format!(
                    "normal={got_z:?} log={:?} minimized={got_zm:?} log={:?}",
                    logged("tabtile-snap-Z"),
                    logged("tabtile-snap-ZM")
                ),
            );
        }
        other => c.check("window-size", false, format!("宿主没有启动 {other:?}")),
    }

    // 7. 应用退出后不再取快照，AX 缓存也会释放。
    if let Some(wb) = wb {
        let key = wb.key as u32;
        let had = on_main(move |_| tabtile_platform::ax_cache_contains(key));
        on_main(move |_| {
            if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(b) {
                app.terminate();
            }
        });
        let gone = harness::wait_until(Duration::from_secs(1), || {
            !on_main(move |_| tabtile_platform::ax_cache_contains(key))
        });
        c.check(
            "ax-cache-drops-gone-windows",
            had && gone,
            format!("had={had} gone={gone}"),
        );
    }
    out!(
        "switcher-snapshot: {}",
        if c.passed() { "ok" } else { "fail" }
    );
    true
}

/// 当前焦点窗口的窗口号（经平台层的 `focused_window`）。
fn focused_key() -> Option<u64> {
    on_main(|_| {
        tabtile_platform::focused_window()
            .and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| i.key)
    })
}

/// 进程是否隐藏 / 是否仍在运行。
fn app_state(pid: i32) -> (bool, bool) {
    on_main(move |_| {
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .map(|a| (a.isHidden(), !a.isTerminated()))
            .unwrap_or((false, false))
    })
}

/// 阻塞刷新后取快照里的某个窗口。
fn fresh_window(pid: i32, key: u64) -> Option<WindowRecord> {
    refresh(vec![pid]);
    snapshot().0.windows.into_iter().find(|w| w.key == key)
}

/// `switcher-actions` 子命令：切换到各类窗口，以及切换器内的 W/M/F/Q/H 操作。
pub fn switcher_actions() -> bool {
    use tabtile_platform::{ActionKey, ItemId};
    harness::run(|| {
        let mut c = Cases::new();
        if !on_main(|_| tabtile_platform::accessibility_trusted(true)) {
            c.check("accessibility", false, "未获得辅助功能权限");
            return false;
        }
        on_main(|_| quit_hosts());
        let ids = [
            launch(&["--title", "tabtile-act-M", "--miniaturize"]),
            launch(&["--title", "tabtile-act-F", "--fullscreen"]),
            launch(&["--title", "tabtile-act-H", "--hide"]),
            launch(&["--title", "tabtile-act-B"]),
            launch(&["--no-window"]),
            launch(&["--no-window"]),
            launch(&["--title", "tabtile-act-P1"]),
            launch(&["--title", "tabtile-act-P2"]),
            launch(&["--title", "tabtile-act-A"]),
        ];
        let Some(v) = ids.iter().copied().collect::<Option<Vec<i32>>>() else {
            c.check("launch", false, format!("{ids:?}"));
            on_main(|_| quit_hosts());
            return false;
        };
        let [m, f, h, b, nw1, nw2, p1, p2, a] = <[i32; 9]>::try_from(v).expect("9 个进程号");
        std::thread::sleep(Duration::from_millis(2500));
        activate(a);
        std::thread::sleep(Duration::from_millis(800));
        refresh(vec![m, f, h, b, p1, p2, a]);
        let (snap, _) = snapshot();
        let key = |pid: i32| windows_of(&snap, pid).first().map(|w| w.key);
        let (Some(km), Some(kf), Some(kh), Some(kb), Some(kp1), Some(ka)) =
            (key(m), key(f), key(h), key(b), key(p1), key(a))
        else {
            c.check("windows", false, "快照里缺少宿主窗口");
            on_main(|_| quit_hosts());
            return false;
        };
        let act = |item: ItemId| on_main(move |_| tabtile_platform::activate(&item));
        let perform = |action: ActionKey, item: ItemId| {
            on_main(move |_| tabtile_platform::perform(action, &item))
        };
        let settle = |ms| std::thread::sleep(Duration::from_millis(ms));

        // 1. 最小化的窗口：恢复并成为焦点。
        let r = act(ItemId::Window(km));
        let ok = harness::wait_until(Duration::from_secs(3), || focused_key() == Some(km));
        let restored = fresh_window(m, km).is_some_and(|w| !w.minimized);
        c.check(
            "activate-minimized",
            r.is_ok() && ok && restored,
            format!("{r:?} focus={ok} restored={restored}"),
        );
        // 2. 全屏窗口（在其他 Space）：成为焦点。
        let r = act(ItemId::Window(kf));
        let ok = harness::wait_until(Duration::from_secs(3), || focused_key() == Some(kf));
        c.check(
            "activate-fullscreen",
            r.is_ok() && ok,
            format!("{r:?} focus={ok}"),
        );
        // 3. 隐藏应用的窗口：不再隐藏。
        let r = act(ItemId::Window(kh));
        let shown = harness::wait_until(Duration::from_secs(2), || !app_state(h).0);
        c.check(
            "activate-hidden",
            r.is_ok() && shown,
            format!("{r:?} shown={shown}"),
        );
        act(ItemId::Window(ka)).ok();
        settle(1000);
        // 诊断（不计入通过判定）：离开全屏桌面后再切到隐藏应用的窗口，看它是否排到了最前。
        on_main(move |_| {
            if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(h) {
                app.hide();
            }
        });
        harness::wait_until(Duration::from_secs(2), || app_state(h).0);
        let desk = fresh_window(h, kh).map(|w| w.on_current_desktop);
        let r = act(ItemId::Window(kh));
        settle(1000);
        refresh(vec![h, b, p1, p2, a]);
        let top = snapshot()
            .0
            .windows
            .into_iter()
            .find(|w| !w.minimized && !w.app_hidden && w.on_current_desktop == Some(true))
            .map(|w| (w.key, w.title));
        out!(
            "diag activate-hidden-front: {r:?} top={top:?} focus={:?} kh={kh} desk_before={desk:?}（Some(true) 走当前桌面分支，否则走跨桌面分支）",
            focused_key()
        );
        act(ItemId::Window(ka)).ok();
        settle(1000);

        // 4. 最小化往返。
        let r1 = perform(ActionKey::Minimize, ItemId::Window(ka));
        settle(1000);
        let min = fresh_window(a, ka).is_some_and(|w| w.minimized);
        let r2 = perform(ActionKey::Minimize, ItemId::Window(ka));
        settle(1000);
        let back = fresh_window(a, ka).is_some_and(|w| !w.minimized);
        c.check(
            "minimize-toggle",
            r1.is_ok() && r2.is_ok() && min && back,
            format!("{r1:?} {r2:?} min={min} back={back}"),
        );
        // 5. 全屏往返。
        let r1 = perform(ActionKey::Fullscreen, ItemId::Window(kb));
        settle(2000);
        let fs = fresh_window(b, kb).is_some_and(|w| w.fullscreen);
        let r2 = perform(ActionKey::Fullscreen, ItemId::Window(kb));
        settle(2000);
        let out = fresh_window(b, kb).is_some_and(|w| !w.fullscreen);
        c.check(
            "fullscreen-toggle",
            r1.is_ok() && r2.is_ok() && fs && out,
            format!("{r1:?} {r2:?} fs={fs} out={out}"),
        );
        // 6. 关闭窗口：关闭后立即取的快照里就没有它（不等变化通知）；之后的后台扫描也不让它回来
        //    （测试宿主保留关闭的窗口对象，CGWindowList 仍列出它）。
        refresh(vec![a]);
        let (r, gone_now) = on_main(move |_| {
            let r = tabtile_platform::perform(ActionKey::Close, &ItemId::Window(ka));
            let gone = !tabtile_platform::snapshot()
                .windows
                .iter()
                .any(|w| w.key == ka);
            (r, gone)
        });
        settle(1000);
        let (s, _) = snapshot();
        let still_gone = !s.windows.iter().any(|w| w.key == ka);
        c.check(
            "close-window",
            r.is_ok() && gone_now && still_gone,
            format!("{r:?} gone_now={gone_now} still_gone={still_gone}"),
        );
        // 7. 隐藏无窗口实例 1，实例 2 不受影响。
        let r = perform(ActionKey::Hide, ItemId::App(nw1 as u32));
        let hidden = harness::wait_until(Duration::from_secs(2), || app_state(nw1).0);
        let other = !app_state(nw2).0;
        c.check(
            "hide-app",
            r.is_ok() && hidden && other,
            format!("{r:?} hidden={hidden} other_visible={other}"),
        );
        // 不适用的组合。
        let r = perform(ActionKey::Close, ItemId::App(nw1 as u32));
        c.check(
            "unsupported",
            matches!(r, Err(tabtile_platform::PlatformError::Unsupported(_))),
            format!("{r:?}"),
        );
        // 8. 退出 P1，同一 bundle 的 P2 仍在。
        let r = perform(ActionKey::Quit, ItemId::Window(kp1));
        let quit = harness::wait_until(Duration::from_secs(2), || !app_state(p1).1);
        let alive = app_state(p2).1;
        c.check(
            "quit-process-only",
            r.is_ok() && quit && alive,
            format!("{r:?} p1_exited={quit} p2_alive={alive}"),
        );

        // 9. 激活没有窗口的应用（例如关掉主窗口的微信）：应用收到 reopen 后显示主窗口并到前台。
        //    按 bundle 再次打开时系统不保证选哪个实例，所以只留这一个测试宿主。
        on_main(|_| quit_hosts());
        match launch(&["--no-window", "--reopen-window", "--title", "tabtile-act-R"]) {
            Some(r) => {
                std::thread::sleep(Duration::from_millis(800));
                // 宿主启动时会自己激活：先隐藏它，确认前台已不是宿主（与微信在后台的情形相同）。
                let front_pid = || {
                    on_main(|_| {
                        NSWorkspace::sharedWorkspace()
                            .frontmostApplication()
                            .map(|a| a.processIdentifier())
                    })
                };
                on_main(move |_| {
                    if let Some(app) =
                        NSRunningApplication::runningApplicationWithProcessIdentifier(r)
                    {
                        app.hide();
                    }
                });
                let away = harness::wait_until(Duration::from_secs(2), || front_pid() != Some(r));
                let res = act(ItemId::App(r as u32));
                let reopened = harness::wait_until(Duration::from_secs(3), || {
                    windows_of(&snapshot().0, r)
                        .iter()
                        .any(|w| w.title == "tabtile-act-R-reopened")
                });
                let front = harness::wait_until(Duration::from_secs(2), || front_pid() == Some(r));
                c.check(
                    "activate-windowless-reopens",
                    away && res.is_ok() && reopened && front,
                    format!("away={away} {res:?} reopened={reopened} front={front}"),
                );
            }
            None => c.check("activate-windowless-reopens", false, "宿主没有启动"),
        }

        // 10. 合并项：G（G1、G2 同一进程）、同一应用另一进程的 H1、遮挡窗口 X（再一个宿主进程）。
        //     应用激活只带出同一进程的窗口；raise_behind 另外激活 H、再激活回 G，应为 G1 > G2 > H1 > X，焦点在 G1。
        on_main(|_| quit_hosts());
        let group = [
            launch(&["--title", "tabtile-act-G1", "--title", "tabtile-act-G2"]),
            launch(&["--title", "tabtile-act-H1"]),
            launch(&["--title", "tabtile-act-X"]),
        ];
        match group {
            [Some(g), Some(hp), Some(x)] => {
                settle(2000);
                refresh(vec![g, hp, x]);
                let (s, _) = snapshot();
                let by_title = |t: &str| s.windows.iter().find(|w| w.title == t).map(|w| w.key);
                match (
                    by_title("tabtile-act-G1"),
                    by_title("tabtile-act-G2"),
                    by_title("tabtile-act-H1"),
                    by_title("tabtile-act-X"),
                ) {
                    (Some(g1), Some(g2), Some(h1), Some(kx)) => {
                        // 先排成 X > H1 > G2 > G1。
                        for k in [g1, g2, h1, kx] {
                            act(ItemId::Window(k)).ok();
                            settle(600);
                        }
                        let names = [(g1, "G1"), (g2, "G2"), (h1, "H1"), (kx, "X")];
                        let order = || {
                            snapshot()
                                .0
                                .windows
                                .iter()
                                .filter_map(|w| names.iter().find(|(k, _)| *k == w.key))
                                .map(|(_, n)| *n)
                                .collect::<Vec<_>>()
                                .join(">")
                        };
                        let before = order();
                        let r = act(ItemId::Window(g1));
                        on_main(move |_| tabtile_platform::raise_behind(g1, &[g2, h1]));
                        settle(1000);
                        let after = order();
                        let focus = focused_key();
                        c.check(
                            "group-raise",
                            r.is_ok() && after == "G1>G2>H1>X" && focus == Some(g1),
                            format!("{r:?} before={before} after={after} focus={focus:?}"),
                        );
                    }
                    other => c.check("group-raise", false, format!("快照里缺少窗口 {other:?}")),
                }
            }
            other => c.check("group-raise", false, format!("宿主没有启动 {other:?}")),
        }

        on_main(|_| quit_hosts());
        out!(
            "switcher-actions: {}",
            if c.passed() { "ok" } else { "fail" }
        );
        c.passed()
    })
}

/// 本进程当前的 phys_footprint 字节数（与“活动监视器”的“内存”同源）；读取失败时返回 0。
fn phys_footprint() -> u64 {
    // SAFETY: info 为对应 flavor 的结构体，指针在调用期间有效。
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::proc_pid_rusage(
            std::process::id() as i32,
            libc::RUSAGE_INFO_V2,
            (&raw mut info).cast(),
        )
    };
    if rc == 0 { info.ri_phys_footprint } else { 0 }
}

/// `icons` 子命令：经图标辅助进程取 4 个路径的图标（含一个不存在的），核对回包、辅助进程已退出与本进程内存增量。
pub fn icons() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        let host = crate::mac::host_app().to_string_lossy().into_owned();
        let apps: Vec<(String, String)> = [
            (
                "finder",
                "/System/Library/CoreServices/Finder.app".to_string(),
            ),
            ("safari", "/Applications/Safari.app".to_string()),
            ("host", host),
            ("none", "/nonexistent/tabtile-none.app".to_string()),
        ]
        .into_iter()
        .map(|(a, p)| (a.to_string(), p))
        .collect();
        // 预热一次：首次启动子进程、起线程的一次性开销不计入（只测每次请求的持续成本）。
        let warm = apps.clone();
        let from = harness::mark();
        on_main(move |_| tabtile_platform::request_icons(warm));
        harness::wait_event(from, "IconsReady", Duration::from_secs(3));
        std::thread::sleep(Duration::from_millis(300));
        let before = phys_footprint();
        let from = harness::mark();
        let start = Instant::now();
        on_main(move |_| tabtile_platform::request_icons(apps));
        let got = harness::wait_event(from, "IconsReady", Duration::from_secs(3));
        let text = harness::event_text(from, "IconsReady").unwrap_or_default();
        let icons = text.matches("Bitmap(256x256)").count();
        let requested = ["\"finder\"", "\"safari\"", "\"host\"", "\"none\""]
            .iter()
            .all(|a| text.contains(a));
        c.check(
            "icons-batch",
            got.is_some() && icons == 3 && requested && !text.contains("(\"none\", Bitmap"),
            format!(
                "after={:?} icons={icons} requested_all={requested}",
                start.elapsed()
            ),
        );
        let helper_alive = std::process::Command::new("/usr/bin/pgrep")
            .args(["-x", "tabtile-iconhelper"])
            .status()
            .is_ok_and(|s| s.success());
        c.check("helper-exited", !helper_alive, "");
        std::thread::sleep(Duration::from_millis(300));
        let delta = phys_footprint().saturating_sub(before);
        c.check(
            "footprint-delta",
            delta < 2 * 1024 * 1024,
            format!("{} KB", delta / 1024),
        );
        out!("icons: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// 用 CGEventPost（HID 层）把光标移到 `(x, y)`（全局坐标，左上原点），`click` 时再按下抬起左键。
pub(crate) fn mouse_at(x: i32, y: i32, click: bool) {
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{
        CGEvent, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType,
        CGMouseButton,
    };
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    let p = CGPoint::new(f64::from(x), f64::from(y));
    let mut kinds = vec![CGEventType::MouseMoved];
    if click {
        kinds.extend([CGEventType::LeftMouseDown, CGEventType::LeftMouseUp]);
    }
    for kind in kinds {
        if let Some(e) = CGEvent::new_mouse_event(source.as_deref(), kind, p, CGMouseButton::Left) {
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

/// 本进程是否有在屏的浮层窗口（层级 NSPopUpMenuWindowLevel = 101）。
fn overlay_on_screen() -> bool {
    use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CFType};
    use objc2_core_graphics::{
        CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowLayer, kCGWindowOwnerPID,
    };
    let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0) else {
        return false;
    };
    // SAFETY: 数组元素都是 CFDictionary<CFString, CFType>；键为 CoreGraphics 常量。
    let (list, k_pid, k_layer) = unsafe {
        let list: &CFArray<CFDictionary<CFString, CFType>> = list.cast_unchecked();
        (list, kCGWindowOwnerPID, kCGWindowLayer)
    };
    let own = i64::from(std::process::id());
    list.iter().any(|info| {
        let n = |k: &CFString| {
            info.get(k)
                .and_then(|v| v.downcast::<CFNumber>().ok())
                .and_then(|n| n.as_i64())
        };
        n(k_pid) == Some(own) && n(k_layer) == Some(101)
    })
}

/// 9 格的浮层模型（草图 A 示例：3 个角标、1 个淡显、标题含 emoji）。
fn sample_model(
    screen: tabtile_platform::Rect,
) -> (
    tabtile_platform::OverlayModel,
    Vec<Option<std::sync::Arc<tabtile_platform::Bitmap>>>,
) {
    use std::sync::Arc;
    use tabtile_core::switcher::{Tile, hint_text};
    let names = [
        "Safari",
        "备忘录",
        "终端",
        "访达",
        "邮件",
        "日历",
        "预览",
        "音乐",
        "照片",
    ];
    let badges = [
        None,
        Some("最小化"),
        None,
        None,
        Some("全屏"),
        None,
        Some("其他桌面"),
        None,
        None,
    ];
    let tiles = names
        .iter()
        .zip(badges)
        .enumerate()
        .map(|(i, (n, b))| Tile {
            app: format!("app.{i}"),
            app_name: n.to_string(),
            badge: b,
            dimmed: i == 7,
            title: String::new(),
            window: None,
            aspect: tabtile_core::switcher::DEFAULT_ASPECT,
            other_desktop: false,
            windows: 1,
        })
        .collect();
    let solid = |r: u8, g: u8, b: u8| {
        let px: Vec<u8> = (0..144 * 144).flat_map(|_| [r, g, b, 255]).collect();
        Some(Arc::new(tabtile_platform::Bitmap {
            width: 144,
            height: 144,
            rgba: px,
        }))
    };
    let icons = vec![
        solid(47, 124, 246),
        solid(245, 197, 66),
        None,
        solid(30, 144, 255),
        solid(52, 199, 89),
        None,
        solid(142, 142, 147),
        solid(250, 60, 86),
        solid(255, 149, 0),
    ];
    let model = tabtile_platform::OverlayModel {
        lang: tabtile_core::i18n::Lang::Zh,
        tiles,
        selected: 1,
        columns: 9,
        title: "测试窗口 😀".into(),
        hint: Some(hint_text(false, tabtile_core::i18n::Lang::Zh)),
        prompt: None,
        screen,
        scale: 1.0,
        style: tabtile_core::switcher::Style::Icons,
        layout: None,
        capture: false,
        tabs: None,
        arrows: false,
        window_hint: None,
        top: None,
    };
    (model, icons)
}

/// `overlay-smoke` 子命令：浮层冷热显示耗时、面板内外鼠标事件、监听随隐藏移除、全屏应用上显示不改前台、截图。
pub fn overlay_smoke() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        if !on_main(|_| tabtile_platform::accessibility_trusted(true)) {
            c.check("accessibility", false, "未获得辅助功能权限");
            return false;
        }
        on_main(|_| quit_hosts());
        let displays = on_main(|_| tabtile_platform::displays());
        let Some(screen) = displays.first().map(|d| d.frame) else {
            c.check("displays", false, "没有显示器");
            return false;
        };
        let (model, icons) = sample_model(screen);
        let show = {
            let (model, icons) = (model.clone(), icons.clone());
            move || {
                let (model, icons) = (model.clone(), icons.clone());
                on_main(move |ctl| {
                    let start = tabtile_platform::now_ms();
                    ctl.show_overlay(&model, &icons)
                        .map_or(u64::MAX, |v| v.saturating_sub(start))
                })
            }
        };
        // 1. 冷、热两次显示。
        let cold = show();
        on_main(|ctl| ctl.hide_overlay());
        let warm = show();
        c.check(
            "show-latency",
            cold < 100 && warm < 100,
            format!("cold={cold}ms warm={warm}ms"),
        );

        // 1b. 光标静止在某格上时显示浮层：面板出现在光标下不算移动、不改选中；真正挪动后才算。
        match on_main(|_| tabtile_platform::overlay_tile_frame(2)) {
            Some(t) => {
                let (x, y) = (t.x + t.w / 2, t.y + t.h / 2);
                on_main(|ctl| ctl.hide_overlay());
                mouse_at(x, y, false);
                std::thread::sleep(Duration::from_millis(200));
                let from = harness::mark();
                show();
                let quiet =
                    harness::wait_event(from, "Overlay(", Duration::from_millis(400)).is_none();
                mouse_at(x + 2, y, false);
                let hover =
                    harness::wait_event(from, "Overlay(Hover(2))", Duration::from_millis(500))
                        .is_some();
                c.check(
                    "static-cursor-no-hover",
                    quiet && hover,
                    format!("quiet={quiet} hover_after_move={hover}"),
                );
                on_main(|ctl| ctl.hide_overlay());
                show();
            }
            None => c.check("static-cursor-no-hover", false, "取不到第 3 格的位置"),
        }

        // 2. 面板内移动、悬停、点击第 3 格。
        let tile = on_main(|_| tabtile_platform::overlay_tile_frame(2));
        if let Some(t) = tile {
            let from = harness::mark();
            mouse_at(t.x + t.w / 2, t.y + t.h / 2, false);
            let moved =
                harness::wait_event(from, "Overlay(Moved)", Duration::from_millis(500)).is_some();
            let hover = harness::wait_event(from, "Overlay(Hover(2))", Duration::from_millis(500))
                .is_some();
            mouse_at(t.x + t.w / 2, t.y + t.h / 2, true);
            let click = harness::wait_event(from, "Overlay(Click(2))", Duration::from_millis(500))
                .is_some();
            c.check(
                "panel-mouse",
                moved && hover && click,
                format!("moved={moved} hover={hover} click={click}"),
            );
        } else {
            c.check("panel-mouse", false, "取不到第 3 格的位置");
        }
        // 3. 面板外点击（同一屏，以及另一屏）。
        let from = harness::mark();
        mouse_at(screen.x + 40, screen.y + 200, true);
        let outside =
            harness::wait_event(from, "Overlay(ClickOutside)", Duration::from_millis(500))
                .is_some();
        c.check("click-outside", outside, "");
        if let Some(d) = displays.get(1) {
            let from = harness::mark();
            mouse_at(d.frame.x + d.frame.w / 2, d.frame.y + d.frame.h / 2, true);
            let other =
                harness::wait_event(from, "Overlay(ClickOutside)", Duration::from_millis(500))
                    .is_some();
            c.check("click-other-screen", other, "");
        } else {
            out!("overlay: 跳过多屏点击");
        }
        // 4. 隐藏后不再收到鼠标事件。
        on_main(|ctl| ctl.hide_overlay());
        let from = harness::mark();
        mouse_at(screen.x + 40, screen.y + 220, true);
        let quiet = harness::wait_event(from, "Overlay(", Duration::from_millis(500)).is_none();
        c.check(
            "monitors-removed",
            quiet && !overlay_on_screen(),
            format!("quiet={quiet}"),
        );

        // 5. 全屏应用在前台时显示，前台应用不变、浮层在屏上。
        if let Some(fpid) = launch(&["--title", "tabtile-ovl-F", "--fullscreen"]) {
            std::thread::sleep(Duration::from_millis(2500));
            activate(fpid);
            std::thread::sleep(Duration::from_millis(800));
            let front = || {
                on_main(|_| {
                    objc2_app_kit::NSWorkspace::sharedWorkspace()
                        .frontmostApplication()
                        .map(|a| a.processIdentifier())
                })
            };
            let before = front();
            show();
            std::thread::sleep(Duration::from_millis(300));
            let after = front();
            let visible = overlay_on_screen();
            c.check(
                "over-fullscreen",
                before == Some(fpid) && after == Some(fpid) && visible,
                format!("front {before:?}→{after:?} visible={visible}"),
            );
            on_main(|ctl| ctl.hide_overlay());
            on_main(|_| quit_hosts());
            std::thread::sleep(Duration::from_millis(1500));
        } else {
            c.check("over-fullscreen", false, "宿主没有启动");
        }
        // 5b. 应用图标样式的格子位置，以及只有 Q 提示时面板增高后的命中范围。
        icons_frame_cases(&mut c, &model, &icons);

        // 6. 截图：显示浮层 3 秒，由外部截图工具截取。
        show();
        out!("overlay: capture");
        std::thread::sleep(Duration::from_secs(3));
        on_main(|ctl| ctl.hide_overlay());

        // 7. 标题列表样式：显示耗时与行位置、滚轮、点击与静止光标。
        list_cases(&mut c, screen);
        // 采集画面安排在原有输入与延时用例之后。
        crate::switcher::english_overlay_cases(&mut c);
        crate::switcher::grouped_overlay_cases(&mut c);
        crate::switcher::badge_layout_cases(&mut c);
        crate::switcher::tabs_overlay_cases(&mut c);
        out!("overlay: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// 应用图标样式的格子位置与命中范围：
/// - `icons-frame-bare`、`icons-frame-prompt`：按 core 的行位置与面板高核对第 3 格（格子含下方的名字位）。无底部行、
///   只有 Q 提示两种情况各核对一次；后一种面板增高一行，再核对鼠标移到该格上得到对应的悬停事件。
/// - `icons-name-click`：点选中项下方的应用名得到该项的点击，点名字位下方的空隙不产生点击。
/// - `icons-footer-toggle`：关闭按键提示时 Q 提示出现又消失，图标格在屏幕上的位置不变；指针停在某格的上边缘，
///   提示消失后原地点击仍命中同一项。
/// - `icons-paging`：屏幕放不下全部行时按页显示，页跟随选中项且互不重叠，面板大小不变、不超出屏幕。
///
/// 最后显示超长标题与超长应用名 3 秒，供主机侧截图。
fn icons_frame_cases(
    c: &mut Cases,
    base: &tabtile_platform::OverlayModel,
    icons: &[Option<std::sync::Arc<tabtile_platform::Bitmap>>],
) {
    use tabtile_core::switcher::{GAP, NAME_H, PADDING, TILE, icons_height, icons_row_y};
    let screen = base.screen;
    let n = base.tiles.len() as f64;
    let width = n * TILE + (n - 1.0) * GAP + 2.0 * PADDING;
    let left = f64::from(screen.x) + (f64::from(screen.w) - width) / 2.0;
    let cases = [
        ("icons-frame-bare", None, false),
        ("icons-frame-prompt", Some("再按 Q 退出「备忘录」"), true),
    ];
    for (name, prompt, footer) in cases {
        let mut m = base.clone();
        m.hint = None;
        m.prompt = prompt.map(str::to_owned);
        show_model(&m, icons);
        // 面板按带底部一行的高度定位：底部一行有无不改变格子在屏幕上的位置。
        let top = f64::from(screen.y) + (f64::from(screen.h) - icons_height(1, true)) / 2.0;
        let (wx, wy) = (left + PADDING + 2.0 * (TILE + GAP), top + icons_row_y(0));
        let got = on_main(|_| tabtile_platform::overlay_tile_frame(2));
        let near = got.is_some_and(|g| {
            (f64::from(g.x) - wx).abs() <= 1.0
                && (f64::from(g.y) - wy).abs() <= 1.0
                && (f64::from(g.w) - TILE).abs() <= 1.0
                && (f64::from(g.h) - (TILE + NAME_H)).abs() <= 1.0
        });
        let hover = match got {
            Some(t) if footer => {
                // 先记下起点再挪两步：第一步就可能已经落在该格上并发出悬停事件。
                let from = harness::mark();
                mouse_at(t.x + t.w / 2 - 20, t.y + TILE as i32 / 2, false);
                mouse_at(t.x + t.w / 2, t.y + TILE as i32 / 2, false);
                harness::wait_event(from, "Overlay(Hover(2))", Duration::from_millis(500)).is_some()
            }
            _ => true,
        };
        c.check(
            name,
            near && hover,
            format!("tile2={got:?} want=({wx:.1},{wy:.1}) hover={hover}"),
        );
        on_main(|ctl| ctl.hide_overlay());
    }

    // icons-name-click：选中第 4 格（9 列排布下在屏幕中部）；点它下方的应用名，再点名字位下方 3 点处的空隙。
    let mut m = base.clone();
    m.hint = None;
    m.selected = 4;
    show_model(&m, icons);
    match on_main(|_| tabtile_platform::overlay_tile_frame(4)) {
        Some(t) => {
            let (x, y) = (t.x + t.w / 2, t.y + TILE as i32 + NAME_H as i32 / 2);
            let from = harness::mark();
            mouse_at(x - 20, y, false);
            mouse_at(x, y, true);
            let click = harness::wait_event(from, "Overlay(Click(4))", Duration::from_millis(500))
                .is_some();
            let from = harness::mark();
            mouse_at(x, t.y + TILE as i32 + NAME_H as i32 + 3, true);
            let gap_quiet =
                harness::wait_event(from, "Overlay(Click(", Duration::from_millis(400)).is_none();
            c.check(
                "icons-name-click",
                click && gap_quiet,
                format!("tile4={t:?} click={click} gap_quiet={gap_quiet}"),
            );
        }
        None => c.check("icons-name-click", false, "取不到第 5 格的位置"),
    }
    on_main(|ctl| ctl.hide_overlay());

    // icons-footer-toggle：3 列 9 项、选中第 4 格（第 2 行）、关闭按键提示。先带 Q 提示显示，指针移到第 4 格
    // 顶边内 2 点处；再按提示消失后的模型重画（悬停清除或超时都是这一步），核对格子位置不变并原地点击。
    let mut m = base.clone();
    m.columns = 3;
    m.hint = None;
    m.selected = 4;
    m.prompt = Some("再按 Q 退出「邮件」".into());
    show_model(&m, icons);
    let with = on_main(|_| tabtile_platform::overlay_tile_frame(4));
    if let Some(t) = with {
        let (x, y) = (t.x + t.w / 2, t.y + 2);
        mouse_at(x - 20, y, false);
        mouse_at(x, y, false);
        m.prompt = None;
        show_model(&m, icons);
        let without = on_main(|_| tabtile_platform::overlay_tile_frame(4));
        let from = harness::mark();
        mouse_at(x, y, true);
        let click =
            harness::wait_event(from, "Overlay(Click(4))", Duration::from_millis(500)).is_some();
        c.check(
            "icons-footer-toggle",
            with == without && click,
            format!("with={with:?} without={without:?} point=({x},{y}) click={click}"),
        );
    } else {
        c.check("icons-footer-toggle", false, "取不到第 5 格的位置");
    }
    on_main(|ctl| ctl.hide_overlay());

    // icons-paging：3 列 9 项排 3 行，屏高 600 只放得下 2 行（2 行面板高 476，3 行 672）。
    // 选中首行时显示第 0、1 行；选中末行时翻到下一页，只有第 2 行、画在页内第一行的位置；
    // 两页的面板大小与位置相同，顶边不超出屏幕。
    let mut m = base.clone();
    m.columns = 3;
    m.hint = None;
    m.screen.h = 600;
    let width = 3.0 * TILE + 2.0 * GAP + 2.0 * PADDING;
    let left = f64::from(screen.x) + (f64::from(screen.w) - width) / 2.0;
    let top = f64::from(screen.y) + (600.0 - icons_height(2, true)) / 2.0;
    let mut ok = top >= f64::from(screen.y);
    let mut detail = Vec::new();
    for (selected, first) in [(1usize, 0usize), (8, 2)] {
        m.selected = selected;
        show_model(&m, icons);
        for i in [0usize, 4, 8] {
            let (col, row) = (i % 3, i / 3);
            let got = on_main(move |_| tabtile_platform::overlay_tile_frame(i));
            let want = (first..first + 2).contains(&row).then(|| {
                (
                    left + PADDING + col as f64 * (TILE + GAP),
                    top + icons_row_y(row - first),
                )
            });
            let same = match (got, want) {
                (Some(g), Some((wx, wy))) => {
                    (f64::from(g.x) - wx).abs() <= 1.0 && (f64::from(g.y) - wy).abs() <= 1.0
                }
                (None, None) => true,
                _ => false,
            };
            ok &= same;
            detail.push(format!("sel={selected} tile{i}={got:?} want={want:?}"));
        }
        if first > 0 {
            // 截图：最后一页（主机侧在标记出现后截取）。
            out!("overlay: capture-page2");
            std::thread::sleep(Duration::from_secs(3));
        }
        on_main(|ctl| ctl.hide_overlay());
    }
    c.check("icons-paging", ok, detail.join("; "));

    // 截图：超长标题与超长应用名（中文、表情与英文混排），3 列排布保证整块面板在屏内。
    let mut m = base.clone();
    m.columns = 3;
    m.title = "测试窗口 😀 一个很长很长的窗口标题，用来检查顶部标题行超宽时末尾省略、不超出面板 The quick brown fox jumps over the lazy dog".into();
    m.tiles[1].app_name = "名字特别长的示例应用 😀 Example Application".into();
    show_model(&m, icons);
    out!("overlay: capture-long");
    std::thread::sleep(Duration::from_secs(3));
    on_main(|ctl| ctl.hide_overlay());
}

/// 标题列表样式的示例模型：`n` 行，含角标、无窗口项（第 2 行）与带表情、带角标的超长标题（第 0 行），选中第 1 行，排布由 core 算出。
fn list_model(
    screen: tabtile_platform::Rect,
    n: usize,
) -> (
    tabtile_platform::OverlayModel,
    Vec<Option<std::sync::Arc<tabtile_platform::Bitmap>>>,
) {
    use tabtile_core::switcher::{DEFAULT_ASPECT, Style, Tile, list_layout};
    let (mut model, sample_icons) = sample_model(screen);
    let badges = [Some("其他桌面"), Some("全屏"), None, Some("最小化"), None];
    model.tiles = (0..n)
        .map(|i| Tile {
            app: format!("app.{i}"),
            app_name: format!("应用 {i}"),
            badge: badges[i % badges.len()],
            dimmed: i == 2,
            title: match i {
                0 => "测试窗口 😀 一个很长很长的窗口标题，用来检查行尾的省略号不会盖住右侧的角标，也不会换到第二行；再补一段让它一定超出行宽".into(),
                2 => String::new(),
                _ => format!("窗口 {i}"),
            },
            window: None,
            aspect: DEFAULT_ASPECT,
            other_desktop: false,
            windows: 1,
        })
        .collect();
    model.selected = 1;
    model.columns = 1;
    model.style = Style::List;
    model.layout = Some(list_layout(&model, 0, Some(1)));
    let icons = (0..n)
        .map(|i| sample_icons[i % sample_icons.len()].clone())
        .collect();
    (model, icons)
}

/// 面板左上角的全局位置：在模型的屏幕上水平居中；`top` 为 Some 时上沿为 `screen.y + top`，否则垂直居中。
pub(crate) fn panel_origin(model: &tabtile_platform::OverlayModel) -> (f64, f64) {
    let l = model.layout.as_ref().expect("新样式带排布");
    let s = model.screen;
    (
        f64::from(s.x) + (f64::from(s.w) - l.width) / 2.0,
        f64::from(s.y) + model.top.unwrap_or((f64::from(s.h) - l.height) / 2.0),
    )
}

/// 在 (x, y)（全局点）注入一个左键类鼠标事件，带上 `mods` 的修饰键标志（鼠标拖动用例）。
fn mouse_event(
    kind: objc2_core_graphics::CGEventType,
    x: i32,
    y: i32,
    mods: &[crate::record::Mod],
) {
    post_mouse(kind, x, y, mods);
    std::thread::sleep(Duration::from_millis(30));
}

/// 立即发出一次无按键的鼠标移动事件到 (x, y)，不等待（高频移动的资源测量用）。
pub(crate) fn mouse_move_now(x: i32, y: i32) {
    post_mouse(objc2_core_graphics::CGEventType::MouseMoved, x, y, &[]);
}

/// 用 CGEventPost（HID 层）发出一次鼠标事件，带上 `mods` 的修饰键标志。
fn post_mouse(kind: objc2_core_graphics::CGEventType, x: i32, y: i32, mods: &[crate::record::Mod]) {
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{
        CGEvent, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGMouseButton,
    };
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    let p = CGPoint::new(f64::from(x), f64::from(y));
    if let Some(e) = CGEvent::new_mouse_event(source.as_deref(), kind, p, CGMouseButton::Left) {
        CGEvent::set_flags(Some(&e), crate::record::flags(mods));
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
    }
}

/// 在 (x, y) 按下（`down`）或松开左键，带上 `mods` 的修饰键标志。
pub(crate) fn mouse_button(x: i32, y: i32, down: bool, mods: &[crate::record::Mod]) {
    use objc2_core_graphics::CGEventType;
    let kind = if down {
        CGEventType::LeftMouseDown
    } else {
        CGEventType::LeftMouseUp
    };
    mouse_event(kind, x, y, mods);
}

/// 左键按住时把光标移到 (x, y)（`LeftMouseDragged`），事件带上 `mods` 的修饰键标志。
pub(crate) fn mouse_drag(x: i32, y: i32, mods: &[crate::record::Mod]) {
    mouse_event(
        objc2_core_graphics::CGEventType::LeftMouseDragged,
        x,
        y,
        mods,
    );
}

/// 不按鼠标键把光标移到 (x, y)，事件带上 `mods` 的修饰键标志（鼠标拖动按事件自带的修饰键复核）。
pub(crate) fn mouse_hover(x: i32, y: i32, mods: &[crate::record::Mod]) {
    mouse_event(objc2_core_graphics::CGEventType::MouseMoved, x, y, mods);
}

/// 在光标处发一次行单位的滚轮事件：`lines` 为负表示向下（显示更靠后的内容）。
pub(crate) fn wheel(lines: i32) {
    use objc2_core_graphics::{
        CGEvent, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGScrollEventUnit,
    };
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    if let Some(e) =
        CGEvent::new_scroll_wheel_event2(source.as_deref(), CGScrollEventUnit::Line, 1, lines, 0, 0)
    {
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
    }
    std::thread::sleep(Duration::from_millis(80));
}

/// 显示一个模型，返回从提交到可见的耗时（毫秒）；失败为 u64::MAX。
fn show_model(
    model: &tabtile_platform::OverlayModel,
    icons: &[Option<std::sync::Arc<tabtile_platform::Bitmap>>],
) -> u64 {
    let (model, icons) = (model.clone(), icons.to_vec());
    on_main(move |ctl| {
        let start = tabtile_platform::now_ms();
        ctl.show_overlay(&model, &icons)
            .map_or(u64::MAX, |v| v.saturating_sub(start))
    })
}

/// `overlay-smoke` 的标题列表用例：`list-render`、`list-scroll`、`list-click`，最后显示 3 秒供截图。
fn list_cases(c: &mut Cases, screen: tabtile_platform::Rect) {
    // list-render：12 行，显示耗时与第 0 行位置（与 core 排布相差不超过 1 点）。
    let (model, icons) = list_model(screen, 12);
    let ms = show_model(&model, &icons);
    let (left, top) = panel_origin(&model);
    let want = model
        .layout
        .as_ref()
        .and_then(|l| l.items[0].clone())
        .map(|b| b.frame);
    let got = on_main(|_| tabtile_platform::overlay_tile_frame(0));
    let near = match (got, want) {
        (Some(g), Some(w)) => {
            (f64::from(g.x) - (left + w.x)).abs() <= 1.0
                && (f64::from(g.y) - (top + w.y)).abs() <= 1.0
                && (f64::from(g.w) - w.w).abs() <= 1.0
                && (f64::from(g.h) - w.h).abs() <= 1.0
        }
        _ => false,
    };
    c.check(
        "list-render",
        ms < 100 && near,
        format!("show={ms}ms tile0={got:?} layout={want:?} origin=({left:.1},{top:.1})"),
    );
    on_main(|ctl| ctl.hide_overlay());

    // list-scroll：40 行，光标停在面板上沿内边距处（不在任何行上），3 次向下、1 次向上。
    // 失败时附上显示到滚动之间的事件与光标处最上层的窗口（曾偶发一个滚轮事件都收不到，原因未查明）。
    let (model, icons) = list_model(screen, 40);
    let shown_at = harness::mark();
    show_model(&model, &icons);
    let (left, top) = panel_origin(&model);
    let width = model.layout.as_ref().map_or(0.0, |l| l.width);
    let (px, py) = ((left + width / 2.0) as i32, (top + 10.0) as i32);
    mouse_at(px, py, false);
    std::thread::sleep(Duration::from_millis(300));
    let pre = harness::events_since(shown_at);
    let under = window_at(px, py);
    let from = harness::mark();
    for _ in 0..3 {
        wheel(-1);
    }
    std::thread::sleep(Duration::from_millis(300));
    let down = harness::events_since(from)
        .iter()
        .filter(|e| e.contains("Overlay(Scroll(1))"))
        .count();
    let mid = harness::mark();
    wheel(1);
    let up = harness::wait_event(mid, "Overlay(Scroll(-1))", Duration::from_millis(500)).is_some();
    let others: Vec<String> = harness::events_since(from)
        .into_iter()
        .filter(|e| e.contains("Overlay(") && !e.contains("Overlay(Scroll("))
        .collect();
    c.check(
        "list-scroll",
        down == 3 && up && others.is_empty(),
        format!("down={down} up={up} others={others:?} pre={pre:?} under={under}"),
    );
    on_main(|ctl| ctl.hide_overlay());

    // list-click：静止光标下显示不触发悬停；挪动后点击第 2 行收到 Click(2)。
    let (model, icons) = list_model(screen, 12);
    show_model(&model, &icons);
    match on_main(|_| tabtile_platform::overlay_tile_frame(2)) {
        Some(t) => {
            let (x, y) = (t.x + t.w / 2, t.y + t.h / 2);
            let pre = harness::mark();
            on_main(|ctl| ctl.hide_overlay());
            mouse_at(x, y, false);
            std::thread::sleep(Duration::from_millis(200));
            let hidden = harness::events_since(pre);
            let from = harness::mark();
            show_model(&model, &icons);
            let quiet = harness::wait_event(from, "Overlay(", Duration::from_millis(400)).is_none();
            mouse_at(x + 2, y, false);
            mouse_at(x + 2, y, true);
            let click = harness::wait_event(from, "Overlay(Click(2))", Duration::from_millis(500))
                .is_some();
            c.check(
                "list-click",
                quiet && click,
                format!(
                    "quiet={quiet} click={click} while_hidden={hidden:?} events={:?}",
                    harness::events_since(from)
                ),
            );
        }
        None => c.check("list-click", false, "取不到第 2 行的位置"),
    }
    on_main(|ctl| ctl.hide_overlay());

    // 截图：显示 12 行的列表 3 秒，由外部截图工具截取。
    let (model, icons) = list_model(screen, 12);
    show_model(&model, &icons);
    out!("overlay: capture-list");
    std::thread::sleep(Duration::from_secs(3));
    on_main(|ctl| ctl.hide_overlay());
}

/// 修饰键的键码与对应的 CGEventFlags 位。
const OPT: (u16, u64) = (0x3A, 0x0008_0000);
const SHIFT: (u16, u64) = (0x38, 0x0002_0000);
const K_TAB: u16 = 0x30;
const K_W: u16 = 0x0D;
const K_GRAVE: u16 = 0x32;
const K_F: u16 = 0x03;

/// 用 CGEventPost（HID 层）发送一个按键事件；`flags` 为此刻按着的修饰键位，`repeat` 标为自动重复。
pub(crate) fn key(code: u16, down: bool, flags: u64, repeat: bool) {
    use objc2_core_graphics::{
        CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID,
        CGEventTapLocation,
    };
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
    if let Some(e) = CGEvent::new_keyboard_event(source.as_deref(), code, down) {
        CGEvent::set_flags(Some(&e), CGEventFlags(flags));
        if repeat {
            CGEvent::set_integer_value_field(Some(&e), CGEventField::KeyboardEventAutorepeat, 1);
        }
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&e));
    }
    std::thread::sleep(Duration::from_millis(40));
}

/// 按下抬起一个键。
fn tap(code: u16, flags: u64) {
    key(code, true, flags, false);
    key(code, false, flags, false);
}

/// 宿主按键记录里的行。
pub(crate) fn host_keys(path: &str) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// 自 `from` 起的平台事件文本（按到达顺序），只取切换器相关的几类。
fn session_events(from: usize) -> Vec<String> {
    harness::events_since(from)
        .into_iter()
        .filter(|t| {
            ["SwitcherOpen", "SessionKey", "HoldReleased"]
                .iter()
                .any(|p| t.starts_with(p))
        })
        .collect()
}

/// `switcher-keys` 子命令：切换快捷键的触发、会话按键的映射与吞键、松开过快、拒绝后不吞键、全屏例外、⌘Tab 位的接管与恢复。
pub fn switcher_keys() -> bool {
    use tabtile_core::switcher::{Exception, NoIntercept, TriggerSpec};
    harness::run(|| {
        let mut c = Cases::new();
        if !on_main(|_| tabtile_platform::accessibility_trusted(true)) {
            c.check("accessibility", false, "未获得辅助功能权限");
            return false;
        }
        on_main(|_| quit_hosts());
        let log = "/tmp/tabtile-switcher-keys-host.log".to_string();
        let _ = std::fs::remove_file(&log);
        let Some(host) = launch(&[
            "--title",
            "tabtile-keys-A",
            "--log-keys",
            &log,
            "--toggle-on-f",
        ]) else {
            c.check("launch", false, "");
            return false;
        };
        std::thread::sleep(Duration::from_millis(1500));
        activate(host);
        std::thread::sleep(Duration::from_millis(500));
        let spec = |s: &str, reverse| TriggerSpec {
            set: 0,
            shortcut: s.parse().unwrap(),
            reverse,
        };
        let alt_tab = vec![spec("alt+tab", false), spec("alt+shift+tab", true)];
        let policy = |exceptions: Vec<Exception>| tabtile_platform::SwitcherPolicy {
            enabled: true,
            exceptions,
        };
        // 本测试会改写系统 ⌘Tab 位：在任何接管之前保存原值，结束时原样恢复（恢复记录在测试专用目录）。
        let bits = || on_main(|_| [1, 2].map(tabtile_platform::symbolic_hotkey_enabled));
        let original_bits = bits();
        let _ = std::fs::remove_file(on_main(|_| tabtile_platform::cmdtab_record_path()));
        on_main(move |ctl| ctl.set_switcher_policy(&policy(Vec::new())));
        let regs = {
            let t = alt_tab.clone();
            on_main(move |ctl| ctl.set_switcher_hotkeys(&t))
        };
        c.check(
            "register",
            regs.iter().all(Result::is_ok),
            format!("{regs:?}"),
        );

        // 1. 按键序列：打开、Next、Prev、W、W（自动重复）、`（不生效）、松开 ⌥。
        let before_keys = host_keys(&log).len();
        let from = harness::mark();
        key(OPT.0, true, OPT.1, false);
        tap(K_TAB, OPT.1);
        tap(K_TAB, OPT.1);
        key(SHIFT.0, true, OPT.1 | SHIFT.1, false);
        tap(K_TAB, OPT.1 | SHIFT.1);
        key(SHIFT.0, false, OPT.1, false);
        key(K_W, true, OPT.1, false);
        key(K_W, true, OPT.1, true);
        key(K_W, false, OPT.1, false);
        tap(K_GRAVE, OPT.1);
        key(OPT.0, false, 0, false);
        std::thread::sleep(Duration::from_millis(300));
        let got = session_events(from);
        let want = [
            "SwitcherOpen { set: 0, reverse: false",
            "SessionKey { key: Next, repeat: false,",
            "SessionKey { key: Prev, repeat: false,",
            "SessionKey { key: Action(Close), repeat: false,",
            "SessionKey { key: Action(Close), repeat: true,",
            "HoldReleased",
        ];
        // 按键带实际发生时刻：依次不减。
        let times: Vec<u64> = got
            .iter()
            .filter_map(|g| g.split_once("at_ms: ")?.1.split_once(' ')?.0.parse().ok())
            .collect();
        let ok = got.len() == want.len()
            && got.iter().zip(want).all(|(g, w)| g.starts_with(w))
            && times.len() == want.len() - 1
            && times.is_sorted();
        c.check("sequence", ok, format!("{got:?}"));
        let leaked: Vec<String> = host_keys(&log)[before_keys..]
            .iter()
            .filter(|l| {
                [K_TAB, K_W, K_GRAVE]
                    .iter()
                    .any(|k| l.contains(&format!("keycode={k} ")))
            })
            .cloned()
            .collect();
        c.check("swallowed", leaked.is_empty(), format!("{leaked:?}"));
        on_main(|ctl| ctl.end_session());

        // 2. 反向打开。
        let from = harness::mark();
        key(OPT.0, true, OPT.1, false);
        key(SHIFT.0, true, OPT.1 | SHIFT.1, false);
        tap(K_TAB, OPT.1 | SHIFT.1);
        key(SHIFT.0, false, OPT.1, false);
        key(OPT.0, false, 0, false);
        std::thread::sleep(Duration::from_millis(300));
        let got = session_events(from);
        c.check(
            "reverse-open",
            got.first()
                .is_some_and(|t| t.starts_with("SwitcherOpen { set: 0, reverse: true")),
            format!("{got:?}"),
        );
        on_main(|ctl| ctl.end_session());

        // 3. 松开过快：打开后立即松开 ⌥，仍收到 HoldReleased。
        let from = harness::mark();
        key(OPT.0, true, OPT.1, false);
        key(K_TAB, true, OPT.1, false);
        key(OPT.0, false, 0, false);
        key(K_TAB, false, 0, false);
        std::thread::sleep(Duration::from_millis(300));
        let got = session_events(from);
        c.check(
            "release-before-open",
            got.first().is_some_and(|t| t.starts_with("SwitcherOpen"))
                && got.iter().any(|t| t == "HoldReleased"),
            format!("{got:?}"),
        );

        // 3b. 同一组合连续触发：上一次会话里抬起的触发键不影响下一次（快速按一下的标准顺序）。
        let mut fired = 0;
        for _ in 0..3 {
            on_main(|ctl| ctl.end_session());
            let from = harness::mark();
            key(OPT.0, true, OPT.1, false);
            tap(K_TAB, OPT.1);
            key(OPT.0, false, 0, false);
            std::thread::sleep(Duration::from_millis(300));
            fired += usize::from(
                session_events(from)
                    .iter()
                    .any(|t| t.starts_with("SwitcherOpen")),
            );
        }
        c.check("repeat-trigger", fired == 3, format!("{fired}/3"));

        // 4. 结束会话后不再吞键。
        on_main(|ctl| ctl.end_session());
        let n = host_keys(&log).len();
        tap(K_W, 0);
        std::thread::sleep(Duration::from_millis(300));
        let passed = host_keys(&log)[n..]
            .iter()
            .any(|l| l.contains(&format!("keycode={K_W} ")));
        c.check("not-swallowed-after-end", passed, "");

        // 5. 全屏例外：宿主原地进出全屏。
        let exception = vec![Exception {
            app: "io.github.jason213.tabtile.testhost".into(),
            hide: false,
            no_intercept: NoIntercept::Fullscreen,
        }];
        on_main(move |ctl| ctl.set_switcher_policy(&policy(exception)));
        let alt_tab_reached = |label: &str, c: &mut Cases, want_intercept: bool| {
            let n = host_keys(&log).len();
            let from = harness::mark();
            key(OPT.0, true, OPT.1, false);
            tap(K_TAB, OPT.1);
            key(OPT.0, false, 0, false);
            std::thread::sleep(Duration::from_millis(400));
            let opened = session_events(from)
                .iter()
                .any(|t| t.starts_with("SwitcherOpen"));
            let reached = host_keys(&log)[n..]
                .iter()
                .any(|l| l.contains(&format!("keycode={K_TAB} ")));
            on_main(|ctl| ctl.end_session());
            c.check(
                label,
                opened == want_intercept && reached != want_intercept,
                format!("opened={opened} reached={reached}"),
            );
        };
        alt_tab_reached("exception-not-fullscreen", &mut c, true);
        tap(K_F, 0);
        std::thread::sleep(Duration::from_millis(2500));
        alt_tab_reached("exception-fullscreen", &mut c, false);
        tap(K_F, 0);
        std::thread::sleep(Duration::from_millis(2500));
        alt_tab_reached("exception-back", &mut c, true);
        on_main(move |ctl| ctl.set_switcher_policy(&policy(Vec::new())));

        // 6. ⌘Tab：系统符号热键 1、2 的接管与恢复。
        let set_bits = |b: [bool; 2]| {
            on_main(move |_| {
                [1, 2]
                    .iter()
                    .zip(b)
                    .for_each(|(id, on)| tabtile_platform::set_symbolic_hotkey_enabled(*id, on))
            })
        };
        let record =
            || std::fs::read_to_string(on_main(|_| tabtile_platform::cmdtab_record_path())).ok();
        let cmd_tab = vec![spec("cmd+tab", false), spec("cmd+shift+tab", true)];
        let bind = |t: Vec<TriggerSpec>| on_main(move |ctl| ctl.set_switcher_hotkeys(&t));
        set_bits([true, true]);
        let _ = std::fs::remove_file(on_main(|_| tabtile_platform::cmdtab_record_path()));
        bind(cmd_tab.clone());
        let during = bits();
        let file = record();
        bind(Vec::new());
        let after = bits();
        c.check(
            "cmdtab-take-and-restore",
            during == [false, false]
                && file
                    .as_deref()
                    .is_some_and(|f| f.contains("\"1\":true") && f.contains("\"2\":true"))
                && after == [true, true]
                && record().is_none(),
            format!("during={during:?} file={file:?} after={after:?}"),
        );
        set_bits([true, false]);
        bind(cmd_tab.clone());
        bind(Vec::new());
        let kept = bits();
        c.check(
            "cmdtab-keeps-user-off-bit",
            kept == [true, false],
            format!("{kept:?}"),
        );
        set_bits([false, false]);
        let path = on_main(|_| tabtile_platform::cmdtab_record_path());
        let _ = std::fs::create_dir_all(path.parent().expect("配置目录"));
        let _ = std::fs::write(&path, "{\"1\":true,\"2\":true}");
        bind(Vec::new());
        let repaired = bits();
        c.check(
            "cmdtab-startup-repair",
            repaired == [true, true] && record().is_none(),
            format!("{repaired:?}"),
        );
        set_bits([false, false]);
        let _ = std::fs::write(&path, "{\"1\":true,\"2\":true}");
        bind(cmd_tab.clone());
        let file = record();
        bind(Vec::new());
        let after = bits();
        c.check(
            "cmdtab-crash-restart",
            file.as_deref()
                .is_some_and(|f| f.contains("\"1\":true") && f.contains("\"2\":true"))
                && after == [true, true],
            format!("file={file:?} after={after:?}"),
        );
        on_main(|ctl| {
            ctl.set_switcher_hotkeys(&[]);
        });
        set_bits(original_bits);
        let _ = std::fs::remove_file(&path);
        on_main(|_| quit_hosts());
        out!("switcher-keys: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// 宿主窗口记录建成缩略图样式的模型：可截取（未最小化、应用未隐藏）的项带窗口号，宽高比取窗口尺寸；
/// `windowless` 为真时末尾加一个无窗口应用。选中第 0 项，排布由 core 算出。
fn thumb_model(
    screen: tabtile_platform::Rect,
    records: &[&WindowRecord],
    windowless: bool,
) -> tabtile_platform::OverlayModel {
    use tabtile_core::switcher::{DEFAULT_ASPECT, Style, Tile, thumbnail_layout};
    let (mut model, _) = sample_model(screen);
    model.tiles = records
        .iter()
        .map(|w| Tile {
            app: w.app.clone(),
            app_name: w.app_name.clone(),
            badge: None,
            dimmed: false,
            title: w.title.clone(),
            window: (!w.minimized && !w.app_hidden).then_some(w.key),
            aspect: match w.size {
                (w, h) if w > 0 && h > 0 => f64::from(w) / f64::from(h),
                _ => DEFAULT_ASPECT,
            },
            other_desktop: w.on_current_desktop == Some(false),
            windows: 1,
        })
        .collect();
    if windowless {
        model.tiles.push(Tile {
            app: "tabtile.windowless".into(),
            app_name: "无窗口".into(),
            badge: None,
            dimmed: true,
            title: String::new(),
            window: None,
            aspect: DEFAULT_ASPECT,
            other_desktop: false,
            windows: 1,
        });
    }
    model.selected = 0;
    model.columns = 1;
    model.style = Style::Thumbnails;
    model.capture = true;
    model.layout = Some(thumbnail_layout(&model, 0, Some(0)));
    model
}

/// 开始会话 `session` 的预览并显示模型（无位图，图标画首字）。
fn show_thumbs(session: u64, allowed: bool, model: &tabtile_platform::OverlayModel) {
    let model = model.clone();
    on_main(move |ctl| {
        tabtile_platform::begin_previews(session, allowed);
        let icons = vec![None; model.tiles.len()];
        ctl.show_overlay(&model, &icons);
    });
}

/// 隐藏浮层并结束会话 `session` 的预览。
fn hide_thumbs(session: u64) {
    on_main(move |ctl| {
        ctl.hide_overlay();
        tabtile_platform::end_previews(session);
    });
}

/// 前 `n` 项当前的预览类型。
fn kinds(n: usize) -> Vec<Option<tabtile_platform::PreviewKind>> {
    on_main(move |_| (0..n).map(tabtile_platform::overlay_preview_kind).collect())
}

/// 等待会话 `session` 第 `batch` 批的 previews 报告行。
fn previews_line(from: usize, session: u64, batch: u32, timeout: Duration) -> Option<String> {
    let pat = format!(" session={session} batch={batch} ");
    let mut hit = None;
    harness::wait_until(timeout, || {
        hit = crate::logged_since(from)
            .into_iter()
            .find(|l| l.starts_with("switcher: previews ") && l.contains(&pat));
        hit.is_some()
    });
    hit
}

/// 报告行里 `key=` 后的数（`-` 或缺失为 None）。
fn field(line: &str, key: &str) -> Option<u64> {
    line.split_whitespace()
        .find_map(|f| f.strip_prefix(key))
        .and_then(|v| v.parse().ok())
}

/// `thumbs-smoke <denied|granted> [revoke]` 子命令：缩略图样式的预览类型、截取与授权状态。
/// `denied` 在屏幕录制授权之前运行（先 `tccutil reset ScreenCapture io.github.jason213.tabtile.itest`），结束时请求一次授权；
/// `granted` 在授权之后运行，带 `revoke` 时最后撤销本程序的授权并核对撤权路径。
pub fn thumbs_smoke(args: &[String]) -> bool {
    let mode = args.first().cloned().unwrap_or_default();
    let revoke = args.iter().any(|a| a == "revoke");
    harness::run(move || {
        let mut c = Cases::new();
        if !on_main(|_| tabtile_platform::accessibility_trusted(true)) {
            c.check("accessibility", false, "未获得辅助功能权限");
            return false;
        }
        on_main(|_| quit_hosts());
        let Some(screen) = on_main(|_| tabtile_platform::displays())
            .first()
            .map(|d| d.frame)
        else {
            c.check("displays", false, "没有显示器");
            return false;
        };
        let allowed = on_main(|_| tabtile_platform::screen_capture_allowed());
        out!("thumbs: mode={mode} preflight={allowed}");
        match mode.as_str() {
            "denied" => thumbs_denied(&mut c, screen, allowed),
            "granted" if allowed => {
                thumbs_granted(&mut c, screen);
                preview_kinds(&mut c, screen);
                window_closed_and_hide(&mut c, screen);
                if revoke {
                    revoke_with_cache(&mut c, screen);
                }
            }
            "granted" => c.check("thumbs-granted", false, "本程序尚未获得屏幕录制权限"),
            other => c.check("mode", false, format!("未知阶段 {other}")),
        }
        on_main(|_| quit_hosts());
        out!("thumbs: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// 启动一个带 `titles` 窗口的宿主，等窗口出现后返回 (pid, 该宿主的窗口记录)。
fn host_windows(titles: &[&str], extra: &[&str]) -> Option<(i32, Vec<WindowRecord>)> {
    let mut args: Vec<&str> = titles.iter().flat_map(|t| ["--title", *t]).collect();
    args.extend_from_slice(extra);
    let pid = launch(&args)?;
    let mut got = Vec::new();
    harness::wait_until(Duration::from_secs(5), || {
        refresh(vec![pid]);
        let (s, _) = snapshot();
        got = windows_of(&s, pid).into_iter().cloned().collect();
        got.len() >= titles.len()
    });
    Some((pid, got))
}

/// thumbs-denied：未授权时缩略图样式全部画图标、零次截图；结束时请求一次授权，让本程序出现在系统设置的列表里。
fn thumbs_denied(c: &mut Cases, screen: tabtile_platform::Rect, allowed: bool) {
    let Some((_, ws)) = host_windows(&["tabtile-td-1", "tabtile-td-2", "tabtile-td-3"], &[]) else {
        c.check("thumbs-denied", false, "宿主没有启动");
        return;
    };
    let model = thumb_model(screen, &ws.iter().collect::<Vec<_>>(), false);
    let before = tabtile_platform::thumb_capture_count();
    show_thumbs(100, allowed, &model);
    std::thread::sleep(Duration::from_millis(1500));
    let k = kinds(model.tiles.len());
    let captured = tabtile_platform::thumb_capture_count() - before;
    c.check(
        "thumbs-denied",
        !allowed
            && captured == 0
            && k.iter()
                .all(|k| *k == Some(tabtile_platform::PreviewKind::Icon)),
        format!("preflight={allowed} kinds={k:?} captures={captured}"),
    );
    hide_thumbs(100);
    on_main(|_| tabtile_platform::request_screen_capture());
    out!("thumbs: 已请求屏幕录制权限；请在系统设置 › 隐私与安全性 › 屏幕录制中允许 TabTileITest");
}

/// thumbs-granted：20 个宿主窗口，冷、热两次显示的就绪批次与 2 倍屏的预览框、请求像素一致性。
fn thumbs_granted(c: &mut Cases, screen: tabtile_platform::Rect) {
    let titles: Vec<String> = (1..=20).map(|i| format!("tabtile-tg-{i}")).collect();
    let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
    let Some((_, ws)) = host_windows(&refs, &[]) else {
        c.check("thumbs-granted", false, "宿主没有启动");
        return;
    };
    let model = thumb_model(screen, &ws.iter().collect::<Vec<_>>(), false);
    let aspect = ws.first().map(|w| w.size);
    // 冷：本进程第一次截取。
    let from = crate::log_mark();
    show_thumbs(101, true, &model);
    let cold = previews_line(from, 101, 0, Duration::from_secs(3));
    let n = cold.as_deref().and_then(|l| field(l, "targets="));
    out!("thumbs: cold windows={} size={aspect:?} {cold:?}", ws.len());
    c.check(
        "thumbs-cold",
        cold.as_deref()
            .and_then(|l| field(l, "ready="))
            .is_some_and(|r| r >= 1),
        format!(
            "targets={n:?} ready={:?} first_ms={:?} all_ms={:?}（超过 300ms 只记录）",
            cold.as_deref().and_then(|l| field(l, "ready=")),
            cold.as_deref().and_then(|l| field(l, "first_ms=")),
            cold.as_deref().and_then(|l| field(l, "all_ms="))
        ),
    );
    hide_thumbs(101);
    // 热：隐藏后立刻再显示。缓存旧图在内容列表返回后即挂上，本会话仍为每个目标重新截图。
    let from = crate::log_mark();
    let start = Instant::now();
    show_thumbs(102, true, &model);
    let visible: Vec<usize> = model
        .layout
        .as_ref()
        .map(|l| {
            (0..l.items.len())
                .filter(|i| l.items[*i].is_some())
                .collect()
        })
        .unwrap_or_default();
    let all_thumb = || {
        let k = kinds(model.tiles.len());
        visible
            .iter()
            .all(|i| k[*i] == Some(tabtile_platform::PreviewKind::Thumbnail))
    };
    let mounted = harness::wait_until(Duration::from_millis(1000), all_thumb);
    let mounted_ms = start.elapsed().as_millis();
    let warm = previews_line(from, 102, 0, Duration::from_secs(3));
    let (ready, all_ms) = (
        warm.as_deref().and_then(|l| field(l, "ready=")),
        warm.as_deref().and_then(|l| field(l, "all_ms=")),
    );
    c.check(
        "thumbs-warm",
        mounted && n.is_some() && ready == n && all_ms.is_some_and(|ms| ms <= 300),
        format!(
            "visible={} mounted={mounted}@{mounted_ms}ms targets={n:?} ready={ready:?} all_ms={all_ms:?}",
            visible.len()
        ),
    );
    // 2 倍屏：预览框位置与排布一致、请求像素为逻辑尺寸 × 倍率、图层按逻辑尺寸。
    let scale = on_main(|_| {
        objc2_app_kit::NSScreen::mainScreen(
            objc2_foundation::MainThreadMarker::new().expect("主线程"),
        )
        .map_or(1.0, |s| s.backingScaleFactor())
    });
    let (left, top) = panel_origin(&model);
    let want = model
        .layout
        .as_ref()
        .and_then(|l| l.items[0].clone())
        .and_then(|b| b.preview);
    let got = on_main(|_| tabtile_platform::overlay_preview_frame(0));
    let wid = model.tiles[0].window;
    let asked = crate::logged_since(from).into_iter().find(|l| {
        wid.is_some_and(|w| l.starts_with(&format!("thumbs: capture session=102 wid={w} ")))
    });
    let consistent = match (got, want) {
        (Some(g), Some(w)) => {
            let px = format!(
                "px={}x{}",
                (w.w * scale).round() as i64,
                (w.h * scale).round() as i64
            );
            (f64::from(g.x) - (left + w.x)).abs() <= 1.0
                && (f64::from(g.y) - (top + w.y)).abs() <= 1.0
                && (f64::from(g.w) - w.w).abs() <= 1.0
                && (f64::from(g.h) - w.h).abs() <= 1.0
                && asked.as_deref().is_some_and(|l| l.ends_with(&px))
        }
        _ => false,
    };
    c.check(
        "thumbs-scale",
        scale == 2.0 && consistent,
        format!("scale={scale} frame={got:?} layout={want:?} asked={asked:?}"),
    );
    hide_thumbs(102);
    on_main(|_| quit_hosts());
    std::thread::sleep(Duration::from_millis(800));
}

/// preview-kinds：普通窗口为缩略图；最小化、应用隐藏、无窗口应用为图标；原生全屏（在其他桌面）记录实际结果。
fn preview_kinds(c: &mut Cases, screen: tabtile_platform::Rect) {
    use tabtile_platform::PreviewKind::{Icon, Thumbnail};
    let hosts = [
        host_windows(&["tabtile-pk-N"], &[]),
        host_windows(&["tabtile-pk-M"], &["--miniaturize"]),
        host_windows(&["tabtile-pk-H"], &["--hide"]),
        host_windows(&["tabtile-pk-F"], &["--fullscreen"]),
    ];
    std::thread::sleep(Duration::from_millis(2500));
    let pids: Vec<i32> = hosts.iter().flatten().map(|(p, _)| *p).collect();
    refresh(pids.clone());
    let (s, _) = snapshot();
    let records: Vec<Option<WindowRecord>> = hosts
        .iter()
        .map(|h| {
            h.as_ref()
                .and_then(|(p, _)| windows_of(&s, *p).first().cloned().cloned())
        })
        .collect();
    if records.iter().any(Option::is_none) {
        c.check(
            "preview-kinds",
            false,
            format!(
                "宿主窗口不全：{:?}",
                records.iter().map(Option::is_some).collect::<Vec<_>>()
            ),
        );
        on_main(|_| quit_hosts());
        return;
    }
    let refs: Vec<&WindowRecord> = records.iter().flatten().collect();
    let model = thumb_model(screen, &refs, true);
    show_thumbs(103, true, &model);
    harness::wait_until(Duration::from_secs(2), || kinds(1)[0] == Some(Thumbnail));
    std::thread::sleep(Duration::from_millis(500));
    let k = kinds(model.tiles.len());
    out!(
        "thumbs: preview-kinds fullscreen={:?} on_current_desktop={:?}",
        k[3],
        refs[3].on_current_desktop
    );
    c.check(
        "preview-kinds",
        k[0] == Some(Thumbnail)
            && k[1] == Some(Icon)
            && k[2] == Some(Icon)
            && k[4] == Some(Icon)
            && k[3].is_some(),
        format!("normal/min/hidden/fullscreen/windowless={k:?}"),
    );
    hide_thumbs(103);
    on_main(|_| quit_hosts());
    std::thread::sleep(Duration::from_millis(1500));
}

/// thumb-window-closed 与 no-capture-after-hide：显示中关掉一个宿主，刷新后该项移除、其余项仍为缩略图；隐藏后不再截图。
fn window_closed_and_hide(c: &mut Cases, screen: tabtile_platform::Rect) {
    use tabtile_platform::PreviewKind::Thumbnail;
    let (Some((x, wx)), Some((_, wy))) = (
        host_windows(&["tabtile-tc-1"], &[]),
        host_windows(&["tabtile-tc-2", "tabtile-tc-3"], &[]),
    ) else {
        c.check("thumb-window-closed", false, "宿主没有启动");
        return;
    };
    let all: Vec<&WindowRecord> = wx.iter().chain(wy.iter()).collect();
    let model = thumb_model(screen, &all, false);
    show_thumbs(104, true, &model);
    let shown = harness::wait_until(Duration::from_secs(2), || {
        kinds(3).iter().all(|k| *k == Some(Thumbnail))
    });
    let _ = std::process::Command::new("/bin/kill")
        .arg(x.to_string())
        .status();
    std::thread::sleep(Duration::from_millis(1000));
    let rest: Vec<&WindowRecord> = wy.iter().collect();
    let refreshed = thumb_model(screen, &rest, false);
    {
        let m = refreshed.clone();
        on_main(move |ctl| {
            let icons = vec![None; m.tiles.len()];
            ctl.show_overlay(&m, &icons);
        });
    }
    let after = kinds(3);
    c.check(
        "thumb-window-closed",
        shown && after[..2].iter().all(|k| *k == Some(Thumbnail)) && after[2].is_none(),
        format!("before_all_thumbnail={shown} after={after:?}"),
    );
    hide_thumbs(104);
    let c0 = tabtile_platform::thumb_capture_count();
    std::thread::sleep(Duration::from_secs(2));
    let c1 = tabtile_platform::thumb_capture_count();
    c.check(
        "no-capture-after-hide",
        c0 == c1,
        format!("captures {c0}→{c1}"),
    );
    on_main(|_| quit_hosts());
    std::thread::sleep(Duration::from_millis(800));
}

/// revoke-with-cache：同一个可见会话里已显示两张预览时撤销本程序的屏幕录制授权，再加入第三个窗口触发新的截图请求：
/// 同一会话收到 `CaptureAccess { granted: false }`，已显示的预览全部撤回为图标，此后截图计数不再增长。
/// 记录撤权后 preflight 是否立即为假。
fn revoke_with_cache(c: &mut Cases, screen: tabtile_platform::Rect) {
    use tabtile_platform::PreviewKind::{Icon, Thumbnail};
    let Some((_, ws)) = host_windows(&["tabtile-rv-1", "tabtile-rv-2", "tabtile-rv-3"], &[]) else {
        c.check("revoke-with-cache", false, "宿主没有启动");
        return;
    };
    let two_windows = thumb_model(screen, &ws.iter().take(2).collect::<Vec<_>>(), false);
    show_thumbs(105, true, &two_windows);
    let two = harness::wait_until(Duration::from_secs(2), || {
        kinds(2).iter().all(|k| *k == Some(Thumbnail))
    });
    let reset = std::process::Command::new("/usr/bin/tccutil")
        .args(["reset", "ScreenCapture", "io.github.jason213.tabtile.itest"])
        .status()
        .is_ok_and(|s| s.success());
    let pre = on_main(|_| tabtile_platform::screen_capture_allowed());
    out!("thumbs: revoke reset={reset} preflight_after_reset={pre}");
    // 同一会话（不重新开始预览）里加入第三个窗口：它在名单里、还没有图，重画时发起截图，撤权后被拒绝。
    let three = thumb_model(screen, &ws.iter().collect::<Vec<_>>(), false);
    let from = harness::mark();
    on_main(move |ctl| {
        let icons = vec![None; three.tiles.len()];
        ctl.show_overlay(&three, &icons);
    });
    let denied = harness::wait_event(
        from,
        "CaptureAccess { session: 105, granted: false }",
        Duration::from_secs(5),
    )
    .is_some();
    let reverted = harness::wait_until(Duration::from_secs(2), || {
        kinds(3).iter().all(|k| *k == Some(Icon))
    });
    let c0 = tabtile_platform::thumb_capture_count();
    std::thread::sleep(Duration::from_millis(1500));
    let c1 = tabtile_platform::thumb_capture_count();
    let k = kinds(3);
    c.check(
        "revoke-with-cache",
        two && reset && denied && reverted && c0 == c1,
        format!(
            "had_two={two} reset={reset} preflight={pre} denied_event={denied} kinds={k:?} captures {c0}→{c1}"
        ),
    );
    hide_thumbs(105);
    out!("thumbs: 已撤销 TabTileITest 的屏幕录制授权，后续需要时请重新允许");
}

/// 诊断：光标处最上层的在屏窗口（所属进程名、进程号、层级、窗口号）。
fn window_at(x: i32, y: i32) -> String {
    use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CFType};
    use objc2_core_graphics::{
        CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowBounds, kCGWindowLayer,
        kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
    };
    let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0) else {
        return "none".into();
    };
    // SAFETY: 数组元素都是 CFDictionary<CFString, CFType>；键为 CoreGraphics 常量。
    let (list, keys) = unsafe {
        let list: &CFArray<CFDictionary<CFString, CFType>> = list.cast_unchecked();
        (
            list,
            (
                kCGWindowBounds,
                kCGWindowLayer,
                kCGWindowNumber,
                kCGWindowOwnerName,
                kCGWindowOwnerPID,
            ),
        )
    };
    for info in list.iter() {
        let n = |k: &CFString| {
            info.get(k)
                .and_then(|v| v.downcast::<CFNumber>().ok())
                .and_then(|n| n.as_i64())
        };
        let Some(b) = info
            .get(keys.0)
            .and_then(|v| v.downcast::<CFDictionary>().ok())
        else {
            continue;
        };
        // SAFETY: 窗口外框字典的键为 X、Y、Width、Height，值为 CFNumber。
        let b: &CFDictionary<CFString, CFNumber> = unsafe { b.cast_unchecked() };
        let f = |k: &str| {
            b.get(&CFString::from_str(k))
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0)
        };
        let (bx, by, bw, bh) = (f("X"), f("Y"), f("Width"), f("Height"));
        let (fx, fy) = (f64::from(x), f64::from(y));
        if fx >= bx && fx < bx + bw && fy >= by && fy < by + bh {
            let owner = info
                .get(keys.3)
                .and_then(|v| v.downcast::<CFString>().ok())
                .map(|s| s.to_string())
                .unwrap_or_default();
            return format!(
                "{owner} pid={:?} layer={:?} wid={:?} own_pid={}",
                n(keys.4),
                n(keys.1),
                n(keys.2),
                std::process::id()
            );
        }
    }
    "none".into()
}

/// 被测浏览器：标签读取用的种类、bundle id、`open -a` 用的应用名与端到端用例的独立用户数据目录名（Safari 不用）。
#[derive(Clone, Copy)]
pub(crate) struct TabApp {
    pub(crate) browser: tabtile_platform::Browser,
    bundle: &'static str,
    name: &'static str,
    profile: &'static str,
}

/// 按子命令参数 `<chrome|edge|safari> [--vertical]` 选被测浏览器；`--vertical`（只限 Chrome、Edge）改用打开了垂直
/// 标签栏的独立用户目录。
///
/// # Errors
/// 浏览器未知、Safari 带 `--vertical` 或写不了垂直标签栏的偏好时返回说明。
pub(crate) fn tab_app(args: &[String]) -> Result<TabApp, String> {
    use tabtile_platform::Browser;
    let vertical = args.iter().any(|a| a == "--vertical");
    let (browser, bundle, name, profile) = match (args.first().map(String::as_str), vertical) {
        (Some("chrome"), false) => (
            Browser::Chrome,
            "com.google.Chrome",
            "Google Chrome",
            "chrome-profile",
        ),
        (Some("chrome"), true) => (
            Browser::Chrome,
            "com.google.Chrome",
            "Google Chrome",
            "chrome-vertical",
        ),
        (Some("edge"), false) => (
            Browser::Edge,
            "com.microsoft.edgemac",
            "Microsoft Edge",
            "edge-profile",
        ),
        (Some("edge"), true) => (
            Browser::Edge,
            "com.microsoft.edgemac",
            "Microsoft Edge",
            "edge-vertical",
        ),
        (Some("safari"), false) => (Browser::Safari, "com.apple.Safari", "Safari", ""),
        _ => return Err(format!("不支持的参数 {args:?}")),
    };
    if vertical {
        crate::tab_smoke::seed_vertical(profile, browser)
            .map_err(|e| format!("写垂直标签栏偏好失败 {e}"))?;
    }
    Ok(TabApp {
        browser,
        bundle,
        name,
        profile,
    })
}

/// 浏览器正在运行的全部进程号（独立用户目录的测试实例与用户自己的实例共用同一应用标识）。
fn bundle_pids(bundle: &'static str) -> Vec<i32> {
    on_main(move |_| {
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(bundle))
            .iter()
            .map(|a| a.processIdentifier())
            .collect()
    })
}

/// 浏览器 `pid` 的全部窗口键与标题（先阻塞补扫）。
fn browser_windows(pid: i32) -> Vec<(u64, String)> {
    refresh(vec![pid]);
    windows_of(&snapshot().0, pid)
        .into_iter()
        .map(|w| (w.key, w.title.clone()))
        .collect()
}

/// 浏览器全部实例当前的窗口键（没运行时为空）。
pub(crate) fn known_windows(app: TabApp) -> Vec<u64> {
    bundle_pids(app.bundle)
        .into_iter()
        .flat_map(|pid| browser_windows(pid).into_iter().map(|(k, _)| k))
        .collect()
}

/// 用 `open` 打开测试页后，等浏览器出现一个不在 `known` 里、标题满足 `want` 的新窗口（10 秒），返回进程号与窗口键。
fn open_tab_window(
    app: TabApp,
    args: &[String],
    known: &[u64],
    want: impl Fn(&str) -> bool,
) -> Option<(i32, u64)> {
    let _ = std::process::Command::new("/usr/bin/open")
        .args(args)
        .status();
    wait_new_window(app, known, want)
}

/// 等浏览器出现一个不在 `known` 里、标题满足 `want` 的新窗口（10 秒）。
fn wait_new_window(app: TabApp, known: &[u64], want: impl Fn(&str) -> bool) -> Option<(i32, u64)> {
    let mut found = None;
    harness::wait_until(Duration::from_secs(10), || {
        found = bundle_pids(app.bundle).into_iter().find_map(|pid| {
            browser_windows(pid)
                .into_iter()
                .find(|(k, t)| !known.contains(k) && want(t))
                .map(|(k, _)| (pid, k))
        });
        found.is_some()
    });
    found
}

/// Chrome、Edge 新开一个测试窗口的 `open` 参数：用测试页目录下的独立用户数据目录（与用户自己的浏览器实例互不
/// 影响），总是新窗口。
fn chromium_args(app: TabApp, pages: &[&str]) -> Vec<String> {
    let mut args = vec![
        "-na".to_owned(),
        app.name.to_owned(),
        "--args".to_owned(),
        format!(
            "--user-data-dir={}",
            crate::tab_smoke::pages_dir().join(app.profile).display()
        ),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--new-window".to_owned(),
    ];
    args.extend(pages.iter().map(|p| tab_url(p)));
    args
}

/// 读辅助功能属性；读不到时为 None。
fn ax_copy(
    e: &objc2_application_services::AXUIElement,
    name: &str,
) -> Option<objc2_core_foundation::CFRetained<objc2_core_foundation::CFType>> {
    use objc2_core_foundation::{CFRetained, CFString, CFType};
    let mut v: *const CFType = std::ptr::null();
    // SAFETY: v 为有效的输出指针；成功时按 Copy 规则返回 +1 引用。
    let err = unsafe {
        e.copy_attribute_value(&CFString::from_str(name), std::ptr::NonNull::from(&mut v))
    };
    // SAFETY: 成功时 v 为空或由调用方持有的 +1 引用。
    (err == objc2_application_services::AXError::Success)
        .then(|| std::ptr::NonNull::new(v.cast_mut()).map(|p| unsafe { CFRetained::from_raw(p) }))
        .flatten()
}

/// 元素数组属性（`AXChildren` 等）；读不到时为空。
fn ax_list(
    e: &objc2_application_services::AXUIElement,
    name: &str,
) -> Vec<objc2_core_foundation::CFRetained<objc2_application_services::AXUIElement>> {
    use objc2_application_services::AXUIElement;
    use objc2_core_foundation::CFArray;
    let Some(list) = ax_copy(e, name).and_then(|v| v.downcast::<CFArray>().ok()) else {
        return Vec::new();
    };
    // SAFETY: 这些属性的元素都是 AXUIElement。
    let list: &CFArray<AXUIElement> = unsafe { list.cast_unchecked() };
    list.iter().collect()
}

/// 字符串属性；读不到时为空串。
fn ax_text(e: &objc2_application_services::AXUIElement, name: &str) -> String {
    ax_copy(e, name)
        .and_then(|v| v.downcast::<objc2_core_foundation::CFString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// 经菜单栏按下 Safari 文件菜单里的“新建窗口”，返回是否按下成功。
fn safari_new_window(pid: i32) -> bool {
    on_main(move |_| {
        use objc2_application_services::{AXError, AXUIElement};
        use objc2_core_foundation::CFString;
        // SAFETY: 为有效进程号创建应用元素。
        let app = unsafe { AXUIElement::new_application(pid) };
        let Some(bar) = ax_copy(&app, "AXMenuBar").and_then(|v| v.downcast::<AXUIElement>().ok())
        else {
            return false;
        };
        let menus = ax_list(&bar, "AXChildren");
        let Some(file) = menus.get(2) else {
            return false;
        };
        let item = ax_list(file, "AXChildren")
            .iter()
            .flat_map(|m| ax_list(m, "AXChildren"))
            .find(|i| ["New Window", "新建窗口"].contains(&ax_text(i, "AXTitle").as_str()));
        // SAFETY: 动作名为有效 CFString。
        item.is_some_and(
            |i| unsafe { i.perform_action(&CFString::from_str("AXPress")) } == AXError::Success,
        )
    })
}

/// 浏览器 `pid` 的焦点窗口子角色（确认框为 `AXDialog`）。
fn focused_subrole(pid: i32) -> String {
    on_main(move |_| {
        use objc2_application_services::AXUIElement;
        // SAFETY: 为有效进程号创建应用元素。
        let app = unsafe { AXUIElement::new_application(pid) };
        ax_copy(&app, "AXFocusedWindow")
            .and_then(|v| v.downcast::<AXUIElement>().ok())
            .map(|w| ax_text(&w, "AXSubrole"))
            .unwrap_or_default()
    })
}

/// 在主线程用驱动的会话号读窗口 `key` 的标签，返回读数与耗时。
pub(crate) fn read_tab_window(app: TabApp, key: u64) -> (tabtile_platform::TabRead, Duration) {
    on_main(move |_| {
        let start = Instant::now();
        let r = tabtile_platform::tabs_blocking(TAB_TOKEN, app.browser, key);
        (r, start.elapsed())
    })
}

/// 在主线程阻塞关闭标签 `target`。
fn close_tab_now(
    app: TabApp,
    target: tabtile_platform::TabTarget,
) -> (tabtile_platform::TabClose, Duration) {
    on_main(move |_| {
        let start = Instant::now();
        let r = tabtile_platform::close_tab_blocking(TAB_TOKEN, app.browser, target);
        (r, start.elapsed())
    })
}

/// 在主线程把窗口 `key` 调到前台。
fn raise_window(key: u64) {
    on_main(move |_| {
        let _ = tabtile_platform::activate(&tabtile_platform::ItemId::Window(key));
    });
}

/// 在主线程阻塞选中窗口 `window` 里身份为 `id` 的标签，返回是否已核实。
pub(crate) fn select_tab_now(app: TabApp, window: u64, id: tabtile_platform::TabId) -> bool {
    on_main(move |_| {
        tabtile_platform::switch_tab_blocking(
            TAB_TOKEN,
            app.browser,
            tabtile_platform::TabRef { window, id },
            true,
        )
    })
}

/// 端到端用例的测试窗口，返回进程号与窗口键：Chrome、Edge 用测试页目录下的独立用户数据目录新开窗口打开 `pages`，
/// 与用户自己的实例互不影响；Safari 没有窗口时直接打开这些页，已有窗口时经菜单新建窗口（第 1 个标签为起始页，
/// 代替 `pages[0]`），再在其中打开其余页。
pub(crate) fn open_test_window(app: TabApp, pages: &[&str]) -> Option<(u32, u64)> {
    use tabtile_platform::Browser;
    let known = known_windows(app);
    let first = *pages.first()?;
    let files = |list: &[&str]| -> Vec<String> {
        let mut a = vec!["-a".to_owned(), app.name.to_owned()];
        a.extend(list.iter().map(|n| tab_page(n)));
        a
    };
    let found = if app.browser != Browser::Safari {
        open_tab_window(app, &chromium_args(app, pages), &known, |t| {
            t.starts_with(first)
        })
    } else if known.is_empty() {
        // Safari 把这些文件开成同一窗口的标签，窗口标题是当前标签（通常是最后一页），按任一测试页认领。
        open_tab_window(app, &files(pages), &known, |t| {
            pages.iter().any(|p| t.starts_with(p))
        })
    } else {
        let pid = *bundle_pids(app.bundle).first()?;
        if !safari_new_window(pid) {
            return None;
        }
        // 只认焦点切到的那个新窗口：Safari 卡住过之后，快照里可能冒出它保留的已关窗口对象（窗口号不在 known 里）。
        let mut w = None;
        harness::wait_until(Duration::from_secs(10), || {
            w = focused_key()
                .filter(|k| !known.contains(k) && browser_windows(pid).iter().any(|(b, _)| b == k))
                .map(|k| (pid, k));
            w.is_some()
        });
        let w = w?;
        if pages.len() > 1 {
            let _ = std::process::Command::new("/usr/bin/open")
                .args(files(&pages[1..]))
                .status();
        }
        Some(w)
    };
    found.map(|(pid, key)| (pid as u32, key))
}

/// 关闭本次打开的窗口，等它们从快照里消失（最多 3 秒）。仍有剩下的（例如弹出离开确认）时报出来；属于 Chrome、Edge
/// 测试实例（命令行带测试页目录）的结束该进程，Safari 是用户自己的进程，只报告。
pub(crate) fn close_test_windows(keys: &[u64]) {
    for &key in keys {
        on_main(move |_| {
            let _ = tabtile_platform::perform(
                tabtile_platform::ActionKey::Close,
                &tabtile_platform::ItemId::Window(key),
            );
        });
        std::thread::sleep(Duration::from_millis(300));
    }
    let left = || -> Vec<u32> {
        let mut pids: Vec<u32> = snapshot()
            .0
            .windows
            .iter()
            .filter(|w| keys.contains(&w.key))
            .map(|w| w.pid)
            .collect();
        pids.sort_unstable();
        pids.dedup();
        pids
    };
    if harness::wait_until(Duration::from_secs(3), || left().is_empty()) {
        return;
    }
    let pids = left();
    out!("diag: 有测试窗口没有关掉，所属进程 {pids:?}");
    for pid in pids {
        let command = std::process::Command::new("/bin/ps")
            .args(["-o", "command=", "-p", &pid.to_string()])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        if !command.contains("tt-tab-smoke") {
            continue;
        }
        let _ = std::process::Command::new("/bin/kill")
            .arg(pid.to_string())
            .status();
        if !harness::wait_until(Duration::from_secs(3), || !left().contains(&pid)) {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
    }
    let gone = harness::wait_until(Duration::from_secs(3), || left().is_empty());
    out!(
        "diag: 测试窗口清理 {}",
        if gone { "完成" } else { "仍有剩余" }
    );
}

/// 浏览器进程 `pid` 是否有离开确认框（焦点窗口或任一窗口的子角色为 `AXDialog`）。
pub(crate) fn dialog_open(_app: TabApp, pid: u32, _key: u64) -> bool {
    let pid = pid as i32;
    focused_subrole(pid) == "AXDialog"
        || on_main(move |_| {
            use objc2_application_services::AXUIElement;
            // SAFETY: 为有效进程号创建应用元素。
            let app = unsafe { AXUIElement::new_application(pid) };
            ax_list(&app, "AXWindows")
                .iter()
                .any(|w| ax_text(w, "AXSubrole") == "AXDialog")
        })
}

/// 在焦点窗口 `key` 的网页区域点一下，让页面得到一次点击激活（离开确认只对激活过的页面生效）：焦点窗口不是
/// 它、或点击点不在任何显示器内时不点击，返回 false。
pub(crate) fn activate_page(key: u64) -> bool {
    let frame = on_main(|_| {
        tabtile_platform::focused_window()
            .and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| (i.key, i.frame))
    });
    let Some((_, f)) = frame.filter(|(k, _)| *k == key) else {
        return false;
    };
    let (x, y) = (f.x + f.w / 2, f.y + f.h * 2 / 3);
    let on_screen = on_main(move |_| {
        tabtile_platform::displays().iter().any(|d| {
            (d.frame.x..d.frame.x + d.frame.w).contains(&x)
                && (d.frame.y..d.frame.y + d.frame.h).contains(&y)
        })
    });
    if !on_screen {
        return false;
    }
    mouse_button(x, y, true, &[]);
    mouse_button(x, y, false, &[]);
    true
}

/// 被暂停的测试浏览器进程：析构时恢复运行。
pub(crate) struct Paused(u32);

impl Drop for Paused {
    fn drop(&mut self) {
        let _ = std::process::Command::new("/bin/kill")
            .args(["-CONT", &self.0.to_string()])
            .status();
    }
}

/// 用 SIGSTOP 暂停测试浏览器进程 `pid`，先起一个 5 秒后无条件 SIGCONT 的保底进程（本进程中途退出也会恢复）；
/// 暂停失败时为 None。
pub(crate) fn pause_process(pid: u32) -> Option<Paused> {
    std::process::Command::new("/bin/sh")
        .args(["-c", &format!("sleep 5; kill -CONT {pid}")])
        .spawn()
        .ok()?;
    let stopped = std::process::Command::new("/bin/kill")
        .args(["-STOP", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success());
    stopped.then_some(Paused(pid))
}

/// `tabs-smoke <chrome|edge|safari> [--vertical]` 子命令：在自己打开的测试窗口里验证标签读取、身份、切换、关闭、
/// 离开确认与多页时关后台页（Safari 不跑最后这项）。每行结果为 `case:` 行，最后输出 `tabs-smoke: N ok, M fail`；
/// 无论成败都关闭本次打开的窗口。
pub fn tabs_smoke(args: &[String]) -> bool {
    let app = match tab_app(args) {
        Ok(app) => app,
        Err(e) => {
            out!("tabs-smoke: {e}");
            return false;
        }
    };
    harness::run(move || {
        let mut t = Tally::new();
        let mut ours = Vec::new();
        if !on_main(|_| tabtile_platform::accessibility_trusted(true)) {
            t.check("accessibility", false, "未获得辅助功能权限");
        } else if let Err(e) = write_tab_pages() {
            t.check("pages", false, format!("写测试页失败 {e}"));
        } else {
            let chrome = app.browser == tabtile_platform::Browser::Chrome;
            if chrome {
                a11y_shot(app, "before", &mut ours);
            }
            tabs_cases(app, &mut t, &mut ours);
            if chrome {
                a11y_shot(app, "after", &mut ours);
            }
        }
        for key in ours {
            on_main(move |_| {
                let _ = tabtile_platform::perform(
                    tabtile_platform::ActionKey::Close,
                    &tabtile_platform::ItemId::Window(key),
                );
            });
            std::thread::sleep(Duration::from_millis(600));
        }
        out!("tabs-smoke: {} ok, {} fail", t.ok, t.fail);
        let want = if app.browser == tabtile_platform::Browser::Safari {
            8
        } else {
            9
        };
        t.fail == 0 && t.ok == want
    })
}

/// tabs-smoke 的各行；本次打开的窗口记入 `ours`，由调用方收尾关闭。
fn tabs_cases(app: TabApp, t: &mut Tally, ours: &mut Vec<u64>) {
    use tabtile_platform::{TabClose, TabRead, TabRef};
    let safari = app.browser == tabtile_platform::Browser::Safari;
    let known = known_windows(app);
    if safari && !known.is_empty() {
        t.check(
            "open",
            false,
            "Safari 已有窗口，未动（测试窗口只在 Safari 没有窗口时打开）",
        );
        return;
    }
    let names = ["tt-tab-1", "tt-tab-2", "tt-tab-3", "tt-tab-4"];
    let args = if safari {
        let mut a = vec!["-a".to_owned(), app.name.to_owned()];
        a.extend(names.iter().map(|n| tab_page(n)));
        a
    } else {
        chromium_args(app, &names)
    };
    let Some((pid, a)) = open_tab_window(app, &args, &known, |title| title.starts_with("tt-tab-"))
    else {
        t.check("open", false, "测试窗口没有出现");
        return;
    };
    ours.push(a);
    out!("tabs-smoke: browser pid={pid} window={a}");
    tabtile_platform::tabs_begin(TAB_TOKEN);
    // 等 4 个页面都加载出标题。
    let mut first = TabRead::Unreadable;
    let mut took = Duration::ZERO;
    harness::wait_until(Duration::from_secs(8), || {
        (first, took) = read_tab_window(app, a);
        let tabs = tab_list(&first);
        tabs.len() == 4
            && tabs
                .iter()
                .zip(names)
                .all(|(tab, n)| tab.title.starts_with(n))
    });
    let tabs = tab_list(&first).to_vec();
    let in_order = tabs.len() == 4
        && tabs
            .iter()
            .zip(names)
            .all(|(tab, n)| tab.title.starts_with(n));
    t.check(
        "read",
        in_order && single_active(&first).is_some(),
        format!("{} {} ms", tab_summary(&first), took.as_millis()),
    );

    // identity：等第 2 页改过标题（后台页的定时器可能被限流，最多等 3 秒）后重读，身份逐个不变。
    let title2 = |r: &TabRead| tab_list(r).get(1).map(|x| x.title.clone());
    let mut again = TabRead::Unreadable;
    let retitled = harness::wait_until(Duration::from_secs(3), || {
        (again, _) = read_tab_window(app, a);
        title2(&again).is_some() && title2(&again) != title2(&first)
    });
    let ids = |r: &TabRead| tab_list(r).iter().map(|x| x.id).collect::<Vec<_>>();
    t.check(
        "identity",
        !tabs.is_empty() && retitled && ids(&again) == ids(&first),
        format!("same={} retitled={retitled}", ids(&again) == ids(&first)),
    );

    // select：选第 3 个，回读它为当前。
    let third = tab_list(&again).get(2).map(|x| x.id);
    let selected = third.is_some_and(|id| {
        on_main(move |_| {
            tabtile_platform::switch_tab_blocking(
                TAB_TOKEN,
                app.browser,
                TabRef { window: a, id },
                true,
            )
        })
    });
    let (after, _) = read_tab_window(app, a);
    t.check(
        "select",
        selected && single_active(&after) == Some(2),
        format!("switched={selected} {}", tab_summary(&after)),
    );

    // changed：用过期的标签数关第 4 个，得“已变化”且没关任何页。
    let stale = tab_target(a, &after, 3).map(|mut x| {
        x.count = 3;
        x
    });
    let (r, _) = stale.map_or((TabClose::Failed, Duration::ZERO), |x| {
        close_tab_now(app, x)
    });
    let (kept, _) = read_tab_window(app, a);
    t.check(
        "changed",
        matches!(r, TabClose::Changed(_)) && ids(&kept) == ids(&after),
        format!("{} then {}", close_name(&r), tab_summary(&kept)),
    );

    // close-background：另开第二个窗口放在前台，关第一个窗口的第 4 页。
    let known = known_windows(app);
    let second = if safari {
        if safari_new_window(pid) {
            wait_new_window(app, &known, |_| true)
        } else {
            None
        }
    } else {
        open_tab_window(app, &chromium_args(app, &["tt-tab-5"]), &known, |title| {
            title.starts_with("tt-tab-5")
        })
    };
    let Some((_, b)) = second else {
        t.check("close-background", false, "第二个测试窗口没有出现");
        return;
    };
    ours.push(b);
    harness::wait_until(Duration::from_secs(3), || focused_key() == Some(b));
    let (before, _) = read_tab_window(app, a);
    let active_before = single_active(&before).map(|i| tab_list(&before)[i].id);
    let fourth = tab_target(a, &before, 3);
    let (r, took) = fourth.map_or((TabClose::Failed, Duration::ZERO), |x| {
        close_tab_now(app, x)
    });
    let (left, _) = read_tab_window(app, a);
    let gone = fourth.is_some_and(|x| tab_list(&left).iter().all(|y| y.id != x.id));
    let active_after = single_active(&left).map(|i| tab_list(&left)[i].id);
    let front = focused_key();
    t.check(
        "close-background",
        matches!(r, TabClose::Closed(_))
            && tab_list(&left).len() == 3
            && gone
            && active_after == active_before
            && front == Some(b),
        format!(
            "{} {} ms left={} same_active={} front_is_second={}",
            close_name(&r),
            took.as_millis(),
            tab_list(&left).len(),
            active_after == active_before,
            front == Some(b)
        ),
    );

    // close-active：关当前页。
    let (now, _) = read_tab_window(app, a);
    let current = single_active(&now).and_then(|i| tab_target(a, &now, i));
    let (r, took) = current.map_or((TabClose::Failed, Duration::ZERO), |x| {
        close_tab_now(app, x)
    });
    let (left, _) = read_tab_window(app, a);
    t.check(
        "close-active",
        matches!(r, TabClose::Closed(_)) && tab_list(&left).len() == 2,
        format!(
            "{} {} ms left={}",
            close_name(&r),
            took.as_millis(),
            tab_list(&left).len()
        ),
    );

    // blocked：第一个窗口调到前台、选中第 1 页并取得用户激活，关它得“弹出确认框”，Esc 取消后标签仍在。
    blocked_case(app, t, pid, a);

    if safari {
        // entry：新建窗口只有一页（无标签栏）读成窗口项；两页的测试窗口关后台页后剩下的成为窗口项。
        let (single, _) = read_tab_window(app, b);
        let (two, _) = read_tab_window(app, a);
        let background =
            (0..tab_list(&two).len()).find(|&i| tab_list(&two)[i].active == Some(false));
        let target = background.and_then(|i| tab_target(a, &two, i));
        let (r, _) = target.map_or((TabClose::Failed, Duration::ZERO), |x| {
            close_tab_now(app, x)
        });
        t.check(
            "entry",
            matches!(single, TabRead::Window(_))
                && matches!(r, TabClose::Closed(TabRead::Window(_))),
            format!("single={} then {}", tab_summary(&single), close_name(&r)),
        );
    } else {
        // close-last：只有一页的窗口关掉后窗口随之关闭。
        let (single, _) = read_tab_window(app, b);
        let target = tab_target(b, &single, 0);
        let (r, took) = target.map_or((TabClose::Failed, Duration::ZERO), |x| {
            close_tab_now(app, x)
        });
        t.check(
            "close-last",
            matches!(r, TabClose::Closed(TabRead::Gone)),
            format!("{} {} ms", close_name(&r), took.as_millis()),
        );

        // close-many：30 页时后台页窄到不显示关闭按钮（垂直标签栏也只有当前页有），关第 20 页（它是当前页时关第
        // 19 页）：先选中再关、切回原当前页，前台不变。Chrome 横向时每页太窄，实测连当前页、选中后的目标也不显示
        // 关闭按钮，预期为没关掉、身份与当前页都不变。
        let closable = !(app.browser == tabtile_platform::Browser::Chrome
            && !app.profile.ends_with("-vertical"));
        let known = known_windows(app);
        let Some((_, m)) = open_tab_window(
            app,
            &chromium_args(app, &["tt-tab-3"; 30]),
            &known,
            |title| title.starts_with("tt-tab-3"),
        ) else {
            t.check("close-many", false, "30 页的测试窗口没有出现");
            return;
        };
        ours.push(m);
        let mut before = TabRead::Unreadable;
        let full = harness::wait_until(Duration::from_secs(10), || {
            (before, _) = read_tab_window(app, m);
            tab_list(&before).len() == 30
        });
        let front_before = focused_key();
        let Some(target) = single_active(&before)
            .filter(|_| full)
            .map(|i| if i == 19 { 18 } else { 19 })
            .and_then(|i| tab_target(m, &before, i))
        else {
            t.check(
                "close-many",
                false,
                format!("没读到 30 页或没有唯一的当前页 {}", tab_summary(&before)),
            );
            return;
        };
        let (r, took) = close_tab_now(app, target);
        let (left, _) = read_tab_window(app, m);
        let front_after = focused_key();
        t.check(
            "close-many",
            crate::tab_smoke::many_closed(closable, &before, target.id, &r, &left)
                && front_after == front_before,
            format!(
                "closable={closable} {} {} ms left={} same_front={}",
                close_name(&r),
                took.as_millis(),
                tab_summary(&left),
                front_after == front_before
            ),
        );
    }
}

/// blocked 行：选中并点击第 1 页取得用户激活后关它，应得 `Blocked`；确认框出现在焦点上时按 Esc 取消，标签仍在。
/// 点击与 Esc 发出前都核对焦点，不符时这一行失败、不发输入。
fn blocked_case(app: TabApp, t: &mut Tally, pid: i32, a: u64) {
    use tabtile_platform::{TabClose, TabRef};
    raise_window(a);
    harness::wait_until(Duration::from_secs(3), || focused_key() == Some(a));
    let (now, _) = read_tab_window(app, a);
    let first = tab_list(&now).first().map(|x| x.id);
    if let Some(id) = first {
        on_main(move |_| {
            tabtile_platform::switch_tab_blocking(
                TAB_TOKEN,
                app.browser,
                TabRef { window: a, id },
                true,
            )
        });
    }
    let (now, _) = read_tab_window(app, a);
    let frame = on_main(|_| {
        tabtile_platform::focused_window()
            .and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| (i.key, i.frame))
    });
    let Some((key, f)) = frame
        .filter(|(k, _)| *k == a)
        .filter(|_| single_active(&now) == Some(0))
    else {
        t.check(
            "blocked",
            false,
            format!(
                "准备失败：焦点不是测试窗口或第 1 页不是当前 {}",
                tab_summary(&now)
            ),
        );
        return;
    };
    let (x, y) = (f.x + f.w / 2, f.y + f.h * 2 / 3);
    mouse_button(x, y, true, &[]);
    mouse_button(x, y, false, &[]);
    std::thread::sleep(Duration::from_millis(400));
    let Some(target) = tab_target(key, &now, 0) else {
        t.check("blocked", false, "读不到第 1 页");
        return;
    };
    let (r, took) = close_tab_now(app, target);
    let dialog = focused_subrole(pid);
    if dialog == "AXDialog" {
        tap(53, 0);
        std::thread::sleep(Duration::from_millis(600));
    }
    let (after, _) = read_tab_window(app, a);
    let kept = tab_list(&after).iter().any(|x| x.id == target.id);
    t.check(
        "blocked",
        matches!(r, TabClose::Blocked) && dialog == "AXDialog" && kept,
        format!(
            "{} {} ms focus={dialog} kept={kept}",
            close_name(&r),
            took.as_millis()
        ),
    );
}

/// Chrome：在焦点窗口的地址栏（窗口里第一个 `AXTextField`，不进网页与滚动区域）填入 `url`，返回是否填入成功。
fn chrome_fill_address(pid: i32, url: &'static str) -> bool {
    on_main(move |_| {
        use objc2_application_services::{AXError, AXUIElement};
        use objc2_core_foundation::{CFBoolean, CFString};
        // SAFETY: 为有效进程号创建应用元素。
        let app = unsafe { AXUIElement::new_application(pid) };
        let Some(w) =
            ax_copy(&app, "AXFocusedWindow").and_then(|v| v.downcast::<AXUIElement>().ok())
        else {
            return false;
        };
        let mut queue = std::collections::VecDeque::from([(w, 0)]);
        while let Some((e, depth)) = queue.pop_front() {
            for k in ax_list(&e, "AXChildren") {
                let role = ax_text(&k, "AXRole");
                if role == "AXTextField" {
                    // SAFETY: 写入地址栏的焦点与文本属性。
                    return unsafe {
                        let _ = k.set_attribute_value(
                            &CFString::from_str("AXFocused"),
                            CFBoolean::new(true),
                        );
                        k.set_attribute_value(
                            &CFString::from_str("AXValue"),
                            &CFString::from_str(url),
                        ) == AXError::Success
                    };
                }
                if depth < 12 && role != "AXWebArea" && role != "AXScrollArea" {
                    queue.push_back((k, depth + 1));
                }
            }
        }
        false
    })
}

/// Chrome：新开一个测试页窗口，经地址栏转到 `chrome://accessibility`（命令行不接受 chrome:// 地址），截取页面上部
/// （全局辅助功能开关所在）存为测试页目录下的 `a11y-<stage>.png`，整窗截图随即删除（页面下方会列出所有标签页）；截完关掉
/// 该窗口。读取前后各截一次，供人工比对全局开关是否被打开。回车前核对焦点窗口是该测试窗口；未获屏幕录制权限时只输出提示。
fn a11y_shot(app: TabApp, stage: &str, ours: &mut Vec<u64>) {
    if !on_main(|_| tabtile_platform::screen_capture_allowed()) {
        out!("diag: a11y {stage} 未获屏幕录制权限，未截图");
        return;
    }
    let known = known_windows(app);
    let args = chromium_args(app, &["tt-tab-a11y"]);
    let Some((pid, c)) = open_tab_window(app, &args, &known, |t| t.starts_with("tt-tab-a11y"))
    else {
        out!("diag: a11y {stage} 测试窗口没有出现");
        return;
    };
    ours.push(c);
    raise_window(c);
    let focused = harness::wait_until(Duration::from_secs(3), || focused_key() == Some(c));
    let filled = focused && chrome_fill_address(pid, "chrome://accessibility");
    std::thread::sleep(Duration::from_millis(300));
    if !filled || focused_key() != Some(c) {
        out!("diag: a11y {stage} 未能填入地址（focused={focused} filled={filled}）");
        return;
    }
    tap(36, 0);
    let loaded = harness::wait_until(Duration::from_secs(5), || {
        browser_windows(pid)
            .iter()
            .any(|(k, t)| *k == c && t.contains("ccessibility"))
    });
    if !loaded {
        out!("diag: a11y {stage} 页面没有打开");
        return;
    }
    std::thread::sleep(Duration::from_millis(1000));
    let full = pages_dir().join("a11y-full.png").display().to_string();
    let crop = pages_dir()
        .join(format!("a11y-{stage}.png"))
        .display()
        .to_string();
    let shot = std::process::Command::new("/usr/sbin/screencapture")
        .args(["-x", "-o", "-l", &c.to_string(), &full])
        .status()
        .is_ok_and(|s| s.success());
    let size = |key: &str| -> Option<u32> {
        let out = std::process::Command::new("/usr/bin/sips")
            .args(["-g", key, &full])
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
            l.trim()
                .strip_prefix(&format!("{key}: "))
                .and_then(|v| v.parse().ok())
        })
    };
    let cropped = shot
        && size("pixelWidth")
            .zip(size("pixelHeight"))
            .is_some_and(|(w, h)| {
                std::process::Command::new("/usr/bin/sips")
                    .args([
                        "--cropToHeightWidth",
                        &(h * 45 / 100).to_string(),
                        &w.to_string(),
                        "--cropOffset",
                        "0",
                        "0",
                        &full,
                        "--out",
                        &crop,
                    ])
                    .output()
                    .is_ok_and(|o| o.status.success())
            });
    let _ = std::fs::remove_file(&full);
    out!("diag: a11y {stage} shot={shot} cropped={cropped} path={crop}");
    on_main(move |_| {
        let _ = tabtile_platform::perform(
            tabtile_platform::ActionKey::Close,
            &tabtile_platform::ItemId::Window(c),
        );
    });
    std::thread::sleep(Duration::from_millis(600));
}
