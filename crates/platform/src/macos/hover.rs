//! macOS：鼠标悬停聚焦（鼠标停在哪个窗口上，就把它提到最前面并获得焦点）。
//!
//! - 鼠标移动：`NSEvent` 全局监听，只监听无按键的移动，只观察、不拦截，不需要“输入监控”权限；回调里只交给核心 `Pacer`。
//! - 计时：按 `Pacer` 给的时刻在主队列延时执行；策略变化时代号加一，之前排下的延时任务到点后直接返回。
//! - 检查：主线程读修饰键、鼠标键、显示器、切换器与拖动状态，再读一次屏上窗口列表（窗口服务器查询，不经过目标应用），
//!   用来判断有没有菜单打开、取焦点窗口外框。
//! - 光标下的窗口：在临时线程里按鼠标命中规则查（`ax::window_at`，会跳过不接收鼠标的透明遮罩窗口；应用不支持命中查询时
//!   按主线程先取好的窗口编号找回），按切换器的规则只认普通应用的标准窗口与对话框。同一时刻只有一个查询；查询中又有检查到点时，结果作废、查询结束后重新检查。
//! - 切换：查询结果回到主线程，按此刻的策略、条件与光标位置复核，晚于 `LOOKUP_TIMEOUT` 的放弃；通过后在临时线程里对
//!   目标窗口做 `AXRaise`、给应用设 `AXFrontmost`，消息超时 0.25 秒。目标应用无响应时只占住后台线程，主线程不等待。
//! - 用户用其他方式切换了窗口（焦点或前台应用变化）时，作废待做的检查。

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSEvent, NSEventMask, NSEventModifierFlags, NSRunningApplication,
};
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CFType, CGRect};
use objc2_core_graphics::{
    CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGMouseButton,
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
    kCGWindowBounds, kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerPID,
};
use tabtile_core::hover_focus::{
    Moment, OwnRaise, Pacer, PauseKey, Skip, Spot, display_at, focus_pane_after_raise, pre_check,
    recheck_due, space_by_activation, spot_check,
};

use super::windows::SendElem;
use super::{ax, bundle_id, cursor_point, drag, mainq, now_ms, private, session, to_rect, windows};
use crate::{Display, HoverFocusSettings, Rect};

/// 弹出菜单的窗口层级（`kCGPopUpMenuWindowLevel`）：菜单栏菜单、右键菜单都在这一层。
const POPUP_MENU_LAYER: i64 = 101;
/// 切换时对目标应用与窗口的 AX 消息超时（秒）。
const RAISE_TIMEOUT_SECS: f32 = 0.25;
/// 查光标下窗口的结果最晚多久内有效：目标应用无响应或很慢时，晚于此的结果放弃，不再切换。
const LOOKUP_TIMEOUT: Duration = Duration::from_millis(250);

/// 作废代号：策略变化、切换桌面、用户用其他方式切换了窗口时加一。查询结果与切换线程的每次写入都核对，
/// 变了就不再切换。
static EPOCH: AtomicU64 = AtomicU64::new(0);
/// 最近一次悬停切换的目标：窗口号与进程号各一条；工作线程写，主线程据此认出悬停自己引起的焦点变化（只认一次）。
static RAISED: Mutex<(OwnRaise, OwnRaise)> = Mutex::new((OwnRaise::new(), OwnRaise::new()));

thread_local! {
    /// 当前策略；未启用时为 `None`。
    static POLICY: RefCell<Option<HoverFocusSettings>> = const { RefCell::new(None) };
    static PACER: RefCell<Option<Pacer>> = const { RefCell::new(None) };
    static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    /// 策略代号：策略变化时加一，之前排下的延时任务到点后据此丢弃。
    static GEN: Cell<u64> = const { Cell::new(0) };
    /// 最近一次切换桌面的时刻与当时是否按着 ⌘。
    static SPACE: Cell<Option<(u64, bool)>> = const { Cell::new(None) };
    /// 光标下窗口的查询（后台线程）是否进行中：同一时刻只有一个，目标应用无响应时不会堆积线程。
    static LOOKING: Cell<bool> = const { Cell::new(false) };
    /// 查询进行中又有检查到点时记下当时的策略代号与移动版本：这次查询的结果作废，查询结束后按 `recheck_due` 决定
    /// 是否立即重新检查。
    static RECHECK: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
}

