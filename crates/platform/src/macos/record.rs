//! 快捷键录制：录制期间用会话级主动 CGEventTap 抓下一次按下的非修饰键并吞掉，
//! 同时临时关闭系统 ⌘Tab 与 ⇧⌘Tab（让这两个组合也能录到），结束时恢复录制前的状态。

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use tabtile_core::shortcut::{Key, Mods, Shortcut};

use super::{event_loop, hyper, keymap, session};
use crate::{Event, PlatformError};

/// 进行中的录制。
struct Recording {
    token: u32,
    tap: CFRetained<CFMachPort>,
    source: CFRetained<CFRunLoopSource>,
    /// 录制开始时实际关闭的系统 ⌘Tab 方向。
    cmdtab: [bool; 2],
}

thread_local! {
    static RECORDING: RefCell<Option<Recording>> = const { RefCell::new(None) };
}

/// 是否正在录制快捷键（鼠标拖动在录制期间不触发）。必须在主线程调用。
pub(crate) fn active() -> bool {
    RECORDING.with_borrow(Option::is_some)
}

/// 开始录制（已在录制时先结束旧的）。没有辅助功能权限、建不了事件拦截时返回错误。
pub(crate) fn begin(token: u32) -> Result<(), PlatformError> {
    end();
    let mask = (1u64 << CGEventType::KeyDown.0) | (1 << CGEventType::FlagsChanged.0);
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
    }
    .ok_or(PlatformError::NotTrusted)?;
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0).ok_or_else(|| {
        PlatformError::LocalizedOs(tabtile_core::i18n::Localized::render(|lang| {
            tabtile_core::i18n::RECORD_EVENT_FAILED.text(lang).into()
        }))
    })?;
    let main = CFRunLoop::main().ok_or_else(|| {
        PlatformError::LocalizedOs(tabtile_core::i18n::Localized::render(|lang| {
            tabtile_core::i18n::NO_RUN_LOOP.text(lang).into()
        }))
    })?;
    // SAFETY: kCFRunLoopCommonModes 是系统常量。
    main.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    let cmdtab = session::suspend_cmdtab_for_recording();
    RECORDING.with_borrow_mut(|r| {
        *r = Some(Recording {
            token,
            tap,
            source,
            cmdtab,
        })
    });
    Ok(())
}

/// 结束录制：拆掉事件拦截并恢复系统 ⌘Tab。没有在录制时什么也不做。
pub(crate) fn end() {
    let Some(r) = RECORDING.with_borrow_mut(Option::take) else {
        return;
    };
    CGEvent::tap_enable(&r.tap, false);
    r.tap.invalidate();
    if let Some(main) = CFRunLoop::main() {
        // SAFETY: 同上。
        main.remove_source(Some(&r.source), unsafe { kCFRunLoopCommonModes });
    }
    session::resume_cmdtab_after_recording(r.cmdtab);
}

/// 拦截回调（主线程）：按下的非修饰键结束录制并吞掉；映射不了的键吞掉继续等；修饰键变化放行。
/// Hyper Key（映射后的 F18）放行给 Hyper 拦截记下按住状态；按住它时录到的组合为 ✦（四个修饰键）。
unsafe extern "C-unwind" fn on_tap(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        RECORDING.with_borrow(|r| {
            if let Some(r) = r {
                CGEvent::tap_enable(&r.tap, true);
            }
        });
        return pass;
    }
    if kind != CGEventType::KeyDown {
        return pass;
    }
    // SAFETY: event 在回调期间有效。
    let e = unsafe { event.as_ref() };
    let code = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventKeycode) as u32;
    if code == hyper::F18_CODE {
        return pass;
    }
    let hyper = hyper::held();
    if hyper {
        hyper::mark_used();
    }
    let Some(key) = keymap::key_for_carbon(code) else {
        return std::ptr::null_mut();
    };
    let mods = if hyper {
        Mods::ALL
    } else {
        session::mods_of(CGEvent::flags(Some(e)))
    };
    let shortcut =
        (key != Key::Escape || mods != Mods::default()).then_some(Shortcut { mods, key });
    let token = RECORDING.with_borrow(|r| r.as_ref().map(|r| r.token));
    if let Some(token) = token {
        // 回调里不拆拦截：回主队列再结束录制并发出结果。
        super::mainq::run(move || {
            if RECORDING.with_borrow(|r| r.as_ref().is_some_and(|r| r.token == token)) {
                end();
                event_loop::dispatch(Event::Recorded {
                    token,
                    shortcut,
                    hyper,
                });
            }
        });
    }
    std::ptr::null_mut()
}
