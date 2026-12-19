//! macOS 切换器的快捷键、会话按键拦截与系统 ⌘Tab。
//!
//! 切换快捷键用 Carbon 热键（signature `tbsw`）。触发时先启用会话期间才开启的 CGEventTap，再投递 `SwitcherOpen`；
//! 拦截回调只把映射后的按键按顺序交给主队列，回调本身立即返回，避免被系统以超时停用。
//! 例外应用在前台（或全屏）时注销切换器热键，把组合键交还给它；未授权或暂停时整套停用并恢复系统 ⌘Tab。

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::NonNull;

use objc2_app_kit::NSWorkspace;
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use tabtile_core::shortcut::{Mods, Shortcut};
use tabtile_core::switcher::{exception_blocks, session_key, session_passthrough};

use super::cmdtab::{self, CmdTabRecord};
use super::{ax, event_loop, hotkey, keymap, mainq, private, tracking};
use crate::{Event, HotkeyError, NoIntercept, SwitcherPolicy, TriggerSpec};

/// 进行中的会话：本套的正向组合与按住键，按住键是否已松开过。
struct Session {
    forward: Shortcut,
    hold: Mods,
    released: bool,
}

/// 切换器快捷键的注册状态。
struct Keys {
    specs: Vec<TriggerSpec>,
    /// 与 specs 一一对应的 Carbon 句柄；被例外或停用注销时为 None。
    handles: Vec<Option<usize>>,
    policy: SwitcherPolicy,
    /// 当前是否因例外应用而注销了热键。
    blocked: bool,
}

thread_local! {
    static KEYS: RefCell<Keys> = const {
        RefCell::new(Keys {
            specs: Vec::new(),
            handles: Vec::new(),
            // 初始为停用：常驻程序下发策略（已授权且未暂停）之前不注册热键、不接管系统 ⌘Tab。
            policy: SwitcherPolicy { enabled: false, exceptions: Vec::new() },
            blocked: false,
        })
    };
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static TAP: RefCell<Option<CFRetained<CFMachPort>>> = const { RefCell::new(None) };
    /// 最近一次结束会话的时刻（`now_ms` 时钟）：悬停聚焦据此判断切换桌面是否由切换器引起。
    static ENDED_MS: Cell<Option<u64>> = const { Cell::new(None) };
}

/// `cmdtab.json` 所在目录；未设置时为配置目录。
static RECORD_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// 把 `cmdtab.json` 放到 `dir`（只在第一次调用时生效）。只给集成测试用：测试进程及其启动的常驻实例放到隔离目录，
/// 不改动或消耗本机常驻实例的恢复记录；正常运行固定在配置目录，与所读配置文件无关。
pub fn set_cmdtab_record_dir(dir: PathBuf) {
    let _ = RECORD_DIR.set(dir);
}

/// `cmdtab.json` 的路径。
pub fn cmdtab_record_path() -> PathBuf {
    RECORD_DIR
        .get()
        .cloned()
        .unwrap_or_else(super::config_dir)
        .join("cmdtab.json")
}

/// 测试与诊断用：系统符号热键当前是否启用（1 = ⌘Tab，2 = ⌘⇧Tab）。
pub fn symbolic_hotkey_enabled(id: i32) -> bool {
    private::symbolic_hotkey(id)
}

/// 测试与诊断用：启用或关闭系统符号热键（测试前后设定初始状态）。
pub fn set_symbolic_hotkey_enabled(id: i32, on: bool) {
    private::set_symbolic_hotkey(id, on);
}

/// CGEventFlags 中的修饰键。
pub(crate) fn mods_of(flags: CGEventFlags) -> Mods {
    Mods {
        ctrl: flags.contains(CGEventFlags::MaskControl),
        alt: flags.contains(CGEventFlags::MaskAlternate),
        shift: flags.contains(CGEventFlags::MaskShift),
        cmd: flags.contains(CGEventFlags::MaskCommand),
    }
}

/// `held` 是否包含 `hold` 的全部修饰键。
fn holds(held: Mods, hold: Mods) -> bool {
    (!hold.ctrl || held.ctrl)
        && (!hold.alt || held.alt)
        && (!hold.shift || held.shift)
        && (!hold.cmd || held.cmd)
}

