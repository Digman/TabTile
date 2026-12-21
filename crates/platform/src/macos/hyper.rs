//! macOS 的 Hyper Key：用 `hidutil` 把选定的键映射成所选的中转键（F17–F20，默认 F20），再用常开的会话级事件拦截
//! 把中转键当作 Hyper：命中 TabTile 的 ✦ 快捷键时投递 `Event::Hotkey`，其余按键加上 ⌃⌥⇧⌘ 交给前台应用，松开时把修饰键状态放开。
//!
//! 映射是整个系统的设置，TabTile 退出后仍会保留：写入前先把恢复记录写到 `hyper.json`，撤掉后再删；
//! 异常退出留下的记录由下次启动的 `recover` 处理，别的软件对同一个键原有的映射随之恢复。
//! 例外应用在前台时让出：撤掉映射、停用拦截，离开后恢复。

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::process::Command;
use std::ptr::NonNull;

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use tabtile_core::hyper::{HyperInput, HyperOutput, HyperRules, HyperState, yields};

use super::hidmap::{self, Mapping, Record, Tables};
use super::{event_loop, keymap, mainq, record, session};
use crate::{Event, HyperKey, HyperPolicy, HyperRelay, HyperStatus};

/// 中转键的 HID 用法值（选定的键映射成它）。
fn relay_usage(relay: HyperRelay) -> u64 {
    match relay {
        HyperRelay::F17 => 0x7_0000_006C,
        HyperRelay::F18 => 0x7_0000_006D,
        HyperRelay::F19 => 0x7_0000_006E,
        HyperRelay::F20 => 0x7_0000_006F,
    }
}

/// 中转键的 Carbon 键码（拦截据此认出 Hyper 的按下与松开）。
fn relay_code(relay: HyperRelay) -> u32 {
    match relay {
        HyperRelay::F17 => 64,
        HyperRelay::F18 => 79,
        HyperRelay::F19 => 80,
        HyperRelay::F20 => 90,
    }
}

/// 左 ⌘ 的 Carbon 键码。
const LEFT_CMD_CODE: i64 = 55;

/// 选定键的 HID 用法值。
fn usage(key: HyperKey) -> u64 {
    match key {
        HyperKey::CapsLock => 0x7_0000_0039,
        HyperKey::RightCmd => 0x7_0000_00E7,
        HyperKey::RightAlt => 0x7_0000_00E6,
        HyperKey::RightCtrl => 0x7_0000_00E4,
        HyperKey::RightShift => 0x7_0000_00E5,
        HyperKey::LeftCmd => 0x7_0000_00E3,
        HyperKey::LeftAlt => 0x7_0000_00E2,
        HyperKey::LeftCtrl => 0x7_0000_00E0,
        HyperKey::LeftShift => 0x7_0000_00E1,
    }
}

/// 自己要写入的映射条目。
fn ours(key: HyperKey, relay: HyperRelay) -> Mapping {
    Mapping {
        src: usage(key),
        dst: relay_usage(relay),
    }
}

/// 开启中的 Hyper Key。
struct Hyper {
    key: HyperKey,
    relay: HyperRelay,
    rules: HyperRules,
    state: HyperState,
    /// 常开的事件拦截；创建失败时为 `None`（此时不写映射）。
    tap: Option<(CFRetained<CFMachPort>, CFRetained<CFRunLoopSource>)>,
    /// 例外应用在前台而让出中（映射已撤掉、拦截已停用）。
    yielded: bool,
    /// 自己的映射已写入（让出中、拦截没建成或写入失败时为 false）。
    mapped: bool,
}

thread_local! {
    static HYPER: RefCell<Option<Hyper>> = const { RefCell::new(None) };
    /// IOHIDSystem 的连接（切换大写锁定用），打开一次复用；0 为还没打开或打开失败。
    static HID_CONN: Cell<u32> = const { Cell::new(0) };
}

/// 恢复记录的路径。
fn record_path() -> PathBuf {
    super::config_dir().join("hyper.json")
}

