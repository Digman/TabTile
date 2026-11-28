//! Carbon 全局热键。
//!
//! `RegisterEventHotKey` 在前台应用之前收到按键，不需要额外权限；回调在主线程的事件循环中执行。

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::OnceLock;

use crate::Event;

type EventTargetRef = *mut c_void;
type EventRef = *mut c_void;
type EventHandlerCallRef = *mut c_void;
type EventHandlerProc = unsafe extern "C" fn(EventHandlerCallRef, EventRef, *mut c_void) -> i32;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventTypeSpec {
    event_class: u32,
    event_kind: u32,
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> EventTargetRef;
    fn InstallEventHandler(
        target: EventTargetRef,
        handler: EventHandlerProc,
        num_types: usize,
        list: *const EventTypeSpec,
        user_data: *mut c_void,
        out_ref: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        key_code: u32,
        modifiers: u32,
        id: EventHotKeyId,
        target: EventTargetRef,
        options: u32,
        out_ref: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(hot_key: *mut c_void) -> i32;
    fn GetEventTime(event: EventRef) -> f64;
    fn GetEventParameter(
        event: EventRef,
        name: u32,
        desired_type: u32,
        actual_type: *mut u32,
        buffer_size: usize,
        actual_size: *mut usize,
        out_data: *mut c_void,
    ) -> i32;
}

const fn four_cc(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

/// 布局快捷键的 signature。
const SIGNATURE: u32 = four_cc(b"tbtl");
/// 切换器快捷键的 signature：与布局快捷键分开编号，id 为 `plan_triggers` 结果里的下标。
pub const SWITCHER_SIGNATURE: u32 = four_cc(b"tbsw");
const K_EVENT_CLASS_KEYBOARD: u32 = four_cc(b"keyb");
const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
const K_EVENT_PARAM_DIRECT_OBJECT: u32 = four_cc(b"----");
const TYPE_EVENT_HOT_KEY_ID: u32 = four_cc(b"hkid");

/// Carbon 事件处理函数的安装结果（OSStatus），整个进程只安装一次。
static INSTALLED: OnceLock<i32> = OnceLock::new();

unsafe extern "C" fn on_carbon_event(
    _call: EventHandlerCallRef,
    event: EventRef,
    _data: *mut c_void,
) -> i32 {
    let mut hot_key = EventHotKeyId::default();
    // SAFETY: event 由 Carbon 传入；输出缓冲区大小与 EventHotKeyID 一致。
    let status = unsafe {
        GetEventParameter(
            event,
            K_EVENT_PARAM_DIRECT_OBJECT,
            TYPE_EVENT_HOT_KEY_ID,
            null_mut(),
            size_of::<EventHotKeyId>(),
            null_mut(),
            (&raw mut hot_key).cast(),
        )
    };
    // 任何 TabTile 热键触发都说明用户在按快捷键：放弃鼠标拖动的这次按住（热键接管的按键不一定送到拖动的监听）。
    if status == 0 {
        super::drag::abandon();
    }
    if status == 0 && hot_key.signature == SIGNATURE {
        super::event_loop::dispatch(Event::Hotkey(hot_key.id));
    } else if status == 0 && hot_key.signature == SWITCHER_SIGNATURE {
        // SAFETY: event 由 Carbon 传入，GetEventTime 只读取事件时间（开机以来的秒数，与 now_ms 同一基准）。
        let at_ms = (unsafe { GetEventTime(event) } * 1000.0) as u64;
        super::session::on_trigger(hot_key.id as usize, at_ms);
    }
    0
}

/// 注册一个布局快捷键，返回热键句柄（用于注销）；失败时返回 Carbon 的 OSStatus。
pub fn register(id: u32, key_code: u32, modifiers: u32) -> Result<usize, i32> {
    register_with(SIGNATURE, id, key_code, modifiers)
}

/// 以指定 signature 注册一个全局热键，返回热键句柄；失败时返回 Carbon 的 OSStatus。
pub fn register_with(signature: u32, id: u32, key_code: u32, modifiers: u32) -> Result<usize, i32> {
    let installed = *INSTALLED.get_or_init(|| {
        let spec = EventTypeSpec {
            event_class: K_EVENT_CLASS_KEYBOARD,
            event_kind: K_EVENT_HOT_KEY_PRESSED,
        };
        // SAFETY: 处理函数为静态函数，类型表在调用期间有效；不需要输出句柄。
        unsafe {
            InstallEventHandler(
                GetApplicationEventTarget(),
                on_carbon_event,
                1,
                &spec,
                null_mut(),
                null_mut(),
            )
        }
    });
    if installed != 0 {
        return Err(installed);
    }
    let mut hot_key_ref = null_mut();
    // SAFETY: 输出指针有效；目标为本应用的事件目标。
    let status = unsafe {
        RegisterEventHotKey(
            key_code,
            modifiers,
            EventHotKeyId { signature, id },
            GetApplicationEventTarget(),
            0,
            &mut hot_key_ref,
        )
    };
    if status == 0 {
        Ok(hot_key_ref as usize)
    } else {
        Err(status)
    }
}

/// 注销一个热键。
pub fn unregister(hot_key: usize) {
    // SAFETY: 句柄来自 register 的成功返回值，且只注销一次。
    unsafe { UnregisterEventHotKey(hot_key as *mut c_void) };
}