/// 注册一个触发组合。
fn register(index: usize, spec: &TriggerSpec) -> Result<usize, HotkeyError> {
    let code = keymap::carbon_keycode(spec.shortcut.key).ok_or(HotkeyError::UnsupportedKey)?;
    hotkey::register_with(
        hotkey::SWITCHER_SIGNATURE,
        index as u32,
        code,
        keymap::carbon_mods(spec.shortcut.mods),
    )
    .map_err(|status| {
        log::warn!("切换器快捷键 {} 注册失败：OSStatus {status}", spec.shortcut);
        HotkeyError::Occupied
    })
}

/// 读取 `cmdtab.json`；不存在或格式不对时为 None。
fn read_record() -> Option<CmdTabRecord> {
    std::fs::read_to_string(cmdtab_record_path())
        .ok()
        .and_then(|t| cmdtab::from_json(&t))
}

/// ⌘Tab 与 ⌘⇧Tab（系统符号热键 1、2 对应的组合）。
fn cmdtab_shortcuts() -> [Shortcut; 2] {
    ["cmd+tab", "cmd+shift+tab"].map(|s| s.parse().expect("合法"))
}

/// 原子写入记录（先写临时文件再改名）；没有 true 的位时删除文件。返回是否成功。
fn write_record(r: CmdTabRecord) -> bool {
    let path = cmdtab_record_path();
    if !r.bits.iter().any(|b| *b) {
        return match std::fs::remove_file(&path) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => {
                log::error!("删除 {} 失败：{e}", path.display());
                false
            }
        };
    }
    let tmp = path.with_extension("json.tmp");
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&tmp, cmdtab::to_json(r)))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = &written {
        log::error!("写入 {} 失败：{e}", path.display());
    }
    written.is_ok()
}

/// 按位启用系统符号热键（`bits[d]` 为 true 的位），返回启用失败、仍处于关闭的位。
fn enable_bits(bits: [bool; 2]) -> [bool; 2] {
    [0, 1].map(|d| {
        let failed = bits[d] && private::set_symbolic_hotkey(d as i32 + 1, true) != 0;
        if failed {
            log::error!("恢复系统符号热键 {} 失败", d + 1);
        }
        failed
    })
}

/// 录制快捷键期间关闭系统 ⌘Tab 与 ⇧⌘Tab，返回本次实际关闭的方向（原本开着、且关闭成功）；关闭的位写入恢复记录。
pub(crate) fn suspend_cmdtab_for_recording() -> [bool; 2] {
    let turned = [1, 2]
        .map(|id| private::symbolic_hotkey(id) && private::set_symbolic_hotkey(id, false) == 0);
    let old = read_record().unwrap_or_default().bits;
    write_record(CmdTabRecord {
        bits: [0, 1].map(|d| old[d] || turned[d]),
    });
    turned
}

/// 录制结束：重新启用录制时关闭的方向；恢复成功的位从记录里去掉。
pub(crate) fn resume_cmdtab_after_recording(turned: [bool; 2]) {
    let failed = enable_bits(turned);
    let old = read_record().unwrap_or_default().bits;
    write_record(CmdTabRecord {
        bits: [0, 1].map(|d| old[d] && !(turned[d] && !failed[d])),
    });
}

/// 整套停用：恢复记录里本程序关闭过的位；恢复失败的位留在记录里，下次再恢复。
fn restore_cmdtab() {
    if let Some(r) = read_record() {
        let failed = enable_bits(cmdtab::plan_restore(Some(r)));
        write_record(CmdTabRecord { bits: failed });
    }
}

/// 按实际注册结果对账：记录里由本程序关闭、但本次没有接管成功的方向立即恢复（恢复失败的留在记录里），接管成功的保留。
fn reconcile_cmdtab(specs: &[TriggerSpec], handles: &[Option<usize>]) {
    let Some(r) = read_record() else { return };
    let registered = cmdtab_shortcuts().map(|c| {
        specs
            .iter()
            .zip(handles)
            .any(|(t, h)| t.shortcut == c && h.is_some())
    });
    let (kept, restore) = cmdtab::plan_rollback(r, registered);
    let failed = enable_bits(restore);
    write_record(CmdTabRecord {
        bits: [0, 1].map(|d| kept.bits[d] || failed[d]),
    });
}