/// 读取恢复记录；不存在或格式不对时为 `None`。
fn read_record() -> Option<Record> {
    std::fs::read_to_string(record_path())
        .ok()
        .and_then(|t| hidmap::parse_record(&t))
}

/// 原子写入恢复记录（先写临时文件再改名），返回是否成功。
fn write_record(r: Record) -> bool {
    let path = record_path();
    let tmp = path.with_extension("json.tmp");
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&tmp, hidmap::record_json(r)))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = &written {
        log::error!("hyper: 写入 {} 失败：{e}", path.display());
    }
    written.is_ok()
}

/// 删除恢复记录（不存在也算成功）。
fn remove_record() {
    let path = record_path();
    if let Err(e) = std::fs::remove_file(&path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::error!("hyper: 删除 {} 失败：{e}", path.display());
    }
}

/// 读取当前的系统映射表：全部服务与键盘服务各读一次（见 `hidmap::parse`），`ours` 为自己的条目（比较各键盘时
/// 不计它）。`hidutil` 运行失败时为 `None`。
fn read_mappings(ours: Mapping) -> Option<Tables> {
    let get = |matching: Option<&str>| {
        let mut cmd = Command::new("/usr/bin/hidutil");
        cmd.arg("property");
        if let Some(m) = matching {
            cmd.args(["--matching", m]);
        }
        match cmd.args(["--get", "UserKeyMapping"]).output() {
            Ok(out) if out.status.success() => {
                Some(String::from_utf8_lossy(&out.stdout).into_owned())
            }
            Ok(out) => {
                log::error!("hyper: 读取键位映射失败：{}", out.status);
                None
            }
            Err(e) => {
                log::error!("hyper: 运行 hidutil 失败：{e}");
                None
            }
        }
    };
    let all = get(None)?;
    let keyboards = get(Some(r#"{"PrimaryUsagePage":1,"PrimaryUsage":6}"#))?;
    Some(hidmap::parse(&all, &keyboards, ours))
}

/// 整表写入系统映射表，返回是否成功。
fn write_mappings(list: &[Mapping]) -> bool {
    match Command::new("/usr/bin/hidutil")
        .args(["property", "--set", &hidmap::set_arg(list)])
        .output()
    {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            log::error!("hyper: 写入键位映射失败：{}", out.status);
            false
        }
        Err(e) => {
            log::error!("hyper: 运行 hidutil 失败：{e}");
            false
        }
    }
}

/// 写入自己的映射：先写恢复记录（含被顶掉的别的映射），再整表写入。有键盘单独设置了映射时不写。返回是否成功。
fn map(key: HyperKey, relay: HyperRelay) -> bool {
    let existing = match read_mappings(ours(key, relay)) {
        Some(Tables::Shared { base, .. }) => base,
        Some(Tables::PerKeyboard) => {
            log::warn!("hyper: 有键盘单独设置了键位映射，不写入");
            return false;
        }
        None => return false,
    };
    let (list, record) = hidmap::merged(&existing, ours(key, relay));
    if !write_record(record) {
        return false;
    }
    if !write_mappings(&list) {
        remove_record();
        return false;
    }
    log::info!("hyper: 已把 {} 映射为 {}", key.name(), relay.label());
    true
}

/// 按记录撤掉映射条目并补回被顶掉的映射；写回成功（或本就不需要改）才删记录，否则留给下次启动的 `recover`。
/// 有键盘单独设置了映射时同样不写（整表写回会把它复制到所有键盘），记录留着。
fn restore(r: Record) {
    let existing = match read_mappings(r.ours) {
        Some(Tables::Shared { base, .. }) => base,
        Some(Tables::PerKeyboard) => {
            log::warn!("hyper: 有键盘单独设置了键位映射，暂不撤销，留待下次启动");
            return;
        }
        None => return,
    };
    let list = hidmap::restored(&existing, r);
    if list == existing || write_mappings(&list) {
        remove_record();
    }
}

/// 撤掉自己把 `key` 映射成 `relay` 的条目：有记录按记录恢复，没有记录时只删自己的条目。
fn unmap(key: HyperKey, relay: HyperRelay) {
    let r = read_record()
        .filter(|r| r.ours == ours(key, relay))
        .unwrap_or(Record {
            ours: ours(key, relay),
            displaced: None,
            kept: false,
        });
    restore(r);
    log::info!("hyper: 已撤掉 {} 的映射", key.name());
}

/// 启动时（`Event::Started` 之前）处理上次异常退出留下的记录：撤掉旧映射、补回被顶掉的映射。
pub(crate) fn recover() {
    if let Some(r) = read_record() {
        log::info!("hyper: 发现上次留下的映射记录，恢复");
        restore(r);
    }
}

/// 设置策略；`None` 为关闭（撤映射、拆拦截），返回 true。`Some` 时返回 ✦ 快捷键是否交给拦截处理（见 `routes`；
/// 拦截没建成或映射没写成时为 false，调用方把 ✦ 快捷键照常注册）。上次没写成的映射在每次设置时重试。
/// 拦截只在不存在时创建，让出 / 恢复只开关，保证录制拦截始终排在它前面。
pub(crate) fn set_policy(policy: Option<HyperPolicy>) -> bool {
    let prev = HYPER.with_borrow_mut(Option::take);
    let Some(policy) = policy else {
        if let Some(h) = prev {
            if h.mapped {
                unmap(h.key, h.relay);
            }
            if let Some((tap, source)) = h.tap {
                remove_tap(&tap, &source);
            }
        }
        return true;
    };
    let rules = HyperRules {
        hotkeys: policy.hotkeys,
        tap_caps_lock: policy.tap_caps_lock,
    };
    let (front, rule) = session::front_rule();
    let yielded = yields(rule);
    let (tap, old_mapped, state) = match prev {
        Some(h) => {
            let mapped = h.mapped.then_some((h.key, h.relay));
            // 换键、换中转键或让出状态变化时按住状态作废。
            let state = if h.key == policy.key && h.relay == policy.relay && h.yielded == yielded {
                h.state
            } else {
                HyperState::default()
            };
            (h.tap, mapped, state)
        }
        None => (None, None, HyperState::default()),
    };
    let tap = tap.or_else(create_tap);
    let want = (tap.is_some() && !yielded).then_some((policy.key, policy.relay));
    let mapped = if old_mapped == want {
        want.is_some()
    } else {
        if let Some((k, r)) = old_mapped {
            unmap(k, r);
        }
        want.is_some_and(|(k, r)| map(k, r))
    };
    if let Some((t, _)) = &tap {
        CGEvent::tap_enable(t, !yielded);
        if yielded {
            log::info!("hyper: 例外应用 {front} 在前台，让出");
        }
    }
    let routed = routes(tap.is_some(), yielded, mapped);
    HYPER.with_borrow_mut(|h| {
        *h = Some(Hyper {
            key: policy.key,
            relay: policy.relay,
            rules,
            state,
            tap,
            yielded,
            mapped,
        })
    });
    routed
}

/// ✦ 快捷键是否交给拦截处理：拦截在运行，且映射已写入或正让出。映射没写成时为 false，调用方照常注册系统热键，
/// 按住四个修饰键仍能触发。
fn routes(tap: bool, yielded: bool, mapped: bool) -> bool {
    tap && (yielded || mapped)
}

/// 退出前撤掉映射、拆掉拦截。
pub(crate) fn release() {
    set_policy(None);
}

/// 前台应用变化（或例外表更新）时重新判定让出：例外应用在前台（不论是否全屏，规则为“从不”的除外）就撤映射、
/// 停用拦截；离开后写回映射、启用拦截。
pub(crate) fn reevaluate() {
    let Some((key, relay, yielded, mapped, tap)) = HYPER.with_borrow(|h| {
        h.as_ref().map(|h| {
            (
                h.key,
                h.relay,
                h.yielded,
                h.mapped,
                h.tap.as_ref().map(|(t, _)| t.clone()),
            )
        })
    }) else {
        return;
    };
    let Some(tap) = tap else {
        return;
    };
    let (front, rule) = session::front_rule();
    let should = yields(rule);
    if should == yielded {
        return;
    }
    let mapped = if should {
        CGEvent::tap_enable(&tap, false);
        if mapped {
            unmap(key, relay);
        }
        log::info!("hyper: 例外应用 {front} 在前台，让出");
        false
    } else {
        let mapped = map(key, relay);
        CGEvent::tap_enable(&tap, true);
        log::info!("hyper: 离开例外应用，恢复");
        mapped
    };
    HYPER.with_borrow_mut(|h| {
        if let Some(h) = h.as_mut() {
            h.yielded = should;
            h.mapped = mapped;
            h.state = HyperState::default();
        }
    });
}

/// Carbon 键码 `code` 是否为当前 Hyper 的中转键（录制据此放行，交给 Hyper 拦截记下按住状态）。
pub(crate) fn is_relay(code: u32) -> bool {
    HYPER.with_borrow(|h| h.as_ref().is_some_and(|h| relay_code(h.relay) == code))
}

/// 是否正按住 Hyper Key（录制据此把组合录成 ✦）。
pub(crate) fn held() -> bool {
    HYPER.with_borrow(|h| h.as_ref().is_some_and(|h| h.state.held()))
}

/// 录制吞掉了按住 Hyper 期间的按键：松开时不算点按。
pub(crate) fn mark_used() {
    HYPER.with_borrow_mut(|h| {
        if let Some(h) = h.as_mut() {
            h.state.mark_used();
        }
    });
}

/// 运行状态：未开启为 `Off`；拦截没能创建为 `HookUnavailable`；让出中为 `Active`；有键盘单独设置了映射
/// （没有写入）为 `PerKeyboardMapping`；否则看映射表里自己的条目还在不在（被别的软件改掉为 `MappingLost`，
/// 不自动抢回）。
pub(crate) fn health() -> HyperStatus {
    let Some((key, relay, yielded, tap)) = HYPER.with_borrow(|h| {
        h.as_ref()
            .map(|h| (h.key, h.relay, h.yielded, h.tap.is_some()))
    }) else {
        return HyperStatus::Off;
    };
    if !tap {
        return HyperStatus::HookUnavailable;
    }
    if yielded {
        return HyperStatus::Active;
    }
    match read_mappings(ours(key, relay)) {
        Some(Tables::Shared { applied: true, .. }) => HyperStatus::Active,
        Some(Tables::PerKeyboard) => HyperStatus::PerKeyboardMapping,
        _ => HyperStatus::MappingLost,
    }
}

/// 创建常开的会话级拦截（按下、抬起、修饰键变化）并加入主线程运行循环；失败时为 `None`。
fn create_tap() -> Option<(CFRetained<CFMachPort>, CFRetained<CFRunLoopSource>)> {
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
        log::error!("hyper: 建不了事件拦截（缺辅助功能权限？）");
        return None;
    };
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0)?;
    let main = CFRunLoop::main()?;
    // SAFETY: kCFRunLoopCommonModes 是系统常量。
    main.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    Some((tap, source))
}

