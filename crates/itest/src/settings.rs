//! 经 IPC 以设置窗口身份连接正在运行的 TabTile。
//!
//! `product-login <status|on|off> [配置文件]`：读或改产品本身的登录时启动（地址由配置文件求得，缺省为产品的默认配置路径），
//! 打印 `product-login: login_item=<..>`。
//! `ui-click <x> <y>`：在屏幕坐标处单击一次（macOS 为全局点，Windows 为物理像素），供手动冒烟时操作虚拟机里的设置窗口。
//! `settings`：设置连接、即时生效、录制、导入、菜单栏图标与转发的端到端用例。

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tabtile_core::action::{Action, Command};
use tabtile_core::binding::BindingTarget;
use tabtile_core::config::{Config, Language, parse, to_value};
use tabtile_core::shortcut::Shortcut;
use tabtile_core::switcher::{Exception, NoIntercept};
use tabtile_ipc::{ClientMsg, LoginState, PROTOCOL, RecordOutcome, Role, ServerMsg};

#[cfg(target_os = "macos")]
use crate::mac as sys;
use crate::record::{Mod, chord};
use crate::switcher::{App, base_config, plat};
#[cfg(windows)]
use crate::win as sys;
use crate::{Cases, harness, out};

/// 以设置窗口身份连接 `config` 对应的实例：发出 Hello，返回发送端与“按超时读下一条消息”的接收通道。
pub(crate) fn connect_settings(
    config: &std::path::Path,
) -> Option<(tabtile_ipc::Sender, mpsc::Receiver<ServerMsg>)> {
    let id = tabtile_ipc::config_identity(config).ok()?;
    let (mut tx, mut rx) = match tabtile_ipc::connect(&tabtile_ipc::endpoint_for(&id)) {
        Ok(pair) => pair,
        Err(e) => {
            out!("diag: 连接 TabTile 失败：{e}");
            return None;
        }
    };
    tx.send(&ClientMsg::Hello {
        protocol: PROTOCOL,
        role: Role::Settings,
    })
    .ok()?;
    let (msg_tx, msg_rx) = mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(m)) = rx.recv::<ServerMsg>() {
            if msg_tx.send(m).is_err() {
                return;
            }
        }
    });
    Some((tx, msg_rx))
}

/// 等到 `ack` 匹配的状态（`ack` 为 `None` 时取第一条状态），途中的错误一并返回。
pub(crate) fn wait_state(
    rx: &mpsc::Receiver<ServerMsg>,
    ack: Option<u64>,
) -> Option<(tabtile_ipc::State, Vec<String>)> {
    let mut errors = Vec::new();
    while let Ok(m) = rx.recv_timeout(Duration::from_secs(5)) {
        match m {
            ServerMsg::State { ack: a, state } if ack.is_none() || a == ack => {
                return Some((*state, errors));
            }
            ServerMsg::Error { message } => errors.push(message),
            _ => {}
        }
    }
    None
}

pub fn product_login(args: &[String]) -> bool {
    let config = args.get(1).map_or_else(
        || tabtile_platform::config_dir().join("config.json"),
        PathBuf::from,
    );
    let Some((mut tx, rx)) = connect_settings(&config) else {
        return false;
    };
    let Some((state, _)) = wait_state(&rx, None) else {
        out!("diag: 没有收到状态");
        return false;
    };
    let enabled = match args.first().map(String::as_str) {
        Some("on") => true,
        Some("off") => false,
        _ => {
            out!("product-login: login_item={:?}", state.login_item);
            return !matches!(state.login_item, LoginState::Error { .. });
        }
    };
    if tx
        .send(&ClientMsg::SetLoginItem { seq: 1, enabled })
        .is_err()
    {
        return false;
    }
    let Some((state, errors)) = wait_state(&rx, Some(1)) else {
        out!("diag: 没有收到确认");
        return false;
    };
    out!(
        "product-login: login_item={:?} errors={errors:?}",
        state.login_item
    );
    errors.is_empty()
}

/// 手动冒烟用：注入一次组合键。`mods` 用逗号分隔（ctrl、alt、shift、cmd；Windows 上 cmd 为 Win；`-` 表示不带修饰键），
/// `keys` 为平台键码（十进制，或 0x 开头的十六进制），多个用逗号分隔时依次按下。
pub fn ui_chord(args: &[String]) -> bool {
    use crate::record::{Mod, chord};
    let mods: Option<Vec<Mod>> = args.first().map_or(Some(Vec::new()), |m| {
        m.split(',')
            .filter(|v| !v.is_empty() && *v != "-")
            .map(|v| match v {
                "ctrl" => Some(Mod::Ctrl),
                "alt" => Some(Mod::Alt),
                "shift" => Some(Mod::Shift),
                "cmd" => Some(Mod::Cmd),
                _ => None,
            })
            .collect()
    });
    let keys: Option<Vec<u16>> = args.get(1).and_then(|ks| {
        ks.split(',')
            .map(|k| match k.strip_prefix("0x") {
                Some(h) => u16::from_str_radix(h, 16).ok(),
                None => k.parse().ok(),
            })
            .collect()
    });
    let (Some(mods), Some(keys)) = (mods, keys) else {
        out!("用法：ui-chord <ctrl,alt,shift,cmd> <键码[,键码…]>");
        return false;
    };
    // Windows：等发起命令的控制台窗口关掉，按键才会送到原来的前台窗口。
    #[cfg(windows)]
    std::thread::sleep(std::time::Duration::from_millis(1500));
    for key in &keys {
        chord(&mods, Some(*key));
    }
    out!("ui-chord: {} {keys:x?}", args[0]);
    true
}

/// 手动冒烟用：在 (x, y) 处向下滚动 `n` 格。
pub fn ui_wheel(args: &[String]) -> bool {
    let nums: Vec<i32> = args.iter().filter_map(|v| v.parse().ok()).collect();
    let [x, y, n] = nums[..] else {
        out!("用法：ui-wheel <x> <y> <格数>");
        return false;
    };
    tabtile_platform::init_process();
    #[cfg(target_os = "macos")]
    {
        crate::mac_switcher::mouse_at(x, y, false);
        for _ in 0..n {
            crate::mac_switcher::wheel(-1);
        }
    }
    #[cfg(windows)]
    {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        crate::win_switcher::cursor_to(x, y);
        for _ in 0..n {
            crate::win_switcher::wheel(-120);
        }
    }
    out!("ui-wheel: {x},{y} x{n}");
    true
}

/// 手动冒烟用：点击 (x, y)，可在其后注入一次组合键（参数同 `ui-chord`）。
pub fn ui_click(args: &[String]) -> bool {
    let (Some(x), Some(y)) = (
        args.first().and_then(|v| v.parse().ok()),
        args.get(1).and_then(|v| v.parse().ok()),
    ) else {
        out!("用法：ui-click <x> <y>");
        return false;
    };
    // Windows 上声明 Per-Monitor V2，坐标才是物理像素。
    tabtile_platform::init_process();
    #[cfg(target_os = "macos")]
    {
        // 本程序经 open 启动时会抢走前台，设置窗口的第一次点击只会用来激活窗口：先把设置进程切回前台。
        let pids = std::process::Command::new("pgrep")
            .args(["-x", "tabtile-settings"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        if let Some(pid) = pids.lines().find_map(|p| p.trim().parse::<u32>().ok()) {
            settings_to_front(pid);
        }
        crate::mac_switcher::mouse_at(x, y, true);
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, WindowFromPoint,
        };
        // 诊断：点下位置的窗口与当前前台窗口（类名、进程号），用于判断点击是否被别的窗口挡住。
        let describe = |hwnd| {
            let mut pid = 0u32;
            let mut class = [0u16; 128];
            // SAFETY: 只读查询窗口所属进程与类名。
            let n = unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                GetClassNameW(hwnd, &mut class)
            };
            let n = usize::try_from(n).unwrap_or(0);
            format!("{} pid={pid}", String::from_utf16_lossy(&class[..n]))
        };
        // 经计划任务启动本程序时，发起命令的控制台窗口会短暂留在前台并可能盖住点击位置，先等它关掉。
        std::thread::sleep(std::time::Duration::from_millis(1500));
        // SAFETY: 只读查询。
        let (under, front) = unsafe { (WindowFromPoint(POINT { x, y }), GetForegroundWindow()) };
        out!("diag: under={} front={}", describe(under), describe(front));
        crate::win_switcher::click_at(x, y);
    }
    out!("ui-click: {x},{y}");
    // 可选的组合键：点击（开始录制）后在同一进程里注入，避免另起进程时前台变化取消录制。
    if args.len() >= 4 {
        std::thread::sleep(std::time::Duration::from_millis(800));
        return ui_chord(&args[2..]);
    }
    true
}