/// 屏上的一个窗口（窗口服务器给出的顺序，从前到后）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct OnScreen {
    id: u32,
    pid: i32,
    layer: i64,
    bounds: Rect,
}

/// 光标下查到的窗口。
struct Hit {
    win: SendElem,
    pid: i32,
    wid: u32,
    frame: Rect,
    /// 所属应用的 bundle id。
    app: String,
}

/// 交给工作线程的事：查光标下的窗口，或把查到的窗口切到前台。同一线程按先后执行，
/// 先选中的目标不会在后选中的之后才写入。
enum Job {
    Lookup {
        x: i32,
        y: i32,
        /// 主线程取得的光标处窗口编号（`windows::window_number_at`）。
        hit: Option<u32>,
        own: i32,
        /// 发起时的策略代号、移动版本与作废代号。
        generation: u64,
        version: u64,
        epoch: u64,
    },
    Raise {
        hit: Hit,
        /// 派出时的作废代号。
        epoch: u64,
        pause_key: PauseKey,
    },
    /// 切到前台后把键盘焦点交给光标下的分屏（见 `focus_pane`）。
    FocusPane {
        pid: i32,
        app: String,
        frame: Rect,
        /// 切换时的作废代号与暂停键。
        epoch: u64,
        pause_key: PauseKey,
    },
}

/// 检查时刻读到的事实（都不经过目标应用）。
struct Facts {
    settings: HoverFocusSettings,
    x: i32,
    y: i32,
    displays: Vec<Display>,
    list: Vec<OnScreen>,
}

/// 设置策略（主线程）；`None` 为不启用。与当前相同时什么也不做，不打断进行中的计时。
pub(crate) fn set_policy(policy: Option<HoverFocusSettings>) {
    if POLICY.with_borrow(|p| *p == policy) {
        return;
    }
    GEN.set(GEN.get() + 1);
    EPOCH.fetch_add(1, Ordering::SeqCst);
    SPACE.set(None);
    RECHECK.set(None);
    PACER.with_borrow_mut(|p| {
        *p = policy
            .as_ref()
            .map(|s| Pacer::new(s.require_stop, s.delay_ms));
    });
    let on = policy.is_some();
    POLICY.with_borrow_mut(|p| *p = policy);
    MONITOR.with_borrow_mut(|m| {
        if on && m.is_none() {
            let block = RcBlock::new(|_e: NonNull<NSEvent>| moved());
            *m = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
                NSEventMask::MouseMoved,
                &block,
            );
            if m.is_none() {
                log::warn!("hover: 无法监听鼠标移动");
            }
        } else if !on && let Some(old) = m.take() {
            // SAFETY: old 为 addGlobalMonitor 返回的监听对象。
            unsafe { NSEvent::removeMonitor(&old) };
        }
    });
}

/// 切换桌面（主线程）：在途的查询与切换一律作废（它们查的是上一个桌面）；勾了“切换桌面后不自动聚焦”时，
/// 切换前排下的检查也作废，否则按光标下的窗口检查一次。
pub(crate) fn on_space_changed() {
    EPOCH.fetch_add(1, Ordering::SeqCst);
    RECHECK.set(None);
    let ignore = POLICY.with_borrow(|p| p.as_ref().is_none_or(|p| p.ignore_space_change));
    if ignore {
        PACER.with_borrow_mut(|p| {
            if let Some(p) = p.as_mut() {
                p.cancel();
            }
        });
        return;
    }
    let now = now_ms();
    let cmd = NSEvent::modifierFlags_class().contains(NSEventModifierFlags::Command);
    SPACE.set(Some((now, cmd)));
    if let Some(due) = PACER.with_borrow_mut(|p| p.as_mut().and_then(|p| p.space_changed(now))) {
        arm(due);
    }
}

/// 鼠标移动（全局监听回调，主线程）：只交给 `Pacer`，需要时排一次延时任务。
/// 每个移动事件都会走到这里：只读一次光标位置（`NSEvent::mouseLocation`，左下角为原点），不换算坐标；
/// `Pacer` 只拿它比较相邻两次的位移，与检查时用的坐标系无关。
fn moved() {
    let p = NSEvent::mouseLocation();
    let (x, y) = (p.x.floor() as i32, p.y.floor() as i32);
    if let Some(due) = PACER.with_borrow_mut(|p| p.as_mut().and_then(|p| p.moved(x, y, now_ms()))) {
        arm(due);
    }
}

