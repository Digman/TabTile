//! 辅助功能（AX）属性读写的薄封装。

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFBoolean, CFRetained, CFString, CFType, CGPoint, CGSize};

/// 读取 AX 属性；属性不存在或读取失败时返回 `None`。
pub fn attr(element: &AXUIElement, name: &str) -> Option<CFRetained<CFType>> {
    let name = CFString::from_str(name);
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: value 指向有效的输出指针；成功时按 Copy 规则返回 +1 引用。
    let err = unsafe { element.copy_attribute_value(&name, NonNull::from(&mut value)) };
    if err != AXError::Success {
        return None;
    }
    // SAFETY: 成功时 value 为非空且由调用方持有的 +1 引用。
    NonNull::new(value.cast_mut()).map(|v| unsafe { CFRetained::from_raw(v) })
}

/// 读取元素类型的属性，例如 `AXFocusedWindow`。
pub fn element_attr(element: &AXUIElement, name: &str) -> Option<CFRetained<AXUIElement>> {
    attr(element, name)?.downcast::<AXUIElement>().ok()
}

/// 读取字符串属性，例如 `AXTitle`、`AXRole`。
pub fn string_attr(element: &AXUIElement, name: &str) -> Option<String> {
    attr(element, name)?
        .downcast::<CFString>()
        .ok()
        .map(|s| s.to_string())
}

/// 读取布尔属性，例如 `AXFullScreen`；读不到时为 false。
pub fn bool_attr(element: &AXUIElement, name: &str) -> bool {
    attr(element, name)
        .and_then(|v| v.downcast::<CFBoolean>().ok())
        .is_some_and(|b| b.as_bool())
}

/// 读取 AXValue 中封装的结构体（CGPoint 或 CGSize）。
fn value_attr<T: Default>(element: &AXUIElement, name: &str, ty: AXValueType) -> Option<T> {
    let value = attr(element, name)?.downcast::<AXValue>().ok()?;
    let mut out = T::default();
    // SAFETY: out 的类型与 ty 对应，指针在调用期间有效。
    unsafe { value.value(ty, NonNull::from(&mut out).cast()) }.then_some(out)
}

/// 读取窗口位置（左上角，全局 pt）与尺寸。
pub fn frame(element: &AXUIElement) -> Option<(CGPoint, CGSize)> {
    let origin: CGPoint = value_attr(element, "AXPosition", AXValueType::CGPoint)?;
    let size: CGSize = value_attr(element, "AXSize", AXValueType::CGSize)?;
    Some((origin, size))
}

/// 读取窗口尺寸。
pub fn size(element: &AXUIElement) -> Option<CGSize> {
    value_attr(element, "AXSize", AXValueType::CGSize)
}

/// 写入一个 AXValue 属性（位置或尺寸），成功返回 true。
fn set_value<T>(element: &AXUIElement, name: &str, ty: AXValueType, mut v: T) -> bool {
    // SAFETY: v 的类型与 ty 对应，指针在调用期间有效。
    let Some(value) = (unsafe { AXValue::new(ty, NonNull::from(&mut v).cast::<c_void>()) }) else {
        return false;
    };
    // SAFETY: 值类型与属性约定一致。
    unsafe { element.set_attribute_value(&CFString::from_str(name), &value) == AXError::Success }
}

/// 设置窗口位置（左上角，全局 pt）。
pub fn set_position(element: &AXUIElement, p: CGPoint) -> bool {
    set_value(element, "AXPosition", AXValueType::CGPoint, p)
}

/// 设置窗口尺寸。
pub fn set_size(element: &AXUIElement, s: CGSize) -> bool {
    set_value(element, "AXSize", AXValueType::CGSize, s)
}

/// 写入布尔属性，例如 `AXFullScreen`，成功返回 true。
pub fn set_bool(element: &AXUIElement, name: &str, on: bool) -> bool {
    // SAFETY: 值为 CFBoolean，符合这些布尔属性的类型约定。
    unsafe {
        element.set_attribute_value(&CFString::from_str(name), CFBoolean::new(on))
            == AXError::Success
    }
}

/// 属性是否可写，例如 `AXSize` 可写说明窗口可调整大小。
pub fn is_settable(element: &AXUIElement, name: &str) -> bool {
    let mut settable: u8 = 0;
    // SAFETY: settable 为有效的输出指针。
    let err = unsafe {
        element.is_attribute_settable(&CFString::from_str(name), NonNull::from(&mut settable))
    };
    err == AXError::Success && settable != 0
}

/// 元素所属进程号。
pub fn pid(element: &AXUIElement) -> Option<i32> {
    let mut pid: libc::pid_t = 0;
    // SAFETY: pid 为有效的输出指针。
    (unsafe { element.pid(NonNull::from(&mut pid)) } == AXError::Success).then_some(pid)
}

/// `element_at`、`window_at` 对命中元素与其窗口设置的消息超时（秒）。
const HIT_TIMEOUT_SECS: f32 = 0.25;

/// 坐标 (x, y)（全局坐标，左上角为原点）处、按鼠标命中规则会收到点击的元素（不接收鼠标的透明遮罩窗口会被跳过）。
/// 命中查询本身经系统级元素发出，不能单独限时（改系统级元素的超时会改掉本进程全部 AX 请求的超时），
/// 应用无响应时会等到系统超时，调用方不要在主线程调用；返回的元素已设 0.25 秒消息超时。查不到时为 `None`。
pub fn element_at(x: i32, y: i32) -> Option<CFRetained<AXUIElement>> {
    // SAFETY: 系统级 AX 元素总是可以创建。
    let system = unsafe { AXUIElement::new_system_wide() };
    let mut hit: *const AXUIElement = std::ptr::null();
    // SAFETY: hit 为有效的输出指针；成功时按 Copy 规则返回 +1 引用。
    let err =
        unsafe { system.copy_element_at_position(x as f32, y as f32, NonNull::from(&mut hit)) };
    if err != AXError::Success {
        return None;
    }
    // SAFETY: 成功时 hit 为非空且由调用方持有的 +1 引用。
    let hit = NonNull::new(hit.cast_mut()).map(|h| unsafe { CFRetained::from_raw(h) })?;
    // SAFETY: 只设置这个元素自己的消息超时。
    let _ = unsafe { hit.set_messaging_timeout(HIT_TIMEOUT_SECS) };
    Some(hit)
}

/// 坐标 (x, y) 处按鼠标命中规则会收到点击的元素（见 `element_at`）所在的窗口；对窗口的读取设 0.25 秒消息超时。
/// 调用方不要在主线程调用。不是窗口（桌面、菜单栏、程序坞等）时为 `None`。
pub fn window_at(x: i32, y: i32) -> Option<CFRetained<AXUIElement>> {
    let hit = element_at(x, y)?;
    let win = if string_attr(&hit, "AXRole").as_deref() == Some("AXWindow") {
        hit
    } else {
        element_attr(&hit, "AXWindow")?
    };
    // SAFETY: 只设置这个元素自己的消息超时。
    let _ = unsafe { win.set_messaging_timeout(HIT_TIMEOUT_SECS) };
    Some(win)
}