// ---- `settings` 子命令：设置连接、即时生效、录制、导入、菜单栏图标与转发的端到端用例 ----
//
// 每个用例用独立的被测实例与配置目录（`switcher::App`）。测试进程以 `Role::Settings` 连接；涉及真实设置窗口的用例
// 经第二个实例转发打开。发 `Record` 后都先等到本次目标的 `ipc: record start` 再注入按键。

/// 用例里用到的平台键码与组合。
#[cfg(target_os = "macos")]
mod keys {
    use crate::record::Mod;
    pub const Y: u16 = 0x10;
    pub const H: u16 = 0x04;
    pub const O: u16 = 0x1F;
    pub const Q: u16 = 0x0C;
    pub const ESC: u16 = 0x35;
    pub const RETURN: u16 = 0x24;
    /// 新增一套切换器时录的组合：⌃`（⌘` 已是默认第三套）。
    pub const NEW_SET: (Mod, u16, &str) = (Mod::Ctrl, 0x32, "ctrl+grave");
    /// 测试宿主收到 Q 时按键日志里的片段（任一即可）。
    pub const HOST_GOT_Q: &[&str] = &["keycode=12 "];
    /// 关闭设置窗口的组合：⌘W。
    pub const CLOSE: (Mod, u16) = (Mod::Cmd, 0x0D);
}
#[cfg(windows)]
mod keys {
    use crate::record::Mod;
    pub const Y: u16 = 0x59;
    pub const H: u16 = 0x48;
    pub const O: u16 = 0x4F;
    pub const Q: u16 = 0x51;
    pub const ESC: u16 = 0x1B;
    pub const RETURN: u16 = 0x0D;
    /// 新增一套切换器时录的组合：Alt+F1。
    pub const NEW_SET: (Mod, u16, &str) = (Mod::Alt, 0x70, "alt+f1");
    /// 中文输入法开启时宿主收到的是输入法处理键 VK_PROCESSKEY（229），同样算收到。
    pub const HOST_GOT_Q: &[&str] = &["vk=81 ", "vk=229 "];
    /// 另一个应用（录制时先放到前台）。用画图：启动是空白画布，不会像记事本那样恢复上次打开的用户文件。
    pub const OTHER_APP: &str = "mspaint.exe";
    /// 关闭设置窗口的组合：Ctrl+W。
    pub const CLOSE: (Mod, u16) = (Mod::Ctrl, 0x57);
}

/// 用例组合的修饰键：Ctrl+Alt+Shift（两个平台默认配置都未使用）。
const MODS: [Mod; 3] = [Mod::Ctrl, Mod::Alt, Mod::Shift];
/// 组合 A（贴上）、B（贴下，空闲）、被其他进程占用的组合。
const A: &str = "ctrl+alt+shift+y";
const B: &str = "ctrl+alt+shift+h";
const OCCUPIED: &str = "ctrl+alt+shift+o";

fn sc(s: &str) -> Shortcut {
    s.parse().expect("测试组合合法")
}

/// 基础配置上把 `move_up` 绑到 A。
fn with_move_up() -> Config {
    let mut cfg = base_config();
    cfg.bindings.insert(Action::MoveUp, Some(sc(A)));
    cfg
}

/// 以设置窗口身份连上被测实例后的会话。
struct Session {
    tx: tabtile_ipc::Sender,
    rx: mpsc::Receiver<ServerMsg>,
    seq: u64,
}

impl Session {
    /// 连接并等到第一份状态。
    fn open(app: &App) -> Option<(Session, tabtile_ipc::State)> {
        let (tx, rx) = connect_settings(&app.config)?;
        let (state, _) = wait_state(&rx, None)?;
        Some((Session { tx, rx, seq: 0 }, state))
    }

    fn next(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// 整份提交配置并等到确认。
    fn apply(&mut self, cfg: &Config) -> Option<tabtile_ipc::State> {
        let seq = self.next();
        self.tx
            .send(&ClientMsg::Apply {
                seq,
                config: to_value(cfg),
            })
            .ok()?;
        wait_state(&self.rx, Some(seq)).map(|(s, _)| s)
    }

    /// 发起录制，等到常驻进程写出本次目标的 `ipc: record start`（录制已开始）后返回请求序号。
    fn record(&mut self, app: &App, target: BindingTarget) -> Option<u64> {
        let from = app.mark();
        let seq = self.next();
        self.tx.send(&ClientMsg::Record { seq, target }).ok()?;
        app.wait(
            from,
            &format!("ipc: record start target={target:?} token="),
            Duration::from_secs(3),
        )?;
        Some(seq)
    }

    /// 等到录制结果与其后的确认状态。
    fn outcome(&self, seq: u64) -> Option<(RecordOutcome, tabtile_ipc::State)> {
        let mut got = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while let Ok(m) = self
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            match m {
                ServerMsg::Recorded { outcome } => got = Some(outcome),
                ServerMsg::State { ack, state } if ack == Some(seq) => {
                    return got.map(|o| (o, *state));
                }
                _ => {}
            }
        }
        None
    }
}

/// `ipc-client <配置文件> <动作>`（供 `settings` 用例在子进程里使用，进程退出即断开连接）：以设置窗口身份连接后，
/// `icon-off` / `icon-on` 在当前配置上改菜单栏图标并等到确认后退出；`record-hold` 发起一次录制（贴下）后保持连接，
/// 直到标准输入关闭或被结束。
pub fn ipc_client(args: &[String]) -> bool {
    let (Some(config), Some(action)) = (args.first(), args.get(1)) else {
        out!("用法：ipc-client <配置文件> <icon-off|icon-on|record-hold>");
        return false;
    };
    let Some((mut tx, rx)) = connect_settings(Path::new(config)) else {
        return false;
    };
    let Some((state, _)) = wait_state(&rx, None) else {
        return false;
    };
    match action.as_str() {
        "icon-off" | "icon-on" => {
            let mut cfg = parse(&state.config.to_string()).config;
            cfg.menu_icon = action == "icon-on";
            let sent = tx
                .send(&ClientMsg::Apply {
                    seq: 1,
                    config: to_value(&cfg),
                })
                .is_ok();
            sent && wait_state(&rx, Some(1)).is_some()
        }
        "record-hold" => {
            let sent = tx
                .send(&ClientMsg::Record {
                    seq: 1,
                    target: BindingTarget::Action(Action::MoveDown),
                })
                .is_ok();
            out!("ipc-client: sent={sent}");
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            sent
        }
        _ => false,
    }
}

/// 在子进程里运行 `ipc-client`（标准输入为管道，结束子进程即断开连接）。
fn client(config: &Path, action: &str) -> Option<std::process::Child> {
    let exe = std::env::current_exe().ok()?;
    std::process::Command::new(exe)
        .arg("ipc-client")
        .arg(config)
        .arg(action)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .ok()
}

/// 运行一次 `ipc-client` 并等它结束，返回是否成功。
fn client_ok(config: &Path, action: &str) -> bool {
    client(config, action)
        .and_then(|mut c| c.wait().ok())
        .is_some_and(|st| st.success())
}

/// 等到前台应用不是测试宿主与测试驱动（另一个应用已到前台），最多 3 秒。
fn wait_other_front(not: &[u32]) -> bool {
    harness::wait_until(Duration::from_secs(3), || {
        plat::front_pid().is_some_and(|p| !not.contains(&p) && p != std::process::id())
    })
}

/// 结束本测试打开的全部测试宿主：`sys::open_host` 打开的宿主由 `sys::close_hosts` 关闭（Windows 登记在 `win.rs`），
/// 切换器测试辅助打开的由 `plat::kill_all` 关闭。macOS 的关闭要在主线程进行。
fn close_all_hosts() {
    harness::on_main(|_| sys::close_hosts());
    plat::kill_all();
}

/// 一个用例的被测实例（独立目录）。
pub(crate) fn case_app(root: &Path, name: &str) -> App {
    let dir = root.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    App {
        config: dir.join("config.json"),
        log: dir.join("logs").join("tabtile.log"),
        pid: None,
    }
}

/// 用同一配置再运行一次常驻程序（转发“打开设置”），返回退出码。
fn second_instance(config: &Path) -> Option<i32> {
    #[cfg(target_os = "macos")]
    let exe = crate::mac::host_app()
        .with_file_name("TabTile.app")
        .join("Contents/MacOS/tabtile");
    #[cfg(windows)]
    let exe = std::env::current_exe().ok()?.with_file_name("tabtile.exe");
    std::process::Command::new(exe)
        .arg("--config")
        .arg(config)
        .status()
        .ok()?
        .code()
}

