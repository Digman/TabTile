//! 键盘钩子的健康检查（事件驱动）：主窗口用 Raw Input 接收键盘输入，与钩子回报的放行键逐条核对；
//! 核对不上的输入在 50ms 后复核，仍不上时主动探测一次，探测确认失效才重装钩子。只在有键盘输入时工作，空闲时没有定时器。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_INPUTSINK, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageTime, KillTimer, RI_KEY_BREAK, SetTimer, WM_APP,
};

use super::hook::{InputMatcher, Probe, ProbeTracker, RawCheck, Recheck};
use super::{event_loop, hookrt, now_ms};
use crate::Event;

/// 钩子回报一个放行的键：wparam 低 16 位为 vk、第 16 位为按下、第 17 位为注入、高 32 位为 `KBDLLHOOKSTRUCT.time`；lparam 为 `dwExtraInfo`。
pub(crate) const WM_HOOK_SEEN: u32 = WM_APP + 5;
/// 复核定时器与探测定时器的原生 id。
pub(crate) const RECHECK_TIMER: usize = 0x201;
pub(crate) const PROBE_TIMER: usize = 0x203;
/// 探测的等待时间。
const PROBE_WAIT_MS: u32 = 100;
/// 探测编号的标记：与其他程序注入时的 `dwExtraInfo` 区分。
const PROBE_TAG: usize = 0x7857_0000;

/// 健康检查的诊断计数。
#[derive(Clone, Debug, Default)]
pub struct HookHealth {
    /// 直接核对上的输入数。
    pub matched: u32,
    /// 复核时核对上的输入数。
    pub rechecked: u32,
    /// 复核仍不上、交给探测的次数。
    pub suspects: u32,
    /// 探测结果为钩子仍有效的次数（误疑）。
    pub false_suspects: u32,
    /// 探测注入被拒绝、无法判断的次数。
    pub inconclusive: u32,
    /// 按 (vk, 是否来自设备) 统计的键盘 `WM_INPUT` 数；注入的输入设备句柄为 0。
    pub raw_inputs: HashMap<(u16, bool), u32>,
    /// 按 (vk, 是否注入) 统计的钩子放行回报数（`LLKHF_INJECTED`）。
    pub hook_seen: HashMap<(u16, bool), u32>,
}

/// 进行中的探测与触发它的输入 (vk, down, time, 设备句柄)。
struct Pending {
    tracker: ProbeTracker,
    injected: u32,
    cause: Option<(u16, bool, u32, isize)>,
}

thread_local! {
    static MATCHER: RefCell<InputMatcher> = RefCell::new(InputMatcher::default());
    /// 复核定时器当前的截止时间（`now_ms` 时钟）。
    static RECHECK_AT: Cell<Option<u64>> = const { Cell::new(None) };
    static PROBE: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static PROBE_SEQ: Cell<usize> = const { Cell::new(0) };
    /// 最近一条待复核输入，复核失败时作为失效日志的内容。
    static LAST_UNMATCHED: Cell<Option<(u16, bool, u32, isize)>> = const { Cell::new(None) };
    /// 失效判定后等待重装期间记下的原因。
    static FAILED: Cell<Option<(u16, bool, u32, isize)>> = const { Cell::new(None) };
    static HEALTH: RefCell<HookHealth> = RefCell::new(HookHealth::default());
}

/// 诊断与测试：健康检查的计数。必须在主线程调用。
pub fn hook_health() -> HookHealth {
    HEALTH.with_borrow(Clone::clone)
}

/// 在主窗口注册 Raw Input 键盘输入（后台也接收）；返回是否成功。
pub(crate) fn register() -> bool {
    let dev = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x06,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: HWND(event_loop::main_hwnd() as *mut _),
    };
    // SAFETY: 设备数组有效，目标为本进程的主窗口。
    let r = unsafe { RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32) };
    if let Err(e) = &r {
        log::error!("switcher: 注册 Raw Input 失败：{e}");
    }
    r.is_ok()
}

/// 钩子线程调用：回报一个放行的键。
pub(crate) fn post_hook_seen(vk: u16, down: bool, injected: bool, time: u32, extra: usize) {
    let w = usize::from(vk)
        | (usize::from(down) << 16)
        | (usize::from(injected) << 17)
        | ((time as usize) << 32);
    hookrt::post_main(WM_HOOK_SEEN, w, extra as isize);
}

/// 主线程处理 `WM_HOOK_SEEN`。
pub(crate) fn on_hook_seen(wparam: usize, lparam: isize) {
    let (vk, down, time) = (
        (wparam & 0xFFFF) as u16,
        wparam & (1 << 16) != 0,
        (wparam >> 32) as u32,
    );
    let injected = wparam & (1 << 17) != 0;
    HEALTH.with_borrow_mut(|h| *h.hook_seen.entry((vk, injected)).or_default() += 1);
    MATCHER.with_borrow_mut(|m| m.on_hook(vk, down, time));
    PROBE.with_borrow_mut(|p| {
        if let Some(p) = p.as_mut() {
            p.tracker.on_hook(vk, down, lparam as usize);
        }
    });
}