/// 设置切换器的触发组合（`plan_triggers` 的结果），按顺序返回各自的注册结果。
///
/// 停用时（未授权或暂停）只记下组合、按记录恢复系统 ⌘Tab，不注册，全部返回成功；启用后调用方再设置一次组合才实际注册。
pub(crate) fn set_hotkeys(specs: &[TriggerSpec]) -> Vec<Result<(), HotkeyError>> {
    unregister_all();
    let enabled = KEYS.with_borrow_mut(|k| {
        k.specs = specs.to_vec();
        k.handles = vec![None; specs.len()];
        k.blocked = false;
        k.policy.enabled
    });
    if !enabled {
        restore_cmdtab();
        return specs.iter().map(|_| Ok(())).collect();
    }
    let results = take_over(specs);
    reevaluate();
    results
}

/// 接管并注册 `specs`，记下句柄，按顺序返回结果。
/// 含 ⌘Tab / ⌘⇧Tab 时先把要关闭的位写入 `cmdtab.json`，写入成功且关闭成功的方向才注册，其余记为未生效；
/// 注册后按实际结果对账（含上次异常退出留下的记录）。
fn take_over(specs: &[TriggerSpec]) -> Vec<Result<(), HotkeyError>> {
    let cmd = cmdtab_shortcuts();
    let wanted = cmd.map(|c| specs.iter().any(|t| t.shortcut == c));
    let mut refused: [Option<tabtile_core::i18n::Label>; 2] = [None; 2];
    if wanted.iter().any(|w| *w) {
        let enabled_now = [1, 2].map(private::symbolic_hotkey);
        let (r, off) = cmdtab::plan_disable(read_record(), enabled_now, wanted);
        if write_record(r) {
            for (d, turn_off) in off.iter().enumerate() {
                if *turn_off && private::set_symbolic_hotkey(d as i32 + 1, false) != 0 {
                    log::error!("关闭系统符号热键 {} 失败", d + 1);
                    refused[d] = Some(tabtile_core::i18n::CMDTAB_OFF_FAILED);
                }
            }
        } else {
            refused = off.map(|o| o.then_some(tabtile_core::i18n::CMDTAB_SAVE_FAILED));
        }
    }
    let results: Vec<Result<usize, HotkeyError>> = specs
        .iter()
        .enumerate()
        .map(|(i, s)| {
            match cmd
                .iter()
                .position(|c| *c == s.shortcut)
                .and_then(|d| refused[d])
            {
                Some(why) => Err(HotkeyError::Unavailable(why)),
                None => register(i, s),
            }
        })
        .collect();
    let handles: Vec<Option<usize>> = results.iter().map(|r| r.as_ref().ok().copied()).collect();
    reconcile_cmdtab(specs, &handles);
    KEYS.with_borrow_mut(|k| k.handles = handles);
    results.into_iter().map(|r| r.map(|_| ())).collect()
}

/// 注销全部切换器热键（保留触发组合，以便之后重新注册）。
fn unregister_all() {
    KEYS.with_borrow_mut(|k| {
        for h in k.handles.iter_mut().filter_map(Option::take) {
            hotkey::unregister(h);
        }
    });
}

/// 设置拦截策略：已授权且未暂停时按例外表决定是否交还快捷键；停用时注销热键并恢复系统 ⌘Tab。
/// 由停用变为启用时不在这里注册：调用方随后重新设置组合，拿到实际注册结果。
pub(crate) fn set_policy(policy: &SwitcherPolicy) {
    let was_enabled =
        KEYS.with_borrow_mut(|k| std::mem::replace(&mut k.policy, policy.clone()).enabled);
    if was_enabled && !policy.enabled {
        unregister_all();
        restore_cmdtab();
        KEYS.with_borrow_mut(|k| k.blocked = false);
    }
    reevaluate();
    super::hyper::reevaluate();
}

