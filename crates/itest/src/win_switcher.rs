//! Windows 切换器平台层的集成测试与测试桌面辅助。
//!
//! 测试逻辑在后台线程顺序执行，需要主线程的调用经 `harness::on_main` 交给事件循环。

use std::process::Child;
use std::time::{Duration, Instant};

use tabtile_platform::{Snapshot, WindowRecord};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_D, VK_F4, VK_LCONTROL, VK_LEFT, VK_LWIN,
};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowThreadProcessId, PostMessageW, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    WM_DISPLAYCHANGE,
};

/// 本进程的隐藏主窗口（类名 `TabTileMain`）。
fn own_main_window() -> Option<HWND> {
    let mut after = None;
    loop {
        // SAFETY: 只读枚举顶层窗口。
        let w =
            unsafe { FindWindowExW(None, after, windows::core::w!("TabTileMain"), None) }.ok()?;
        let mut pid = 0;
        // SAFETY: 只读查询窗口所属进程。
        unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) };
        if pid == std::process::id() {
            return Some(w);
        }
        after = Some(w);
    }
}

use crate::harness::{self, on_main};
use crate::win::{WM_HOST_NEW_WINDOW, spawn_host, wait_window};
use crate::{Cases, out};

/// 本测试启动的宿主进程（结束时逐个结束）。
static CHILDREN: std::sync::Mutex<Vec<Child>> = std::sync::Mutex::new(Vec::new());

/// 启动宿主并等待其窗口，返回窗口句柄与进程号。
pub(crate) fn launch(title: &str, extra: &[&str]) -> Option<(HWND, u32)> {
    let mut args = vec!["--title", title];
    args.extend_from_slice(extra);
    let child = spawn_host(&args)?;
    let pid = child.id();
    CHILDREN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(child);
    let w = wait_window(title)?;
    let hwnd = HWND(tabtile_platform::raw_handle(&w) as *mut _);
    // 按标题找到的窗口必须属于刚启动的进程，避免把同名的其他窗口当作测试宿主。
    let mut owner = 0u32;
    // SAFETY: 只读查询窗口所属进程号。
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut owner))
    };
    if owner != pid {
        out!("diag: 标题 {title} 的窗口属于进程 {owner}，不是新启动的 {pid}");
        return None;
    }
    Some((hwnd, pid))
}

/// 结束指定进程号的宿主。
pub(crate) fn kill(pid: u32) {
    let mut children = CHILDREN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = children.iter().position(|c| c.id() == pid) {
        let mut c = children.remove(i);
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// 结束本测试启动的全部宿主。
pub(crate) fn kill_all() {
    for mut c in CHILDREN.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// 用平台的切前台回退链把窗口切到前台，并等它确实成为前台窗口（最多 2 秒）。测试宿主窗口可能互相重叠，不用点击。
pub(crate) fn front(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let raw = hwnd.0 as usize;
    on_main(move |_| {
        tabtile_platform::bring_to_front(HWND(raw as *mut _));
    });
    // SAFETY: 只读查询前台窗口。
    harness::wait_until(
        Duration::from_secs(2),
        || unsafe { GetForegroundWindow() }.0 as usize == raw,
    )
}

/// 在主线程取快照，并返回快照本身的耗时。
fn snapshot() -> (Snapshot, Duration) {
    on_main(|_| {
        let start = Instant::now();
        let s = tabtile_platform::snapshot();
        (s, start.elapsed())
    })
}

/// 快照里某个窗口。
fn find(s: &Snapshot, hwnd: HWND) -> Option<&WindowRecord> {
    s.windows.iter().find(|w| w.key == hwnd.0 as usize as u64)
}

/// 发送 Win+Ctrl+<键>（新建、切换、关闭虚拟桌面）。
fn win_ctrl(vk: VIRTUAL_KEY) {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                ..Default::default()
            },
        },
    };
    let inputs = [
        key(VK_LWIN, false),
        key(VK_LCONTROL, false),
        key(vk, false),
        key(vk, true),
        key(VK_LCONTROL, true),
        key(VK_LWIN, true),
    ];
    // SAFETY: inputs 为有效的 INPUT 数组。
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    std::thread::sleep(Duration::from_millis(900));
}

/// 本线程的虚拟桌面管理器。
fn manager() -> Option<IVirtualDesktopManager> {
    // SAFETY: 本线程初始化 COM 后创建系统提供的 VirtualDesktopManager。
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok()
    }
}

/// 窗口是否在当前桌面。
fn on_current(vdm: &IVirtualDesktopManager, hwnd: HWND) -> Option<bool> {
    // SAFETY: hwnd 为顶层窗口句柄。
    unsafe { vdm.IsWindowOnCurrentVirtualDesktop(hwnd) }
        .ok()
        .map(|b| b.as_bool())
}

/// 窗口所在桌面的 ID。
fn desktop_id(vdm: &IVirtualDesktopManager, hwnd: HWND) -> Option<windows::core::GUID> {
    // SAFETY: hwnd 为顶层窗口句柄。
    unsafe { vdm.GetWindowDesktopId(hwnd) }.ok()
}

/// 注册表中的虚拟桌面 ID 列表（`VirtualDesktopIDs` 为依次排列的 16 字节 GUID）。
fn desktop_ids() -> Option<Vec<windows::core::GUID>> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
    use windows::core::w;
    let mut buf = vec![0u8; 16 * 64];
    let mut size = buf.len() as u32;
    // SAFETY: 缓冲区与长度一致，读取二进制值。
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops"),
            w!("VirtualDesktopIDs"),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    r.is_ok().then(|| {
        buf[..size as usize]
            .as_chunks::<16>()
            .0
            .iter()
            .map(|b| {
                // 内存布局：前三段小端，后 8 字节原样。
                windows::core::GUID::from_values(
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    u16::from_le_bytes([b[4], b[5]]),
                    u16::from_le_bytes([b[6], b[7]]),
                    [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
                )
            })
            .collect()
    })
}

/// 本测试建出的虚拟桌面：锚点宿主在新桌面上，原宿主在原桌面上。
pub(crate) struct TestDesktop {
    vdm: IVirtualDesktopManager,
    pub anchor: HWND,
    pub anchor_pid: u32,
    original: HWND,
    new_id: windows::core::GUID,
    ids_before: Vec<windows::core::GUID>,
}

/// 新建一个虚拟桌面，在上面启动标题为 `anchor_title`、附加参数为 `extra` 的锚点宿主，再回到原桌面；
/// `original` 为原桌面上的本测试宿主。任何一步核对失败返回 Err（此时不发送关闭桌面的按键，由调用方报告）。
pub(crate) fn vdesk_create(
    original: HWND,
    anchor_title: &str,
    extra: &[&str],
) -> Result<TestDesktop, String> {
    let vdm = manager().ok_or("取不到虚拟桌面管理器")?;
    let ids_before = desktop_ids().ok_or("读不到 VirtualDesktopIDs")?;
    win_ctrl(VK_D);
    let (anchor, anchor_pid) = launch(anchor_title, extra).ok_or("锚点宿主没有出现")?;
    let new_id = desktop_id(&vdm, anchor).ok_or("取不到锚点宿主的桌面 ID")?;
    // 锚点必须在本次唯一新增的桌面上（不能是期间切到的原有桌面）。
    let ids_after = desktop_ids().ok_or("读不到 VirtualDesktopIDs")?;
    let added: Vec<_> = ids_after
        .iter()
        .filter(|g| !ids_before.contains(g))
        .collect();
    if ids_after.len() != ids_before.len() + 1 || added != [&new_id] {
        return Err(format!(
            "锚点不在唯一新增的桌面上：新增 {added:?}，锚点 {new_id:?}"
        ));
    }
    win_ctrl(VK_LEFT);
    let ok = on_current(&vdm, anchor) == Some(false) && on_current(&vdm, original) == Some(true);
    if !ok {
        return Err(format!(
            "回到原桌面失败：anchor={:?} original={:?}",
            on_current(&vdm, anchor),
            on_current(&vdm, original)
        ));
    }
    Ok(TestDesktop {
        vdm,
        anchor,
        anchor_pid,
        original,
        new_id,
        ids_before,
    })
}

/// 关闭本测试建出的虚拟桌面：先切到锚点宿主并核对当前桌面就是新桌面，锚点仍在时发 Win+Ctrl+F4（窗口随之移到相邻桌面），
/// 再结束锚点，最后核对回到原桌面且桌面数复原。
pub(crate) fn vdesk_close(d: TestDesktop) -> Result<(), String> {
    let anchor = d.anchor.0 as usize;
    on_main(move |_| {
        tabtile_platform::bring_to_front(HWND(anchor as *mut _));
    });
    std::thread::sleep(Duration::from_millis(900));
    let here = on_current(&d.vdm, d.anchor) == Some(true)
        && desktop_id(&d.vdm, d.anchor) == Some(d.new_id);
    if !here {
        return Err("切不到测试桌面，未发送关闭桌面的按键".into());
    }
    win_ctrl(VK_F4);
    kill(d.anchor_pid);
    let back = on_current(&d.vdm, d.original) == Some(true);
    let ids = desktop_ids();
    if !back || ids.as_ref() != Some(&d.ids_before) {
        return Err(format!(
            "关闭后核对失败：original_current={back} ids={ids:?} before={:?}",
            d.ids_before
        ));
    }
    Ok(())
}

/// `vdesk-cleanup` 子命令：测试残留的虚拟桌面多于 1 个时，反复按 Win+Ctrl+F4 关闭当前桌面（窗口移到相邻桌面，不会关闭），
/// 直到只剩 1 个；最多 6 次。
pub fn vdesk_cleanup() -> bool {
    harness::run(|| {
        let before = desktop_ids().map(|v| v.len());
        for _ in 0..6 {
            if desktop_ids().is_none_or(|v| v.len() <= 1) {
                break;
            }
            win_ctrl(VK_F4);
            std::thread::sleep(Duration::from_millis(1200));
        }
        let after = desktop_ids().map(|v| v.len());
        out!("vdesk-cleanup: desktops {before:?} → {after:?}");
        after == Some(1)
    })
}

/// `switcher-snapshot` 子命令（Windows）。
pub fn switcher_snapshot() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        let ok = run_snapshot_cases(&mut c);
        kill_all();
        out!(
            "switcher-snapshot: {}",
            if ok && c.passed() { "ok" } else { "fail" }
        );
        ok && c.passed()
    })
}

fn run_snapshot_cases(c: &mut Cases) -> bool {
    let hosts = [
        launch("tabtile-ws-B", &[]),
        launch("tabtile-ws-M", &["--minimized"]),
        launch("tabtile-ws-FS", &["--borderless-fullscreen"]),
        launch("tabtile-ws-T", &["--tool"]),
        launch("tabtile-ws-O", &["--owned"]),
        launch("tabtile-ws-A", &[]),
    ];
    let Some(v) = hosts.iter().copied().collect::<Option<Vec<_>>>() else {
        c.check("launch", false, format!("{hosts:?}"));
        return false;
    };
    let [(b, pb), (m, _), (fs, _), (t, _), (o, _), (a, pa)] =
        <[(HWND, u32); 6]>::try_from(v).expect("6 个宿主");
    let desktop = match vdesk_create(a, "tabtile-ws-D", &[]) {
        Ok(d) => d,
        Err(e) => {
            c.check("vdesk-create", false, e);
            return false;
        }
    };
    let d = desktop.anchor;
    let fronted = front(a);

    // 2. 本进程第一次快照。
    let (snap, took) = snapshot();
    c.check(
        "first-snapshot-fast",
        took < Duration::from_millis(30),
        format!("{took:?}"),
    );
    let present = [a, b, m, fs, d].iter().all(|h| find(&snap, *h).is_some());
    let o_dlg = tabtile_platform::find_window("tabtile-ws-O-dlg")
        .map(|w| HWND(tabtile_platform::raw_handle(&w) as *mut _));
    let absent = find(&snap, t).is_none() && o_dlg.is_none_or(|h| find(&snap, h).is_none());
    c.check(
        "membership",
        present && absent && find(&snap, o).is_some(),
        format!("present={present} absent={absent}"),
    );
    let wm = find(&snap, m);
    let wfs = find(&snap, fs);
    c.check(
        "flags",
        wm.is_some_and(|w| w.minimized) && wfs.is_some_and(|w| w.fullscreen),
        format!(
            "M.min={:?} FS.fs={:?}",
            wm.map(|w| w.minimized),
            wfs.map(|w| w.fullscreen)
        ),
    );
    let desk = |h: HWND| find(&snap, h).map(|w| w.on_current_desktop);
    c.check(
        "desktops",
        desk(d) == Some(Some(false)) && [a, b, m, fs].iter().all(|h| desk(*h) == Some(Some(true))),
        format!(
            "D={:?} A={:?} M={:?} FS={:?}",
            desk(d),
            desk(a),
            desk(m),
            desk(fs)
        ),
    );
    let wa = find(&snap, a);
    c.check(
        "app-and-pid",
        snap.windows
            .iter()
            .filter(|w| {
                [a, b, m, fs, d]
                    .iter()
                    .any(|h| w.key == h.0 as usize as u64)
            })
            .all(|w| w.app.ends_with("tabtile-itest.exe"))
            && wa.is_some_and(|w| w.pid == pa)
            && find(&snap, b).is_some_and(|w| w.pid == pb),
        format!("A={:?}", wa.map(|w| (&w.app, w.pid))),
    );
    c.check(
        "frontmost",
        wa.is_some_and(|w| snap.frontmost_app.as_deref() == Some(w.app.as_str()))
            && snap.focused_window == Some(a.0 as usize as u64),
        format!(
            "fronted={fronted} front={:?} focused={:?} A={}",
            snap.frontmost_app, snap.focused_window, a.0 as usize
        ),
    );

    // 3. 停住的宿主不拖慢快照。
    if launch("tabtile-ws-G", &["--hang"]).is_some() {
        std::thread::sleep(Duration::from_millis(800));
        let (_, took) = snapshot();
        c.check(
            "hung-snapshot-fast",
            took < Duration::from_millis(30),
            format!("{took:?}"),
        );
    } else {
        c.check("hung-snapshot-fast", false, "宿主没有启动");
    }

    // 4. B 在前台时结束它：1 秒内收到 WindowGone(B)。
    let b_front = front(b);
    std::thread::sleep(Duration::from_millis(300));
    let from = harness::mark();
    kill(pb);
    let gone = harness::wait_event(
        from,
        &format!("WindowGone({})", b.0 as usize),
        Duration::from_secs(1),
    );
    c.check(
        "window-gone",
        b_front && gone.is_some(),
        format!("b_front={b_front} {gone:?}"),
    );

    // 5. 会话期间的变化跟踪。
    on_main(|ctl| ctl.track_changes(&[]));
    let from = harness::mark();
    // SAFETY: 向宿主窗口投递自定义消息。
    let _ = unsafe { PostMessageW(Some(a), WM_HOST_NEW_WINDOW, WPARAM(0), LPARAM(0)) };
    let created = harness::wait_event(from, "WindowsChanged", Duration::from_millis(200));
    std::thread::sleep(Duration::from_millis(100));
    let from = harness::mark();
    // SAFETY: 移动宿主窗口。
    let _ = unsafe { SetWindowPos(a, None, 300, 220, 0, 0, SWP_NOSIZE | SWP_NOZORDER) };
    let moved = harness::wait_event(from, "WindowsChanged", Duration::from_millis(200));
    // 显示器配置变化（只送消息，不真的改显示器）也要在会话中报告。
    std::thread::sleep(Duration::from_millis(100));
    let from = harness::mark();
    let display = match own_main_window() {
        Some(main) => {
            // SAFETY: 向本进程的隐藏主窗口投递显示器变化消息。
            let _ = unsafe { PostMessageW(Some(main), WM_DISPLAYCHANGE, WPARAM(32), LPARAM(0)) };
            harness::wait_event(from, "WindowsChanged", Duration::from_millis(200))
        }
        None => None,
    };
    on_main(|ctl| ctl.end_session());
    std::thread::sleep(Duration::from_millis(200));
    let from = harness::mark();
    // SAFETY: 同上。
    let _ = unsafe { PostMessageW(Some(a), WM_HOST_NEW_WINDOW, WPARAM(0), LPARAM(0)) };
    let quiet = harness::wait_event(from, "WindowsChanged", Duration::from_secs(1));
    c.check(
        "tracking",
        created.is_some() && moved.is_some() && quiet.is_none(),
        format!("created={created:?} moved={moved:?} after_end={quiet:?}"),
    );
    c.check(
        "tracking-display-change",
        display.is_some(),
        format!("{display:?}"),
    );

    // 6. 图标。
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let apps = vec![
        ("itest".to_string(), exe),
        (
            "notepad".to_string(),
            r"C:\Windows\System32\notepad.exe".to_string(),
        ),
    ];
    let from = harness::mark();
    on_main(move |_| tabtile_platform::request_icons(apps));
    let got = harness::wait_event(from, "IconsReady", Duration::from_secs(3));
    let text = harness::event_text(from, "IconsReady").unwrap_or_default();
    c.check(
        "icons",
        got.is_some() && text.matches("Bitmap(256x256)").count() == 2,
        format!("{got:?} n={}", text.matches("Bitmap(256x256)").count()),
    );
    // 6b. 窗口尺寸（只用于缩略图宽高比）：正常时与宿主记下的 DWM 外框、最小化后与宿主记下的窗口矩形（含透明边框）相差不超过 1 像素。
    let log_of = |t: &str| std::env::temp_dir().join(format!("{t}.frame"));
    let logged = |t: &str| -> Option<Vec<i32>> {
        let text = std::fs::read_to_string(log_of(t)).ok()?;
        let line = text.lines().find(|l| l.split(' ').next() == Some(t))?;
        let v: Vec<i32> = line
            .split(' ')
            .skip(1)
            .filter_map(|x| x.parse().ok())
            .collect();
        (v.len() == 4).then_some(v)
    };
    for t in ["tabtile-ws-Z", "tabtile-ws-ZM"] {
        let _ = std::fs::remove_file(log_of(t));
    }
    let (pz, pzm) = (log_of("tabtile-ws-Z"), log_of("tabtile-ws-ZM"));
    let z = launch("tabtile-ws-Z", &["--frame-log", &pz.to_string_lossy()]);
    let zm = launch(
        "tabtile-ws-ZM",
        &["--minimized", "--frame-log", &pzm.to_string_lossy()],
    );
    match (z, zm) {
        (Some((z, _)), Some((zm, _))) => {
            let (s, _) = snapshot();
            let near = |a: (i32, i32), w: i32, h: i32| (a.0 - w).abs() <= 1 && (a.1 - h).abs() <= 1;
            let got_z = find(&s, z).map(|w| w.size);
            let got_zm = find(&s, zm).map(|w| (w.size, w.minimized));
            let (lz, lzm) = (logged("tabtile-ws-Z"), logged("tabtile-ws-ZM"));
            let ok_z = matches!((got_z, &lz), (Some(sz), Some(v)) if near(sz, v[0], v[1]));
            let ok_zm =
                matches!((got_zm, &lzm), (Some((sz, true)), Some(v)) if near(sz, v[2], v[3]));
            c.check(
                "window-size",
                ok_z && ok_zm,
                format!("normal={got_z:?} log={lz:?} minimized={got_zm:?} log={lzm:?}"),
            );
        }
        other => c.check("window-size", false, format!("宿主没有启动 {other:?}")),
    }
    // 7. 关闭测试桌面。
    if let Err(e) = vdesk_close(desktop) {
        c.check("vdesk-close", false, e);
    }
    true
}

