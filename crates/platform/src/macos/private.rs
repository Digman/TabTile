//! macOS 私有接口（集中放在本模块）。部分常量与合成事件的字节布局改编自 MIT 许可的开源项目，声明见仓库根目录的 THIRD-PARTY-NOTICES.md。

use std::collections::HashSet;
use std::ptr::NonNull;

use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{
    CFArray, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};

/// remote token 第 8~11 字节的固定值。
const REMOTE_TOKEN_MAGIC: u32 = 0x636f_636f;

unsafe extern "C" {
    fn _AXUIElementGetWindow(element: &AXUIElement, wid: *mut u32) -> AXError;
    fn _AXUIElementCreateWithRemoteToken(data: &CFData) -> Option<NonNull<AXUIElement>>;
}

/// AX 窗口元素对应的窗口号（CGWindowID）；取不到时返回 `None`。
pub fn window_id(element: &AXUIElement) -> Option<u32> {
    let mut wid = 0u32;
    // SAFETY: element 为有效的 AX 元素，wid 为有效的输出指针。
    (unsafe { _AXUIElementGetWindow(element, &mut wid) } == AXError::Success && wid != 0)
        .then_some(wid)
}

/// 用远程令牌创建进程 `pid` 中编号为 `token` 的 AX 元素（含其他桌面上的窗口），不读取任何属性。
///
/// 这里是推测：创建是本地构造、不向目标进程发消息（集成测试里停住的宿主用例检验其耗时）。
pub fn remote_element(pid: i32, token: u32) -> Option<CFRetained<AXUIElement>> {
    let mut bytes = [0u8; 0x14];
    bytes[0x00..0x04].copy_from_slice(&pid.to_ne_bytes());
    bytes[0x08..0x0c].copy_from_slice(&REMOTE_TOKEN_MAGIC.to_ne_bytes());
    bytes[0x0c..0x14].copy_from_slice(&u64::from(token).to_ne_bytes());
    let data = CFData::from_bytes(&bytes);
    // SAFETY: 令牌为 20 字节；返回值为 +1 引用或空。
    let raw = unsafe { _AXUIElementCreateWithRemoteToken(&data) }?;
    // SAFETY: Create 规则返回的 +1 引用。
    Some(unsafe { CFRetained::from_raw(raw) })
}

/// Carbon 进程序列号。
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessSerialNumber {
    high: u32,
    low: u32,
}

/// `_SLPSSetFrontProcessWithOptions` 的模式：标记为用户触发的前台切换（kCPSUserGenerated）。
const CPS_USER_GENERATED: u32 = 0x200;

#[link(name = "SkyLight", kind = "framework")]
unsafe extern "C" {
    fn _SLPSSetFrontProcessWithOptions(psn: *mut ProcessSerialNumber, wid: u32, mode: u32) -> i32;
    fn SLPSPostEventRecordTo(psn: *mut ProcessSerialNumber, bytes: *mut u8) -> i32;
    fn SLSMainConnectionID() -> i32;
    fn SLSCopySpacesForWindows(cid: i32, mask: i32, windows: &CFArray) -> Option<NonNull<CFArray>>;
    fn SLSCopyManagedDisplaySpaces(cid: i32) -> Option<NonNull<CFArray>>;
    fn SLSWindowQueryWindows(cid: i32, windows: &CFArray, count: i32) -> Option<NonNull<CFType>>;
    fn SLSWindowQueryResultCopyWindows(query: &CFType) -> Option<NonNull<CFType>>;
    fn SLSWindowIteratorAdvance(iterator: &CFType) -> bool;
    fn SLSWindowIteratorGetTags(iterator: &CFType) -> u64;
    fn SLSWindowIteratorGetAttributes(iterator: &CFType) -> u64;
}

/// SkyLight 窗口属性位：窗口在所属桌面上处于显示状态。
const ATTR_SHOWN: u64 = 0x2;
/// SkyLight 窗口标签位：窗口已最小化（在 macOS 27.2.1 上实测）。
const TAG_MINIMIZED: u64 = 1 << 60;