/// 在 `due` 时刻（`now_ms` 时钟）于主线程执行一次 `fire`。
fn arm(due: u64) {
    let generation = GEN.get();
    mainq::after(due.saturating_sub(now_ms()), move || fire(generation));
}

/// 延时任务到点：策略已变时丢弃；否则按 `Pacer` 的结果再排一次和/或检查。
fn fire(generation: u64) {
    if generation != GEN.get() {
        return;
    }
    let Some(wake) = PACER.with_borrow_mut(|p| p.as_mut().map(|p| p.fired(now_ms()))) else {
        return;
    };
    if let Some(next) = wake.next_ms {
        arm(next);
    }
    if wake.check {
        check();
    }
}

/// 切换器打开（主线程）：已派出、还没写入的切换作废。
pub(crate) fn on_switcher_open() {
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// 焦点窗口（`wid`）或前台应用（`pid`）变了（主线程）。悬停自己刚切过去的不算；其余视为用户用其他方式切换了窗口：
/// 作废待做的检查、待重查的检查和已派出、还没写入的切换。由切换桌面触发的检查除外：切换桌面时系统本身也会激活
/// 新桌面上的应用。
pub(crate) fn on_focus_changed(pid: Option<i32>, wid: Option<u32>) {
    let now = now_ms();
    let own = {
        let mut raised = RAISED.lock().unwrap_or_else(|e| e.into_inner());
        let own = match (wid, pid) {
            (Some(w), _) => raised.0.take(u64::from(w), now),
            (None, Some(p)) => raised.1.take(p as u64, now),
            (None, None) => false,
        };
        // 一次切换可能先后引起前台应用与焦点窗口两条通知，每条只消耗同类的那一条记录；
        // 不是它引起的说明焦点已转到别处，两条记录都作废。
        if !own {
            raised.0.clear();
            raised.1.clear();
        }
        own
    };
    if own {
        return;
    }
    let by_space = PACER.with_borrow(|p| p.as_ref().is_some_and(Pacer::by_space));
    if by_space {
        return;
    }
    PACER.with_borrow_mut(|p| {
        if let Some(p) = p.as_mut() {
            p.cancel();
        }
    });
    RECHECK.set(None);
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// 读此刻的事实；未启用或读不到光标位置时为 None。`with_list` 为假时不读屏上窗口列表（列表为空、不判断菜单）：
/// 检查到点时先做开销小的判定，列表留到查询结果回来复核时只读一次。
fn facts(with_list: bool) -> Option<Facts> {
    let settings = POLICY.with_borrow(Clone::clone)?;
    let (x, y) = cursor_point()?;
    Some(Facts {
        settings,
        x,
        y,
        displays: super::displays(),
        list: if with_list { on_screen() } else { Vec::new() },
    })
}

/// 不经过目标应用的条件（暂停键、鼠标键、切换器、拖动、菜单、显示器数、切换桌面的来由）。
fn moment_check(f: &Facts) -> Result<(), Skip> {
    let own = std::process::id() as i32;
    let by_space = PACER.with_borrow(|p| p.as_ref().is_some_and(Pacer::by_space));
    let moment = Moment {
        displays: f.displays.len(),
        held: drag::mods_of(NSEvent::modifierFlags_class()),
        button_held: NSEvent::pressedMouseButtons() != 0,
        switcher_open: session::active(),
        drag_engaged: drag::listening(),
        menu_open: menu_open(&f.list, own),
        by_activation: by_space
            && SPACE.get().is_some_and(|(at, cmd)| {
                space_by_activation(at, cmd, session::active(), session::ended_ms())
            }),
    };
    pre_check(&f.settings, &moment)
}

/// 检查一次：此刻的条件满足时，在后台线程查光标下的窗口，结果交回主线程的 `on_hit`。
/// 查询进行中时只记下要重新检查。
fn check() {
    let Some(f) = facts(false) else {
        return;
    };
    if let Err(skip) = moment_check(&f) {
        log_skip(skip);
        return;
    }
    let version = PACER.with_borrow(|p| p.as_ref().map_or(0, Pacer::version));
    if LOOKING.get() {
        RECHECK.set(Some((GEN.get(), version)));
        log::debug!("hover: busy, recheck later");
        return;
    }
    LOOKING.set(true);
    send(Job::Lookup {
        x: f.x,
        y: f.y,
        hit: windows::window_number_at(f.x, f.y),
        own: std::process::id() as i32,
        generation: GEN.get(),
        version,
        epoch: EPOCH.load(Ordering::SeqCst),
    });
}

/// 把事交给工作线程（首次调用时启动它）。
fn send(job: Job) {
    static WORKER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    let tx = WORKER.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        std::thread::spawn(move || {
            for job in rx {
                match job {
                    Job::Lookup {
                        x,
                        y,
                        hit,
                        own,
                        generation,
                        version,
                        epoch,
                    } => {
                        // 期限从真正开始查询时算起：排在前面的切换耗时不算在内。
                        let asked = Instant::now();
                        let found = lookup(x, y, hit, own);
                        mainq::run(move || on_hit(generation, version, epoch, asked, found));
                    }
                    Job::Raise {
                        hit,
                        epoch,
                        pause_key,
                    } => raise(&hit, epoch, pause_key),
                    Job::FocusPane {
                        pid,
                        app,
                        frame,
                        epoch,
                        pause_key,
                    } => focus_pane(pid, &app, &frame, epoch, pause_key),
                }
            }
        });
        Mutex::new(tx)
    });
    if tx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .send(job)
        .is_err()
    {
        log::warn!("hover: 工作线程不可用");
    }
}