/// 进程是否仍在运行（本测试启动的宿主）。
pub(crate) fn alive(pid: u32) -> bool {
    let mut children = CHILDREN.lock().unwrap_or_else(|e| e.into_inner());
    children
        .iter_mut()
        .find(|c| c.id() == pid)
        .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
}

/// 窗口状态：是否最小化、是否最大化、句柄是否有效。
fn state(hwnd: HWND) -> (bool, bool, bool) {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, IsZoomed};
    // SAFETY: 只读查询窗口状态。
    unsafe {
        (
            IsIconic(hwnd).as_bool(),
            IsZoomed(hwnd).as_bool(),
            IsWindow(Some(hwnd)).as_bool(),
        )
    }
}

/// 当前前台窗口是否为 `hwnd`。
fn is_front(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    // SAFETY: 只读查询前台窗口。
    unsafe { GetForegroundWindow() == hwnd }
}

/// `switcher-actions` 子命令（Windows）：切换到最小化与其他桌面上的窗口，以及 W/M/F/Q/H。
pub fn switcher_actions() -> bool {
    use tabtile_platform::{ActionKey, ItemId, PlatformError};
    harness::run(|| {
        let mut c = Cases::new();
        let hosts = [
            launch("tabtile-wa-M", &["--minimized"]),
            launch(
                "tabtile-wa-P1a",
                &["--title", "tabtile-wa-P1b", "--hidden-window"],
            ),
            launch("tabtile-wa-P2", &[]),
            launch("tabtile-wa-A", &[]),
        ];
        let Some(v) = hosts.iter().copied().collect::<Option<Vec<_>>>() else {
            c.check("launch", false, format!("{hosts:?}"));
            kill_all();
            return false;
        };
        let [(m, _), (p1a, p1), (_, p2), (a, _)] =
            <[(HWND, u32); 4]>::try_from(v).expect("4 个宿主");
        let p1b = tabtile_platform::find_window("tabtile-wa-P1b")
            .map(|w| HWND(tabtile_platform::raw_handle(&w) as *mut _));
        let key = |h: HWND| h.0 as usize as u64;
        let act = |h: HWND| {
            let k = key(h);
            on_main(move |_| tabtile_platform::activate(&ItemId::Window(k)))
        };
        let perform = |action: ActionKey, h: HWND| {
            let k = key(h);
            on_main(move |_| tabtile_platform::perform(action, &ItemId::Window(k)))
        };
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));

        // 1. 最小化的窗口：恢复并成为前台。
        let r = act(m);
        wait(300);
        c.check(
            "activate-minimized",
            r.is_ok() && !state(m).0 && is_front(m),
            format!("{r:?} state={:?}", state(m)),
        );
        // 2. 其他桌面上的窗口：成为前台并在当前桌面，然后关闭测试桌面。
        match vdesk_create(a, "tabtile-wa-D", &[]) {
            Ok(d) => {
                let r = act(d.anchor);
                wait(900);
                let here = manager().and_then(|vdm| on_current(&vdm, d.anchor));
                c.check(
                    "activate-other-desktop",
                    r.is_ok() && is_front(d.anchor) && here == Some(true),
                    format!("{r:?} current={here:?}"),
                );
                if let Err(e) = vdesk_close(d) {
                    c.check("vdesk-close", false, e);
                }
            }
            Err(e) => c.check("vdesk-create", false, e),
        }
        front(a);
        // 3. 最小化往返。
        let r1 = perform(ActionKey::Minimize, a);
        wait(400);
        let min = state(a).0;
        let r2 = perform(ActionKey::Minimize, a);
        wait(400);
        c.check(
            "minimize-toggle",
            r1.is_ok() && r2.is_ok() && min && !state(a).0,
            format!("{r1:?} {r2:?} min={min}"),
        );
        // 4. 最大化往返。
        let r1 = perform(ActionKey::Fullscreen, a);
        wait(400);
        let max = state(a).1;
        let r2 = perform(ActionKey::Fullscreen, a);
        wait(400);
        c.check(
            "maximize-toggle",
            r1.is_ok() && r2.is_ok() && max && !state(a).1,
            format!("{r1:?} {r2:?} max={max}"),
        );
        // 5. 关闭窗口。
        let r = perform(ActionKey::Close, a);
        let gone = harness::wait_until(Duration::from_secs(1), || !state(a).2);
        c.check(
            "close-window",
            r.is_ok() && gone,
            format!("{r:?} gone={gone}"),
        );
        // 6. 退出 P1（两个可见窗口加一个隐藏窗口）：P1 退出，同一 exe 的 P2 仍在。
        let r = perform(ActionKey::Quit, p1a);
        let exited = harness::wait_until(Duration::from_secs(2), || !alive(p1));
        let windows_gone = !state(p1a).2 && p1b.is_some_and(|h| !state(h).2);
        c.check(
            "quit-process-only",
            r.is_ok() && exited && windows_gone && alive(p2),
            format!(
                "{r:?} exited={exited} windows_gone={windows_gone} p2_alive={}",
                alive(p2)
            ),
        );
        // 7. H 在 Windows 上不支持。
        let r = perform(ActionKey::Hide, m);
        c.check(
            "hide-unsupported",
            matches!(r, Err(PlatformError::Unsupported(_))),
            format!("{r:?}"),
        );
        // 8. 合并项：G（G1、G2、G3 同一进程）、同一 exe 另一进程的 H1、遮挡窗口 X。激活 G1 后把其余窗口排到它后面，
        // 另带一个已关闭窗口的 key（第 5 步关掉的 A）。不同进程的窗口之间先后不保证，只断言同进程顺序与都在 X 前。
        let group = [
            launch(
                "tabtile-wa-G1",
                &["--title", "tabtile-wa-G2", "--title", "tabtile-wa-G3"],
            ),
            launch("tabtile-wa-H1", &[]),
            launch("tabtile-wa-X", &[]),
        ];
        let g2 = tabtile_platform::find_window("tabtile-wa-G2")
            .map(|w| HWND(tabtile_platform::raw_handle(&w) as *mut _));
        let g3 = tabtile_platform::find_window("tabtile-wa-G3")
            .map(|w| HWND(tabtile_platform::raw_handle(&w) as *mut _));
        let (Some((g1, _)), Some((h1, _)), Some((x, _)), Some(g2), Some(g3)) =
            (group[0], group[1], group[2], g2, g3)
        else {
            c.check("group-launch", false, format!("{group:?} {g2:?} {g3:?}"));
            kill_all();
            return false;
        };
        // 窗口在 Z 序里的位置（0 为最前）；找不到时为 None。
        let z = |h: HWND| {
            use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDNEXT, GetTopWindow, GetWindow};
            // SAFETY: 只读遍历顶层窗口的 Z 序。
            let mut cur = unsafe { GetTopWindow(None) }.ok();
            let mut i = 0usize;
            while let Some(w) = cur {
                if w == h {
                    return Some(i);
                }
                i += 1;
                // SAFETY: 同上。
                cur = unsafe { GetWindow(w, GW_HWNDNEXT) }.ok();
            }
            None
        };
        let before = |a: HWND, b: HWND| matches!((z(a), z(b)), (Some(i), Some(j)) if i < j);
        let order = |names: &[(&str, HWND)]| {
            let mut v: Vec<(Option<usize>, &str)> =
                names.iter().map(|(n, h)| (z(*h), *n)).collect();
            v.sort();
            v.iter().map(|(_, n)| *n).collect::<Vec<_>>().join(">")
        };
        let raise = |keys: Vec<u64>| {
            let front = key(g1);
            on_main(move |_| {
                let start = Instant::now();
                tabtile_platform::raise_behind(front, &keys);
                start.elapsed()
            })
        };
        front(x);
        let r = act(g1);
        raise(vec![key(g2), key(h1), key(g3), key(a)]);
        wait(300);
        let names = [("G1", g1), ("G2", g2), ("G3", g3), ("H1", h1), ("X", x)];
        c.check(
            "group-raise",
            r.is_ok()
                && is_front(g1)
                && before(g1, g2)
                && before(g2, g3)
                && before(g3, x)
                && before(g1, h1)
                && before(h1, x),
            format!("{r:?} order={}", order(&names)),
        );
        // 9. 组里有一个已停住、尚未判为无响应的窗口 HH：raise_behind 不等它，其余窗口照常排好。
        front(x);
        let launched = Instant::now();
        match launch("tabtile-wa-HH", &["--hang"]) {
            Some((hh, _)) => {
                wait(1000);
                use windows::Win32::UI::WindowsAndMessaging::{IsHungAppWindow, IsIconic};
                let here = manager().and_then(|vdm| on_current(&vdm, hh));
                // SAFETY: 只读查询窗口状态。
                let (iconic, hung) =
                    unsafe { (IsIconic(hh).as_bool(), IsHungAppWindow(hh).as_bool()) };
                let since = launched.elapsed().as_millis();
                if !state(hh).2 || iconic || here != Some(true) || hung {
                    c.check(
                        "group-raise-busy",
                        false,
                        format!(
                            "夹具无效 alive={} iconic={iconic} current={here:?} hung={hung} {since}ms",
                            state(hh).2
                        ),
                    );
                } else {
                    let r = act(g1);
                    let took = raise(vec![key(g2), key(hh), key(g3)]);
                    wait(300);
                    c.check(
                        "group-raise-busy",
                        r.is_ok()
                            && took < Duration::from_millis(500)
                            && is_front(g1)
                            && before(g1, g2)
                            && before(g2, g3)
                            && before(g3, x),
                        format!(
                            "{r:?} took={took:?} since={since}ms order={}",
                            order(&[("G1", g1), ("G2", g2), ("G3", g3), ("X", x), ("HH", hh)])
                        ),
                    );
                }
            }
            None => c.check("group-raise-busy", false, "HH 没有启动"),
        }
        kill_all();
        out!(
            "switcher-actions: {}",
            if c.passed() { "ok" } else { "fail" }
        );
        c.passed()
    })
}

/// 逐个注入键事件（每个事件一次 `SendInput`，中间不等待）；`(vk, down)`。
pub(crate) fn keys(seq: &[(u16, bool)]) {
    for &(vk, down) in seq {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    dwFlags: if down {
                        KEYBD_EVENT_FLAGS(0)
                    } else {
                        KEYEVENTF_KEYUP
                    },
                    ..Default::default()
                },
            },
        };
        // SAFETY: 有效的 INPUT 数组。
        unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    }
}

/// 宿主记录的按键行（`--log-keys`）。
pub(crate) fn host_keys(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// 自第 `from` 行起宿主是否收到虚拟键 `vk` 的按下。
pub(crate) fn host_got(path: &std::path::Path, from: usize, vk: u16) -> bool {
    host_keys(path)
        .get(from..)
        .unwrap_or_default()
        .iter()
        .any(|l| l.starts_with(&format!("keydown vk={vk} ")))
}

/// 自 `from` 起的切换器相关平台事件文本。
fn session_events(from: usize) -> Vec<String> {
    harness::events_since(from)
        .into_iter()
        .filter(|t| {
            [
                "SwitcherOpen",
                "SessionKey",
                "HoldReleased",
                "SessionAborted",
            ]
            .iter()
            .any(|p| t.starts_with(p))
        })
        .collect()
}

/// 当前前台窗口的句柄、类名与标题（诊断用）。
pub(crate) fn foreground_desc() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowTextW,
    };
    let (mut class, mut title) = ([0u16; 256], [0u16; 256]);
    // SAFETY: 只读查询前台窗口的类名与标题，缓冲区有效。
    unsafe {
        let fg = GetForegroundWindow();
        let nc = GetClassNameW(fg, &mut class).max(0) as usize;
        let nt = GetWindowTextW(fg, &mut title).max(0) as usize;
        format!(
            "fg={:#x} class={} title={}",
            fg.0 as usize,
            String::from_utf16_lossy(&class[..nc]),
            String::from_utf16_lossy(&title[..nt])
        )
    }
}

/// 窗口所在线程是否处于菜单模式（`GUI_INMENUMODE`）。
fn in_menu_mode(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GUI_INMENUMODE, GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId,
    };
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 只读查询窗口线程的 GUI 状态。
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd, None);
        GetGUIThreadInfo(tid, &mut info).is_ok() && info.flags.0 & GUI_INMENUMODE.0 != 0
    }
}

/// 模拟点击窗口中心，不等待它成为前台。
fn click(hwnd: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SetCursorPos};
    let button = |flags: MOUSE_EVENT_FLAGS| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let mut r = windows::Win32::Foundation::RECT::default();
    // SAFETY: 读窗口矩形，移动光标并注入一次左键单击；本进程为 Per-Monitor V2，坐标为物理像素。
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
        let _ = SetCursorPos((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        SendInput(
            &[button(MOUSEEVENTF_LEFTDOWN), button(MOUSEEVENTF_LEFTUP)],
            size_of::<INPUT>() as i32,
        );
    }
}

const VK_ALT: u16 = 0x12;
const VK_SHIFT: u16 = 0x10;
const VK_CTRL: u16 = 0x11;
const VK_TAB: u16 = 0x09;
const VK_W: u16 = 0x57;
const VK_GRAVE: u16 = 0xC0;
const VK_F11: u16 = 0x7A;
const VK_F12: u16 = 0x7B;

/// 输入法接管按键时宿主收到的虚拟键（`VK_PROCESSKEY`）。
const VK_PROCESSKEY: u16 = 0xE5;

/// 把宿主的输入法切到英文模式：敲 W，收到 `VK_PROCESSKEY` 时按 Esc 取消输入、单独按一次 Shift 切换，最多三次。
fn ensure_english(log: &std::path::Path) -> bool {
    for _ in 0..3 {
        let n = host_keys(log).len();
        keys(&[(VK_W, true), (VK_W, false)]);
        std::thread::sleep(Duration::from_millis(300));
        if host_got(log, n, VK_W) {
            return true;
        }
        keys(&[
            (0x1B, true),
            (0x1B, false),
            (VK_SHIFT, true),
            (VK_SHIFT, false),
        ]);
        std::thread::sleep(Duration::from_millis(300));
    }
    false
}