/// 结束全部设置进程（测试结束或开始前清理残留窗口）。
fn kill_settings_processes() {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/pkill")
        .args(["-f", "tabtile-settings"])
        .status();
    #[cfg(windows)]
    let _ = std::process::Command::new("taskkill")
        .args(["/f", "/im", "tabtile-settings.exe"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    std::thread::sleep(Duration::from_millis(300));
}

/// 把设置进程的窗口切到前台，返回前台是否确实是它。
#[cfg(target_os = "macos")]
fn settings_to_front(pid: u32) -> bool {
    use objc2_application_services::AXUIElement;
    use objc2_core_foundation::{CFBoolean, CFString};
    let pid = pid as i32;
    // 经 open 启动的本程序激活是异步的，可能晚于置前：反复置前，直到前台确实是设置进程（最多约 3 秒）。
    for _ in 0..10 {
        // SAFETY: 为有效进程号创建应用 AX 元素，并写入布尔属性 AXFrontmost。
        unsafe {
            AXUIElement::new_application(pid)
                .set_attribute_value(&CFString::from_str("AXFrontmost"), CFBoolean::new(true));
        }
        std::thread::sleep(Duration::from_millis(300));
        let front = objc2_app_kit::NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map_or(0, |a| a.processIdentifier());
        if front == pid {
            return true;
        }
    }
    false
}

/// 把设置进程的窗口切到前台（点标题栏），返回前台窗口是否属于它。
#[cfg(windows)]
fn settings_to_front(pid: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let Some(f) = host_frame("TabTile 设置") else {
        return false;
    };
    plat::click_at(f.x + f.w / 2, f.y + 15);
    std::thread::sleep(Duration::from_millis(500));
    let mut owner = 0u32;
    // SAFETY: 只读查询前台窗口所属进程。
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut owner)) };
    owner == pid
}

/// 进程是否存在。
fn pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "macos")]
    // SAFETY: 信号 0 只检查进程是否存在。
    return unsafe { libc::kill(pid as i32, 0) } == 0;
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: 只读打开进程查询退出码，用后关闭句柄。
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut code = 0u32;
            let running = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
            let _ = CloseHandle(h);
            running
        }
    }
}

/// 日志行里 `pid=` 之后的进程号。
fn pid_in(line: &str) -> Option<u32> {
    line.split("pid=")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// 是否出现标题为“TabTile 设置”的窗口（最多等 `timeout`）。
fn settings_window(timeout: Duration) -> bool {
    harness::wait_until(timeout, || {
        harness::on_main(|_| tabtile_platform::snapshot())
            .windows
            .iter()
            .any(|w| w.title == "TabTile 设置")
    })
}

/// 测试宿主：在主线程打开、放到起始位置并置前，返回起始外框。宿主窗口按标题在主线程里查找与操作
/// （macOS 的辅助函数要在主线程运转运行循环，本测试线程不能直接调用）。
fn host(title: &'static str, keys_log: &Path) -> Option<tabtile_platform::Rect> {
    let log = keys_log.to_string_lossy().into_owned();
    harness::on_main(move |_| {
        let w = sys::open_host(title, &["--log-keys", &log])?;
        let work = tabtile_platform::displays().first()?.work;
        let start = tabtile_platform::Rect {
            x: work.x + 200,
            y: work.y + 150,
            w: 800,
            h: 600,
        };
        let _ = tabtile_platform::set_frame(&w, start);
        sys::activate(title);
        Some(start)
    })
}

/// 宿主窗口所属进程号。
fn host_pid(title: &'static str) -> Option<u32> {
    harness::on_main(move |_| {
        tabtile_platform::snapshot()
            .windows
            .iter()
            .find(|w| w.title == title)
            .map(|w| w.pid)
    })
}

/// 宿主外框内一个最上层窗口属于宿主进程的点（宿主可能被其他应用的窗口部分遮住）；Windows 取中心
/// （另一个应用的窗口已挪开）。
#[cfg(windows)]
fn click_point(_pid: u32, f: tabtile_platform::Rect) -> Option<(i32, i32)> {
    Some((f.x + f.w / 2, f.y + f.h / 2))
}

/// macOS：按在屏普通窗口（层级 0）的前后顺序，在宿主外框内 5×5 个候选点里取第一个最上层窗口属于 `pid` 的点。
#[cfg(target_os = "macos")]
fn click_point(pid: u32, f: tabtile_platform::Rect) -> Option<(i32, i32)> {
    use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CFType};
    use objc2_core_graphics::{
        CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowBounds, kCGWindowLayer,
        kCGWindowOwnerPID,
    };
    let list = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0)?;
    // SAFETY: 数组元素都是 CFDictionary<CFString, CFType>；键为 CoreGraphics 常量。
    let (list, k_pid, k_layer, k_bounds) = unsafe {
        let list: &CFArray<CFDictionary<CFString, CFType>> = list.cast_unchecked();
        (list, kCGWindowOwnerPID, kCGWindowLayer, kCGWindowBounds)
    };
    let num = |d: &CFDictionary<CFString, CFType>, k: &CFString| {
        d.get(k)
            .and_then(|v| v.downcast::<CFNumber>().ok())
            .and_then(|n| n.as_f64())
    };
    // 前后顺序的 (进程号, x, y, 宽, 高)。
    let windows: Vec<(f64, [f64; 4])> = list
        .iter()
        .filter(|w| num(w, k_layer) == Some(0.0))
        .filter_map(|w| {
            let b = w.get(k_bounds)?.downcast::<CFDictionary>().ok()?;
            // SAFETY: 窗口外框字典的键值都是 CFString 与 CFNumber。
            let b: &CFDictionary<CFString, CFType> = unsafe { b.cast_unchecked() };
            let v = |k: &str| num(b, &CFString::from_str(k));
            Some((
                num(&w, k_pid)?,
                [v("X")?, v("Y")?, v("Width")?, v("Height")?],
            ))
        })
        .collect();
    (1..6)
        .flat_map(|j| (1..6).map(move |i| (f.x + f.w * i / 6, f.y + f.h * j / 6)))
        .find(|&(x, y)| {
            let (px, py) = (f64::from(x), f64::from(y));
            windows
                .iter()
                .find(|(_, [wx, wy, ww, wh])| {
                    px >= *wx && px < wx + ww && py >= *wy && py < wy + wh
                })
                .is_some_and(|(owner, _)| *owner == f64::from(pid))
        })
}

/// 宿主窗口当前外框。
fn host_frame(title: &'static str) -> Option<tabtile_platform::Rect> {
    harness::on_main(move |_| {
        tabtile_platform::find_window(title)
            .and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| i.frame)
    })
}

/// 按 A 后宿主是否贴到上沿（按核心布局算出的期望外框）：先把宿主放回起始位置并置前。
fn move_up_works(
    cfg: &Config,
    title: &'static str,
    start: tabtile_platform::Rect,
) -> (bool, String) {
    let cfg = cfg.clone();
    let want = harness::on_main(move |_| {
        let w = tabtile_platform::find_window(title)?;
        let _ = tabtile_platform::set_frame(&w, start);
        sys::activate(title);
        crate::layout::expected(Command::Action(Action::MoveUp), &cfg, 0, Some(start))
    });
    std::thread::sleep(Duration::from_millis(200));
    chord(&MODS, Some(keys::Y));
    let (ok, got) = harness::on_main(move |_| match tabtile_platform::find_window(title) {
        Some(w) => crate::hotkeys::wait_rect(&w, want),
        None => (false, None),
    });
    (ok, format!("want={want:?} got={got:?}"))
}