/// 查询结果回到主线程（`generation`、`version`、`epoch` 为发起时的策略代号、移动版本与作废代号）。
/// 查询期间又有检查到点且按 `recheck_due` 仍有效时，结果作废、立即重新检查；策略已变、作废代号已变（切换桌面、
/// 用户切换了窗口）时丢弃。停下才切换时，发起之后又有移动的结果作废（由新的计时检查）；移动中也切换时，
/// 光标已离开查到的窗口的放弃。超时、此刻条件不再满足的放弃；其余按光标下窗口的条件判定，通过后交给工作线程切换。
fn on_hit(generation: u64, version: u64, epoch: u64, asked: Instant, hit: Option<Hit>) {
    LOOKING.set(false);
    let Some(require_stop) = POLICY.with_borrow(|p| p.as_ref().map(|p| p.require_stop)) else {
        RECHECK.set(None);
        return;
    };
    let current = PACER.with_borrow(|p| p.as_ref().map_or(0, Pacer::version));
    if recheck_due(RECHECK.take(), GEN.get(), require_stop, current) {
        check();
        return;
    }
    if generation != GEN.get() {
        return;
    }
    if EPOCH.load(Ordering::SeqCst) != epoch {
        log::debug!("hover: skip stale");
        return;
    }
    if asked.elapsed() > LOOKUP_TIMEOUT {
        log::info!("hover: skip timeout");
        return;
    }
    let Some(f) = facts(true) else {
        return;
    };
    if let Err(skip) = moment_check(&f) {
        log_skip(skip);
        return;
    }
    if f.settings.require_stop && current != version {
        log::debug!("hover: skip moved");
        return;
    }
    let hit = hit.filter(|h| {
        f.x >= h.frame.x && f.x < h.frame.right() && f.y >= h.frame.y && f.y < h.frame.bottom()
    });
    let focused = windows::last_focus();
    let focused_frame = focused
        .and_then(|id| f.list.iter().find(|w| w.id == id))
        .map(|w| w.bounds);
    let spot = hit.as_ref().map(|h| Spot {
        app: h.app.clone(),
        frame: h.frame,
        is_focused: Some(h.wid) == focused,
        focused_frame,
        cursor_display: display_at(&f.displays, f.x, f.y),
        focused_display: focused_frame.and_then(|r| {
            let (cx, cy) = r.center();
            display_at(&f.displays, cx, cy)
        }),
    });
    match (spot_check(&f.settings, spot.as_ref()), hit) {
        (Ok(()), Some(h)) => send(Job::Raise {
            hit: h,
            epoch,
            pause_key: f.settings.pause_key,
        }),
        (Err(skip), _) => log_skip(skip),
        _ => {}
    }
}