/// 按一次 Ctrl+F12（例外用例的测试组合）。
fn ctrl_f12() {
    keys(&[
        (VK_CTRL, true),
        (VK_F12, true),
        (VK_F12, false),
        (VK_CTRL, false),
    ]);
}

/// `switcher-keys` 子命令（Windows）：触发与会话按键、松开过快、结束后不吞键、Alt 菜单抑制、全屏与前台例外、回调耗时。
pub fn switcher_keys() -> bool {
    use tabtile_core::switcher::{Exception, NoIntercept, TriggerSpec};
    harness::run(|| {
        let mut c = Cases::new();
        let log = std::env::temp_dir().join("tabtile-keys-host.log");
        let log_arg = log.to_string_lossy().into_owned();
        let Some((a, _)) = launch(
            "tabtile-keys-A",
            &["--log-keys", &log_arg, "--toggle-on-f11"],
        ) else {
            c.check("launch", false, "");
            return false;
        };
        let fronted = front(a);
        c.check(
            "front",
            fronted,
            if fronted {
                String::new()
            } else {
                foreground_desc()
            },
        );
        let spec = |s: &str, reverse| TriggerSpec {
            set: 0,
            shortcut: s.parse().unwrap(),
            reverse,
        };
        let policy = |exceptions: Vec<Exception>| tabtile_platform::SwitcherPolicy {
            enabled: true,
            exceptions,
        };
        // 输入法规范到英文模式（中文系统默认中文模式，字母键会被输入法接管）；之后用 W 检查模式没被会话改变。
        let english = ensure_english(&log);
        c.check("ime-english", english, "");
        let set_triggers = |t: Vec<TriggerSpec>| on_main(move |ctl| ctl.set_switcher_hotkeys(&t));
        on_main(move |ctl| ctl.set_switcher_policy(&policy(Vec::new())));
        let regs = set_triggers(vec![spec("alt+tab", false), spec("alt+shift+tab", true)]);
        c.check(
            "register",
            regs.iter().all(Result::is_ok),
            format!("{regs:?}"),
        );
        let settle = || std::thread::sleep(Duration::from_millis(300));
        let end = || on_main(|ctl| ctl.end_session());

        // 1. 按键序列：打开、Next、Prev、W、W（自动重复）、`（不生效）、松开 Alt。
        let n = host_keys(&log).len();
        let from = harness::mark();
        keys(&[
            (VK_ALT, true),
            (VK_TAB, true),
            (VK_TAB, false),
            (VK_TAB, true),
            (VK_TAB, false),
        ]);
        keys(&[
            (VK_SHIFT, true),
            (VK_TAB, true),
            (VK_TAB, false),
            (VK_SHIFT, false),
        ]);
        keys(&[
            (VK_W, true),
            (VK_W, true),
            (VK_W, false),
            (VK_GRAVE, true),
            (VK_GRAVE, false),
        ]);
        keys(&[(VK_ALT, false)]);
        settle();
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
        let leaked: Vec<u16> = [VK_TAB, VK_W, VK_GRAVE]
            .into_iter()
            .filter(|vk| host_got(&log, n, *vk))
            .collect();
        c.check("swallowed", leaked.is_empty(), format!("{leaked:?}"));
        end();

        // 2. 反向打开。
        let from = harness::mark();
        keys(&[
            (VK_ALT, true),
            (VK_SHIFT, true),
            (VK_TAB, true),
            (VK_TAB, false),
            (VK_SHIFT, false),
            (VK_ALT, false),
        ]);
        settle();
        let got = session_events(from);
        c.check(
            "reverse-open",
            got.first()
                .is_some_and(|t| t.starts_with("SwitcherOpen { set: 0, reverse: true")),
            format!("{got:?}"),
        );
        end();

        // 3. 松开过快：打开后立即松开 Alt，仍收到 HoldReleased。
        let from = harness::mark();
        keys(&[
            (VK_ALT, true),
            (VK_TAB, true),
            (VK_ALT, false),
            (VK_TAB, false),
        ]);
        settle();
        let got = session_events(from);
        c.check(
            "release-before-open",
            got.first().is_some_and(|t| t.starts_with("SwitcherOpen"))
                && got.iter().any(|t| t == "HoldReleased"),
            format!("{got:?}"),
        );
        // 松开过快时无操作键也必须落在 Alt 抬起之前，否则宿主进入菜单模式。
        let menu = in_menu_mode(a);
        c.check("release-before-open-no-menu", !menu, format!("menu={menu}"));
        if menu {
            keys(&[(0x1B, true), (0x1B, false)]);
        }

        // 3b. 同一组合连续触发。
        let mut fired = 0;
        for _ in 0..3 {
            end();
            let from = harness::mark();
            keys(&[
                (VK_ALT, true),
                (VK_TAB, true),
                (VK_TAB, false),
                (VK_ALT, false),
            ]);
            settle();
            fired += usize::from(
                session_events(from)
                    .iter()
                    .any(|t| t.starts_with("SwitcherOpen")),
            );
        }
        c.check("repeat-trigger", fired == 3, format!("{fired}/3"));

        // 4. 结束会话后不再吞键；会话中单独按下抬起的 Shift 没有让输入法切换中英文（W 仍为原样到达）。
        end();
        let n = host_keys(&log).len();
        keys(&[(VK_W, true), (VK_W, false)]);
        settle();
        let lines = host_keys(&log).get(n..).unwrap_or_default().to_vec();
        c.check(
            "not-swallowed-after-end",
            host_got(&log, n, VK_W) || host_got(&log, n, VK_PROCESSKEY),
            format!("{lines:?}"),
        );
        c.check("ime-mode-kept", host_got(&log, n, VK_W), "");
        if !host_got(&log, n, VK_W) {
            ensure_english(&log);
        }

        // 5. Alt 菜单抑制：对照组单独按 Alt 应进入菜单模式；快速 Alt+Tab 50 次都不进入。
        keys(&[(VK_ALT, true), (VK_ALT, false)]);
        let control = harness::wait_until(Duration::from_millis(500), || in_menu_mode(a));
        keys(&[(0x1B, true), (0x1B, false)]);
        std::thread::sleep(Duration::from_millis(200));
        c.check(
            "menu-mode-control",
            control && !in_menu_mode(a),
            format!("control={control}"),
        );
        let mut menu = 0;
        let mut opened = 0;
        for _ in 0..50 {
            let from = harness::mark();
            keys(&[
                (VK_ALT, true),
                (VK_TAB, true),
                (VK_TAB, false),
                (VK_ALT, false),
            ]);
            std::thread::sleep(Duration::from_millis(100));
            menu += usize::from(in_menu_mode(a));
            opened += usize::from(
                session_events(from)
                    .iter()
                    .any(|t| t.starts_with("SwitcherOpen")),
            );
            if in_menu_mode(a) {
                keys(&[(0x1B, true), (0x1B, false)]);
            }
            end();
        }
        c.check(
            "no-menu-mode",
            menu == 0 && opened == 50,
            format!("menu={menu}/50 opened={opened}/50"),
        );

        // 6. 全屏例外：测试组合改为 Ctrl+F12；宿主原地进出无边框全屏。
        let regs = set_triggers(vec![spec("ctrl+f12", false), spec("ctrl+shift+f12", true)]);
        c.check(
            "register-ctrl-f12",
            regs.iter().all(Result::is_ok),
            format!("{regs:?}"),
        );
        let fullscreen = vec![Exception {
            app: "tabtile-itest.exe".into(),
            hide: false,
            no_intercept: NoIntercept::Fullscreen,
        }];
        on_main(move |ctl| ctl.set_switcher_policy(&policy(fullscreen)));
        let probe = |label: &str, c: &mut Cases, want_intercept: bool| {
            let n = host_keys(&log).len();
            let from = harness::mark();
            ctrl_f12();
            settle();
            let opened = session_events(from)
                .iter()
                .any(|t| t.starts_with("SwitcherOpen"));
            let reached = host_got(&log, n, VK_F12);
            c.check(
                label,
                opened == want_intercept && reached != want_intercept,
                format!("opened={opened} reached={reached}"),
            );
            end();
        };
        probe("fullscreen-exception-windowed", &mut c, true);
        keys(&[(VK_F11, true), (VK_F11, false)]);
        std::thread::sleep(Duration::from_millis(500));
        probe("fullscreen-exception-fullscreen", &mut c, false);
        keys(&[(VK_F11, true), (VK_F11, false)]);
        std::thread::sleep(Duration::from_millis(500));
        probe("fullscreen-exception-restored", &mut c, true);

        // 7. 切入前台例外后立即按键：本程序的副本作为非例外窗口 X（例外按 exe 文件名匹配，副本不命中）。
        let frontmost = vec![Exception {
            app: "tabtile-itest.exe".into(),
            hide: false,
            no_intercept: NoIntercept::Frontmost,
        }];
        on_main(move |ctl| ctl.set_switcher_policy(&policy(frontmost)));
        let other = std::env::temp_dir().join("tabtile-itest-other.exe");
        let x = std::env::current_exe()
            .ok()
            .and_then(|exe| std::fs::copy(exe, &other).ok())
            .and_then(|_| {
                std::process::Command::new(&other)
                    .args(["host", "--title", "tabtile-keys-X"])
                    .spawn()
                    .ok()
            })
            .and_then(|child| {
                CHILDREN
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(child);
                crate::win::wait_window("tabtile-keys-X")
            })
            .map(|w| HWND(tabtile_platform::raw_handle(&w) as *mut _));
        let Some(x) = x else {
            c.check("launch-other", false, other.display().to_string());
            kill_all();
            return false;
        };
        // SAFETY: 把 X 移到宿主右侧，两者不重叠，点击才能落在目标上。
        let _ = unsafe { SetWindowPos(x, None, 840, 150, 0, 0, SWP_NOSIZE | SWP_NOZORDER) };
        std::thread::sleep(Duration::from_millis(300));
        let (mut host_ok, mut x_ok) = (0, 0);
        let mut failures = Vec::new();
        for round in 0..20 {
            let n = host_keys(&log).len();
            let from = harness::mark();
            click(a);
            ctrl_f12();
            settle();
            let opened = session_events(from)
                .iter()
                .any(|t| t.starts_with("SwitcherOpen"));
            if !opened && host_got(&log, n, VK_F12) {
                host_ok += 1;
            } else {
                failures.push(format!("{round}:A opened={opened}"));
            }
            end();
            let from = harness::mark();
            click(x);
            ctrl_f12();
            settle();
            if session_events(from)
                .iter()
                .any(|t| t.starts_with("SwitcherOpen"))
            {
                x_ok += 1;
            } else {
                failures.push(format!("{round}:X"));
            }
            end();
        }
        c.check(
            "frontmost-immediate",
            host_ok == 20 && x_ok == 20,
            format!("A={host_ok}/20 X={x_ok}/20 {failures:?}"),
        );

        // 8. 回调耗时：上限 100ms，大于前台为空时的最长等待（50ms）并留余量，比 LowLevelHooksTimeout 的上限（1000ms）低一个数量级。
        // 实测切换窗口期间投递消息会等待数毫秒，所以不以 1ms 为判据。
        let max_us = tabtile_platform::hook_callback_max_us();
        out!("diag: hook_callback_max_us={max_us}");
        c.check(
            "callback-under-100ms",
            max_us < 100_000,
            format!("{max_us}us"),
        );
        kill_all();
        let _ = std::fs::remove_file(&other);
        out!("switcher-keys: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// F15：健康检查的对照键（应用不处理它）。
const VK_F15: u16 = 0x7E;

/// 等待计数达到 `want`：连续 10 秒没有增长即放弃（主机侧按键较慢，只限制停顿时间）。返回最后读到的值。
fn wait_count(want: u32, read: impl Fn() -> u32) -> u32 {
    let mut last = read();
    let mut since = Instant::now();
    while last < want && since.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
        let now = read();
        if now != last {
            last = now;
            since = Instant::now();
        }
    }
    last
}

/// 主线程上的健康检查计数。
fn health() -> tabtile_platform::HookHealth {
    on_main(|_| tabtile_platform::hook_health())
}

/// 某键来自注入（false）或设备（true）的 `WM_INPUT` 数。
fn raw_count(vk: u16, device: bool) -> u32 {
    health().raw_inputs.get(&(vk, device)).copied().unwrap_or(0)
}

/// 自日志起点 `from` 起是否有包含全部片段的一条平台日志。
fn logged(from: usize, parts: &[&str]) -> Option<String> {
    crate::logged_since(from)
        .into_iter()
        .find(|l| parts.iter().all(|p| l.contains(p)))
}

/// 通知主机侧驱动脚本发送第 `n` 阶段的按键。
fn phase(n: u32) {
    out!("hook-health: phase={n} ready");
}

/// `hook-health --mode event|probe` 子命令（Windows，debug 构建）：键盘钩子健康检查的正常对照、静默移除后的发现与恢复。
/// 由主机侧脚本驱动：日志出现 `hook-health: phase=<n> ready` 时主机侧经虚拟键盘发送该阶段的按键。
pub fn hook_health(args: &[String]) -> bool {
    let mode = args
        .iter()
        .position(|a| a == "--mode")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_default();
    harness::run(move || {
        let mut c = Cases::new();
        if mode != "event" {
            c.check("mode", false, format!("{mode}：只实现了事件驱动模式"));
            return false;
        }
        if !cfg!(debug_assertions) {
            c.check("debug-build", false, "需要 debug 构建");
            return false;
        }
        run_hook_health(&mut c);
        kill_all();
        let h = health();
        out!(
            "hook-health: {} mode=event matched={} rechecked={} suspects={} false_suspects={} inconclusive={} reinstalls={} callback_max_us={}",
            if c.passed() { "ok" } else { "fail" },
            h.matched,
            h.rechecked,
            h.suspects,
            h.false_suspects,
            h.inconclusive,
            tabtile_platform::hook_reinstall_count(),
            tabtile_platform::hook_callback_max_us()
        );
        c.passed()
    })
}

/// `hook-health --mode event` 的各阶段。
#[cfg(debug_assertions)]
fn run_hook_health(c: &mut Cases) {
    use tabtile_core::switcher::TriggerSpec;
    let log = std::env::temp_dir().join("tabtile-hh-host.log");
    let log_arg = log.to_string_lossy().into_owned();
    let Some((a, _)) = launch("tabtile-hh-A", &["--log-keys", &log_arg]) else {
        c.check("launch", false, "");
        return;
    };
    c.check("front", front(a), "");
    let spec = |s: &str, reverse| TriggerSpec {
        set: 0,
        shortcut: s.parse().unwrap(),
        reverse,
    };
    let triggers = vec![spec("alt+tab", false), spec("alt+shift+tab", true)];
    on_main(|ctl| {
        ctl.set_switcher_policy(&tabtile_platform::SwitcherPolicy {
            enabled: true,
            exceptions: Vec::new(),
        })
    });
    let regs = on_main(move |ctl| ctl.set_switcher_hotkeys(&triggers));
    c.check(
        "register",
        regs.iter().all(Result::is_ok),
        format!("{regs:?}"),
    );
    let end = || on_main(|ctl| ctl.end_session());
    let event_within = |from: usize, pat: &str, secs: u64| {
        harness::wait_event(from, pat, Duration::from_secs(secs)).is_some()
    };

    // 1. 正常对照：测试进程内一次 SendInput 连发 100 对 F15，主机侧虚拟键盘 100 对（间隔 200ms）。
    let mut seq = Vec::new();
    for _ in 0..100 {
        seq.push((VK_F15, true));
        seq.push((VK_F15, false));
    }
    let inputs: Vec<INPUT> = seq
        .iter()
        .map(|&(vk, down)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    dwFlags: if down {
                        KEYBD_EVENT_FLAGS(0)
                    } else {
                        KEYEVENTF_KEYUP
                    },
                    ..Default::default()
                },
            },
        })
        .collect();
    // SAFETY: 有效的 INPUT 数组。
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    let injected = wait_count(200, || raw_count(VK_F15, false));
    phase(1);
    let device = wait_count(200, || raw_count(VK_F15, true));
    std::thread::sleep(Duration::from_millis(500));
    let h = health();
    out!(
        "diag: phase1 sent={sent} injected={injected} device={device} matched={} rechecked={} suspects={} false_suspects={} inconclusive={} callback_max_us={} raw={:?} hook_seen={:?}",
        h.matched,
        h.rechecked,
        h.suspects,
        h.false_suspects,
        h.inconclusive,
        tabtile_platform::hook_callback_max_us(),
        h.raw_inputs,
        h.hook_seen
    );
    c.check(
        "control-counts",
        injected == 200 && device == 200,
        format!("injected={injected} device={device}"),
    );
    c.check(
        "control-no-reinstall",
        tabtile_platform::hook_reinstall_count() == 0,
        tabtile_platform::hook_reinstall_count(),
    );
    c.check(
        "control-false-suspects",
        h.false_suspects <= 4,
        h.false_suspects,
    );

    // 2. 吞键之后失效的第一键：会话中 5 次 Tab 被吞，结束会话后让钩子在 F15 按下后自行卸载，F15 抬起应被发现。
    let from = harness::mark();
    phase(2);
    let opened = event_within(from, "SwitcherOpen", 10);
    let released = event_within(from, "HoldReleased", 10);
    end();
    c.check(
        "session-before-drop",
        opened && released,
        format!("opened={opened} released={released}"),
    );
    let check_drop =
        |c: &mut Cases, label: &str, reinstalls: u32, device: bool, send: &dyn Fn()| {
            let lm = crate::log_mark();
            tabtile_platform::debug_drop_hook_after(VK_F15, true, 1);
            send();
            let dropped = harness::wait_until(Duration::from_secs(11), || {
                logged(lm, &["hook: dropped for test", "vk=126", "down=true"]).is_some()
            });
            let reinstalled = harness::wait_until(Duration::from_secs(1), || {
                tabtile_platform::hook_reinstall_count() == reinstalls
            });
            // 重装计数在钩子线程上先变，失效日志随后在主线程写出。
            let mut fail_log = String::new();
            harness::wait_until(Duration::from_secs(1), || {
                fail_log = logged(lm, &["键盘钩子失效"]).unwrap_or_default();
                !fail_log.is_empty()
            });
            let source_ok = fail_log.contains("source=0x0 ") != device;
            c.check(
                label,
                dropped
                    && reinstalled
                    && fail_log.contains("vk=126 down=false")
                    && fail_log.contains("reinstall=ok")
                    && source_ok,
                format!("dropped={dropped} reinstalled={reinstalled} log={fail_log}"),
            );
        };
    check_drop(c, "drop-after-swallowed-injected", 1, false, &|| {
        keys(&[(VK_F15, true), (VK_F15, false)]);
    });
    check_drop(c, "drop-after-swallowed-device", 2, true, &|| phase(3));

    // 3. 恢复：重装后的钩子能打开会话。
    let from = harness::mark();
    phase(4);
    c.check("recovered-open", event_within(from, "SwitcherOpen", 10), "");
    std::thread::sleep(Duration::from_millis(300));
    end();

    // 4. 会话中失效：会话保持，钩子在 W 按下（被吞）后卸载，W 抬起时被发现并收到 SessionAborted。
    let from = harness::mark();
    phase(5);
    let opened = event_within(from, "SwitcherOpen", 10);
    std::thread::sleep(Duration::from_millis(500));
    let lm = crate::log_mark();
    tabtile_platform::debug_drop_hook_after(VK_W, true, 1);
    let from = harness::mark();
    phase(6);
    let dropped = harness::wait_until(Duration::from_secs(10), || {
        logged(lm, &["hook: dropped for test", "vk=87", "down=true"]).is_some()
    });
    let aborted = event_within(from, "SessionAborted", 2);
    c.check(
        "drop-in-session",
        opened && dropped && aborted && tabtile_platform::hook_reinstall_count() == 3,
        format!(
            "opened={opened} dropped={dropped} aborted={aborted} reinstalls={}",
            tabtile_platform::hook_reinstall_count()
        ),
    );
    let n = host_keys(&log).len();
    phase(7);
    let reached = harness::wait_until(Duration::from_secs(10), || {
        host_got(&log, n, VK_W) || host_got(&log, n, VK_PROCESSKEY)
    });
    c.check("not-swallowed-after-abort", reached, "");
    let from = harness::mark();
    phase(8);
    c.check(
        "reopen-after-abort",
        event_within(from, "SwitcherOpen", 10),
        "",
    );
    std::thread::sleep(Duration::from_millis(300));
    end();
}