/// 窗口是否在所属桌面上显示，或已最小化。两者都不是的，是应用关闭后仍保留的窗口对象之类，
/// 另有一种是应用隐藏后的窗口，这里不认，由调用方按应用是否隐藏放行。
/// 依据：真机与虚拟机上的实测取值（见本文件的测试）。
pub fn shown_or_minimized(tags: u64, attrs: u64) -> bool {
    attrs & ATTR_SHOWN != 0 || tags & TAG_MINIMIZED != 0
}

/// 窗口的 SkyLight（标签, 属性）；接口失败时为 None。
pub fn window_state(wid: u32) -> Option<(u64, u64)> {
    let ids = CFArray::from_retained_objects(&[CFNumber::new_i64(i64::from(wid))]);
    // SAFETY: 主连接号由系统给出；参数为 CFNumber 数组与其长度；查询结果与迭代器都是 +1 引用或空，交给 CFRetained 释放。
    unsafe {
        let query: CFRetained<CFType> = CFRetained::from_raw(SLSWindowQueryWindows(
            SLSMainConnectionID(),
            ids.as_opaque(),
            1,
        )?);
        let iterator: CFRetained<CFType> =
            CFRetained::from_raw(SLSWindowQueryResultCopyWindows(&query)?);
        SLSWindowIteratorAdvance(&iterator).then(|| {
            (
                SLSWindowIteratorGetTags(&iterator),
                SLSWindowIteratorGetAttributes(&iterator),
            )
        })
    }
}

/// `SLSCopySpacesForWindows` 的掩码：当前、其他与全屏桌面都算。
const ALL_SPACES_MASK: i32 = 0x7;

/// 窗口所在的桌面（Space）号；不在任何桌面时为空（实测：未激活的标签页如此，最小化、应用隐藏、
/// 已关闭但对象仍在的窗口都还有桌面）。接口失败时为 None。
pub fn window_spaces(wid: u32) -> Option<Vec<u64>> {
    let ids = CFArray::from_retained_objects(&[CFNumber::new_i64(i64::from(wid))]);
    // SAFETY: 主连接号由系统给出；参数为 CFNumber 数组；返回值为 +1 引用或空。
    let raw = unsafe {
        SLSCopySpacesForWindows(SLSMainConnectionID(), ALL_SPACES_MASK, ids.as_opaque())
    }?;
    // SAFETY: Copy 规则返回的 +1 引用；数组元素为 CFNumber。
    let spaces: CFRetained<CFArray<CFNumber>> = unsafe { CFRetained::from_raw(raw.cast()) };
    Some(
        spaces
            .iter()
            .filter_map(|n| n.as_i64())
            .map(|n| n as u64)
            .collect(),
    )
}

/// 每块屏幕当前显示的桌面号；接口失败或一个都解析不出时为 None。
pub fn current_spaces() -> Option<HashSet<u64>> {
    // SAFETY: 返回值为 +1 引用或空；元素为每块屏幕一个字典。
    let raw = unsafe { SLSCopyManagedDisplaySpaces(SLSMainConnectionID()) }?;
    // SAFETY: Copy 规则返回的 +1 引用；元素为 CFDictionary<CFString, CFType>。
    let displays: CFRetained<CFArray<CFDictionary<CFString, CFType>>> =
        unsafe { CFRetained::from_raw(raw.cast()) };
    let (current, id) = (
        CFString::from_str("Current Space"),
        CFString::from_str("ManagedSpaceID"),
    );
    let spaces: HashSet<u64> = displays
        .iter()
        .filter_map(|d| {
            let c = d.get(&current)?.downcast::<CFDictionary>().ok()?;
            // SAFETY: “Current Space” 的值是键为 CFString 的字典。
            let c: &CFDictionary<CFString, CFType> = unsafe { c.cast_unchecked() };
            c.get(&id)?.downcast::<CFNumber>().ok()?.as_i64()
        })
        .map(|n| n as u64)
        .collect();
    (!spaces.is_empty()).then_some(spaces)
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn GetProcessForPID(pid: i32, psn: *mut ProcessSerialNumber) -> i32;
}