/// 记一行不切换的原因：常见的“已是焦点”“不是窗口”“同一显示器”“忽略”“会压住焦点窗口”只记 debug，其余记 info。
fn log_skip(skip: Skip) {
    match skip {
        Skip::Focused | Skip::NotWindow | Skip::SameDisplay | Skip::Ignored | Skip::Covers => {
            log::debug!("hover: skip {}", skip.as_str());
        }
        _ => log::info!("hover: skip {}", skip.as_str()),
    }
}

/// 光标下的窗口是否按切换器的规则算普通窗口：所属应用为普通应用（激活策略 Regular），
/// 子角色读不到或为标准窗口、对话框（浮动面板等不算）。
fn normal_window(regular_app: bool, subrole: Option<&str>) -> bool {
    regular_app && subrole.is_none_or(|s| s == "AXStandardWindow" || s == "AXDialog")
}

/// 光标处会收到点击的普通窗口（后台线程；`hit` 见 `ax::window_at`）；不是普通窗口、属于本进程（`own`）或读不到外框时为 None。
fn lookup(x: i32, y: i32, hit: Option<u32>, own: i32) -> Option<Hit> {
    let win = ax::window_at(x, y, hit)?;
    let pid = ax::pid(&win).filter(|&p| p != own)?;
    let regular = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .is_some_and(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular);
    if !normal_window(regular, ax::string_attr(&win, "AXSubrole").as_deref()) {
        return None;
    }
    let wid = private::window_id(&win)?;
    let (origin, size) = ax::frame(&win)?;
    Some(Hit {
        win: SendElem(win),
        pid,
        wid,
        frame: to_rect(origin, size),
        app: bundle_id(pid),
    })
}

/// 把查到的窗口提到最前面并激活它的应用（工作线程）。每次写入之前核对：作废代号仍是派出时的 `epoch`
/// （期间关闭、暂停、切换桌面、打开切换器或用户切换了窗口就不再写），此刻没有按着暂停键或鼠标键，光标仍在该窗口上，
/// 也没有打开的菜单；`AXRaise` 失败时不再激活应用。结果只记日志。
fn raise(h: &Hit, epoch: u64, pause_key: PauseKey) {
    let own = std::process::id() as i32;
    let valid = || {
        EPOCH.load(Ordering::SeqCst) == epoch
            && !held_now(pause_key)
            && cursor_on(&h.frame)
            && !menu_open(&on_screen(), own)
    };
    if !valid() {
        log::info!("hover: skip cancelled");
        return;
    }
    {
        let mut raised = RAISED.lock().unwrap_or_else(|e| e.into_inner());
        raised.0.note(u64::from(h.wid), now_ms());
        raised.1.note(h.pid as u64, now_ms());
    }
    // SAFETY: 为任意进程号创建应用元素是安全的；进程不存在时后续读写失败。
    let app_el = unsafe { AXUIElement::new_application(h.pid) };
    // SAFETY: 只设置这两个元素自己的消息超时；动作名为有效 CFString。
    let raised = unsafe {
        let _ = h.win.0.set_messaging_timeout(RAISE_TIMEOUT_SECS);
        let _ = app_el.set_messaging_timeout(RAISE_TIMEOUT_SECS);
        h.win.0.perform_action(&CFString::from_str("AXRaise")) == AXError::Success
    };
    let clear = || {
        let mut raised = RAISED.lock().unwrap_or_else(|e| e.into_inner());
        raised.0.clear();
        raised.1.clear();
    };
    if !raised {
        clear();
        log::info!("hover: raise failed {} {} raise=false", h.app, h.wid);
        return;
    }
    if !valid() {
        clear();
        log::info!("hover: skip cancelled");
        return;
    }
    if ax::set_bool(&app_el, "AXFrontmost", true) {
        log::info!("hover: raise {} {}", h.app, h.wid);
        if focus_pane_after_raise(&h.app) {
            let (pid, app, frame) = (h.pid, h.app.clone(), h.frame);
            // 等约 100 毫秒让激活生效，免得应用随后又恢复原来的分屏。
            mainq::after(100, move || {
                send(Job::FocusPane {
                    pid,
                    app,
                    frame,
                    epoch,
                    pause_key,
                })
            });
        }
    } else {
        clear();
        log::info!("hover: raise failed {} {} front=false", h.app, h.wid);
    }
}