#[cfg(not(debug_assertions))]
fn run_hook_health(_c: &mut Cases) {}

/// 浮层测试用的示例模型：9 个图标格（3 个角标、1 个淡显、2 个无位图），标题含 emoji。
fn sample_model(
    display: &tabtile_platform::Display,
) -> (
    tabtile_platform::OverlayModel,
    Vec<Option<std::sync::Arc<tabtile_platform::Bitmap>>>,
) {
    use std::sync::Arc;
    use tabtile_core::switcher::{Tile, hint_text};
    let names = [
        "Edge",
        "记事本",
        "终端",
        "资源管理器",
        "邮件",
        "日历",
        "画图",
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
        hint: Some(hint_text(true, tabtile_core::i18n::Lang::Zh)),
        prompt: None,
        screen: display.frame,
        scale: display.scale,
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

/// 本进程的私有字节数（`PrivateUsage`）。
fn private_bytes() -> usize {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
    // SAFETY: 输出结构体有效，大小如实传入。
    let _ = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut pmc).cast::<PROCESS_MEMORY_COUNTERS>(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    };
    pmc.PrivateUsage
}

/// 截取屏幕上一块区域（含分层窗口），返回按行排列的 BGRA 像素。
pub(crate) fn capture(r: tabtile_platform::Rect) -> Vec<[u8; 4]> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
        SRCCOPY, SelectObject,
    };
    let mut px = vec![[0u8; 4]; (r.w.max(0) * r.h.max(0)) as usize];
    // SAFETY: 屏幕 DC 与内存 DC、位图用完释放；GetDIBits 的缓冲区按区域大小分配。
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, r.w, r.h);
        let old = SelectObject(mem, bmp.into());
        let _ = BitBlt(
            mem,
            0,
            0,
            r.w,
            r.h,
            Some(screen),
            r.x,
            r.y,
            SRCCOPY | CAPTUREBLT,
        );
        SelectObject(mem, old);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: r.w,
                biHeight: -r.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        GetDIBits(
            mem,
            bmp,
            0,
            r.h as u32,
            Some(px.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
    px
}

/// 把光标移到 (x, y)（先偏一像素再移回，确保产生鼠标移动消息）。
pub(crate) fn cursor_to(x: i32, y: i32) {
    use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;
    // SAFETY: 移动光标；本进程为 Per-Monitor V2，坐标为物理像素。
    unsafe {
        let _ = SetCursorPos(x - 1, y);
        let _ = SetCursorPos(x, y);
    }
}

/// 用绝对坐标注入一次鼠标输入，`buttons` 为另带的按键标志（为空时只移动）。
/// `SetCursorPos` 不经过低级鼠标钩子，鼠标拖动用例必须用 `SendInput` 让钩子看到按下、移动与松开。
fn mouse_input(
    x: i32,
    y: i32,
    buttons: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
) {
    send_mouse(x, y, buttons);
    std::thread::sleep(std::time::Duration::from_millis(30));
}

/// 立即注入一次无按键的鼠标移动到 (x, y)，不等待（高频移动的资源测量用）。
pub(crate) fn mouse_move_now(x: i32, y: i32) {
    send_mouse(
        x,
        y,
        windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS(0),
    );
}

/// 用绝对坐标注入一次鼠标输入（`SendInput`），`buttons` 为另带的按键标志。
fn send_mouse(
    x: i32,
    y: i32,
    buttons: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    // SAFETY: 只读查询虚拟桌面范围。
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    // 绝对坐标按虚拟桌面归一到 0..=65535。
    let norm = |v: i32, origin: i32, len: i32| {
        ((i64::from(v - origin) * 65535 + i64::from(len - 1) / 2) / i64::from((len - 1).max(1)))
            as i32
    };
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: norm(x, vx, vw),
                dy: norm(y, vy, vh),
                dwFlags: MOUSEEVENTF_MOVE
                    | MOUSEEVENTF_ABSOLUTE
                    | MOUSEEVENTF_VIRTUALDESK
                    | buttons,
                ..Default::default()
            },
        },
    };
    // SAFETY: 有效的 INPUT 数组。
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
}

/// 在 (x, y) 按下（`down`）或松开左键；修饰键由 `record::hold` 事先按住，这里不另加。
pub(crate) fn mouse_button(x: i32, y: i32, down: bool, _mods: &[crate::record::Mod]) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP};
    mouse_input(
        x,
        y,
        if down {
            MOUSEEVENTF_LEFTDOWN
        } else {
            MOUSEEVENTF_LEFTUP
        },
    );
}

/// 左键按住时把光标移到 (x, y)：Windows 的移动事件不区分是否按着键，与 `mouse_hover` 相同。
pub(crate) fn mouse_drag(x: i32, y: i32, mods: &[crate::record::Mod]) {
    mouse_hover(x, y, mods);
}

/// 不按鼠标键把光标移到 (x, y)；修饰键由 `record::hold` 事先按住，这里不另加。
pub(crate) fn mouse_hover(x: i32, y: i32, _mods: &[crate::record::Mod]) {
    mouse_input(
        x,
        y,
        windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS(0),
    );
}

/// 在 (x, y) 处注入一次左键单击。
pub(crate) fn click_at(x: i32, y: i32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
    };
    cursor_to(x, y);
    let button = |flags: MOUSE_EVENT_FLAGS| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    // SAFETY: 有效的 INPUT 数组。
    unsafe {
        SendInput(
            &[button(MOUSEEVENTF_LEFTDOWN), button(MOUSEEVENTF_LEFTUP)],
            size_of::<INPUT>() as i32,
        )
    };
}