/// macOS：常驻进程 `pid` 是否有菜单栏图标（辅助功能属性 `AXExtrasMenuBar` 下有子项）。
/// 菜单栏额外项不出现在该进程的 CGWindowList 窗口里（实测），只能经辅助功能读取。
#[cfg(target_os = "macos")]
fn icon_present(pid: u32) -> bool {
    harness::on_main(move |_| {
        use objc2_application_services::{AXError, AXUIElement};
        use objc2_core_foundation::{CFArray, CFRetained, CFString, CFType};
        use std::ptr::NonNull;
        let copy = |el: &AXUIElement, name: &str| -> Option<CFRetained<CFType>> {
            let mut v: *const CFType = std::ptr::null();
            // SAFETY: 输出指针有效；成功时得到 +1 引用，交给 CFRetained 管理。
            unsafe {
                let err = el.copy_attribute_value(&CFString::from_str(name), NonNull::from(&mut v));
                if err != AXError::Success || v.is_null() {
                    return None;
                }
                Some(CFRetained::from_raw(NonNull::new_unchecked(
                    v as *mut CFType,
                )))
            }
        };
        // SAFETY: 为任意 pid 创建应用元素是安全的；进程不存在时读取失败。
        let app = unsafe { AXUIElement::new_application(pid as i32) };
        copy(&app, "AXExtrasMenuBar")
            .and_then(|bar| bar.downcast::<AXUIElement>().ok())
            .and_then(|bar| copy(&bar, "AXChildren"))
            .and_then(|kids| kids.downcast::<CFArray>().ok())
            .is_some_and(|kids| {
                // SAFETY: AXChildren 的元素都是 CF 对象。
                let kids: &CFArray<CFType> = unsafe { kids.cast_unchecked() };
                kids.iter().count() > 0
            })
    })
}

/// Windows：常驻进程 `pid` 的主窗口（类名 TabTileMain）；测试驱动自己也可能有同类窗口，按进程号选定。
#[cfg(windows)]
fn main_window(pid: u32) -> Option<usize> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};
    use windows::core::w;
    let mut after = None;
    loop {
        // SAFETY: 只读枚举顶层窗口并查询所属进程。
        let hwnd = unsafe { FindWindowExW(None, after, w!("TabTileMain"), None) }.ok()?;
        let mut owner = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        if owner == pid {
            return Some(hwnd.0 as usize);
        }
        after = Some(hwnd);
    }
}

/// Windows：托盘图标是否存在（`Shell_NotifyIconGetRect` 成功即存在；uID 与常驻进程一致为 1）。
#[cfg(windows)]
fn icon_present(hwnd: usize) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};
    let id = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: HWND(hwnd as *mut _),
        uID: 1,
        ..Default::default()
    };
    // SAFETY: 只读查询托盘图标位置。
    unsafe { Shell_NotifyIconGetRect(&id) }.is_ok()
}

/// 在本进程注册一个全局热键（模拟“被其他程序占用”），返回注销函数。
#[cfg(target_os = "macos")]
fn occupy(key: u16) -> Option<Box<dyn FnOnce()>> {
    use std::ffi::c_void;
    #[repr(C)]
    struct HotKeyId {
        signature: u32,
        id: u32,
    }
    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn GetApplicationEventTarget() -> *mut c_void;
        fn RegisterEventHotKey(
            code: u32,
            mods: u32,
            id: HotKeyId,
            target: *mut c_void,
            options: u32,
            out: *mut *mut c_void,
        ) -> i32;
        fn UnregisterEventHotKey(r: *mut c_void) -> i32;
    }
    // controlKey | optionKey | shiftKey
    const MODS: u32 = 0x1000 | 0x0800 | 0x0200;
    let r = harness::on_main(move |_| {
        let mut r: *mut c_void = std::ptr::null_mut();
        // SAFETY: 在主线程以应用事件目标注册一个热键；`r` 接收句柄。
        let st = unsafe {
            RegisterEventHotKey(
                u32::from(key),
                MODS,
                HotKeyId {
                    signature: u32::from_be_bytes(*b"tbit"),
                    id: 1,
                },
                GetApplicationEventTarget(),
                0,
                &mut r,
            )
        };
        (st == 0).then_some(r as usize)
    })?;
    Some(Box::new(move || {
        harness::on_main(move |_| {
            // SAFETY: 注销本进程注册的热键句柄。
            unsafe { UnregisterEventHotKey(r as *mut c_void) };
        });
    }))
}

#[cfg(windows)]
fn occupy(key: u16) -> Option<Box<dyn FnOnce()>> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
    };
    // SAFETY: 为本线程注册一个热键（不需要窗口）。
    unsafe {
        RegisterHotKey(
            None,
            0x7A01,
            MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
            u32::from(key),
        )
    }
    .ok()?;
    Some(Box::new(|| {
        // SAFETY: 注销本线程注册的热键。
        let _ = unsafe { UnregisterHotKey(None, 0x7A01) };
    }))
}

/// 把另一个应用放到前台，且不让它的窗口盖住测试宿主的点击位置：macOS 打开计算器（窗口小，点击时另取未遮挡的点），
/// 结束时正常退出；Windows 启动画图，确认前台窗口属于这次启动的进程后把它挪到主屏右下角，结束时只关闭这次启动的实例。
/// 返回结束它的函数。
pub(crate) fn other_app_front() -> Box<dyn FnOnce()> {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/open")
            .args(["-a", "Calculator"])
            .status();
        std::thread::sleep(Duration::from_millis(1500));
        Box::new(|| {
            harness::on_main(|_| {
                use objc2_app_kit::NSRunningApplication;
                use objc2_foundation::NSString;
                for a in NSRunningApplication::runningApplicationsWithBundleIdentifier(
                    &NSString::from_str("com.apple.calculator"),
                )
                .iter()
                {
                    a.terminate();
                }
            });
        })
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, SWP_NOACTIVATE,
            SWP_NOZORDER, SetWindowPos, WM_CLOSE,
        };
        // 只认这次启动的画图子进程：它的顶层窗口归该进程所有（虚拟机实测窗口类 MSPaintApp）。
        // 启动失败或等不到它的窗口到前台时不挪、不关任何窗口，调用方的前台检查会判失败。
        let Ok(mut child) = std::process::Command::new(keys::OTHER_APP).spawn() else {
            return Box::new(|| {});
        };
        let pid = child.id();
        // 前台窗口及其所属进程号（在同一时刻读取，避免挪到中途换上来的其他窗口）。
        let front = || {
            // SAFETY: 只读取当前前台窗口句柄与所属进程号。
            unsafe {
                let h = GetForegroundWindow();
                let mut owner = 0u32;
                GetWindowThreadProcessId(h, Some(&mut owner));
                (h, owner)
            }
        };
        let mut window: Option<HWND> = None;
        harness::wait_until(Duration::from_secs(5), || {
            let (h, owner) = front();
            if owner == pid {
                window = Some(h);
            }
            window.is_some()
        });
        if let (Some(h), Some(work)) =
            (window, tabtile_platform::displays().first().map(|d| d.work))
        {
            // SAFETY: h 已核对属于本次启动的画图进程；只改位置大小，不改变层叠与激活状态。
            let _ = unsafe {
                SetWindowPos(
                    h,
                    None,
                    work.right() - 420,
                    work.bottom() - 320,
                    400,
                    300,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }
        let raw = window.map(|h| h.0 as usize);
        Box::new(move || {
            // 先请求本次启动的窗口正常关闭（空白画布不会提示保存），仍在运行再结束这个子进程。
            if let Some(raw) = raw {
                // SAFETY: 向本次启动的画图窗口投递关闭消息，参数只含整数。
                let _ = unsafe {
                    PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0))
                };
            }
            let closed = harness::wait_until(Duration::from_secs(3), || {
                child.try_wait().ok().flatten().is_some()
            });
            if !closed {
                let _ = child.kill();
                let _ = child.wait();
            }
        })
    }
}