/// 主线程处理 `WM_INPUT`：取键盘输入的 vk、按下或抬起与消息时间，与钩子回报核对。
pub(crate) fn on_input(hwnd: HWND, lparam: LPARAM) {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: 缓冲区为 RAWINPUT，键盘输入不超过它的大小。
    let n = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as *mut _),
            RID_INPUT,
            Some((&raw mut raw).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if n == u32::MAX {
        return;
    }
    if raw.header.dwType == RIM_TYPEMOUSE.0 {
        // SAFETY: dwType 为鼠标时联合体为 mouse；按键标志字段总是有效。
        let flags = unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags };
        super::hover::on_mouse_input(flags);
        return;
    }
    if raw.header.dwType != RIM_TYPEKEYBOARD.0 {
        return;
    }
    // SAFETY: dwType 为键盘时联合体为 keyboard。
    let kb = unsafe { raw.data.keyboard };
    // 0xFF 为扩展键序列里的附加码，钩子不会单独回报它。
    if kb.VKey == 0xFF {
        return;
    }
    let (vk, down) = (kb.VKey, u32::from(kb.Flags) & RI_KEY_BREAK == 0);
    // SAFETY: 读取当前消息（WM_INPUT）的时间。
    let time = unsafe { GetMessageTime() } as u32;
    let dev = raw.header.hDevice.0 as isize;
    HEALTH.with_borrow_mut(|h| *h.raw_inputs.entry((vk, dev != 0)).or_default() += 1);
    match MATCHER.with_borrow_mut(|m| m.on_raw(vk, down, time, now_ms())) {
        RawCheck::Matched => HEALTH.with_borrow_mut(|h| h.matched += 1),
        RawCheck::Pending { deadline_ms } => {
            LAST_UNMATCHED.set(Some((vk, down, time, dev)));
            if RECHECK_AT.get().is_none_or(|at| at > deadline_ms) {
                set_recheck(hwnd, deadline_ms);
            }
        }
    }
}

/// 把复核定时器设到 `deadline_ms`。
fn set_recheck(hwnd: HWND, deadline_ms: u64) {
    RECHECK_AT.set(Some(deadline_ms));
    let ms = deadline_ms.saturating_sub(now_ms()).max(1) as u32;
    // SAFETY: 定时器挂在主窗口上；同 id 再次设置即替换。
    unsafe { SetTimer(Some(hwnd), RECHECK_TIMER, ms, None) };
}

/// 复核定时器到点：处理到期的待复核输入，有 Suspect 时开始探测；按下一个截止时间重设或关闭定时器。
pub(crate) fn on_recheck_timer(hwnd: HWND) {
    // SAFETY: 关闭本窗口的复核定时器（SetTimer 为周期定时器）。
    let _ = unsafe { KillTimer(Some(hwnd), RECHECK_TIMER) };
    RECHECK_AT.set(None);
    let (result, next) = MATCHER.with_borrow_mut(|m| m.recheck_due(now_ms()));
    match result {
        Some(Recheck::Matched) => HEALTH.with_borrow_mut(|h| h.rechecked += 1),
        Some(Recheck::Suspect) => {
            HEALTH.with_borrow_mut(|h| h.suspects += 1);
            start_probe(hwnd, LAST_UNMATCHED.get());
        }
        None => {}
    }
    if let Some(at) = next {
        set_recheck(hwnd, at);
    }
}

/// 开始一次探测（已有进行中的探测时不重复）：注入带本次编号的无操作键，`PROBE_WAIT_MS` 后判定。
fn start_probe(hwnd: HWND, cause: Option<(u16, bool, u32, isize)>) {
    if PROBE.with_borrow(Option::is_some) || FAILED.get().is_some() {
        return;
    }
    let seq = PROBE_SEQ.get().wrapping_add(1) & 0xFFFF;
    PROBE_SEQ.set(seq);
    let id = PROBE_TAG | seq;
    let tracker = ProbeTracker::new(id);
    PROBE.with_borrow_mut(|p| {
        *p = Some(Pending {
            tracker,
            injected: 0,
            cause,
        })
    });
    let injected = hookrt::send_noop(id);
    PROBE.with_borrow_mut(|p| {
        if let Some(p) = p.as_mut() {
            p.injected = injected;
        }
    });
    // SAFETY: 定时器挂在主窗口上。
    unsafe { SetTimer(Some(hwnd), PROBE_TIMER, PROBE_WAIT_MS, None) };
}

/// 探测定时器到点：判定钩子是否有效；失效时请钩子线程重装。
pub(crate) fn on_probe_timer(hwnd: HWND) {
    // SAFETY: 关闭本窗口的探测定时器。
    let _ = unsafe { KillTimer(Some(hwnd), PROBE_TIMER) };
    let Some(p) = PROBE.with_borrow_mut(Option::take) else {
        return;
    };
    match p.tracker.result(p.injected) {
        Probe::Alive => HEALTH.with_borrow_mut(|h| h.false_suspects += 1),
        Probe::Inconclusive => {
            HEALTH.with_borrow_mut(|h| h.inconclusive += 1);
            log::info!(
                "switcher: 键盘钩子探测无法判断（注入 {} 个事件）",
                p.injected
            );
        }
        Probe::Dead => {
            FAILED.set(Some(p.cause.unwrap_or_default()));
            hookrt::request_reinstall();
        }
    }
}

/// 钩子线程重装完成后在主线程调用：清空核对记录，失效时会话进行中（`aborted`，钩子线程重装前取走）则投递 `SessionAborted`，写失效日志。
pub(crate) fn on_reinstalled(ok: bool, aborted: bool) {
    MATCHER.with_borrow_mut(InputMatcher::clear);
    let (vk, down, time, dev) = FAILED.take().unwrap_or_default();
    log::warn!(
        "switcher: 键盘钩子失效 vk={vk} down={down} time={time} source={dev:#x} reinstall={}",
        if ok { "ok" } else { "err" }
    );
    if aborted {
        event_loop::dispatch(Event::SessionAborted);
    }
}