/// `overlay-smoke` 子命令（Windows）：冷热显示耗时、前台不变、彩色 emoji、面板内外鼠标事件、隐藏后监听移除与内存回落。
pub fn overlay_smoke() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    harness::run(|| {
        let mut c = Cases::new();
        let Some((host, _)) = launch("tabtile-ovl-H", &[]) else {
            c.check("launch", false, "");
            return false;
        };
        c.check("front", front(host), "");
        let displays = on_main(|_| tabtile_platform::displays());
        let Some(display) = displays
            .iter()
            .find(|d| d.frame.x == 0 && d.frame.y == 0)
            .or(displays.first())
            .cloned()
        else {
            c.check("displays", false, "没有显示器");
            kill_all();
            return false;
        };
        let (model, icons) = sample_model(&display);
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
        let hide = || on_main(|ctl| ctl.hide_overlay());
        let fg = || unsafe { GetForegroundWindow() }.0 as usize;
        // 与常驻程序相同：显示浮层之前已设置切换快捷键（键盘钩子线程已在运行）。
        let regs = on_main(|ctl| {
            ctl.set_switcher_hotkeys(&[tabtile_core::switcher::TriggerSpec {
                set: 0,
                shortcut: "alt+tab".parse().unwrap(),
                reverse: false,
            }])
        });
        c.check(
            "register",
            regs.iter().all(Result::is_ok),
            format!("{regs:?}"),
        );
        std::thread::sleep(Duration::from_millis(200));
        let mem_before = private_bytes();

        // 1. 冷、热两次显示；3. 前台不变。
        let fg_before = fg();
        let cold = show();
        hide();
        // 第一轮显示会按实际字号与字形建立文字缓存（一次性，不随显示次数增长），以第一轮隐藏后的内存为基准。
        std::thread::sleep(Duration::from_millis(200));
        let mem_hidden = private_bytes();
        out!(
            "diag: 首次显示的一次性增长 {}KB",
            (mem_hidden as i64 - mem_before as i64) / 1024
        );
        let warm = show();
        std::thread::sleep(Duration::from_millis(300));
        c.check(
            "show-latency",
            cold < 100 && warm < 100,
            format!("cold={cold}ms warm={warm}ms"),
        );
        let fg_after = fg();
        c.check(
            "foreground-kept",
            fg_before == host.0 as usize && fg_after == fg_before,
            format!("{fg_before:#x}→{fg_after:#x}"),
        );

        // 4. 从面板顶部到第一行图标格上沿截取标题带。两侧按面板的 28 逻辑像素圆角内缩，
        // 避免把透明圆角后方的桌面颜色计入 emoji 的高饱和像素。
        let panel = on_main(|_| tabtile_platform::overlay_frame());
        let first = on_main(|_| tabtile_platform::overlay_tile_frame(0));
        match (panel, first) {
            (Some(p), Some(t)) => {
                let corner_inset = (28.0 * display.scale).ceil() as i32;
                let text = tabtile_platform::Rect {
                    x: p.x + corner_inset,
                    y: p.y,
                    w: p.w - 2 * corner_inset,
                    h: t.y - p.y,
                };
                let colored = capture(text)
                    .iter()
                    .filter(|px| {
                        let (b, g, r) = (px[0] as i32, px[1] as i32, px[2] as i32);
                        r.max(g).max(b) - r.min(g).min(b) > 100
                    })
                    .count();
                c.check(
                    "emoji-color",
                    colored >= 20,
                    format!("colored_px={colored} panel={p:?}"),
                );
            }
            _ => c.check(
                "emoji-color",
                false,
                format!("panel={panel:?} first={first:?}"),
            ),
        }

        // 1b. 光标静止在某格上时显示浮层：系统补发的“鼠标移动”不算移动、不改选中；真正挪动后才算。
        match on_main(|_| tabtile_platform::overlay_tile_frame(2)) {
            Some(t) => {
                let (x, y) = (t.x + t.w / 2, t.y + t.h / 2);
                hide();
                cursor_to(x, y);
                std::thread::sleep(Duration::from_millis(200));
                let from = harness::mark();
                show();
                let quiet =
                    harness::wait_event(from, "Overlay(", Duration::from_millis(400)).is_none();
                cursor_to(x + 2, y);
                let hover =
                    harness::wait_event(from, "Overlay(Hover(2))", Duration::from_millis(500))
                        .is_some();
                c.check(
                    "static-cursor-no-hover",
                    quiet && hover,
                    format!("quiet={quiet} hover_after_move={hover}"),
                );
                hide();
                show();
            }
            None => c.check("static-cursor-no-hover", false, "取不到第 3 格的位置"),
        }

        // 2. 面板内移动、悬停、点击第 3 格；面板外点击；隐藏后再点击不再收到。
        match on_main(|_| tabtile_platform::overlay_tile_frame(2)) {
            Some(t) => {
                let (x, y) = (t.x + t.w / 2, t.y + t.h / 2);
                let from = harness::mark();
                cursor_to(x, y);
                let moved = harness::wait_event(from, "Overlay(Moved)", Duration::from_millis(500))
                    .is_some();
                let hover =
                    harness::wait_event(from, "Overlay(Hover(2))", Duration::from_millis(500))
                        .is_some();
                click_at(x, y);
                let click =
                    harness::wait_event(from, "Overlay(Click(2))", Duration::from_millis(500))
                        .is_some();
                c.check(
                    "panel-mouse",
                    moved && hover && click,
                    format!("moved={moved} hover={hover} click={click}"),
                );
            }
            None => c.check("panel-mouse", false, "取不到第 3 格的位置"),
        }
        let from = harness::mark();
        click_at(
            display.frame.x + 40,
            display.frame.y + display.frame.h - 200,
        );
        let outside =
            harness::wait_event(from, "Overlay(ClickOutside)", Duration::from_millis(500))
                .is_some();
        c.check("click-outside", outside, "");
        hide();
        let from = harness::mark();
        click_at(
            display.frame.x + 40,
            display.frame.y + display.frame.h - 220,
        );
        let quiet = harness::wait_event(from, "Overlay(", Duration::from_millis(500)).is_none();
        let gone = on_main(|_| tabtile_platform::overlay_frame()).is_none();
        c.check(
            "listener-removed",
            quiet && gone,
            format!("quiet={quiet} gone={gone}"),
        );

        // 5. 第二轮显示并隐藏后，私有字节比显示前（第一轮隐藏后）多不超过 1MB：隐藏释放了 DIB、DC 与绘制目标。
        std::thread::sleep(Duration::from_millis(300));
        let delta = private_bytes() as i64 - mem_hidden as i64;
        c.check(
            "memory-after-hide",
            delta <= 1 << 20,
            format!("delta={}KB", delta / 1024),
        );
        // 5b. 应用图标样式的格子位置，以及只有 Q 提示时面板增高后的命中范围。
        icons_frame_cases(&mut c, &model, &icons);

        // 6. 截图：显示浮层 3 秒，由外部截图工具截取（测试须经计划任务启动，窗口才在用户桌面上）。
        show();
        out!("overlay: capture");
        std::thread::sleep(Duration::from_secs(3));
        hide();
        // 7. 标题列表样式：行位置、点击与静止光标、滚轮转为行滚动、面板外与图标样式的滚轮放行。
        list_cases(&mut c, &display);
        kill_all();
        // 8. 缩略图样式：DWM 实时缩略图的颜色、预览类型、注销、滚动与部分失败。
        thumb_cases(&mut c, &display);
        kill_all();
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
/// - `icons-frame-bare`、`icons-frame-prompt`：按 core 的行位置与面板高（乘缩放）核对面板高与第 3 格相对面板的位置
///   （格子含下方的名字位），相差不超过 1 像素。无底部行、只有 Q 提示两种情况各核对一次；后一种面板增高一行，
///   再核对点击该格得到对应的点击事件。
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
    let s = base.scale;
    let cases = [
        ("icons-frame-bare", None, false),
        ("icons-frame-prompt", Some("再按 Q 退出「记事本」"), true),
    ];
    for (name, prompt, footer) in cases {
        let mut m = base.clone();
        m.hint = None;
        m.prompt = prompt.map(str::to_owned);
        show_model(&m, icons);
        let panel = on_main(|_| tabtile_platform::overlay_frame());
        let got = on_main(|_| tabtile_platform::overlay_tile_frame(2));
        let near = match (panel, got) {
            (Some(p), Some(g)) => {
                (f64::from(p.h) - (icons_height(1, footer) * s).ceil()).abs() <= 1.0
                    && (f64::from(g.y - p.y) - icons_row_y(0) * s).abs() <= 1.0
                    && (f64::from(g.w) - TILE * s).abs() <= 1.0
                    && (f64::from(g.h) - (TILE + NAME_H) * s).abs() <= 1.0
            }
            _ => false,
        };
        let click = match got {
            Some(t) if footer => {
                let from = harness::mark();
                click_at(t.x + t.w / 2, t.y + (TILE * s) as i32 / 2);
                harness::wait_event(from, "Overlay(Click(2))", Duration::from_millis(500)).is_some()
            }
            _ => true,
        };
        c.check(
            name,
            near && click,
            format!("panel={panel:?} tile2={got:?} scale={s} click={click}"),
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
            let x = t.x + t.w / 2;
            let name_y = t.y + ((TILE + NAME_H / 2.0) * s) as i32;
            let from = harness::mark();
            click_at(x, name_y);
            let click = harness::wait_event(from, "Overlay(Click(4))", Duration::from_millis(500))
                .is_some();
            let from = harness::mark();
            click_at(x, t.y + ((TILE + NAME_H + 3.0) * s) as i32);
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

    // icons-footer-toggle：3 列 9 项、选中第 4 格（第 2 行）、关闭按键提示。先带 Q 提示显示，记下第 4 格
    // 顶边内 2 点处的屏幕坐标；再按提示消失后的模型重画（悬停清除或超时都是这一步），核对格子位置不变并原地点击。
    let mut m = base.clone();
    m.columns = 3;
    m.hint = None;
    m.selected = 4;
    m.prompt = Some("再按 Q 退出「邮件」".into());
    show_model(&m, icons);
    let with = on_main(|_| tabtile_platform::overlay_tile_frame(4));
    if let Some(t) = with {
        let (x, y) = (t.x + t.w / 2, t.y + (2.0 * s) as i32);
        cursor_to(x, y);
        m.prompt = None;
        show_model(&m, icons);
        let without = on_main(|_| tabtile_platform::overlay_tile_frame(4));
        let from = harness::mark();
        click_at(x, y);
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

    // icons-paging：3 列 9 项排 3 行，屏高 600（逻辑单位）只放得下 2 行（2 行面板高 476，3 行 672）。
    // 选中首行时显示第 0、1 行；选中末行时翻到下一页，只有第 2 行、画在页内第一行的位置；
    // 两页的面板大小相同，不超出屏幕。
    let mut m = base.clone();
    m.columns = 3;
    m.hint = None;
    m.screen.h = (600.0 * s) as i32;
    let mut ok = true;
    let mut detail = Vec::new();
    for (selected, first) in [(1usize, 0usize), (8, 2)] {
        m.selected = selected;
        show_model(&m, icons);
        let panel = on_main(|_| tabtile_platform::overlay_frame());
        ok &= panel.is_some_and(|p| {
            p.y >= m.screen.y && (f64::from(p.h) - (icons_height(2, false) * s).ceil()).abs() <= 1.0
        });
        for i in [0usize, 4, 8] {
            let (col, row) = (i % 3, i / 3);
            let got = on_main(move |_| tabtile_platform::overlay_tile_frame(i));
            let want = (first..first + 2).contains(&row).then(|| {
                (
                    (PADDING + col as f64 * (TILE + GAP)) * s,
                    icons_row_y(row - first) * s,
                )
            });
            let same = match (panel, got, want) {
                (Some(p), Some(g), Some((wx, wy))) => {
                    (f64::from(g.x - p.x) - wx).abs() <= 1.0
                        && (f64::from(g.y - p.y) - wy).abs() <= 1.0
                }
                (_, None, None) => true,
                _ => false,
            };
            ok &= same;
            detail.push(format!(
                "sel={selected} panel={panel:?} tile{i}={got:?} want={want:?}"
            ));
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
    display: &tabtile_platform::Display,
    n: usize,
) -> (
    tabtile_platform::OverlayModel,
    Vec<Option<std::sync::Arc<tabtile_platform::Bitmap>>>,
) {
    use tabtile_core::switcher::{DEFAULT_ASPECT, Style, Tile, list_layout};
    let (mut model, sample_icons) = sample_model(display);
    let badges = [Some("其他桌面"), Some("最小化"), None, Some("全屏"), None];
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

/// 在光标处注入一次滚轮：`delta` 为增量（`WHEEL_DELTA` = 120，朝用户转动为负）。
pub(crate) fn wheel(delta: i32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT};
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: delta as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                ..Default::default()
            },
        },
    };
    // SAFETY: 有效的 INPUT 数组。
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    std::thread::sleep(Duration::from_millis(80));
}

/// 系统的“悬停时滚动非活动窗口”设置（`HKCU\Control Panel\Desktop\MouseWheelRouting`）；读不到为 None。
fn wheel_routing() -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: 输出缓冲区为 u32，大小如实传入。
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Desktop"),
            w!("MouseWheelRouting"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    err.is_ok().then_some(value)
}

/// 自 `from` 起的 Scroll 事件（按到达顺序）。
fn scrolls(from: usize) -> Vec<String> {
    harness::events_since(from)
        .into_iter()
        .filter(|e| e.contains("Overlay(Scroll("))
        .collect()
}

/// `overlay-smoke` 的标题列表用例：`list-render`、`list-click`、`list-scroll`、`wheel-passthrough`。
fn list_cases(c: &mut Cases, display: &tabtile_platform::Display) {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOZORDER, SetWindowPos};
    let s = display.scale;
    // list-render：12 行，显示耗时与第 0 行位置（与 core 排布乘缩放后相差不超过 1 像素）。
    let (model, icons) = list_model(display, 12);
    let ms = show_model(&model, &icons);
    let panel = on_main(|_| tabtile_platform::overlay_frame());
    let want = model
        .layout
        .as_ref()
        .and_then(|l| l.items[0].clone())
        .map(|b| b.frame);
    let got = on_main(|_| tabtile_platform::overlay_tile_frame(0));
    let near = match (panel, got, want) {
        (Some(p), Some(g), Some(w)) => {
            let d = |a: i32, b: f64| (f64::from(a) - b).abs() <= 1.0;
            d(g.x - p.x, w.x * s) && d(g.y - p.y, w.y * s) && d(g.w, w.w * s) && d(g.h, w.h * s)
        }
        _ => false,
    };
    c.check(
        "list-render",
        ms < 100 && near,
        format!("show={ms}ms panel={panel:?} tile0={got:?} layout={want:?} scale={s}"),
    );
    out!("overlay: capture-list");
    std::thread::sleep(Duration::from_secs(3));
    // list-click：静止光标下显示不触发悬停；挪动后点击第 2 行收到 Click(2)。
    match on_main(|_| tabtile_platform::overlay_tile_frame(2)) {
        Some(t) => {
            let (x, y) = (t.x + t.w / 2, t.y + t.h / 2);
            on_main(|ctl| ctl.hide_overlay());
            cursor_to(x, y);
            std::thread::sleep(Duration::from_millis(200));
            let from = harness::mark();
            show_model(&model, &icons);
            let quiet = harness::wait_event(from, "Overlay(", Duration::from_millis(400)).is_none();
            click_at(x + 2, y);
            let click = harness::wait_event(from, "Overlay(Click(2))", Duration::from_millis(500))
                .is_some();
            c.check(
                "list-click",
                quiet && click,
                format!(
                    "quiet={quiet} click={click} events={:?}",
                    harness::events_since(from)
                ),
            );
        }
        None => c.check("list-click", false, "取不到第 2 行的位置"),
    }
    on_main(|ctl| ctl.hide_overlay());

    // 带滚轮记录的宿主，放到屏幕左上角（面板居中，不会盖住它），并置于前台。
    let log = std::env::temp_dir().join("tabtile-ovl-wheel.log");
    let Some((host, _)) = launch("tabtile-ovl-W", &["--log-wheel", &log.to_string_lossy()]) else {
        c.check("list-scroll", false, "宿主没有启动");
        return;
    };
    // SAFETY: 移动测试宿主窗口。
    let _ = unsafe {
        SetWindowPos(
            host,
            None,
            display.frame.x + 10,
            display.frame.y + 10,
            (300.0 * s) as i32,
            (200.0 * s) as i32,
            SWP_NOZORDER,
        )
    };
    std::thread::sleep(Duration::from_millis(300));
    front(host);
    let host_wheels = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("wheel "))
            .count()
    };

    // list-scroll：光标在面板上沿内边距处；3 次 −120、两次 −60、一次 +120。
    let (model, icons) = list_model(display, 40);
    show_model(&model, &icons);
    let Some(p) = on_main(|_| tabtile_platform::overlay_frame()) else {
        c.check("list-scroll", false, "浮层没有显示");
        return;
    };
    cursor_to(p.x + p.w / 2, p.y + (10.0 * s) as i32);
    std::thread::sleep(Duration::from_millis(300));
    let (from, swallowed, got) = (
        harness::mark(),
        tabtile_platform::wheel_swallowed_count(),
        host_wheels(),
    );
    for _ in 0..3 {
        wheel(-120);
    }
    std::thread::sleep(Duration::from_millis(200));
    let three = scrolls(from);
    let eaten = tabtile_platform::wheel_swallowed_count() - swallowed;
    let mid = harness::mark();
    wheel(-60);
    wheel(-60);
    std::thread::sleep(Duration::from_millis(200));
    let half = scrolls(mid);
    let mid = harness::mark();
    wheel(120);
    std::thread::sleep(Duration::from_millis(200));
    let up = scrolls(mid);
    let leaked = host_wheels() - got;
    c.check(
        "list-scroll",
        three == ["Overlay(Scroll(1))"; 3]
            && eaten == 3
            && half == ["Overlay(Scroll(1))"]
            && up == ["Overlay(Scroll(-1))"]
            && leaked == 0,
        format!("three={three:?} eaten={eaten} half={half:?} up={up:?} host_got={leaked}"),
    );

    // wheel-passthrough：列表样式下面板外（宿主窗口上）的滚轮放行；应用图标样式下面板内的滚轮放行。
    let routing = wheel_routing();
    let mut r = windows::Win32::Foundation::RECT::default();
    // SAFETY: 只读查询宿主窗口矩形。
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(host, &mut r) };
    cursor_to(
        r.left + (r.right - r.left) / 2,
        r.top + (r.bottom - r.top) / 2,
    );
    std::thread::sleep(Duration::from_millis(300));
    let (from, swallowed, got) = (
        harness::mark(),
        tabtile_platform::wheel_swallowed_count(),
        host_wheels(),
    );
    wheel(-120);
    std::thread::sleep(Duration::from_millis(300));
    let outside = (
        scrolls(from),
        tabtile_platform::wheel_swallowed_count() - swallowed,
        host_wheels() - got,
    );
    on_main(|ctl| ctl.hide_overlay());
    let (icons_model, sample) = sample_model(display);
    show_model(&icons_model, &sample);
    let ip = on_main(|_| tabtile_platform::overlay_frame());
    if let Some(ip) = ip {
        cursor_to(ip.x + ip.w / 2, ip.y + (10.0 * s) as i32);
    }
    std::thread::sleep(Duration::from_millis(300));
    let (from, swallowed, got) = (
        harness::mark(),
        tabtile_platform::wheel_swallowed_count(),
        host_wheels(),
    );
    wheel(-120);
    std::thread::sleep(Duration::from_millis(300));
    let inside_icons = (
        scrolls(from),
        tabtile_platform::wheel_swallowed_count() - swallowed,
        host_wheels() - got,
    );
    out!(
        "overlay: wheel routing={routing:?} icons-style receiver host_got={}",
        inside_icons.2
    );
    c.check(
        "wheel-passthrough",
        outside.0.is_empty()
            && outside.1 == 0
            && outside.2 == 1
            && ip.is_some()
            && inside_icons.0.is_empty()
            && inside_icons.1 == 0,
        format!(
            "routing={routing:?} outside(scroll,eaten,host)={outside:?} icons_inside(scroll,eaten,host)={inside_icons:?}"
        ),
    );
    on_main(|ctl| ctl.hide_overlay());
}

