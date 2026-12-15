//! Windows 切换器的窗口快照、会话期间的窗口变化跟踪与窗口释放。
//!
//! 快照只做不向目标窗口发消息的查询（`InternalGetWindowText`、样式、DWM 属性），窗口无响应也不阻塞；
//! 应用名（exe 的 FileDescription）按 exe 路径缓存。Windows 只列有窗口的应用，没有无窗口应用项。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use tabtile_core::geometry::display_for;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE,
    EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, EnumWindows, FindWindowExW, GA_ROOT, GW_OWNER, GWL_EXSTYLE,
    GWL_STYLE, GetAncestor, GetForegroundWindow, GetWindow, GetWindowLongW, InternalGetWindowText,
    IsIconic, IsWindow, IsWindowVisible, IsZoomed, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

use super::switchable::{WindowFlags, desktop_class, is_switchable, on_current_desktop};
use super::{
    class_name, event_loop, frame_bounds, is_borderless_fullscreen, monitor_of, process_id,
};
use crate::{Event, Snapshot, WindowRecord};

/// 窗口变化合并定时器的原生 id（归平台所有，与会话定时器的 `0x101..=0x1FF` 分开）。
pub(crate) const CHANGES_TIMER: usize = 0x200;
/// 合并窗口变化的间隔。
const COALESCE_MS: u32 = 50;

thread_local! {
    /// exe 路径（小写）→ 应用名。
    static NAMES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    /// 曾在快照或前台事件里报告过的窗口：前台变化时检查哪些已不存在。
    static KNOWN: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
    static VDM: RefCell<Option<IVirtualDesktopManager>> = const { RefCell::new(None) };
    /// 是否已尝试创建虚拟桌面管理器（只试一次），以及本线程 COM 是否由这里初始化成功（退出时配对反初始化）。
    static VDM_TRIED: Cell<bool> = const { Cell::new(false) };
    static COM_OWNED: Cell<bool> = const { Cell::new(false) };
    static HOOKS: RefCell<Vec<HWINEVENTHOOK>> = const { RefCell::new(Vec::new()) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

/// 进程的 exe 完整路径；取不到时为 None。
fn exe_path(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;
    // SAFETY: 以只读查询权限打开进程，用完关闭句柄。
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// exe 的 FileDescription；没有版本信息时为 None。
fn file_description(path: &str) -> Option<String> {
    let wide = HSTRING::from(path);
    // SAFETY: 版本信息缓冲区按查询到的大小分配；VerQueryValueW 返回的指针指向该缓冲区内部。
    unsafe {
        let size = GetFileVersionInfoSizeW(&wide, None);
        if size == 0 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        GetFileVersionInfoW(&wide, None, size, block.as_mut_ptr().cast()).ok()?;
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(
            block.as_ptr().cast(),
            w!("\\VarFileInfo\\Translation"),
            &mut ptr,
            &mut len,
        )
        .as_bool()
            || len < 4
        {
            return None;
        }
        let lang = *(ptr as *const u16);
        let cp = *(ptr as *const u16).add(1);
        let key = HSTRING::from(format!(
            "\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription"
        ));
        if !VerQueryValueW(block.as_ptr().cast(), &key, &mut ptr, &mut len).as_bool() || len == 0 {
            return None;
        }
        let text = std::slice::from_raw_parts(ptr as *const u16, len as usize);
        let s = String::from_utf16_lossy(text)
            .trim_end_matches('\0')
            .trim()
            .to_owned();
        (!s.is_empty()).then_some(s)
    }
}

/// 应用名：exe 的 FileDescription，没有时用文件名去掉扩展名；按路径缓存。
pub(super) fn app_name(path: &str) -> String {
    let key = path.to_lowercase();
    if let Some(n) = NAMES.with_borrow(|m| m.get(&key).cloned()) {
        return n;
    }
    let name = file_description(path).unwrap_or_else(|| {
        let file = path.rsplit('\\').next().unwrap_or(path);
        file.rsplit_once('.')
            .map_or(file, |(stem, _)| stem)
            .to_owned()
    });
    NAMES.with_borrow_mut(|m| m.insert(key, name.clone()));
    name
}

/// 窗口所属应用的进程号：UWP 的 `ApplicationFrameWindow` 取其 `Windows.UI.Core.CoreWindow` 子窗口所属进程。
pub(crate) fn real_pid(hwnd: HWND) -> u32 {
    if class_name(hwnd) == "ApplicationFrameWindow" {
        // SAFETY: 只读查找子窗口。
        if let Ok(core) = unsafe {
            FindWindowExW(
                Some(hwnd),
                None,
                w!("Windows.UI.Core.CoreWindow"),
                PCWSTR::null(),
            )
        } {
            return process_id(core);
        }
    }
    process_id(hwnd)
}

/// 判断窗口是否可切换所需的属性与 DWM 的 cloak 值（不为 0 时窗口被系统隐藏）；`title` 为窗口标题。
/// 只用不向目标窗口发消息的查询。
pub(crate) fn flags_of(hwnd: HWND, title: &str) -> (WindowFlags, u32) {
    // SAFETY: 以下均为对窗口句柄的只读查询；句柄失效时返回失败值。
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let owner = GetWindow(hwnd, GW_OWNER).ok().filter(|o| !o.is_invalid());
        let mut cloak = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloak).cast(),
            size_of::<u32>() as u32,
        );
        (
            WindowFlags {
                visible: IsWindowVisible(hwnd).as_bool(),
                tool: ex & WS_EX_TOOLWINDOW.0 != 0,
                app_window: ex & WS_EX_APPWINDOW.0 != 0,
                owner_visible: owner.is_some_and(|o| IsWindowVisible(o).as_bool()),
                titled: !title.is_empty(),
            },
            cloak,
        )
    }
}