/// 拆掉拦截。
fn remove_tap(tap: &CFMachPort, source: &CFRunLoopSource) {
    CGEvent::tap_enable(tap, false);
    tap.invalidate();
    if let Some(main) = CFRunLoop::main() {
        // SAFETY: 同上。
        main.remove_source(Some(source), unsafe { kCFRunLoopCommonModes });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 映射没写成（有键盘单独设置了映射、hidutil 失败）时不接管 ✦ 快捷键，调用方照常注册系统热键；
    /// 让出中仍算接管（例外应用在前台，本来就不处理）；拦截没建成时不接管。
    #[test]
    fn routes_hotkeys_only_with_mapping_or_while_yielded() {
        assert!(routes(true, false, true));
        assert!(!routes(true, false, false));
        assert!(routes(true, true, false));
        assert!(!routes(false, false, false));
    }

    /// 转发过 ✦ 组合后松开 Hyper：中转键的抬起改成“修饰键已放开”，否则系统的修饰键状态会停在四个都按着，直到下次按键。
    #[test]
    fn forwarded_release_clears_modifier_flags() {
        let e = CGEvent::new_keyboard_event(None, 90, false).unwrap();
        // 另一侧真的还按着的修饰键保留；功能键事件自带的 Fn 标志去掉。
        CGEvent::set_flags(
            Some(&e),
            CGEventFlags::MaskShift | CGEventFlags::MaskSecondaryFn,
        );
        to_modifiers_released(&e);
        assert_eq!(CGEvent::r#type(Some(&e)), CGEventType::FlagsChanged);
        assert_eq!(CGEvent::flags(Some(&e)), CGEventFlags::MaskShift);
        assert_eq!(
            CGEvent::integer_value_field(Some(&e), CGEventField::KeyboardEventKeycode),
            55
        );
    }

    /// 各备选键的 HID 用法值（键盘用法页：大写锁定 0x39，左侧 Ctrl / Shift / Alt / Cmd 为 0xE0–0xE3，右侧为 0xE4–0xE7）。
    #[test]
    fn key_usage() {
        let of = |k: HyperKey| (k.name(), usage(k));
        assert_eq!(
            HyperKey::ALL.map(of),
            [
                ("caps_lock", 0x7_0000_0039),
                ("right_cmd", 0x7_0000_00E7),
                ("right_alt", 0x7_0000_00E6),
                ("right_ctrl", 0x7_0000_00E4),
                ("right_shift", 0x7_0000_00E5),
                ("left_cmd", 0x7_0000_00E3),
                ("left_alt", 0x7_0000_00E2),
                ("left_ctrl", 0x7_0000_00E0),
                ("left_shift", 0x7_0000_00E1),
            ]
        );
    }

    /// 各中转键的 HID 用法值与 Carbon 键码（F17–F20 的用法值连续，键码不连续）。
    #[test]
    fn relay_usage_and_keycode() {
        assert_eq!(
            HyperRelay::ALL.map(relay_usage),
            [0x7_0000_006C, 0x7_0000_006D, 0x7_0000_006E, 0x7_0000_006F]
        );
        assert_eq!(HyperRelay::ALL.map(relay_code), [64, 79, 80, 90]);
    }
}

/// 把中转键的抬起改成“左 ⌘ 已放开”的修饰键变化，只留实际还按着的修饰键。转发 ✦ 组合时事件带着四个修饰键，
/// 系统据此更新修饰键状态，松开时不补这一次的话会一直停在四个都按着，直到下次按键（鼠标拖动、悬停聚焦与其他应用都读它）。
fn to_modifiers_released(e: &CGEvent) {
    // 功能键事件自带 Fn 标志，不代表按着 Fn。
    let flags = CGEvent::flags(Some(e)) & !CGEventFlags::MaskSecondaryFn;
    CGEvent::set_type(Some(e), CGEventType::FlagsChanged);
    CGEvent::set_integer_value_field(Some(e), CGEventField::KeyboardEventKeycode, LEFT_CMD_CODE);
    CGEvent::set_flags(Some(e), flags);
}

/// 拦截回调（主线程）：中转键为 Hyper 的按下 / 松开；其余按键交给状态机决定放行、吞掉、触发或加修饰键转发。
unsafe extern "C-unwind" fn on_tap(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _user: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        let tap = HYPER.with_borrow(|h| {
            h.as_ref()
                .filter(|h| !h.yielded)
                .and_then(|h| h.tap.as_ref().map(|(t, _)| t.clone()))
        });
        if let Some(tap) = tap {
            CGEvent::tap_enable(&tap, true);
            log::warn!("hyper: 拦截被系统停用（{kind:?}），已重新启用");
        }
        return pass;
    }
    if kind != CGEventType::KeyDown && kind != CGEventType::KeyUp {
        return pass;
    }
    // SAFETY: event 在回调期间有效。
    let e = unsafe { event.as_ref() };
    let code = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventKeycode) as u32;
    let down = kind == CGEventType::KeyDown;
    let Some(relay) = HYPER.with_borrow(|h| h.as_ref().map(|h| relay_code(h.relay))) else {
        return pass;
    };
    let input = if code == relay {
        if down {
            HyperInput::HyperDown
        } else {
            HyperInput::HyperUp
        }
    } else {
        HyperInput::Key {
            code: code as u16,
            key: keymap::key_for_carbon(code),
            down,
            repeat: CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventAutorepeat)
                != 0,
        }
    };
    let out = HYPER.with_borrow_mut(|h| {
        h.as_mut().map(|h| {
            // 拦截收不到的抬起（安全输入期间、拦截被系统停用期间）：按下别的键时先看中转键实际是否还按着
            // （HID 系统状态不受拦截吞键影响），已松开就先结束这次按住，免得之后打字都被当成 ✦ 组合。
            if down
                && code != relay
                && h.state.held()
                && !CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, relay as u16)
            {
                h.state.release_unseen();
            }
            h.state.step(input, &h.rules)
        })
    });
    match out {
        None | Some(HyperOutput::Pass) => pass,
        Some(HyperOutput::Swallow) => std::ptr::null_mut(),
        Some(HyperOutput::Hotkey(id)) if !record::active() => {
            mainq::run(move || {
                // 与 Carbon 热键相同：触发快捷键时放弃鼠标拖动的这次按住。
                super::drag::abandon();
                event_loop::dispatch(Event::Hotkey(id));
            });
            std::ptr::null_mut()
        }
        Some(HyperOutput::Hotkey(_) | HyperOutput::Forward { .. }) => {
            let all = CGEventFlags::MaskControl
                | CGEventFlags::MaskAlternate
                | CGEventFlags::MaskShift
                | CGEventFlags::MaskCommand;
            CGEvent::set_flags(Some(e), CGEvent::flags(Some(e)) | all);
            pass
        }
        Some(HyperOutput::Released { tap, forwarded }) => {
            if tap {
                toggle_caps_lock();
            }
            if forwarded {
                to_modifiers_released(e);
                pass
            } else {
                std::ptr::null_mut()
            }
        }
    }
}