/// 选择浮层窗口类型用的候选宿主：`layered` 为真时为分层窗口（与现有浮层相同，`UpdateLayeredWindow` 画不透明灰底），
/// 否则为非分层的顶层弹出窗口（窗口类背景为灰色）。位置 `rect` 为物理像素，不激活。必须在主线程调用。
fn gate_window(layered: bool, rect: tabtile_platform::Rect) -> Option<HWND> {
    use windows::Win32::Foundation::{COLORREF, POINT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GRAY_BRUSH,
        GetDC, GetStockObject, HBRUSH, ReleaseDC, SelectObject,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow, ULW_ALPHA,
        UpdateLayeredWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };
    use windows::core::w;
    unsafe extern "system" fn proc_(
        h: HWND,
        m: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        // SAFETY: 全部交给默认处理。
        unsafe { DefWindowProcW(h, m, w, l) }
    }
    // SAFETY: 注册窗口类并创建本线程的窗口；分层窗口用自顶向下的 32 位 DIB 一次性更新，用完释放 DC 与位图。
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let class = w!("TabTileDwmGate");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            hInstance: module.into(),
            lpszClassName: class,
            hbrBackground: HBRUSH(GetStockObject(GRAY_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(
            if layered { ex | WS_EX_LAYERED } else { ex },
            class,
            w!("tabtile-dwm-gate"),
            WS_POPUP,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            None,
            None,
            Some(module.into()),
            None,
        )
        .ok()?;
        if layered {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: rect.w,
                    biHeight: -rect.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let dib = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            // 不透明灰色（预乘后与原色相同）。
            std::slice::from_raw_parts_mut(bits.cast::<u32>(), (rect.w * rect.h) as usize)
                .fill(0xFF80_8080);
            let old = SelectObject(dc, dib.into());
            let screen = GetDC(None);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&POINT {
                    x: rect.x,
                    y: rect.y,
                }),
                Some(&SIZE {
                    cx: rect.w,
                    cy: rect.h,
                }),
                Some(dc),
                Some(&POINT { x: 0, y: 0 }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            ReleaseDC(None, screen);
            SelectObject(dc, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(dc);
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Some(hwnd)
    }
}

/// 在 `dest` 上注册 `src` 的 DWM 缩略图，目标为客户区 `r`（物理像素），可见、不透明；返回句柄。
fn gate_thumb(dest: HWND, src: HWND, r: windows::Win32::Foundation::RECT) -> Result<isize, String> {
    use windows::Win32::Graphics::Dwm::{
        DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
        DwmRegisterThumbnail, DwmUpdateThumbnailProperties,
    };
    // SAFETY: 两个句柄均为有效的顶层窗口；属性结构体按标志填写。
    unsafe {
        let thumb = DwmRegisterThumbnail(dest, src).map_err(|e| format!("register: {e}"))?;
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
            rcDestination: r,
            opacity: 255,
            fVisible: true.into(),
            ..Default::default()
        };
        DwmUpdateThumbnailProperties(thumb, &props).map_err(|e| format!("update: {e}"))?;
        Ok(thumb)
    }
}

/// 颜色 (R, G, B)。
type Rgb = (u8, u8, u8);

/// 屏幕上一点的颜色。
fn pixel(x: i32, y: i32) -> Option<Rgb> {
    capture(tabtile_platform::Rect { x, y, w: 1, h: 1 })
        .first()
        .map(|p| (p[2], p[1], p[0]))
}

/// 颜色是否在期望值 ±8 之内。
fn near_color(got: Option<Rgb>, want: Rgb) -> bool {
    got.is_some_and(|(r, g, b)| {
        (i32::from(r) - i32::from(want.0)).abs() <= 8
            && (i32::from(g) - i32::from(want.1)).abs() <= 8
            && (i32::from(b) - i32::from(want.2)).abs() <= 8
    })
}

/// `dwm-gate` 子命令（选择浮层窗口类型用）：分层浮层与非分层弹出窗口上各挂一个纯色宿主（#2E8B57）的 DWM 缩略图，
/// 截屏取预览框中心色（±8 为可见）；再对其他虚拟桌面上的纯色宿主做同样的取色。只记录结果，由人工判断。
pub fn dwm_gate() -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Dwm::DwmUnregisterThumbnail;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, SWP_NOZORDER, SetWindowPos};
    const GREEN: Rgb = (0x2E, 0x8B, 0x57);
    harness::run(|| {
        let mut c = Cases::new();
        let (Some((orig, _)), Some((src, _))) = (
            launch("tabtile-dg-O", &[]),
            launch("tabtile-dg-S", &["--fill", "2E8B57"]),
        ) else {
            c.check("hosts", false, "宿主没有启动");
            return false;
        };
        // 纯色宿主放在左上角，候选窗口放在它右侧，采样点不与宿主重叠。
        // SAFETY: 移动测试宿主窗口。
        let _ = unsafe { SetWindowPos(src, None, 20, 20, 400, 300, SWP_NOZORDER) };
        front(orig);
        std::thread::sleep(Duration::from_millis(500));
        let rect = tabtile_platform::Rect {
            x: 600,
            y: 200,
            w: 500,
            h: 400,
        };
        let dest = RECT {
            left: 50,
            top: 50,
            right: 450,
            bottom: 350,
        };
        let center = (rect.x + 250, rect.y + 200);
        // 依次测一个候选窗口：挂 `source` 的缩略图后取中心色，再清理。
        let probe =
            |layered: bool, source: HWND| -> (Result<isize, String>, Option<Rgb>, Option<Rgb>) {
                let src_raw = source.0 as usize;
                let made = on_main(move |_| {
                    let w = gate_window(layered, rect)?;
                    Some(w.0 as usize)
                });
                let Some(w) = made else {
                    return (Err("候选窗口没有建出".into()), None, None);
                };
                std::thread::sleep(Duration::from_millis(300));
                let before = pixel(center.0, center.1);
                let thumb =
                    on_main(move |_| gate_thumb(HWND(w as *mut _), HWND(src_raw as *mut _), dest));
                std::thread::sleep(Duration::from_millis(500));
                let after = pixel(center.0, center.1);
                let handle = thumb.as_ref().ok().copied();
                on_main(move |_| {
                    // SAFETY: 注销本测试注册的缩略图并销毁本线程创建的窗口。
                    unsafe {
                        if let Some(t) = handle {
                            let _ = DwmUnregisterThumbnail(t);
                        }
                        let _ = DestroyWindow(HWND(w as *mut _));
                    }
                });
                (thumb, before, after)
            };
        for (name, layered) in [("dwm-on-layered", true), ("dwm-on-popup", false)] {
            let (thumb, before, after) = probe(layered, src);
            out!(
                "gate: {name} thumb={thumb:?} before={before:?} after={after:?} visible={}",
                near_color(after, GREEN)
            );
            c.check(
                name,
                thumb.is_ok(),
                format!("visible={} after={after:?}", near_color(after, GREEN)),
            );
        }
        // 其他虚拟桌面上的纯色宿主。
        match vdesk_create(orig, "tabtile-dg-V", &["--fill", "2E8B57"]) {
            Ok(d) => {
                for (name, layered) in [
                    ("dwm-other-desktop-layered", true),
                    ("dwm-other-desktop-popup", false),
                ] {
                    let (thumb, before, after) = probe(layered, d.anchor);
                    out!(
                        "gate: {name} thumb={thumb:?} before={before:?} after={after:?} visible={}",
                        near_color(after, GREEN)
                    );
                    c.check(
                        name,
                        thumb.is_ok(),
                        format!("visible={} after={after:?}", near_color(after, GREEN)),
                    );
                }
                if let Err(e) = vdesk_close(d) {
                    c.check("vdesk-close", false, e);
                }
            }
            Err(e) => c.check("vdesk-create", false, e),
        }
        kill_all();
        out!("dwm-gate: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// 缩略图用例的纯色：彼此相差明显，也不与面板的灰白底与选中蓝相近。
const FILLS: [&str; 12] = [
    "E6194B", "3CB44B", "FFE119", "4363D8", "F58231", "911EB4", "46F0F0", "F032E6", "BCF60C",
    "FABEBE", "008080", "9A6324",
];

/// 十六进制色转 (R, G, B)。
fn rgb(hex: &str) -> Rgb {
    let v = u32::from_str_radix(hex, 16).unwrap_or(0);
    ((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// 启动第 `k` 个纯色宿主（颜色 `FILLS[k]`），改为 160×300（客户区占绝大部分，缩略图中心落在填充色上），
/// 沿屏幕左边缘纵向错开叠放（全屏模型的面板居中，不会盖住它们）。
fn fill_host(display: &tabtile_platform::Display, k: usize, extra: &[&str]) -> Option<(HWND, u32)> {
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
    let mut args = vec!["--fill", FILLS[k]];
    args.extend_from_slice(extra);
    let (h, pid) = launch(&format!("tabtile-dt-{k}"), &args)?;
    // SAFETY: 移动测试宿主窗口。
    let _ = unsafe {
        SetWindowPos(
            h,
            None,
            display.frame.x + 10,
            display.frame.y + 10 + 60 * k as i32,
            160,
            300,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    Some((h, pid))
}

/// 缩略图样式的模型：每个句柄一项（Some 为可截取的窗口，None 为拿不到画面的项），宽高比取默认值；
/// `screen` 为模型使用的屏幕与缩放，首个可见行 `first_row`。
fn thumb_model(
    display: &tabtile_platform::Display,
    windows: &[Option<HWND>],
    screen: (tabtile_platform::Rect, f64),
    first_row: usize,
) -> tabtile_platform::OverlayModel {
    use tabtile_core::switcher::{DEFAULT_ASPECT, Style, Tile, thumbnail_layout};
    let (mut model, _) = sample_model(display);
    model.tiles = windows
        .iter()
        .enumerate()
        .map(|(i, w)| Tile {
            app: format!("app.{i}"),
            app_name: format!("宿主 {i}"),
            badge: None,
            dimmed: false,
            title: format!("tabtile-dt-{i}"),
            window: w.map(|h| h.0 as usize as u64),
            aspect: DEFAULT_ASPECT,
            other_desktop: false,
            windows: 1,
        })
        .collect();
    model.selected = 0;
    // 顶部标题按产品规则取选中项的窗口标题；沿用示例模型里带表情的标题会在面板内画出彩色像素，
    // 干扰下面“面板内没有不可见宿主的颜色”的检查。
    model.title = model.tiles[0].title.clone();
    model.columns = 1;
    model.style = Style::Thumbnails;
    model.capture = true;
    (model.screen, model.scale) = screen;
    model.layout = Some(thumbnail_layout(&model, first_row, None));
    model
}

/// 第 `i` 项预览框中心的颜色。
fn preview_color(i: usize) -> Option<Rgb> {
    on_main(move |_| tabtile_platform::overlay_preview_frame(i))
        .and_then(|r| pixel(r.x + r.w / 2, r.y + r.h / 2))
}

/// 前 `n` 项的预览类型。
fn kinds(n: usize) -> Vec<Option<tabtile_platform::PreviewKind>> {
    on_main(move |_| (0..n).map(tabtile_platform::overlay_preview_kind).collect())
}

/// 区域内与 `c` 相近（±8）的像素数。
fn count_color(r: tabtile_platform::Rect, c: Rgb) -> usize {
    capture(r)
        .iter()
        .filter(|p| near_color(Some((p[2], p[1], p[0])), c))
        .count()
}

/// 开始会话 `session` 的预览并显示模型，返回从提交到可见的耗时（毫秒）。
fn show_thumbs(session: u64, model: &tabtile_platform::OverlayModel) -> u64 {
    on_main(move |_| tabtile_platform::begin_previews(session, true));
    let icons = vec![None; model.tiles.len()];
    show_model(model, &icons)
}

/// 隐藏浮层并结束会话 `session` 的预览。
fn hide_thumbs(session: u64) {
    on_main(move |ctl| {
        ctl.hide_overlay();
        tabtile_platform::end_previews(session);
    });
}

/// `overlay-smoke` 的缩略图用例：`dwm-thumbs`、`preview-kinds`、`dwm-unregister`、`dwm-scroll`、`dwm-partial-failure`。
fn thumb_cases(c: &mut Cases, display: &tabtile_platform::Display) {
    use tabtile_platform::PreviewKind::{Icon, Thumbnail};
    let full = (display.frame, display.scale);
    // dwm-thumbs：6 个纯色宿主，6 个预览框中心为对应颜色，全部为缩略图，注册数为 6，显示 < 100ms，第 0 批报告 6/6。
    let hosts: Vec<(HWND, u32)> = (0..6).filter_map(|k| fill_host(display, k, &[])).collect();
    if hosts.len() != 6 {
        c.check(
            "dwm-thumbs",
            false,
            format!("宿主只启动了 {} 个", hosts.len()),
        );
        return;
    }
    std::thread::sleep(Duration::from_millis(500));
    let model = thumb_model(
        display,
        &hosts.iter().map(|h| Some(h.0)).collect::<Vec<_>>(),
        full,
        0,
    );
    let from = crate::log_mark();
    let ms = show_thumbs(201, &model);
    std::thread::sleep(Duration::from_millis(400));
    let colors: Vec<Option<Rgb>> = (0..6).map(preview_color).collect();
    let matched = (0..6)
        .filter(|i| near_color(colors[*i], rgb(FILLS[*i])))
        .count();
    let k = kinds(6);
    let count = on_main(|_| tabtile_platform::thumb_capture_count());
    let report = crate::logged_since(from)
        .into_iter()
        .find(|l| l.starts_with("switcher: previews ") && l.contains(" session=201 batch=0 "));
    c.check(
        "dwm-thumbs",
        ms < 100
            && matched == 6
            && k.iter().all(|k| *k == Some(Thumbnail))
            && count == 6
            && report.as_deref().is_some_and(|r| r.contains(" targets=6 ready=6 fallback=0 ")),
        format!("show={ms}ms matched={matched} colors={colors:?} kinds={k:?} registered={count} report={report:?}"),
    );
    out!("overlay: capture-thumbs");
    std::thread::sleep(Duration::from_secs(3));
    // 截图：选中卡片带状态角标，标题与应用名超长（中文、表情与英文混排）。
    let mut long = model.clone();
    long.title = "测试窗口 😀 一个很长很长的窗口标题，用来检查顶部标题行超宽时末尾省略、不超出面板 The quick brown fox jumps over the lazy dog".into();
    long.tiles[0].app_name = "名字特别长的示例应用 😀 Example Application".into();
    long.tiles[0].badge = Some("最小化");
    long.tiles[1].badge = Some("其他桌面");
    // 合并项的窗口数画在预览下方一行，不能被 DWM 实时缩略图盖住。
    long.tiles[0].windows = 12;
    long.tiles[1].windows = 2;
    show_model(&long, &vec![None; long.tiles.len()]);
    out!("overlay: capture-thumbs-long");
    std::thread::sleep(Duration::from_secs(3));

    // dwm-unregister：显示中结束宿主 0，刷新后该项移除，其余颜色不变；隐藏后注册数为 0，原预览位置不再是宿主颜色。
    kill(hosts[0].1);
    std::thread::sleep(Duration::from_millis(600));
    let rest: Vec<Option<HWND>> = hosts[1..].iter().map(|h| Some(h.0)).collect();
    let model = thumb_model(display, &rest, full, 0);
    show_model(&model, &vec![None; 5]);
    std::thread::sleep(Duration::from_millis(300));
    let kept = (0..5)
        .filter(|i| near_color(preview_color(*i), rgb(FILLS[i + 1])))
        .count();
    let count = on_main(|_| tabtile_platform::thumb_capture_count());
    let spot = on_main(|_| tabtile_platform::overlay_preview_frame(0));
    hide_thumbs(201);
    std::thread::sleep(Duration::from_millis(300));
    let after_hide = on_main(|_| tabtile_platform::thumb_capture_count());
    let leftover = spot.and_then(|r| pixel(r.x + r.w / 2, r.y + r.h / 2));
    c.check(
        "dwm-unregister",
        kept == 5 && count == 5 && after_hide == 0 && !near_color(leftover, rgb(FILLS[1])),
        format!("kept={kept} registered={count} after_hide={after_hide} leftover={leftover:?}"),
    );

    // preview-kinds：最小化宿主为图标；其他虚拟桌面上的宿主按实测结果为缩略图。
    let minimized = fill_host(display, 6, &["--minimized"]);
    let other = vdesk_create(hosts[1].0, "tabtile-dt-V", &["--fill", FILLS[7]]);
    match (minimized, other) {
        (Some(_), Ok(d)) => {
            let model = thumb_model(display, &[Some(hosts[1].0), None, Some(d.anchor)], full, 0);
            show_thumbs(202, &model);
            std::thread::sleep(Duration::from_millis(400));
            let k = kinds(3);
            let other_color = preview_color(2);
            c.check(
                "preview-kinds",
                k == [Some(Thumbnail), Some(Icon), Some(Thumbnail)]
                    && near_color(other_color, rgb(FILLS[7])),
                format!("normal/minimized/other-desktop={k:?} other_color={other_color:?}"),
            );
            hide_thumbs(202);
            if let Err(e) = vdesk_close(d) {
                c.check("vdesk-close", false, e);
            }
        }
        (m, d) => c.check(
            "preview-kinds",
            false,
            format!("minimized={:?} other={:?}", m.is_some(), d.err()),
        ),
    }
    kill_all();
    std::thread::sleep(Duration::from_millis(800));

    // dwm-scroll：12 个宿主，800×480、缩放 1 的屏幕：4 行、每行 3 项、可见 2 行；滚动一行前可见 0..5，后为 3..8。
    let hosts: Vec<(HWND, u32)> = (0..12).filter_map(|k| fill_host(display, k, &[])).collect();
    if hosts.len() != 12 {
        c.check(
            "dwm-scroll",
            false,
            format!("宿主只启动了 {} 个", hosts.len()),
        );
        return;
    }
    std::thread::sleep(Duration::from_millis(500));
    let small = (
        tabtile_platform::Rect {
            x: display.frame.x,
            y: display.frame.y,
            w: 800,
            h: 480,
        },
        1.0,
    );
    let all: Vec<Option<HWND>> = hosts.iter().map(|h| Some(h.0)).collect();
    let mut detail = Vec::new();
    let mut ok = true;
    for (first, visible) in [(0usize, 0..6usize), (1, 3..9)] {
        let model = thumb_model(display, &all, small, first);
        let rows = model
            .layout
            .as_ref()
            .map(|l| (l.rows.clone(), l.visible_rows));
        if first == 0 {
            show_thumbs(203, &model);
        } else {
            show_model(&model, &vec![None; 12]);
        }
        std::thread::sleep(Duration::from_millis(400));
        let shown: Vec<usize> = (0..12)
            .filter(|i| {
                on_main({
                    let i = *i;
                    move |_| tabtile_platform::overlay_preview_frame(i)
                })
                .is_some()
            })
            .collect();
        let matched = visible
            .clone()
            .filter(|i| near_color(preview_color(*i), rgb(FILLS[*i])))
            .count();
        let count = on_main(|_| tabtile_platform::thumb_capture_count());
        // 面板四角为透明圆角，会透出下面的宿主：只查内缩 30 像素后的区域。
        let panel =
            on_main(|_| tabtile_platform::overlay_frame()).map(|p| tabtile_platform::Rect {
                x: p.x + 30,
                y: p.y + 30,
                w: p.w - 60,
                h: p.h - 60,
            });
        let strays: Vec<(usize, usize)> = (0..12)
            .filter(|i| !visible.contains(i))
            .map(|i| (i, panel.map_or(0, |p| count_color(p, rgb(FILLS[i])))))
            .filter(|(_, n)| *n > 0)
            .collect();
        let stray: usize = strays.iter().map(|(_, n)| n).sum();
        ok &= rows == Some((vec![3, 3, 3, 3], 2))
            && shown == visible.clone().collect::<Vec<_>>()
            && matched == 6
            && count == 6
            && stray == 0;
        detail.push(format!(
            "first_row={first} rows={rows:?} shown={shown:?} matched={matched} registered={count} stray={strays:?}"
        ));
    }
    c.check("dwm-scroll", ok, detail.join("; "));
    hide_thumbs(203);

    // dwm-partial-failure：已销毁窗口的句柄为图标、其余为缩略图；显示后再销毁一个宿主并重画，该项回退为图标、注册数减 1。
    let gone = launch("tabtile-dt-gone", &[]);
    if let Some((_, pid)) = gone {
        kill(pid);
    }
    std::thread::sleep(Duration::from_millis(600));
    match gone {
        Some((dead, _)) => {
            let windows = [Some(dead), Some(hosts[0].0), Some(hosts[1].0)];
            let model = thumb_model(display, &windows, full, 0);
            show_thumbs(204, &model);
            std::thread::sleep(Duration::from_millis(400));
            let k1 = kinds(3);
            let n1 = on_main(|_| tabtile_platform::thumb_capture_count());
            let spot = on_main(|_| tabtile_platform::overlay_preview_frame(2));
            kill(hosts[1].1);
            std::thread::sleep(Duration::from_millis(600));
            show_model(&model, &vec![None; 3]);
            std::thread::sleep(Duration::from_millis(400));
            let k2 = kinds(3);
            let n2 = on_main(|_| tabtile_platform::thumb_capture_count());
            let at = spot.and_then(|r| pixel(r.x + r.w / 2, r.y + r.h / 2));
            c.check(
                "dwm-partial-failure",
                k1 == [Some(Icon), Some(Thumbnail), Some(Thumbnail)]
                    && k2 == [Some(Icon), Some(Thumbnail), Some(Icon)]
                    && n2 + 1 == n1
                    && !near_color(at, rgb(FILLS[1])),
                format!("before={k1:?}/{n1} after={k2:?}/{n2} spot_color={at:?}"),
            );
            hide_thumbs(204);
        }
        None => c.check("dwm-partial-failure", false, "宿主没有启动"),
    }
}

/// 被测浏览器（Windows）：标签读取用的种类、可执行文件、快照里的应用文件名与独立用户数据目录名。
#[derive(Clone, Copy)]
pub(crate) struct TabBrowser {
    pub(crate) browser: tabtile_platform::Browser,
    exe: &'static str,
    file: &'static str,
    profile: &'static str,
}

/// 按子命令参数 `<chrome|edge> [--vertical]` 选被测浏览器；`--vertical` 改用打开了垂直标签栏的独立用户目录。
///
/// # Errors
/// 浏览器未知或写不了垂直标签栏的偏好时返回说明。
pub(crate) fn tab_app(args: &[String]) -> Result<TabBrowser, String> {
    use tabtile_platform::Browser;
    let vertical = args.iter().any(|a| a == "--vertical");
    let app = match args.first().map(String::as_str) {
        Some("chrome") => TabBrowser {
            browser: Browser::Chrome,
            exe: r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            file: "chrome.exe",
            profile: if vertical {
                "chrome-vertical"
            } else {
                "chrome-profile"
            },
        },
        Some("edge") => TabBrowser {
            browser: Browser::Edge,
            exe: r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            file: "msedge.exe",
            profile: if vertical {
                "edge-vertical"
            } else {
                "edge-profile"
            },
        },
        _ => return Err(format!("不支持的参数 {args:?}")),
    };
    if vertical {
        crate::tab_smoke::seed_vertical(app.profile, app.browser)
            .map_err(|e| format!("写垂直标签栏偏好失败 {e}"))?;
    }
    Ok(app)
}

/// 快照里该浏览器的全部窗口键。
pub(crate) fn known_windows(app: TabBrowser) -> Vec<u64> {
    browser_windows(app).into_iter().map(|(k, _)| k).collect()
}

/// 端到端用例的测试窗口：用独立用户数据目录新开窗口打开 `pages`，返回进程号与窗口键。
pub(crate) fn open_test_window(app: TabBrowser, pages: &[&str]) -> Option<(u32, u64)> {
    let mut ours = Vec::new();
    let key = open_tabs(app, pages, &mut ours)?;
    let pid = snapshot()
        .0
        .windows
        .iter()
        .find(|w| w.key == key)
        .map(|w| w.pid)?;
    Some((pid, key))
}

/// 窗口 `key` 里是否有离开确认框（类名为 `DialogClientView` 的元素）。在新线程里初始化 MTA 查找，查不到或出错为 false。
pub(crate) fn dialog_open(_app: TabBrowser, _pid: u32, key: u64) -> bool {
    /// 在已初始化 COM 的线程里查找窗口子树中的确认框。
    fn find(key: u64) -> windows::core::Result<bool> {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::Win32::System::Variant::VARIANT;
        use windows::Win32::UI::Accessibility::{
            CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ClassNamePropertyId,
        };
        // SAFETY: 调用方已在本线程初始化 COM；只读查询，接口在返回前释放。
        unsafe {
            let auto: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let root = auto.ElementFromHandle(key_hwnd(key))?;
            let cond = auto.CreatePropertyCondition(
                UIA_ClassNamePropertyId,
                &VARIANT::from("DialogClientView"),
            )?;
            Ok(root.FindFirst(TreeScope_Descendants, &cond).is_ok())
        }
    }
    std::thread::spawn(move || {
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
        // SAFETY: 本线程初始化 MTA，查找结束、接口释放后反初始化。
        if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
            return false;
        }
        let found = find(key).unwrap_or(false);
        // SAFETY: 与上面成功的 CoInitializeEx 配对。
        unsafe { CoUninitialize() };
        found
    })
    .join()
    .unwrap_or(false)
}

/// 在前台窗口 `key` 的网页区域点一下，让页面得到一次点击激活（离开确认只对激活过的页面生效）：前台不是它、点击点
/// 不在显示器工作区内、或点下方的顶层窗口不是它时不点击，返回 false。
pub(crate) fn activate_page(key: u64) -> bool {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint};
    let wa = key_hwnd(key);
    if !is_front(wa) {
        return false;
    }
    let r = window_rect(wa);
    let (x, y) = (r.x + r.w / 2, r.y + r.h * 2 / 3);
    let pt = POINT { x, y };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: 只读查询点击点所在显示器的工作区与点下方的顶层窗口，结构体有效。
    let ok = unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONULL);
        !mon.is_invalid()
            && GetMonitorInfoW(mon, &mut info).as_bool()
            && (info.rcWork.left..info.rcWork.right).contains(&x)
            && (info.rcWork.top..info.rcWork.bottom).contains(&y)
            && GetAncestor(WindowFromPoint(pt), GA_ROOT) == wa
    };
    if ok {
        click_at(x, y);
    }
    ok
}

/// 以调试方式挂起的测试浏览器进程：析构时结束调试，进程恢复运行。必须在挂起它的线程里析构（调试关系属于该线程）。
pub(crate) struct Paused(u32);

impl Drop for Paused {
    fn drop(&mut self) {
        // SAFETY: 结束本线程对该进程的调试，被调试进程恢复运行。
        let _ =
            unsafe { windows::Win32::System::Diagnostics::Debug::DebugActiveProcessStop(self.0) };
    }
}

/// 用 `DebugActiveProcess` 挂起测试浏览器进程 `pid`，并立即设为本进程退出时不结束它（中途退出时它随调试关系解除而恢复）；
/// 挂起失败时为 None。
pub(crate) fn pause_process(pid: u32) -> Option<Paused> {
    use windows::Win32::System::Diagnostics::Debug::{
        DebugActiveProcess, DebugSetProcessKillOnExit,
    };
    // SAFETY: 只挂起本测试打开的浏览器进程；调试关系由返回的 Paused 在同一线程解除。
    unsafe {
        DebugActiveProcess(pid).ok()?;
        let _ = DebugSetProcessKillOnExit(false);
    }
    Some(Paused(pid))
}

/// 窗口键对应的句柄。
fn key_hwnd(key: u64) -> HWND {
    HWND(key as usize as *mut _)
}

/// 用测试页目录下的独立用户数据目录启动浏览器，在新窗口里打开 `urls`：与用户自己的浏览器实例互不影响。
fn launch_browser(app: TabBrowser, urls: &[String]) -> bool {
    std::process::Command::new(app.exe)
        .arg(format!(
            "--user-data-dir={}",
            crate::tab_smoke::pages_dir().join(app.profile).display()
        ))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--new-window",
        ])
        .args(urls)
        .spawn()
        .is_ok()
}

/// 快照里该浏览器的全部窗口键与标题。
fn browser_windows(app: TabBrowser) -> Vec<(u64, String)> {
    snapshot()
        .0
        .windows
        .iter()
        .filter(|w| tabtile_core::switcher::app_matches(&w.app, app.file))
        .map(|w| (w.key, w.title.clone()))
        .collect()
}

/// 进程 `pid` 的命令行是否带本测试的用户数据目录（经 PowerShell 查询，查不到为 false）：只认独立测试实例，不碰
/// 用户自己的浏览器。
fn is_test_instance(pid: u32) -> bool {
    let dir = crate::tab_smoke::pages_dir().display().to_string();
    std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CommandLine"),
        ])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&dir))
}