/// 窗口标题（`InternalGetWindowText` 不向目标窗口发消息）。
pub(crate) fn title_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: 缓冲区有效。
    let n = unsafe { InternalGetWindowText(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// 窗口是否在当前虚拟桌面；虚拟桌面管理器在主线程首次使用时创建（只试一次，不可用时为未知）。
pub(super) fn on_current(hwnd: HWND) -> Option<bool> {
    VDM.with_borrow_mut(|slot| {
        if !VDM_TRIED.replace(true) {
            // SAFETY: 主线程初始化 COM（单线程套间）后创建系统提供的 VirtualDesktopManager；初始化成功时记下，退出时配对反初始化。
            *slot = unsafe {
                COM_OWNED.set(CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok());
                CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok()
            };
        }
        // SAFETY: hwnd 为顶层窗口句柄。
        slot.as_ref().and_then(|m| {
            unsafe { m.IsWindowOnCurrentVirtualDesktop(hwnd) }
                .ok()
                .map(|b| b.as_bool())
        })
    })
}

/// 最小化窗口还原后的窗口矩形宽高（含透明缩放边框，只用于宽高比）；读不到为 (0, 0)。
fn restored_size(hwnd: HWND) -> (i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, WINDOWPLACEMENT};
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: 输出结构体已按约定填好 length。
    if unsafe { GetWindowPlacement(hwnd, &mut p) }.is_err() {
        return (0, 0);
    }
    let r = p.rcNormalPosition;
    (r.right - r.left, r.bottom - r.top)
}

/// 读取一个顶层窗口；不可切换或被隐藏时为 None。
fn record(hwnd: HWND, own: u32, displays: &[crate::Display]) -> Option<WindowRecord> {
    let pid = real_pid(hwnd);
    if pid == own || process_id(hwnd) == own {
        return None;
    }
    let title = title_of(hwnd);
    let (flags, cloak) = flags_of(hwnd, &title);
    // SAFETY: 以下均为对窗口句柄的只读查询；句柄失效时返回失败值。
    let (minimized, style, zoomed) = unsafe {
        (
            IsIconic(hwnd).as_bool(),
            GetWindowLongW(hwnd, GWL_STYLE) as u32,
            IsZoomed(hwnd).as_bool(),
        )
    };
    if !is_switchable(&flags) {
        return None;
    }
    let class = desktop_class(cloak, on_current(hwnd));
    if class == super::DesktopClass::Hidden {
        return None;
    }
    let path = exe_path(pid).unwrap_or_default();
    let frame = frame_bounds(hwnd);
    Some(WindowRecord {
        key: hwnd.0 as usize as u64,
        pid,
        app: path.to_lowercase(),
        app_name: app_name(&path),
        icon_path: path,
        title,
        minimized,
        fullscreen: !minimized
            && frame.is_some_and(|f| {
                monitor_of(&f).is_some_and(|m| is_borderless_fullscreen(style, f, m, zoomed))
            }),
        app_hidden: false,
        on_current_desktop: on_current_desktop(class),
        display: frame.and_then(|f| display_for(&f, displays)),
        size: if minimized {
            restored_size(hwnd)
        } else {
            frame.map_or((0, 0), |f| (f.w, f.h))
        },
    })
}

/// 取一次快照：按 Z 序（最前的在前）列出可切换的顶层窗口。必须在主线程调用。
pub fn snapshot() -> Snapshot {
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam 指向 snapshot() 栈上的 Vec，回调期间有效。
        unsafe { &mut *(lparam.0 as *mut Vec<HWND>) }.push(hwnd);
        BOOL(1)
    }
    let mut hwnds: Vec<HWND> = Vec::new();
    // SAFETY: 回调只在 EnumWindows 返回前被调用。
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut hwnds as isize)) };
    let own = std::process::id();
    let displays = super::displays();
    let windows: Vec<WindowRecord> = hwnds
        .into_iter()
        .filter_map(|h| record(h, own, &displays))
        .collect();
    KNOWN.with_borrow_mut(|k| k.extend(windows.iter().map(|w| w.key)));
    // SAFETY: 只读查询前台窗口。
    let fg = unsafe { GetForegroundWindow() };
    let fg_pid = real_pid(fg);
    let frontmost_app = (!fg.is_invalid() && fg_pid != own)
        .then(|| exe_path(fg_pid))
        .flatten()
        .map(|p| p.to_lowercase());
    let fg_key = fg.0 as usize as u64;
    Snapshot {
        focused_window: windows.iter().any(|w| w.key == fg_key).then_some(fg_key),
        frontmost_app,
        windows,
        windowless_apps: Vec::new(),
    }
}