/// 前台应用的 bundle id，及其在当前例外表中匹配到的“不拦截”规则（没有匹配为 `None`）。
pub(crate) fn front_rule() -> (String, Option<NoIntercept>) {
    let front = NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .and_then(|a| a.bundleIdentifier())
        .map(|b| b.to_string())
        .unwrap_or_default();
    let rule = KEYS.with_borrow(|k| {
        k.policy
            .exceptions
            .iter()
            .find(|e| tabtile_core::switcher::app_matches(&front, &e.app))
            .map(|e| e.no_intercept)
    });
    (front, rule)
}

/// 前台应用、焦点窗口或 Space 变化时重新判定例外：命中时注销切换器热键，不再命中时注册回来。系统 ⌘Tab 保持关闭。
pub(crate) fn reevaluate() {
    let (enabled, exceptions, has_specs, blocked) = KEYS.with_borrow(|k| {
        (
            k.policy.enabled,
            k.policy.exceptions.clone(),
            !k.specs.is_empty(),
            k.blocked,
        )
    });
    if !enabled || !has_specs {
        return;
    }
    let (front, rule) = front_rule();
    let needs_fullscreen = rule == Some(NoIntercept::Fullscreen);
    let fullscreen = needs_fullscreen
        && super::focused_window().is_some_and(|w| ax::bool_attr(&w.element, "AXFullScreen"));
    let block = exception_blocks(&exceptions, &front, fullscreen);
    if block == blocked {
        return;
    }
    if block {
        unregister_all();
        log::info!("switcher: 例外应用 {front} 在前台，交还切换快捷键");
    } else {
        // 与首次接管相同的步骤（写记录、关闭系统位、注册、对账）；失败只能写日志，菜单仍是上次设置组合时的结果。
        let specs = KEYS.with_borrow(|k| k.specs.clone());
        for (s, r) in specs.iter().zip(take_over(&specs)) {
            if let Err(e) = r {
                log::error!("switcher: 恢复拦截 {} 失败：{e:?}", s.shortcut);
            }
        }
        log::info!("switcher: 恢复拦截切换快捷键");
    }
    KEYS.with_borrow_mut(|k| k.blocked = block);
}

/// 事件循环退出时：注销热键、结束会话、恢复系统 ⌘Tab。
pub(crate) fn release_all() {
    end_session();
    unregister_all();
    restore_cmdtab();
}

/// 最近一次结束切换器会话的时刻（主线程）；还没有结束过会话时为 None。
pub(crate) fn ended_ms() -> Option<u64> {
    ENDED_MS.get()
}

/// 切换器会话是否进行中（主线程）：鼠标拖动在切换器显示中不抓窗口。
pub(crate) fn active() -> bool {
    SESSION.with_borrow(Option::is_some)
}

/// 切换快捷键触发（Carbon 回调，主线程）：启用拦截，投递 `SwitcherOpen`；启用之前按住键已松开时补发 `HoldReleased`。
pub(crate) fn on_trigger(index: usize, at_ms: u64) {
    let Some((spec, forward)) = KEYS.with_borrow(|k| {
        let spec = *k.specs.get(index)?;
        let forward = k
            .specs
            .iter()
            .find(|t| t.set == spec.set && !t.reverse)
            .map_or(spec.shortcut, |t| t.shortcut);
        Some((spec, forward))
    }) else {
        return;
    };
    SESSION.with_borrow_mut(|s| {
        *s = Some(Session {
            forward,
            hold: forward.mods,
            released: false,
        })
    });
    // 拦截不可用时会话里的按键（含松开按住键）收不到，不打开会话。
    if !enable_tap(true) {
        log::error!("switcher: 会话按键拦截不可用，不打开切换器");
        SESSION.with_borrow_mut(|s| *s = None);
        return;
    }
    super::hover::on_switcher_open();
    event_loop::dispatch(Event::SwitcherOpen {
        set: spec.set,
        reverse: spec.reverse,
        at_ms,
    });
    let held = mods_of(CGEventSource::flags_state(
        CGEventSourceStateID::HIDSystemState,
    ));
    let release = SESSION.with_borrow_mut(|s| match s {
        Some(s) if !s.released && !holds(held, s.hold) => {
            s.released = true;
            true
        }
        _ => false,
    });
    if release {
        event_loop::dispatch(Event::HoldReleased);
    }
}