/// 等浏览器的独立测试实例出现一个不在 `known` 里、标题满足 `want` 的新窗口（10 秒），并把它摆到屏幕内的固定位置。
/// 其他实例（用户自己的浏览器）新开的窗口不认领。
fn wait_browser_window(app: TabBrowser, known: &[u64], want: impl Fn(&str) -> bool) -> Option<u64> {
    let mut found = None;
    let mut checked: Vec<(u32, bool)> = Vec::new();
    harness::wait_until(Duration::from_secs(10), || {
        found = snapshot()
            .0
            .windows
            .iter()
            .filter(|w| {
                tabtile_core::switcher::app_matches(&w.app, app.file)
                    && !known.contains(&w.key)
                    && want(&w.title)
            })
            .find(|w| {
                if let Some(&(_, ours)) = checked.iter().find(|(p, _)| *p == w.pid) {
                    return ours;
                }
                let ours = is_test_instance(w.pid);
                checked.push((w.pid, ours));
                ours
            })
            .map(|w| w.key);
        found.is_some()
    });
    let w = found?;
    // 用户目录会记住窗口位置并让新窗口逐次错开，多次运行后窗口会伸出屏幕；统一摆到屏幕内的固定位置。
    use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
    // SAFETY: 只移动本次打开的测试窗口。
    let _ = unsafe {
        SetWindowPos(
            key_hwnd(w),
            None,
            80,
            40,
            1000,
            1000,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    Some(w)
}

/// 打开由测试页 `pages` 组成的新窗口，等标题以首页名开头的新窗口出现后记入 `ours`。
fn open_tabs(app: TabBrowser, pages: &[&str], ours: &mut Vec<u64>) -> Option<u64> {
    let known: Vec<u64> = browser_windows(app).into_iter().map(|(k, _)| k).collect();
    let urls: Vec<String> = pages.iter().map(|p| crate::tab_smoke::tab_url(p)).collect();
    let first = *pages.first()?;
    if !launch_browser(app, &urls) {
        return None;
    }
    let w = wait_browser_window(app, &known, |t| t.starts_with(first))?;
    ours.push(w);
    Some(w)
}

/// 阻塞读窗口 `key` 的标签（平台在自己的 MTA 线程里读），返回读数与耗时。
pub(crate) fn read_tabs_of(app: TabBrowser, key: u64) -> (tabtile_platform::TabRead, Duration) {
    let start = Instant::now();
    let r = tabtile_platform::tabs_blocking(crate::tab_smoke::TAB_TOKEN, app.browser, key);
    (r, start.elapsed())
}

/// 阻塞关闭标签 `target`，返回结果与耗时。
fn close_tab_now(
    app: TabBrowser,
    target: tabtile_platform::TabTarget,
) -> (tabtile_platform::TabClose, Duration) {
    let start = Instant::now();
    let r = tabtile_platform::close_tab_blocking(crate::tab_smoke::TAB_TOKEN, app.browser, target);
    (r, start.elapsed())
}

/// 阻塞选中窗口 `window` 里身份为 `id` 的标签，返回是否已核实。
pub(crate) fn select_tab_now(app: TabBrowser, window: u64, id: tabtile_platform::TabId) -> bool {
    tabtile_platform::switch_tab_blocking(
        crate::tab_smoke::TAB_TOKEN,
        app.browser,
        tabtile_platform::TabRef { window, id },
        true,
    )
}

/// 前台是窗口 `hwnd` 本身，或所属链的根为它的窗口（例如它弹出的确认框），返回是否成立与前台类名（诊断用）。
fn front_within(hwnd: HWND) -> (bool, String) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOTOWNER, GetAncestor, GetClassNameW, GetForegroundWindow,
    };
    let mut class = [0u16; 128];
    // SAFETY: 只读查询前台窗口、其所属根窗口与类名，缓冲区有效。
    unsafe {
        let fg = GetForegroundWindow();
        let n = GetClassNameW(fg, &mut class).max(0) as usize;
        let ok = fg == hwnd || GetAncestor(fg, GA_ROOTOWNER) == hwnd;
        (ok, String::from_utf16_lossy(&class[..n]))
    }
}

/// 前台窗口在两个测试窗口中的代号：`A`、`B`，其余为 `other`。
fn front_tag(a: u64, b: u64) -> &'static str {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() }.0 as usize as u64;
    if fg == a {
        "A"
    } else if fg == b {
        "B"
    } else {
        "other"
    }
}

/// 窗口的可见外框（DWM 扩展边界，不含不可见的缩放边框；物理像素）。
fn window_rect(hwnd: HWND) -> tabtile_platform::Rect {
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    let mut r = windows::Win32::Foundation::RECT::default();
    // SAFETY: 只读查询窗口的可见边界，缓冲区大小与 RECT 一致。
    let _ = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<windows::Win32::Foundation::RECT>() as u32,
        )
    };
    tabtile_platform::Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    }
}

/// 逐字注入 Unicode 文本（不经输入法）。
fn type_text(text: &str) {
    use windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_UNICODE;
    for unit in text.encode_utf16() {
        for up in [false, true] {
            let input = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wScan: unit,
                        dwFlags: if up {
                            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                        } else {
                            KEYEVENTF_UNICODE
                        },
                        ..Default::default()
                    },
                },
            };
            // SAFETY: 有效的 INPUT 数组。
            unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
        }
    }
}

/// 把按行排列（自上而下）的 BGRA 像素存为 32 位 BMP。
pub(crate) fn save_bmp(path: &str, w: i32, h: i32, px: &[[u8; 4]]) -> std::io::Result<()> {
    let data = u32::try_from(px.len() * 4).unwrap_or(0);
    let mut out = Vec::with_capacity(54 + px.len() * 4);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(54 + data).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&(-h).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&data.to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for p in px {
        out.extend_from_slice(p);
    }
    std::fs::write(path, out)
}

/// 新开一个窗口转到 `chrome://accessibility`（命令行打不开时核对前台后用键盘输入地址），把窗口上半部（全局辅助
/// 功能开关所在）存为日志目录下的 `tabs-a11y-<stage>.bmp`，只截这一块、不截整屏，并识别其中的开关状态（见
/// [`mode_boxes`]）；窗口留到收尾再关，以保持同一个浏览器实例。没能截图或识别时为 None。
fn a11y_shot(app: TabBrowser, stage: &str, ours: &mut Vec<u64>) -> Option<Vec<bool>> {
    let known: Vec<u64> = browser_windows(app).into_iter().map(|(k, _)| k).collect();
    if !launch_browser(app, &["chrome://accessibility".to_owned()]) {
        out!("diag: a11y {stage} 启动失败");
        return None;
    }
    let Some(c) = wait_browser_window(app, &known, |_| true) else {
        out!("diag: a11y {stage} 窗口没有出现");
        return None;
    };
    ours.push(c);
    let wc = key_hwnd(c);
    let titled = || {
        browser_windows(app)
            .iter()
            .any(|(k, t)| *k == c && t.contains("ccessibility"))
    };
    if !harness::wait_until(Duration::from_secs(3), titled) {
        if !front(wc) {
            out!("diag: a11y {stage} 窗口未到前台，未输入地址");
            return None;
        }
        keys(&[
            (VK_CTRL, true),
            (0x4C, true),
            (0x4C, false),
            (VK_CTRL, false),
        ]);
        std::thread::sleep(Duration::from_millis(300));
        if !is_front(wc) {
            out!("diag: a11y {stage} 前台已变，未输入地址");
            return None;
        }
        type_text("chrome://accessibility");
        keys(&[(0x0D, true), (0x0D, false)]);
        if !harness::wait_until(Duration::from_secs(5), titled) {
            out!("diag: a11y {stage} 页面没有打开");
            return None;
        }
        out!("diag: a11y {stage} 经地址栏打开");
    }
    if !front(wc) {
        out!("diag: a11y {stage} 窗口未到前台，未截图");
        return None;
    }
    std::thread::sleep(Duration::from_millis(1200));
    // 截整个窗口：垂直标签栏占去左侧宽度，页面说明文字折行变多，五个开关会越过窗口上半部分。
    let full = window_rect(wc);
    if !is_front(wc) {
        out!("diag: a11y {stage} 前台已变，未截图");
        return None;
    }
    let path = crate::shot_dir().join(format!("tabs-a11y-{stage}.bmp"));
    let px = capture(full);
    let saved = save_bmp(&path.to_string_lossy(), full.w, full.h, &px).is_ok();
    let modes = mode_boxes(&px, full.w as usize, full.h as usize);
    out!(
        "diag: a11y {stage} saved={saved} {}x{} modes={modes:?}",
        full.w,
        full.h
    );
    modes
}