/// 前台变化（前台检查定时器发现）：记下新前台窗口，并对报告过的窗口逐个 `IsWindow`，失效的发出 `WindowGone`。
pub(crate) fn on_foreground(hwnd: HWND) {
    let gone: Vec<u64> = KNOWN.with_borrow_mut(|k| {
        k.insert(hwnd.0 as usize as u64);
        // SAFETY: 只读检查句柄是否仍有效。
        let dead: Vec<u64> = k
            .iter()
            .copied()
            .filter(|key| !unsafe { IsWindow(Some(HWND(*key as usize as *mut _))) }.as_bool())
            .collect();
        for key in &dead {
            k.remove(key);
        }
        dead
    });
    for key in gone {
        event_loop::dispatch(Event::WindowGone(key));
    }
}

/// 会话期间的窗口变化回调：只看顶层窗口，合并后发出 `WindowsChanged`。
unsafe extern "system" fn on_change(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    obj: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    let watched = [
        EVENT_OBJECT_CREATE,
        EVENT_OBJECT_DESTROY,
        EVENT_OBJECT_SHOW,
        EVENT_OBJECT_HIDE,
        EVENT_OBJECT_LOCATIONCHANGE,
        EVENT_OBJECT_NAMECHANGE,
        EVENT_SYSTEM_MINIMIZESTART,
        EVENT_SYSTEM_MINIMIZEEND,
    ];
    if obj != 0 || child != 0 || !watched.contains(&event) {
        return;
    }
    // 销毁时窗口可能已无法查询，直接记为变化；其余只看顶层窗口。
    // SAFETY: 只读查询窗口的根窗口。
    if event != EVENT_OBJECT_DESTROY && unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
        return;
    }
    if !PENDING.replace(true) {
        event_loop::set_native_timer(CHANGES_TIMER, COALESCE_MS);
    }
}

/// 显示器配置变化（`WM_DISPLAYCHANGE`）：会话中与窗口变化一样合并后发出 `WindowsChanged`，控制器据此核对显示器。
pub(crate) fn note_display_change() {
    if HOOKS.with_borrow(|h| !h.is_empty()) && !PENDING.replace(true) {
        event_loop::set_native_timer(CHANGES_TIMER, COALESCE_MS);
    }
}

/// 开始会话期间的窗口变化跟踪；重复调用时不重复安装。由 `Control::track_changes` 调用。
pub(crate) fn start_change_tracking() {
    HOOKS.with_borrow_mut(|hooks| {
        if !hooks.is_empty() {
            return;
        }
        // SAFETY: 回调为静态函数；钩子在 stop_change_tracking 中卸载。
        unsafe {
            for (lo, hi) in [
                (EVENT_OBJECT_CREATE, EVENT_OBJECT_NAMECHANGE),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            ] {
                let h = SetWinEventHook(
                    lo,
                    hi,
                    None,
                    Some(on_change),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                if !h.is_invalid() {
                    hooks.push(h);
                }
            }
        }
    });
}

/// 停止跟踪：卸载钩子并停止合并定时器。由 `Control::end_session` 调用。
pub(crate) fn stop_change_tracking() {
    HOOKS.with_borrow_mut(|hooks| {
        for h in hooks.drain(..) {
            // SAFETY: 卸载本线程安装的钩子。
            let _ = unsafe { UnhookWinEvent(h) };
        }
    });
    if PENDING.replace(false) {
        event_loop::kill_native_timer(CHANGES_TIMER);
    }
}

/// 事件循环结束前在主线程释放虚拟桌面管理器：留到线程退出时再释放，消息循环已停，COM 调用会卡住进程退出。
pub(crate) fn shutdown() {
    VDM.with_borrow_mut(Option::take);
    VDM_TRIED.set(false);
    if COM_OWNED.replace(false) {
        // SAFETY: 与 on_current 里成功的 CoInitializeEx 配对，接口已先释放。
        unsafe { CoUninitialize() };
    }
}

/// 合并定时器到点：会话中发出 `WindowsChanged`。
pub(crate) fn changes_due() {
    event_loop::kill_native_timer(CHANGES_TIMER);
    PENDING.set(false);
    if HOOKS.with_borrow(|h| !h.is_empty()) {
        event_loop::dispatch(Event::WindowsChanged);
    }
}