/// 结束会话：停用拦截，停止窗口变化跟踪。
pub(crate) fn end_session() {
    SESSION.with_borrow_mut(|s| *s = None);
    ENDED_MS.set(Some(super::now_ms()));
    enable_tap(false);
    tracking::stop_change_tracking();
}

/// 启用或停用会话拦截；第一次启用时创建事件拦截并挂到主运行循环。返回拦截是否存在（创建失败时为 false）。
fn enable_tap(on: bool) -> bool {
    TAP.with_borrow_mut(|slot| {
        if slot.is_none() && on {
            *slot = create_tap();
        }
        let Some(tap) = slot.as_ref() else {
            return false;
        };
        CGEvent::tap_enable(tap, on);
        true
    })
}

/// 创建会话拦截（按下、抬起、修饰键变化）。没有辅助功能权限时创建失败，返回 None。
fn create_tap() -> Option<CFRetained<CFMachPort>> {
    let mask = (1u64 << CGEventType::KeyDown.0)
        | (1 << CGEventType::KeyUp.0)
        | (1 << CGEventType::FlagsChanged.0);
    // SAFETY: 回调为静态函数，不使用 user_info。
    let tap = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            mask,
            Some(on_tap),
            std::ptr::null_mut(),
        )
    };
    let Some(tap) = tap else {
        log::error!("创建会话按键拦截失败（需要辅助功能权限）");
        return None;
    };
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0)?;
    let main = CFRunLoop::main()?;
    // SAFETY: kCFRunLoopCommonModes 是系统常量。
    main.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    Some(tap)
}

/// 会话拦截回调：切换器用到的按下映射后吞掉；用不到的按下中，组合键与功能键放行（截图等全局快捷键可用，见
/// `session_passthrough`），其余吞掉；抬起与修饰键放行。按住键中任一个松开时发一次 `HoldReleased`。
/// 事件经主队列按顺序投递，回调立即返回。
unsafe extern "C-unwind" fn on_tap(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        if SESSION.with_borrow(Option::is_some) {
            log::warn!("会话按键拦截被系统停用（{kind:?}），已重新启用");
            enable_tap(true);
        }
        return pass;
    }
    // SAFETY: event 在回调期间有效。
    let e = unsafe { event.as_ref() };
    let held = mods_of(CGEvent::flags(Some(e)));
    let mut out = None;
    let swallow = SESSION.with_borrow_mut(|s| {
        let Some(s) = s.as_mut() else { return false };
        if kind == CGEventType::FlagsChanged {
            if !s.released && !holds(held, s.hold) {
                s.released = true;
                out = Some(None);
            }
            return false;
        }
        if kind == CGEventType::KeyDown {
            let code =
                CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventKeycode) as u32;
            let repeat =
                CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventAutorepeat) != 0;
            // 事件时间戳为开机以来的纳秒（与 now_ms 同一时钟），主线程忙时回调延后执行也按实际按下时刻计时。
            let at_ms = CGEvent::timestamp(Some(e)) / 1_000_000;
            let Some(nav) =
                keymap::key_for_carbon(code).and_then(|k| session_key(&s.forward, k, held))
            else {
                return !session_passthrough(held, keymap::is_function_key(code));
            };
            out = Some(Some((nav, repeat, at_ms)));
            return true;
        }
        // 抬起事件一律放行：吞掉触发键的抬起时，Carbon 认为该热键一直按着，下一次按同一组合不再触发。
        false
    });
    if let Some(ev) = out {
        // 只传可跨线程的数据，到主队列再组装事件（Event 本身含 AX 元素，不能跨线程）。
        mainq::run(move || {
            event_loop::dispatch(match ev {
                None => Event::HoldReleased,
                Some((key, repeat, at_ms)) => Event::SessionKey { key, repeat, at_ms },
            })
        });
    }
    if swallow { std::ptr::null_mut() } else { pass }
}