/// 把键盘焦点交给光标下的终端分屏（工作线程，在悬停把名单内应用切到前台约 100 毫秒后执行）。按光标此刻的位置
/// 查元素，查之前与写焦点之前都核对：作废代号未变（期间没有用其他方式切换窗口、关闭功能或切换桌面）、光标仍在该窗口内
/// 且没离开查询时的位置、没按暂停键或鼠标键、没有打开的菜单。查到的元素属于该应用进程、且角色是文本区（终端分屏）时
/// 才设它的焦点属性，侧栏、标签栏等其他元素保持应用自己的焦点。结果只记日志。
fn focus_pane(pid: i32, app: &str, frame: &Rect, epoch: u64, pause_key: PauseKey) {
    let own = std::process::id() as i32;
    let p = CGEvent::location(CGEvent::new(None).as_deref());
    let (x, y) = (p.x.floor() as i32, p.y.floor() as i32);
    let valid = || {
        let now = CGEvent::location(CGEvent::new(None).as_deref());
        EPOCH.load(Ordering::SeqCst) == epoch
            && (now.x.floor() as i32, now.y.floor() as i32) == (x, y)
            && x >= frame.x
            && x < frame.right()
            && y >= frame.y
            && y < frame.bottom()
            && !held_now(pause_key)
            && !menu_open(&on_screen(), own)
    };
    if !valid() {
        log::info!("hover: skip pane cancelled");
        return;
    }
    let Some(el) = ax::element_at(x, y) else {
        log::info!("hover: skip pane none");
        return;
    };
    if ax::pid(&el) != Some(pid) {
        log::info!("hover: skip pane other-app");
        return;
    }
    let role = ax::string_attr(&el, "AXRole");
    if role.as_deref() != Some("AXTextArea") {
        log::info!("hover: skip pane {}", role.as_deref().unwrap_or("none"));
    } else if !valid() {
        log::info!("hover: skip pane cancelled");
    } else if ax::set_bool(&el, "AXFocused", true) {
        log::info!("hover: focus pane {app}");
    } else {
        log::info!("hover: focus pane failed {app}");
    }
}

/// 光标此刻是否仍在查到的窗口范围内（窗口服务器记录的位置，任意线程可读；原点在主屏左上角，与 AX 坐标一致）。
fn cursor_on(frame: &Rect) -> bool {
    let p = CGEvent::location(CGEvent::new(None).as_deref());
    let (x, y) = (p.x.floor() as i32, p.y.floor() as i32);
    x >= frame.x && x < frame.right() && y >= frame.y && y < frame.bottom()
}

/// 此刻是否按着暂停键或任一鼠标键（窗口服务器记录的物理状态，任意线程可读）。
fn held_now(pause_key: PauseKey) -> bool {
    let state = CGEventSourceStateID::CombinedSessionState;
    let flags = CGEventSource::flags_state(state);
    let paused = match pause_key {
        PauseKey::Ctrl => flags.contains(CGEventFlags::MaskControl),
        PauseKey::Alt => flags.contains(CGEventFlags::MaskAlternate),
        PauseKey::Off => false,
    };
    paused
        || [
            CGMouseButton::Left,
            CGMouseButton::Right,
            CGMouseButton::Center,
        ]
        .into_iter()
        .any(|b| CGEventSource::button_state(state, b))
}