const K_IO_HID_PARAM_CONNECT_TYPE: u32 = 1;
const K_IO_HID_CAPS_LOCK_STATE: i32 = 1;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> u32;
    fn IOServiceOpen(service: u32, owning_task: u32, kind: u32, connect: *mut u32) -> i32;
    fn IOObjectRelease(object: u32) -> i32;
    fn IOHIDGetModifierLockState(handle: u32, selector: i32, state: *mut bool) -> i32;
    fn IOHIDSetModifierLockState(handle: u32, selector: i32, state: bool) -> i32;
}

unsafe extern "C" {
    static mach_task_self_: u32;
}

/// IOHIDSystem 的连接，第一次用时打开；打开失败为 0（下次再试）。
fn hid_conn() -> u32 {
    if HID_CONN.get() == 0 {
        // SAFETY: 参数均为系统常量或本函数内的局部变量；IOServiceGetMatchingService 接管 matching 的引用。
        let conn = unsafe {
            let service =
                IOServiceGetMatchingService(0, IOServiceMatching(c"IOHIDSystem".as_ptr()));
            if service == 0 {
                0
            } else {
                let mut conn = 0;
                let kr = IOServiceOpen(
                    service,
                    mach_task_self_,
                    K_IO_HID_PARAM_CONNECT_TYPE,
                    &mut conn,
                );
                IOObjectRelease(service);
                if kr != 0 {
                    log::error!("hyper: 打开 IOHIDSystem 失败：{kr}");
                }
                if kr == 0 { conn } else { 0 }
            }
        };
        HID_CONN.set(conn);
    }
    HID_CONN.get()
}

/// 切换一次大写锁定（单独点按 Hyper Key 时还原它原来的作用，输入法用它切换中英文也随之生效）。
fn toggle_caps_lock() {
    let conn = hid_conn();
    if conn == 0 {
        return;
    }
    let mut on = false;
    // SAFETY: conn 为已打开的 IOHIDSystem 连接，on 为局部变量。
    let kr = unsafe {
        IOHIDGetModifierLockState(conn, K_IO_HID_CAPS_LOCK_STATE, &mut on);
        IOHIDSetModifierLockState(conn, K_IO_HID_CAPS_LOCK_STATE, !on)
    };
    if kr != 0 {
        log::error!("hyper: 切换大写锁定失败：{kr}");
    }
}