/// `settings` 子命令。
pub fn settings_e2e() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        let root = std::env::temp_dir().join("tabtile-itest-settings");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(&root);
        close_all_hosts();
        #[cfg(windows)]
        first_run_welcome(&mut c, &root);
        language_switch(&mut c, &root);
        connection_cases(&mut c, &root);
        record_cases(&mut c, &root);
        #[cfg(target_os = "macos")]
        cmdtab_case(&mut c, &root);
        import_cases(&mut c, &root);
        icon_cases(&mut c, &root);
        forward_cases(&mut c, &root);
        plat::stop_app();
        close_all_hosts();
        out!("settings: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// 连接、即时生效、重启后仍生效、连续提交。
fn connection_cases(c: &mut Cases, root: &Path) {
    let mut app = case_app(root, "connect");
    if app.start(c, "state_on_connect", &base_config(), &[]) {
        let file = std::fs::read_to_string(&app.config)
            .ok()
            .map(|t| parse(&t).config);
        match Session::open(&app) {
            Some((_s, state)) => {
                let same = file.as_ref() == Some(&parse(&state.config.to_string()).config);
                c.check(
                    "state_on_connect",
                    same && state.version == env!("CARGO_PKG_VERSION"),
                    format!("version={} same_config={same}", state.version),
                );
            }
            None => c.check("state_on_connect", false, "连不上或没有状态"),
        }
    }

    let mut app = case_app(root, "apply");
    let keys_log = root.join("apply-keys.log");
    if app.start(c, "apply_takes_effect", &base_config(), &[]) {
        let hosted = host("tabtile-set-A", &keys_log);
        let session = Session::open(&app);
        match (hosted, session) {
            (Some(start), Some((mut s, _))) => {
                let from = app.mark();
                let cfg = with_move_up();
                let acked = s.apply(&cfg).is_some();
                let applied = app.wait(from, "ipc: apply ok", ACTION_WAIT).is_some();
                let (moved, detail) = move_up_works(&cfg, "tabtile-set-A", start);
                c.check(
                    "apply_takes_effect",
                    acked && applied && moved,
                    format!("acked={acked} applied={applied} {detail}"),
                );
            }
            _ => c.check("apply_takes_effect", false, "宿主或连接失败"),
        }
    }

    let mut app = case_app(root, "persist");
    if app.start(c, "apply_persists", &base_config(), &[]) {
        let cfg = with_move_up();
        let acked = Session::open(&app)
            .and_then(|(mut s, _)| s.apply(&cfg))
            .is_some();
        let before = std::fs::read(&app.config).ok();
        let restarted = app.restart(c, "apply_persists");
        let unchanged = std::fs::read(&app.config).ok() == before;
        match host("tabtile-set-A", &keys_log) {
            Some(start) if restarted => {
                let (moved, detail) = move_up_works(&cfg, "tabtile-set-A", start);
                c.check(
                    "apply_persists",
                    acked && unchanged && moved,
                    format!("acked={acked} unchanged={unchanged} {detail}"),
                );
            }
            _ => c.check("apply_persists", false, format!("restarted={restarted}")),
        }
    }

    let mut app = case_app(root, "rapid");
    if app.start(c, "rapid_applies_both_kept", &base_config(), &[]) {
        let ok = Session::open(&app).and_then(|(mut s, _)| {
            let first = with_move_up();
            let mut second = first.clone();
            second.bindings.insert(Action::MoveDown, Some(sc(B)));
            for (seq, cfg) in [(1, &first), (2, &second)] {
                s.tx.send(&ClientMsg::Apply {
                    seq,
                    config: to_value(cfg),
                })
                .ok()?;
            }
            let (state, _) = wait_state(&s.rx, Some(2))?;
            let both = |c: &Config| {
                c.bindings.get(&Action::MoveUp) == Some(&Some(sc(A)))
                    && c.bindings.get(&Action::MoveDown) == Some(&Some(sc(B)))
            };
            let in_state = both(&parse(&state.config.to_string()).config);
            let in_file =
                std::fs::read_to_string(&app.config).is_ok_and(|t| both(&parse(&t).config));
            Some((in_state, in_file))
        });
        c.check(
            "rapid_applies_both_kept",
            ok == Some((true, true)),
            format!("(state, file)={ok:?}"),
        );
    }
}

/// 单个动作或日志等待的上限。
const ACTION_WAIT: Duration = Duration::from_secs(2);

/// 录制：保存、重复、取消、新增一套，被其他程序占用，断开连接与切换前台后恢复。
fn record_cases(c: &mut Cases, root: &Path) {
    let mut app = case_app(root, "record");
    if app.start(c, "record_cases", &with_move_up(), &[]) {
        let _ = host("tabtile-set-R", &root.join("record-r-keys.log"));
        std::thread::sleep(Duration::from_millis(800));
        if let Some((mut s, _)) = Session::open(&app) {
            let down = BindingTarget::Action(Action::MoveDown);
            let run = |s: &mut Session, target, inject: &dyn Fn()| {
                let seq = s.record(&app, target)?;
                inject();
                s.outcome(seq)
            };
            let saved = run(&mut s, down, &|| chord(&MODS, Some(keys::H)));
            c.check(
                "record_saved",
                matches!(&saved, Some((RecordOutcome::Saved { shortcut }, _)) if shortcut == B),
                format!("{:?}", saved.map(|(o, _)| o)),
            );
            let dup = run(&mut s, down, &|| chord(&MODS, Some(keys::Y)));
            c.check(
                "record_conflict_duplicate",
                matches!(&dup, Some((RecordOutcome::Conflict { reason, .. }, _)) if reason == "与「贴上」重复"),
                format!("{:?}", dup.map(|(o, _)| o)),
            );
            let esc = run(&mut s, down, &|| chord(&[], Some(keys::ESC)));
            c.check(
                "record_cancelled_by_esc",
                matches!(&esc, Some((RecordOutcome::Cancelled, _))),
                format!("{:?}", esc.map(|(o, _)| o)),
            );
            let (m, k, name) = keys::NEW_SET;
            let new = run(&mut s, BindingTarget::NewSwitcherSet, &|| {
                chord(&[m], Some(k))
            });
            let added =
                matches!(&new, Some((RecordOutcome::Saved { shortcut }, _)) if shortcut == name);
            let from = app.mark();
            chord(&[m], Some(k));
            let opened = app
                .wait(from, "switcher: open set=3", ACTION_WAIT)
                .is_some();
            c.check(
                "record_new_switcher_set",
                added && opened,
                format!("{:?} opened={opened}", new.map(|(o, _)| o)),
            );
        } else {
            c.check("record_cases", false, "连不上或没有状态");
        }
    }

    let mut app = case_app(root, "occupied");
    if cfg!(target_os = "macos") {
        out!(
            "diag: record_occupied_by_other_process 不适用于 macOS：其他进程注册同一 Carbon 热键时本程序注册仍成功（实测）"
        );
    } else if app.start(c, "record_occupied_by_other_process", &base_config(), &[]) {
        let release = occupy(keys::O);
        let before = std::fs::read(&app.config).ok();
        let got = Session::open(&app).and_then(|(mut s, _)| {
            let seq = s.record(&app, BindingTarget::Action(Action::MoveDown))?;
            chord(&MODS, Some(keys::O));
            s.outcome(seq).map(|(o, _)| o)
        });
        let unchanged = std::fs::read(&app.config).ok() == before;
        c.check(
            "record_occupied_by_other_process",
            release.is_some()
                && matches!(&got, Some(RecordOutcome::Conflict { shortcut, .. }) if shortcut == OCCUPIED)
                && unchanged,
            format!("registered={} {got:?} unchanged={unchanged}", release.is_some()),
        );
        if let Some(r) = release {
            r();
        }
    }

    let keys_log = root.join("record-keys.log");
    let mut app = case_app(root, "close");
    if app.start(c, "record_then_close_window", &with_move_up(), &[]) {
        let hosted = host("tabtile-set-B", &keys_log);
        let from = app.mark();
        let mut child = client(&app.config, "record-hold");
        let started = child.is_some()
            && app
                .wait(
                    from,
                    "ipc: record start target=Action(MoveDown) token=",
                    Duration::from_secs(3),
                )
                .is_some();
        let from = app.mark();
        if let Some(ch) = child.as_mut() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
        let cancelled = app
            .wait(from, "ipc: record cancelled reason=disconnect", ACTION_WAIT)
            .is_some();
        match hosted {
            Some(start) => {
                let (moved, detail) = move_up_works(&with_move_up(), "tabtile-set-B", start);
                c.check(
                    "record_then_close_window",
                    started && cancelled && moved,
                    format!("started={started} cancelled={cancelled} {detail}"),
                );
            }
            None => c.check("record_then_close_window", false, "宿主失败"),
        }
    }

    let mut app = case_app(root, "switch");
    if app.start(c, "record_then_switch_app", &with_move_up(), &[]) {
        // 其他测试宿主与 C 同属一个应用，它们之间切换不算前台应用变化：先全部结束。
        close_all_hosts();
        let _ = std::fs::remove_file(&keys_log);
        let hosted = host("tabtile-set-C", &keys_log);
        let close_other = other_app_front();
        let other = wait_other_front(&host_pid("tabtile-set-C").into_iter().collect::<Vec<_>>());
        let session = Session::open(&app);
        match (hosted, session) {
            (Some(start), Some((mut s, _))) if other => {
                let started = s
                    .record(&app, BindingTarget::Action(Action::MoveDown))
                    .is_some();
                let from = app.mark();
                let point = host_pid("tabtile-set-C")
                    .zip(host_frame("tabtile-set-C"))
                    .and_then(|(pid, f)| click_point(pid, f));
                if let Some((x, y)) = point {
                    plat::click_at(x, y);
                }
                // 前台变化经系统通知到达，虚拟机里实测点击后 2–3 秒才记到取消。
                let cancelled = app
                    .wait(
                        from,
                        "ipc: record cancelled reason=focus",
                        Duration::from_secs(5),
                    )
                    .is_some();
                std::thread::sleep(Duration::from_millis(300));
                let (moved, detail) = move_up_works(&with_move_up(), "tabtile-set-C", start);
                let lines_before = lines_of(&keys_log).len();
                chord(&[], Some(keys::Q));
                let typed = harness::wait_until(ACTION_WAIT, || {
                    lines_of(&keys_log)
                        .iter()
                        .skip(lines_before)
                        .any(|l| keys::HOST_GOT_Q.iter().any(|p| l.contains(p)))
                });
                c.check(
                    "record_then_switch_app",
                    started && point.is_some() && cancelled && moved && typed,
                    format!(
                        "started={started} point={point:?} cancelled={cancelled} typed={typed} {detail}"
                    ),
                );
            }
            _ => c.check(
                "record_then_switch_app",
                false,
                format!("宿主、连接或另一个应用到前台失败 other={other}"),
            ),
        }
        close_other();
    }
}

/// 文件的行数（不存在时为 0）。
fn lines_of(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|s| s.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// macOS：第一套改为 ⌘Tab 时关闭系统 ⌘Tab，改回后恢复为原值（原值为开、为关各测一次）。
/// 默认配置本身就占用 ⌘Tab（第一套 ⌘Tab、第三套 ⌘`），基线改用去掉含 ⌘ 的几套后的配置。
#[cfg(target_os = "macos")]
fn cmdtab_case(c: &mut Cases, root: &Path) {
    let original = [1, 2].map(tabtile_platform::symbolic_hotkey_enabled);
    let plain = || {
        let mut cfg = base_config();
        cfg.switcher.sets.retain(|s| !s.shortcut.mods.cmd);
        cfg
    };
    let mut app = case_app(root, "cmdtab");
    if app.start(c, "cmdtab_restores_baseline", &plain(), &[]) {
        if let Some((mut s, _)) = Session::open(&app) {
            for initial in [true, false] {
                for id in [1, 2] {
                    tabtile_platform::set_symbolic_hotkey_enabled(id, initial);
                }
                let mut cfg = plain();
                cfg.switcher.sets[0].shortcut = sc("cmd+tab");
                let a = s.apply(&cfg).is_some();
                let off = harness::wait_until(ACTION_WAIT, || {
                    [1, 2].map(tabtile_platform::symbolic_hotkey_enabled) == [false; 2]
                });
                let b = s.apply(&plain()).is_some();
                let back = harness::wait_until(Duration::from_secs(1), || {
                    [1, 2].map(tabtile_platform::symbolic_hotkey_enabled) == [initial; 2]
                });
                c.check(
                    &format!("cmdtab_restores_baseline_{initial}"),
                    a && b && off && back,
                    format!(
                        "acked={a}/{b} off={off} back={back} now={:?}",
                        [1, 2].map(tabtile_platform::symbolic_hotkey_enabled)
                    ),
                );
            }
        } else {
            c.check("cmdtab_restores_baseline", false, "连不上或没有状态");
        }
    }
    for (id, on) in [1, 2].into_iter().zip(original) {
        tabtile_platform::set_symbolic_hotkey_enabled(id, on);
    }
}

/// 导入：备份与导入前逐字节相同；另一平台的应用标识重启后原样保留。
fn import_cases(c: &mut Cases, root: &Path) {
    let mut app = case_app(root, "import");
    if app.start(c, "import_backup", &base_config(), &[]) {
        let before = std::fs::read(&app.config).ok();
        let foreign = if cfg!(windows) {
            "com.apple.Safari"
        } else {
            "mstsc.exe"
        };
        let rule = Exception {
            app: foreign.into(),
            hide: true,
            no_intercept: NoIntercept::Frontmost,
        };
        let mut imported = with_move_up();
        imported.exceptions.push(rule.clone());
        let acked = Session::open(&app).and_then(|(mut s, _)| {
            let seq = s.next();
            s.tx.send(&ClientMsg::Import {
                seq,
                config: to_value(&imported),
            })
            .ok()?;
            wait_state(&s.rx, Some(seq))
        });
        let backup = std::fs::read(app.config.with_file_name("config.json.before-import")).ok();
        c.check(
            "import_backup",
            acked.is_some() && before.is_some() && backup == before,
            format!("acked={} same={}", acked.is_some(), backup == before),
        );
        let restarted = app.restart(c, "import_round_trip_keeps_foreign_ids");
        let kept = Session::open(&app).is_some_and(|(_, state)| {
            parse(&state.config.to_string())
                .config
                .exceptions
                .contains(&rule)
        });
        c.check(
            "import_round_trip_keeps_foreign_ids",
            restarted && kept,
            format!("restarted={restarted} kept={kept}"),
        );
    }
}

/// 菜单栏（托盘）图标显隐与隐藏后再次打开进入设置。修改都经子进程客户端提交（结束即断开），
/// 再次打开时被测实例没有已连接的设置窗口。
fn icon_cases(c: &mut Cases, root: &Path) {
    let mut app = case_app(root, "icon");
    if !app.start(c, "menu_icon_toggle", &base_config(), &[]) {
        return;
    }
    let Some(pid) = app.pid else { return };
    #[cfg(target_os = "macos")]
    let probe = move || icon_present(pid);
    #[cfg(windows)]
    let probe = {
        let hwnd = main_window(pid);
        move || hwnd.is_some_and(icon_present)
    };
    let shown = harness::wait_until(ACTION_WAIT, &probe);
    let from = app.mark();
    let hid = client_ok(&app.config, "icon-off");
    let logged = app
        .wait(from, "menu: icon visible=false", ACTION_WAIT)
        .is_some();
    let gone = harness::wait_until(ACTION_WAIT, || !probe());
    let back = client_ok(&app.config, "icon-on");
    let again = harness::wait_until(ACTION_WAIT, &probe);
    c.check(
        "menu_icon_toggle",
        shown && hid && logged && gone && back && again,
        format!("shown={shown} hid={hid} logged={logged} gone={gone} again={again}"),
    );

    #[cfg(windows)]
    {
        // 隐藏状态下重启资源管理器：重建托盘时仍不显示；之后显示能查到，证明此时 Shell 可查询。
        let hid = client_ok(&app.config, "icon-off");
        let from = app.mark();
        let _ = std::process::Command::new("taskkill")
            .args(["/f", "/im", "explorer.exe"])
            .status();
        std::thread::sleep(Duration::from_millis(1500));
        let _ = std::process::Command::new("explorer.exe").spawn();
        let rebuilt = app
            .wait(from, "menu: icon visible=false", Duration::from_secs(30))
            .is_some();
        std::thread::sleep(Duration::from_millis(1000));
        let absent = !probe();
        let shown_again = client_ok(&app.config, "icon-on")
            && harness::wait_until(Duration::from_secs(3), &probe);
        c.check(
            "menu_icon_after_explorer_restart",
            hid && rebuilt && absent && shown_again,
            format!("rebuilt={rebuilt} absent={absent} shown_again={shown_again}"),
        );
    }

    // 隐藏图标、没有设置连接时再次打开 TabTile：被测实例启动设置进程并出现设置窗口。先结束残留的设置进程：
    // 它与常驻进程同属一个应用包，macOS 上 `open` 可能把重新打开交给它，它的窗口也会让“出现设置窗口”误判成立。
    let hid = client_ok(&app.config, "icon-off");
    kill_settings_processes();
    std::thread::sleep(Duration::from_millis(500));
    let from = app.mark();
    #[cfg(target_os = "macos")]
    let reopened = std::process::Command::new("/usr/bin/open")
        .arg(crate::mac::host_app().with_file_name("TabTile.app"))
        .status()
        .is_ok_and(|st| st.success());
    #[cfg(windows)]
    let reopened = second_instance(&app.config) == Some(0);
    let window = settings_window(Duration::from_secs(10));
    let spawned = !app.since(from, "settings: spawn pid=").is_empty();
    c.check(
        "reopen_with_hidden_icon",
        hid && reopened && spawned && window,
        format!("hid={hid} reopened={reopened} spawned={spawned} window={window}"),
    );
    plat::stop_app();
}

/// 第二个实例转发“打开设置”：只启动一次设置进程；已连接时置前；常驻进程退出后设置进程随之退出。
fn forward_cases(c: &mut Cases, root: &Path) {
    let mut app = case_app(root, "forward");
    if app.start(c, "forward_spawns_once", &base_config(), &[]) {
        let from = app.mark();
        let code = second_instance(&app.config);
        let forwarded = app
            .wait(from, "app: forwarded to running instance", ACTION_WAIT)
            .is_some();
        let spawn = app.wait(from, "settings: spawn pid=", ACTION_WAIT);
        let again = second_instance(&app.config);
        std::thread::sleep(Duration::from_millis(500));
        let spawns = app.since(from, "settings: spawn pid=").len();
        let followed = !app.since(from, "settings: pending").is_empty()
            || !app.since(from, "settings: raise").is_empty();
        c.check(
            "forward_spawns_once",
            code == Some(0) && again == Some(0) && forwarded && spawns == 1 && followed,
            format!("code={code:?}/{again:?} forwarded={forwarded} spawns={spawns} followed={followed} spawn={spawn:?}"),
        );
        plat::stop_app();
        // 设置进程若在连上之前被测实例就已结束，会停在“TabTile 未在运行。”等人关闭：一并结束，不留给后续用例。
        kill_settings_processes();
    }

    let mut app = case_app(root, "raise");
    if app.start(c, "forward_raises_when_connected", &base_config(), &[]) {
        match Session::open(&app) {
            Some((s, _)) => {
                let from = app.mark();
                let code = second_instance(&app.config);
                let raised = harness::wait_until(ACTION_WAIT, || {
                    matches!(s.rx.try_recv(), Ok(ServerMsg::Raise { .. }))
                });
                let spawns = app.since(from, "settings: spawn").len();
                c.check(
                    "forward_raises_when_connected",
                    code == Some(0) && raised && spawns == 0,
                    format!("code={code:?} raised={raised} spawns={spawns}"),
                );
            }
            None => c.check("forward_raises_when_connected", false, "连不上或没有状态"),
        }
    }

    let mut app = case_app(root, "exit");
    if app.start(c, "settings_exits_with_resident", &base_config(), &[]) {
        let from = app.mark();
        let code = second_instance(&app.config);
        let pid = app
            .wait(from, "settings: spawn pid=", ACTION_WAIT)
            .as_deref()
            .and_then(pid_in);
        let connected = app
            .wait(
                from,
                "ipc: connected role=settings",
                Duration::from_secs(10),
            )
            .is_some();
        let alive = pid.is_some_and(pid_alive);
        plat::stop_app();
        let gone =
            pid.is_some_and(|p| harness::wait_until(Duration::from_secs(3), || !pid_alive(p)));
        c.check(
            "settings_exits_with_resident",
            code == Some(0) && connected && alive && gone,
            format!("code={code:?} pid={pid:?} connected={connected} alive={alive} gone={gone}"),
        );
    }

    let mut app = case_app(root, "close-key");
    if app.start(c, "close_shortcut_closes_settings", &base_config(), &[]) {
        let from = app.mark();
        let code = second_instance(&app.config);
        let pid = app
            .wait(from, "settings: spawn pid=", ACTION_WAIT)
            .as_deref()
            .and_then(pid_in);
        let connected = app
            .wait(
                from,
                "ipc: connected role=settings",
                Duration::from_secs(10),
            )
            .is_some();
        // 设置窗口切到前台后按关闭组合。判断关闭看窗口消失与连接断开，不看进程号：
        // 退出的设置进程要等常驻进程下次打开设置时才被回收，在此之前进程号仍然存在。
        let front =
            pid.is_some_and(|p| settings_window(Duration::from_secs(5)) && settings_to_front(p));
        let closed_at = app.mark();
        if front {
            chord(&[keys::CLOSE.0], Some(keys::CLOSE.1));
        }
        let disconnected = app
            .wait(closed_at, "ipc: disconnected", Duration::from_secs(3))
            .is_some();
        let window_gone = harness::wait_until(Duration::from_secs(3), || {
            !harness::on_main(|_| tabtile_platform::snapshot())
                .windows
                .iter()
                .any(|w| w.title == "TabTile 设置")
        });
        c.check(
            "close_shortcut_closes_settings",
            code == Some(0) && connected && front && disconnected && window_gone,
            format!(
                "code={code:?} pid={pid:?} connected={connected} front={front} disconnected={disconnected} window_gone={window_gone}"
            ),
        );
        kill_settings_processes();
    }

    // 设置窗口侧栏底部的“退出 TabTile”：常驻进程退出，设置进程随之退出。
    let mut app = case_app(root, "quit");
    if app.start(c, "quit_button_quits", &base_config(), &[]) {
        let from = app.mark();
        let code = second_instance(&app.config);
        let pid = app
            .wait(from, "settings: spawn pid=", ACTION_WAIT)
            .as_deref()
            .and_then(pid_in);
        let connected = app
            .wait(
                from,
                "ipc: connected role=settings",
                Duration::from_secs(10),
            )
            .is_some();
        let front =
            pid.is_some_and(|p| settings_window(Duration::from_secs(5)) && settings_to_front(p));
        // 设置窗口要完整落在某块显示器的可用区域内（小屏幕、高缩放下也够得到侧栏底部的按钮），并在其中居中：
        // 外框中心与可用区域中心相差不超过 20（平台原生单位；标题栏高度按估计值预留，留出余量）。
        let frame = host_frame("TabTile 设置");
        let displays = harness::on_main(|_| tabtile_platform::displays());
        let fits = frame.is_some_and(|f| {
            displays.iter().any(|d| {
                let (fc, wc) = (f.center(), d.work.center());
                f.x >= d.work.x - 2
                    && f.y >= d.work.y - 2
                    && f.right() <= d.work.right() + 2
                    && f.bottom() <= d.work.bottom() + 2
                    && (fc.0 - wc.0).abs() <= 20
                    && (fc.1 - wc.1).abs() <= 20
            })
        });
        c.check(
            "settings_window_fits_screen",
            fits,
            format!(
                "frame={frame:?} work={:?}",
                displays.iter().map(|d| d.work).collect::<Vec<_>>()
            ),
        );
        // 按钮在侧栏底部：侧栏宽 220、内边距 14、行高 34，点窗口底边往上 31 处。点了先弹确认，不直接退出。
        let click_quit = || {
            if let Some(f) = frame {
                plat::click_at(f.x + 110, f.y + f.h - 31);
            }
            std::thread::sleep(Duration::from_millis(800));
        };
        let resident = app.pid;
        let alive = |p: Option<u32>| p.is_some_and(pid_alive);
        click_quit();
        let asks = alive(resident) && alive(pid);
        c.check(
            "quit_button_asks_first",
            asks,
            format!("resident={resident:?} settings={pid:?} asks={asks}"),
        );
        // Esc 关闭确认；之后回车不再触发退出。
        chord(&[], Some(keys::ESC));
        std::thread::sleep(Duration::from_millis(300));
        chord(&[], Some(keys::RETURN));
        std::thread::sleep(Duration::from_millis(800));
        let cancelled = alive(resident) && alive(pid);
        c.check(
            "quit_confirm_cancelled_by_esc",
            cancelled,
            format!("resident={resident:?} settings={pid:?}"),
        );
        // 再点一次并回车确认：常驻进程退出，设置进程随之退出。
        click_quit();
        chord(&[], Some(keys::RETURN));
        let quit =
            resident.is_some_and(|p| harness::wait_until(Duration::from_secs(5), || !pid_alive(p)));
        let settings_gone =
            pid.is_some_and(|p| harness::wait_until(Duration::from_secs(5), || !pid_alive(p)));
        c.check(
            "quit_button_quits",
            code == Some(0) && connected && front && quit && settings_gone,
            format!(
                "code={code:?} pid={pid:?} connected={connected} front={front} frame={frame:?} resident={resident:?} quit={quit} settings_gone={settings_gone}"
            ),
        );
        plat::stop_app();
        kill_settings_processes();
    }
}

/// 在真实通用页操作语言选择框，两次都核对落盘语言和最初的进程及原生窗口标识。
fn language_switch(c: &mut Cases, root: &Path) {
    let mut app = case_app(root, "language");
    let cfg = Config {
        language: Language::En,
        ..base_config()
    };
    if !app.start(c, "language-switch", &cfg, &[]) {
        return;
    }
    let from = app.mark();
    let code = second_instance(&app.config);
    let pid = app
        .wait(from, "settings: spawn pid=", ACTION_WAIT)
        .as_deref()
        .and_then(pid_in);
    let window = |title: &'static str| {
        harness::on_main(move |_| {
            tabtile_platform::snapshot()
                .windows
                .into_iter()
                .find(|w| Some(w.pid) == pid && w.title == title)
                .map(|w| w.key)
        })
    };
    let mut detail = String::new();
    let ok = (|| {
        let pid = pid?;
        let en = "TabTile Settings";
        let zh = "TabTile 设置";
        let wait = Duration::from_secs(6);
        if code != Some(0) || !harness::wait_until(wait, || window(en).is_some()) {
            return None;
        }
        let key = window(en)?;
        harness::on_main(move |_| {
            tabtile_platform::activate(&tabtile_core::switcher::ItemId::Window(key))
        })
        .ok()?;
        app.wait(from, "ipc: connected role=settings", wait)?;
        // 首次绘制要等首份 State，页面加载完再操作首行。
        std::thread::sleep(Duration::from_millis(500));
        #[cfg(target_os = "macos")]
        harness::on_main(move |_| {
            // 测试桌面上可能另有窗口遮住居中的设置窗口；将本用例自己的窗口放到工作区右上方。
            let w = tabtile_platform::find_window(en)?;
            let mut f = tabtile_platform::window_info(&w).ok()?.frame;
            let displays = tabtile_platform::displays();
            let work = displays[tabtile_core::geometry::display_for(&f, &displays)?].work;
            f.x = work.right() - f.w;
            f.y = work.y;
            tabtile_platform::set_frame(&w, f).ok()
        })?;
        let f = host_frame(en)?;
        let scale = harness::on_main(move |_| {
            let ds = tabtile_platform::displays();
            tabtile_core::geometry::display_for(&f, &ds).map(|i| ds[i].scale)
        })
        .unwrap_or(1.0);
        let scale = if cfg!(windows) { scale } else { 1.0 };
        let unit = |v: f64| (v * scale).round() as i32;
        // 首个侧栏导航是“通用”；语言框是该页第一行右侧控件。
        let click = |x, y| {
            // macOS 先核对目标位置的最前窗口，避开可能遮挡它的系统弹窗。
            let target = tabtile_platform::Rect {
                x: x - 2,
                y: y - 2,
                w: 4,
                h: 4,
            };
            let (px, py) = click_point(pid, target)?;
            plat::click_at(px, py);
            Some(())
        };
        detail.push_str(&format!(" frame={f:?}"));
        click(f.x + unit(85.0), f.y + unit(144.0))?;
        detail.push_str(" general");
        std::thread::sleep(Duration::from_millis(250));
        #[cfg(windows)]
        let hwnd = {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            };
            use windows::Win32::UI::Accessibility::{
                CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ComboBoxControlTypeId,
                UIA_ControlTypePropertyId,
            };
            let hwnd = HWND(key as usize as *mut _);
            // SAFETY: 测试线程初始化 COM；所有接口在释放 COM 之前析构。只在已核对 PID 的窗口中定位通用页首个下拉框。
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
                let focused = (|| -> windows::core::Result<()> {
                    let automation: IUIAutomation =
                        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
                    let window = automation.ElementFromHandle(hwnd)?;
                    let combos = automation.CreatePropertyCondition(
                        UIA_ControlTypePropertyId,
                        &UIA_ComboBoxControlTypeId.0.into(),
                    )?;
                    window.FindFirst(TreeScope_Descendants, &combos)?.SetFocus()
                })();
                CoUninitialize();
                focused.ok()?;
            }
            hwnd
        };
        for (title, stored) in [(zh, Language::ZhHans), (en, Language::En)] {
            // macOS：每轮点开语言菜单，方向键移到目标项，回车确认（展开的菜单里方向键只移动候选项）。
            // 标题栏与侧栏合一，内容从窗口顶边开始：语言框所在首行的中心约在顶边下 169 处。
            // 窗口宽度不小于 820 时通用页右侧有 138 宽的分组索引，语言框随之左移。
            #[cfg(target_os = "macos")]
            {
                let index = if f.w >= unit(820.0) { 138.0 } else { 0.0 };
                click(f.right() - unit(115.0 + index), f.y + unit(169.0))?;
                std::thread::sleep(Duration::from_millis(250));
                chord(&[], Some(if stored == Language::En { 0x7d } else { 0x7e }));
                std::thread::sleep(Duration::from_millis(120));
                chord(&[], Some(0x24));
            }
            #[cfg(windows)]
            {
                use windows::Win32::Foundation::{LPARAM, WPARAM};
                use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_KEYDOWN, WM_KEYUP};
                // 上、下方向键的扩展扫描码。事件只发给有焦点的真实设置控件所在窗口。
                let (vk, scan) = if stored == Language::En {
                    (0x28, 0x150)
                } else {
                    (0x26, 0x148)
                };
                let press = 1 | (scan << 16);
                // SAFETY: hwnd 为前面验证的原生窗口，键盘消息只含整数。
                unsafe {
                    PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(vk), LPARAM(press)).ok()?;
                    PostMessageW(Some(hwnd), WM_KEYUP, WPARAM(vk), LPARAM(press | (3 << 30)))
                        .ok()?;
                }
            }
            let switched = harness::wait_until(wait, || {
                window(title) == Some(key)
                    && std::fs::read_to_string(&app.config)
                        .ok()
                        .is_some_and(|s| parse(&s).config.language == stored)
            });
            let persisted = std::fs::read_to_string(&app.config)
                .ok()
                .map(|s| parse(&s).config.language);
            detail.push_str(&format!(
                " {title}={:?}/{key} saved={persisted:?} ok={switched}",
                window(title)
            ));
            if !switched {
                return None;
            }
        }
        Some(())
    })()
    .is_some();
    c.check(
        "language-switch",
        ok,
        format!("pid={pid:?} code={code:?}{detail}"),
    );
    plat::stop_app();
    kill_settings_processes();
}