/// 把窗口所在进程切到前台并把该窗口设为 key 窗口；窗口在其他桌面时系统会切到那个桌面。
///
/// 返回 `_SLPSSetFrontProcessWithOptions` 的 CGError（0 为成功）；找不到进程时返回 -1。
pub fn focus_window(pid: i32, window_id: u32) -> i32 {
    let mut psn = ProcessSerialNumber::default();
    // SAFETY: psn 指向有效的输出结构体。
    if unsafe { GetProcessForPID(pid, &mut psn) } != 0 {
        return -1;
    }
    // SAFETY: psn 有效；窗口号为值类型。
    let err = unsafe { _SLPSSetFrontProcessWithOptions(&mut psn, window_id, CPS_USER_GENERATED) };
    // 两条合成事件记录使该窗口成为 key 窗口（字节布局的出处见 THIRD-PARTY-NOTICES.md）。
    let mut bytes = [0u8; 0xf8];
    bytes[0x04] = 0xf8;
    bytes[0x3a] = 0x10;
    bytes[0x3c..0x40].copy_from_slice(&window_id.to_ne_bytes());
    bytes[0x20..0x30].fill(0xff);
    for phase in [0x01, 0x02] {
        bytes[0x08] = phase;
        // SAFETY: psn 有效，bytes 长度为 0xf8。
        unsafe { SLPSPostEventRecordTo(&mut psn, bytes.as_mut_ptr()) };
    }
    err
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSSetSymbolicHotKeyEnabled(hot_key: i32, enabled: bool) -> i32;
    fn CGSIsSymbolicHotKeyEnabled(hot_key: i32) -> bool;
}

/// 启用或关闭一个系统符号热键（1 = ⌘Tab，2 = ⌘⇧Tab），返回 CGError（0 为成功）。关闭状态在本进程退出后不会自动恢复。
pub fn set_symbolic_hotkey(id: i32, enabled: bool) -> i32 {
    // SAFETY: 参数为值类型，签名与系统框架导出的 `CGSSetSymbolicHotKeyEnabled(int, bool) -> CGError` 一致。
    unsafe { CGSSetSymbolicHotKeyEnabled(id, enabled) }
}

/// 系统符号热键当前是否启用。
pub fn symbolic_hotkey(id: i32) -> bool {
    // SAFETY: 参数为值类型的只读查询。
    unsafe { CGSIsSymbolicHotKeyEnabled(id) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_or_minimized_matches_measured_windows() {
        // 实测的 (标签, 属性)。真机 macOS 27.2.1：正常窗口（当前桌面与未显示的全屏桌面），以及应用关闭后仍保留的窗口；
        // 虚拟机 macOS 27.2.1：测试宿主的正常、最小化、应用隐藏窗口。
        let shown = [
            (0x300000100482001, 0x3), // Sourcetree，当前桌面
            (0x300040100082401, 0x3), // Zed 全屏，其所在全屏桌面当前未显示
            (0x300000100482001, 0x2), // 虚拟机测试宿主，正常窗口
        ];
        for (tags, attrs) in shown {
            assert!(shown_or_minimized(tags, attrs), "{tags:#x} {attrs:#x}");
        }
        assert!(shown_or_minimized(0x1300000100480001, 0x0), "最小化");
        let retained = [
            (0x1000c0001, 0x0),       // Sequel Ace 关闭后仍保留
            (0x1400c0001, 0x1),       // Sequel Ace
            (0x1400c0402, 0x1),       // Microsoft Edge
            (0x300000100480001, 0x1), // 信息
            (0x300000100080001, 0x1), // 微信，在未显示的普通桌面上
            (0x300008100480001, 0x0), // 应用隐藏的窗口：本函数不认，由调用方按应用是否隐藏放行
        ];
        for (tags, attrs) in retained {
            assert!(!shown_or_minimized(tags, attrs), "{tags:#x} {attrs:#x}");
        }
    }
}