/// 识别 accessibility 页面截图（自上而下的 BGRA 像素，宽 `w` 高 `h`）左半边的模式开关：复选框是带圆角的浅灰方框
/// （四边亮度低于 215、左侧为白底），框内暗像素（低于 160）超过 8 个为已勾选。取同一列上自上而下的前五个框，依次为
/// Native accessibility API support、Web accessibility、Text metrics、Extended properties、Screen reader；不足五个时为 None。
fn mode_boxes(px: &[[u8; 4]], w: usize, h: usize) -> Option<Vec<bool>> {
    let lum = |x: usize, y: usize| {
        let [b, g, r, _] = px[y * w + x];
        ((u16::from(b) + u16::from(g) + u16::from(r)) / 3) as u8
    };
    let edge = |x: usize, y: usize| lum(x, y) < 215;
    let mut found: Vec<(usize, usize, bool)> = Vec::new();
    for y in 1..h.saturating_sub(22) {
        for x in 1..(w / 2).saturating_sub(22) {
            if !edge(x, y) || edge(x, y - 1) || lum(x - 1, y) < 240 {
                continue;
            }
            let side = (0..).take_while(|&i| y + i < h && edge(x, y + i)).count();
            if !(9..=18).contains(&side) {
                continue;
            }
            let width = (side - 2..=side + 2).find(|&d| {
                x + d < w
                    && (0..side).all(|i| edge(x + d, y + i))
                    && (1..d).all(|j| edge(x + j, y - 1) && edge(x + j, y + side))
            });
            if let Some(d) = width {
                let dark = (1..side - 1)
                    .flat_map(|i| (2..d - 1).map(move |j| (i, j)))
                    .filter(|&(i, j)| lum(x + j, y + i) < 160)
                    .count();
                found.push((x, y, dark > 8));
            }
        }
    }
    let column = found
        .iter()
        .map(|&(x, _, _)| x)
        .max_by_key(|&x| found.iter().filter(|f| f.0 == x).count())?;
    let states: Vec<bool> = found
        .iter()
        .filter(|f| f.0 == column)
        .map(|f| f.2)
        .take(5)
        .collect();
    (states.len() == 5).then_some(states)
}

/// `tabs-smoke <chrome|edge> [--vertical]` 子命令（Windows）：用独立的用户数据目录起一个只含测试窗口的浏览器实例，
/// 验证标签读取、身份、切换、已变化、关后台窗口的页、关当前页、离开确认框、最后一页、40 页读取耗时与关其中的后台页，
/// 以及读取前后浏览器的 Web accessibility 与 Extended properties 两项开关都保持关闭。每行结果为 `case:` 行，最后
/// 输出 `tabs-smoke: N ok, M fail`；无论成败都关闭本次打开的窗口，关不掉时结束这个测试实例。
pub fn tabs_smoke(args: &[String]) -> bool {
    let app = match tab_app(args) {
        Ok(app) => app,
        Err(e) => {
            out!("tabs-smoke: {e}");
            return false;
        }
    };
    harness::run(move || {
        let mut t = crate::tab_smoke::Tally::new();
        let mut ours = Vec::new();
        if let Err(e) = crate::tab_smoke::write_tab_pages() {
            t.check("pages", false, format!("写测试页失败 {e}"));
        } else {
            let before = a11y_shot(app, "before", &mut ours);
            tabs_cases(app, &mut t, &mut ours);
            let after = a11y_shot(app, "after", &mut ours);
            // 只认 Web accessibility（第 2 项）与 Extended properties（第 4 项）保持关闭；Native 一项在 Windows 上读标签绕不开。
            let web_off = |m: &Option<Vec<bool>>| m.as_ref().is_some_and(|m| !m[1] && !m[3]);
            t.check(
                "a11y",
                web_off(&before) && web_off(&after),
                format!("before={before:?} after={after:?}"),
            );
        }
        close_test_windows(&ours);
        out!("tabs-smoke: {} ok, {} fail", t.ok, t.fail);
        t.fail == 0 && t.ok == 11
    })
}

/// 关闭本次打开的窗口；1.5 秒后仍有剩下的（例如浏览器弹出“关闭全部标签页”确认），结束这些窗口所属的测试实例进程
/// （核对不是独立测试实例的不结束，只报告）。
pub(crate) fn close_test_windows(ours: &[u64]) {
    use tabtile_platform::{ActionKey, ItemId};
    for &key in ours {
        on_main(move |_| {
            let _ = tabtile_platform::perform(ActionKey::Close, &ItemId::Window(key));
        });
        std::thread::sleep(Duration::from_millis(300));
    }
    let left = || {
        let (s, _) = snapshot();
        s.windows
            .iter()
            .filter(|w| ours.contains(&w.key))
            .map(|w| w.pid)
            .collect::<Vec<u32>>()
    };
    if harness::wait_until(Duration::from_millis(1500), || left().is_empty()) {
        return;
    }
    let mut pids = left();
    pids.sort_unstable();
    pids.dedup();
    let (pids, other): (Vec<u32>, Vec<u32>) = pids.into_iter().partition(|p| is_test_instance(*p));
    if !other.is_empty() {
        out!("diag: 进程 {other:?} 不是独立测试实例，未结束");
    }
    out!(
        "diag: {} 个测试窗口未关闭，结束测试实例进程 {pids:?}",
        ours.len()
    );
    for pid in pids {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output();
    }
    let gone = harness::wait_until(Duration::from_secs(3), || left().is_empty());
    out!(
        "diag: 测试窗口清理 {}",
        if gone { "完成" } else { "仍有剩余" }
    );
}

/// tabs-smoke 的各行；本次打开的窗口记入 `ours`，由调用方收尾关闭。
fn tabs_cases(app: TabBrowser, t: &mut crate::tab_smoke::Tally, ours: &mut Vec<u64>) {
    use crate::tab_smoke::{close_name, single_active, tab_list, tab_summary, tab_target};
    use tabtile_platform::{TabClose, TabRead};
    let names = ["tt-tab-1", "tt-tab-2", "tt-tab-3", "tt-tab-4"];
    let Some(a) = open_tabs(app, &names, ours) else {
        t.check("open", false, "测试窗口没有出现");
        return;
    };
    out!("tabs-smoke: window={a}");
    tabtile_platform::tabs_begin(crate::tab_smoke::TAB_TOKEN);
    // 等 4 个页面都加载出标题；第一次读取的结果与耗时单独记一行（冷启动）。
    let loaded = |r: &TabRead| {
        let tabs = tab_list(r);
        tabs.len() == 4 && tabs.iter().zip(names).all(|(x, n)| x.title.starts_with(n))
    };
    let mut first = TabRead::Unreadable;
    let mut took = Duration::ZERO;
    let mut reads = 0;
    harness::wait_until(Duration::from_secs(8), || {
        (first, took) = read_tabs_of(app, a);
        reads += 1;
        if reads == 1 {
            out!(
                "diag: first-read {} {} ms",
                tab_summary(&first),
                took.as_millis()
            );
        }
        loaded(&first)
    });
    let tabs = tab_list(&first).to_vec();
    t.check(
        "read",
        loaded(&first) && single_active(&first).is_some(),
        format!(
            "{} {} ms reads={reads}",
            tab_summary(&first),
            took.as_millis()
        ),
    );

    // identity：等第 2 页改过标题（后台页的定时器可能被限流，最多等 3 秒）后重读，身份逐个不变。
    let title2 = |r: &TabRead| tab_list(r).get(1).map(|x| x.title.clone());
    let mut again = TabRead::Unreadable;
    let retitled = harness::wait_until(Duration::from_secs(3), || {
        (again, _) = read_tabs_of(app, a);
        title2(&again).is_some() && title2(&again) != title2(&first)
    });
    let ids = |r: &TabRead| tab_list(r).iter().map(|x| x.id).collect::<Vec<_>>();
    t.check(
        "identity",
        !tabs.is_empty() && retitled && ids(&again) == ids(&first),
        format!("same={} retitled={retitled}", ids(&again) == ids(&first)),
    );

    // select：选第 3 个，回读它为当前。
    let selected = tab_list(&again)
        .get(2)
        .is_some_and(|x| select_tab_now(app, a, x.id));
    let (after, _) = read_tabs_of(app, a);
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
    let (kept, _) = read_tabs_of(app, a);
    t.check(
        "changed",
        matches!(r, TabClose::Changed(_)) && ids(&kept) == ids(&after),
        format!("{} then {}", close_name(&r), tab_summary(&kept)),
    );

    // close-background：另开第二个窗口放在前台，关第一个窗口的第 4 页；前台变化只记录不判定（规格第 8 节）。
    let Some(b) = open_tabs(app, &["tt-tab-5"], ours) else {
        t.check("close-background", false, "第二个测试窗口没有出现");
        return;
    };
    harness::wait_until(Duration::from_secs(3), || is_front(key_hwnd(b)));
    let (before, _) = read_tabs_of(app, a);
    let active_before = single_active(&before).map(|i| tab_list(&before)[i].id);
    let fourth = tab_target(a, &before, 3);
    let front_before = front_tag(a, b);
    let (r, took) = fourth.map_or((TabClose::Failed, Duration::ZERO), |x| {
        close_tab_now(app, x)
    });
    let front_after = front_tag(a, b);
    let (left, _) = read_tabs_of(app, a);
    let gone = fourth.is_some_and(|x| tab_list(&left).iter().all(|y| y.id != x.id));
    let active_after = single_active(&left).map(|i| tab_list(&left)[i].id);
    t.check(
        "close-background",
        matches!(r, TabClose::Closed(_))
            && tab_list(&left).len() == 3
            && gone
            && active_after == active_before,
        format!(
            "{} {} ms left={} same_active={} front {front_before}->{front_after}",
            close_name(&r),
            took.as_millis(),
            tab_list(&left).len(),
            active_after == active_before
        ),
    );

    // close-active：关当前页。
    let (now, _) = read_tabs_of(app, a);
    let current = single_active(&now).and_then(|i| tab_target(a, &now, i));
    let (r, took) = current.map_or((TabClose::Failed, Duration::ZERO), |x| {
        close_tab_now(app, x)
    });
    let (left, _) = read_tabs_of(app, a);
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
    if !blocked_case(app, t, a) {
        return;
    }

    // close-last：关掉窗口里唯一一页。Chrome 与用过的 Edge 用户目录会关掉窗口；Edge 新用户目录会换成一个新标签页，
    // 平台只在原标签身份消失后才判“已关闭”，两种都算通过，前后标题写进日志。
    let (single, _) = read_tabs_of(app, b);
    let target = tab_target(b, &single, 0);
    let (r, took) = target.map_or((TabClose::Failed, Duration::ZERO), |x| {
        close_tab_now(app, x)
    });
    let titles = |x: &TabRead| {
        tab_list(x)
            .iter()
            .map(|y| y.title.clone())
            .collect::<Vec<_>>()
    };
    let after_titles = match &r {
        TabClose::Closed(x) => titles(x),
        _ => Vec::new(),
    };
    t.check(
        "close-last",
        matches!(r, TabClose::Closed(_)),
        format!(
            "{} {} ms before={:?} after={after_titles:?}",
            close_name(&r),
            took.as_millis(),
            titles(&single)
        ),
    );

    // read-many：40 页的窗口在 350 ms 内读完（含建立 UIA 对象）。
    let Some(m) = open_tabs(app, &["tt-tab-3"; 40], ours) else {
        t.check("read-many", false, "40 页的测试窗口没有出现");
        return;
    };
    let mut got = TabRead::Unreadable;
    harness::wait_until(Duration::from_secs(10), || {
        (got, _) = read_tabs_of(app, m);
        tab_list(&got).len() == 40
    });
    let timed: Vec<(usize, u128)> = (0..3)
        .map(|_| {
            let (r, d) = read_tabs_of(app, m);
            (tab_list(&r).len(), d.as_millis())
        })
        .collect();
    t.check(
        "read-many",
        timed.iter().all(|&(n, ms)| n == 40 && ms < 350),
        format!("{} reads(tabs,ms)={timed:?}", tab_summary(&got)),
    );

    // close-many：40 页时后台页窄到不显示关闭按钮（垂直标签栏也只有当前页有），关第 20 页（它是当前页时关第 19 页）：
    // 先选中再关、切回原当前页。Chrome 横向时每页太窄，实测连当前页、选中后的目标也不显示关闭按钮，预期为没关掉、
    // 身份与当前页都不变。前台变化只记录不判定。
    let closable =
        !(app.browser == tabtile_platform::Browser::Chrome && !app.profile.ends_with("-vertical"));
    let (before, _) = read_tabs_of(app, m);
    let Some(target) = single_active(&before)
        .map(|i| if i == 19 { 18 } else { 19 })
        .and_then(|i| tab_target(m, &before, i))
    else {
        t.check(
            "close-many",
            false,
            format!("没有唯一的当前页 {}", tab_summary(&before)),
        );
        return;
    };
    let front_before = is_front(key_hwnd(m));
    let (r, took) = close_tab_now(app, target);
    let front_after = is_front(key_hwnd(m));
    let (left, _) = read_tabs_of(app, m);
    t.check(
        "close-many",
        crate::tab_smoke::many_closed(closable, &before, target.id, &r, &left),
        format!(
            "closable={closable} {} {} ms left={} front {front_before}->{front_after}",
            close_name(&r),
            took.as_millis(),
            tab_summary(&left)
        ),
    );
}

/// blocked 行：选中并点击第 1 页取得用户激活后关它，应得 `Blocked`；前台为测试窗口或它弹出的确认框时按 Esc 取消，
/// 标签仍在。点击前核对前台是测试窗口、点击点在显示器工作区内且下方是测试窗口，Esc 前核对前台属于测试窗口，
/// 不符时这一行失败、不发输入。准备阶段失败时返回 false，调用方不再继续。
fn blocked_case(app: TabBrowser, t: &mut crate::tab_smoke::Tally, a: u64) -> bool {
    use crate::tab_smoke::{close_name, single_active, tab_list, tab_summary, tab_target};
    use tabtile_platform::TabClose;
    let wa = key_hwnd(a);
    let fronted = front(wa);
    let (now, _) = read_tabs_of(app, a);
    if let Some(x) = tab_list(&now).first() {
        select_tab_now(app, a, x.id);
    }
    let (now, _) = read_tabs_of(app, a);
    if !fronted || single_active(&now) != Some(0) || !is_front(wa) {
        t.check(
            "blocked",
            false,
            format!(
                "准备失败：前台不是测试窗口或第 1 页不是当前 front={fronted} {}",
                tab_summary(&now)
            ),
        );
        return false;
    }
    let r = window_rect(wa);
    let (x, y) = (r.x + r.w / 2, r.y + r.h * 2 / 3);
    // 点击点必须在显示器工作区内、且下方的顶层窗口是测试窗口：窗口伸出屏幕时，
    // 屏幕外的点会被夹到屏幕边缘（实测落到任务栏上，打开了其他应用）。
    let (on_screen, under_class) = {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GA_ROOT, GetAncestor, GetClassNameW, WindowFromPoint,
        };
        let pt = POINT { x, y };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut class = [0u16; 128];
        // SAFETY: 只读查询点击点所在显示器的工作区、点下方的顶层窗口与类名，结构体与缓冲区有效。
        unsafe {
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONULL);
            let in_work = !mon.is_invalid()
                && GetMonitorInfoW(mon, &mut info).as_bool()
                && (info.rcWork.left..info.rcWork.right).contains(&x)
                && (info.rcWork.top..info.rcWork.bottom).contains(&y);
            let root = GetAncestor(WindowFromPoint(pt), GA_ROOT);
            let n = GetClassNameW(root, &mut class).max(0) as usize;
            (in_work && root == wa, String::from_utf16_lossy(&class[..n]))
        }
    };
    if !on_screen {
        t.check(
            "blocked",
            false,
            format!("点击点不在工作区内的测试窗口上，不点击 ({x},{y}) under_class={under_class} rect={r:?}"),
        );
        return false;
    }
    click_at(x, y);
    std::thread::sleep(Duration::from_millis(400));
    let (after_click, after_click_class) = front_within(wa);
    let Some(target) = tab_target(a, &now, 0) else {
        t.check("blocked", false, "读不到第 1 页");
        return false;
    };
    let (res, took) = close_tab_now(app, target);
    let (front_is_test, front_class) = front_within(wa);
    if matches!(res, TabClose::Blocked) && front_is_test {
        keys(&[(0x1B, true), (0x1B, false)]);
        std::thread::sleep(Duration::from_millis(600));
    }
    let (after, _) = read_tabs_of(app, a);
    let kept = tab_list(&after).iter().any(|x| x.id == target.id);
    t.check(
        "blocked",
        matches!(res, TabClose::Blocked) && front_is_test && kept,
        format!(
            "{} {} ms click_front={after_click}/{after_click_class} front_is_test={front_is_test} front_class={front_class} kept={kept}",
            close_name(&res),
            took.as_millis()
        ),
    );
    true
}