/// 从空目录启动两次。第一次通过真实欢迎页的按钮关闭设置，第二次复用落盘配置且只启动常驻进程。
#[cfg(windows)]
fn first_run_welcome(c: &mut Cases, root: &Path) {
    use tabtile_core::i18n::{Lang, resolve};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, TreeScope_Descendants,
        UIA_InvokePatternId, UIA_NamePropertyId,
    };

    let app = case_app(root, "first-run-welcome");
    let wait = Duration::from_secs(8);
    let mut detail = String::new();
    let passed = (|| {
        let first = plat::start_app(&app.config, &[])?;
        let pid = pid_in(&app.wait(0, "settings: spawn pid=", wait)?)?;
        detail.push_str(&format!(" resident={first} settings={pid}"));
        let lang = resolve(Language::System, &tabtile_platform::preferred_languages());
        let dismiss = if lang == Lang::Zh {
            "知道了"
        } else {
            "Got it"
        };
        let window = || {
            harness::on_main(move |_| {
                tabtile_platform::snapshot()
                    .windows
                    .into_iter()
                    .find(|w| w.pid == pid)
                    .map(|w| w.key)
            })
        };
        // SAFETY: 本测试线程使用独立 COM 单元，接口在 CoUninitialize 之前析构。
        let clicked = unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            let result = (|| -> windows::core::Result<bool> {
                let uia: IUIAutomation =
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
                let condition = uia.CreatePropertyCondition(UIA_NamePropertyId, &dismiss.into())?;
                Ok(harness::wait_until(wait, || {
                    let Some(key) = window() else { return false };
                    let hwnd = HWND(key as usize as *mut _);
                    let button = uia
                        .ElementFromHandle(hwnd)
                        .and_then(|root| root.FindFirst(TreeScope_Descendants, &condition))
                        .and_then(|e| {
                            e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                        });
                    button.is_ok_and(|p| p.Invoke().is_ok())
                }))
            })();
            CoUninitialize();
            result.ok()?
        };
        detail.push_str(&format!(" {lang:?} dismiss={clicked}"));
        let saved = std::fs::read_to_string(&app.config).ok()?;
        if !clicked
            || saved != tabtile_core::config::to_json_string(&Config::default())
            || !harness::wait_until(wait, || window().is_none())
            || app.wait(0, "ipc: disconnected", wait).is_none()
            || !harness::wait_until(wait, || !pid_alive(pid))
        {
            return None;
        }
        plat::stop_app();
        let from = app.mark();
        let second = plat::start_app(&app.config, &[])?;
        app.wait(from, "source=Parsed", wait)?;
        app.wait(from, "switcher: triggers=", wait)?;
        let unexpected = app.wait(from, "settings: spawn pid=", ACTION_WAIT);
        detail.push_str(&format!(" restart={second} unexpected={unexpected:?}"));
        (unexpected.is_none()
            && pid_alive(second)
            && std::fs::read_to_string(&app.config).ok().as_ref() == Some(&saved))
        .then_some(())
    })()
    .is_some();
    plat::stop_app();
    c.check("first-run-welcome", passed, detail);
}