/// 屏上的窗口（只含当前显示的、不含桌面元素），从前到后。
fn on_screen() -> Vec<OnScreen> {
    let option =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(option, 0) else {
        return Vec::new();
    };
    // SAFETY: 该函数返回的数组元素都是 CFDictionary<CFString, CFType>；以下键均为 CoreGraphics 导出的常量。
    let (list, k_id, k_pid, k_layer, k_bounds) = unsafe {
        let list: &CFArray<CFDictionary<CFString, CFType>> = list.cast_unchecked();
        (
            list,
            kCGWindowNumber,
            kCGWindowOwnerPID,
            kCGWindowLayer,
            kCGWindowBounds,
        )
    };
    let mut out = Vec::new();
    for info in list.iter() {
        let number = |k: &CFString| info.get(k).and_then(|v| v.downcast::<CFNumber>().ok());
        let (Some(id), Some(pid), Some(layer)) = (
            number(k_id).and_then(|n| n.as_i64()),
            number(k_pid).and_then(|n| n.as_i64()),
            number(k_layer).and_then(|n| n.as_i64()),
        ) else {
            continue;
        };
        let Some(dict) = info
            .get(k_bounds)
            .and_then(|v| v.downcast::<CFDictionary>().ok())
        else {
            continue;
        };
        let mut r = CGRect::default();
        // SAFETY: bounds 字典由系统生成，r 为有效的输出结构。
        if !unsafe { CGRectMakeWithDictionaryRepresentation(Some(&dict), &mut r) } {
            continue;
        }
        out.push(OnScreen {
            id: id as u32,
            pid: pid as i32,
            layer,
            bounds: Rect {
                x: r.origin.x.round() as i32,
                y: r.origin.y.round() as i32,
                w: r.size.width.round() as i32,
                h: r.size.height.round() as i32,
            },
        });
    }
    out
}

/// 屏上有其他进程的弹出菜单层窗口：有菜单或右键菜单打开着。本进程（`own`）的切换器浮层也在这一层，
/// 切换器另由会话状态判断，这里不算。
fn menu_open(list: &[OnScreen], own: i32) -> bool {
    list.iter()
        .any(|w| w.layer == POPUP_MENU_LAYER && w.pid != own)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rect;

    /// 下面两个测试都读写作废代号等全局状态，串行执行。
    static SERIAL: Mutex<()> = Mutex::new(());

    /// 一次悬停切换先后引起前台应用与焦点窗口两条通知：两条都认作自身引起，不作废待做的检查；
    /// 之后用户手动切回同一窗口则作废。
    #[test]
    fn both_notifications_of_one_raise_are_own() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        {
            let mut raised = RAISED.lock().unwrap_or_else(|e| e.into_inner());
            raised.0.note(77, now);
            raised.1.note(66, now);
        }
        let before = EPOCH.load(Ordering::SeqCst);
        on_focus_changed(Some(66), None);
        on_focus_changed(None, Some(77));
        assert_eq!(EPOCH.load(Ordering::SeqCst), before);
        on_focus_changed(None, Some(77));
        assert_eq!(EPOCH.load(Ordering::SeqCst), before + 1);
    }

    /// 勾选“切换桌面后不自动聚焦”时，切换桌面作废切换前排下的检查：旧桌面上的移动不会在新桌面上触发切换。
    #[test]
    fn space_change_cancels_pending_when_ignored() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        POLICY.set(Some(HoverFocusSettings {
            enabled: true,
            ignore_space_change: true,
            ..HoverFocusSettings::default()
        }));
        PACER.set(Some(Pacer::new(true, 50)));
        PACER.with_borrow_mut(|p| p.as_mut().map(|p| p.moved(10, 10, 1_000)));
        on_space_changed();
        let wake = PACER.with_borrow_mut(|p| p.as_mut().map(|p| p.fired(5_000)));
        assert!(wake.is_some_and(|w| !w.check));
        POLICY.set(None);
        PACER.set(None);
    }

    /// 光标下的窗口按切换器的规则判断：普通应用的标准窗口、对话框算，浮动面板、非普通应用的窗口不算；子角色读不到时算。
    #[test]
    fn normal_window_follows_switcher_rules() {
        assert!(normal_window(true, Some("AXStandardWindow")));
        assert!(normal_window(true, Some("AXDialog")));
        assert!(normal_window(true, None));
        assert!(!normal_window(true, Some("AXFloatingWindow")));
        assert!(!normal_window(true, Some("AXSystemFloatingWindow")));
        assert!(!normal_window(false, Some("AXStandardWindow")));
    }

    /// 屏上有其他进程的弹出菜单层窗口即视为有菜单打开；本进程的切换器浮层也在这一层，不算。
    #[test]
    fn menu_layer_detected() {
        let w = |pid, layer| OnScreen {
            id: 1,
            pid,
            layer,
            bounds: Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
        };
        assert!(menu_open(&[w(1, 0), w(1, 101)], 9));
        assert!(!menu_open(&[w(1, 0), w(1, 25)], 9));
        assert!(!menu_open(&[w(1, 0), w(9, 101)], 9));
    }
}
