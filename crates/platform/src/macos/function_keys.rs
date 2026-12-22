//! macOS 按前台应用启用标准 F 键。IOKit 负责物理键顶行，事件拦截仅负责自定义输出。
//! 在主线程切换策略。只改动本进程新增的键位，并在写入前留下同一次启动内的恢复记录。
mod hid;
mod mapping;

use super::{hidmap::Mapping, keymap, record, session};
use hid::{Client, Keyboard};
use mapping::Owned;
use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use objc2_foundation::{NSUserDefaults, ns_string};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::NonNull;
use tabtile_core::app_info::APP_ID;
use tabtile_core::function_keys::{Output, ROW, Rule};
use tabtile_core::shortcut::{Mods, Shortcut};

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> bool;
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static LOCKED: Cell<bool> = const { Cell::new(false) };
}

fn path() -> PathBuf {
    super::config_dir().join("function-keys.recovery")
}

fn secure() -> bool {
    // SAFETY: 系统只读查询，无入参。
    LOCKED.get() || unsafe { IsSecureEventInputEnabled() } || !super::accessibility_trusted(false)
}

/// 顶行录入只允许在设置所在的应用前台进行，同步检查而不依赖激活通知的顺序。
pub(super) fn can_capture() -> bool {
    !secure() && session::front_rule().0 == APP_ID
}

fn standard_mode() -> bool {
    NSUserDefaults::standardUserDefaults().boolForKey(ns_string!("com.apple.keyboard.fnState"))
}

#[derive(Default)]
struct Presses(HashMap<u32, (Output, bool)>);

impl Presses {
    fn cancel_repeats(&mut self) {
        for (_, repeatable) in self.0.values_mut() {
            *repeatable = false;
        }
    }
    fn down(&mut self, code: u32, output: Output) {
        self.0
            .insert(code, (output, !matches!(output, Output::Extended(..))));
    }
    /// 暂停或切换配置时，保留尚未配对的释放事件，但不接受新的连按。
    fn drain(&mut self, trusted: bool) -> bool {
        self.cancel_repeats();
        if !trusted {
            self.0.clear();
        }
        !self.0.is_empty()
    }
    fn forget_released(&mut self, pressed: impl Fn(u16) -> bool) {
        self.0
            .retain(|&code, (_, repeatable)| *repeatable || pressed(code as u16));
    }
    fn up(&mut self, code: u32) -> Option<Output> {
        self.0.remove(&code).map(|(out, _)| out)
    }
}

struct Engine {
    rules: Vec<Rule>,
    client: Client,
    owned: Owned,
    seen: HashSet<u64>,
    active: String,
    selected: Vec<u64>,
    held: Presses,
    pending: bool,
    failed_app: Option<String>,
    tap: Option<Tap>,
}

impl Engine {
    fn new() -> Option<Self> {
        let owned = mapping::load(&path())
            .map_err(|e| log::error!("function keys: {e}"))
            .ok()?;
        let client = Client::new()?;
        Some(Self {
            rules: Vec::new(),
            client,
            pending: !owned.is_empty() || path().exists(),
            failed_app: None,
            owned,
            seen: HashSet::new(),
            active: String::new(),
            selected: Vec::new(),
            held: Presses::default(),
            tap: None,
        })
    }

    fn restore(&mut self) -> bool {
        self.reset_input();
        if self.owned.is_empty() && !self.pending {
            return true;
        }
        self.pending = true;
        if !self.owned.is_empty() && !self.restore_devices() {
            return false;
        }
        if let Err(e) = mapping::save(&path(), &self.owned) {
            log::error!("function keys: 不能更新恢复记录 {e}");
            return false;
        }
        self.pending = !self.owned.is_empty();
        !self.pending
    }

    fn reset_input(&mut self) {
        self.held.cancel_repeats();
        self.active.clear();
        self.selected.clear();
        self.seen.clear();
    }

    fn restore_devices(&mut self) -> bool {
        let Some(devices) = self.client.keyboards() else {
            return false;
        };
        for k in devices {
            let Some(ours) = self.owned.get(&k.id) else {
                continue;
            };
            // 恢复记录不能借用别的键盘或伪造的用途码去改写现有表。
            let Some(available) = k.function_map().and_then(|s| mapping::function_map(&s)) else {
                continue;
            };
            if !ours.iter().all(|m| available.contains(m)) {
                continue;
            }
            let Some(current) = k.read() else { continue };
            let remaining = mapping::remove(&current, ours);
            if current == remaining || k.replace(&current, &remaining) == Some(true) {
                self.owned.remove(&k.id);
            }
        }
        // 断开的服务不再持有映射，新连接会有新的 RegistryID。
        if let Some(live) = self.client.keyboards() {
            self.owned.retain(|id, _| live.iter().any(|k| k.id == *id));
        }
        true
    }

    fn install(&mut self, k: &Keyboard) -> bool {
        let Some(available) = k.function_map().and_then(|s| mapping::function_map(&s)) else {
            return true;
        };
        let Some(current) = k.read() else {
            return false;
        };
        let additions = mapping::additions(&current, &available, &self.selected);
        if additions.is_empty() {
            return true;
        }
        let mut wanted = current.clone();
        wanted.extend_from_slice(&additions);
        self.owned.insert(k.id, additions);
        if let Err(e) = mapping::save(&path(), &self.owned) {
            self.owned.remove(&k.id);
            log::error!("function keys: 写入恢复记录失败 {e}");
            return false;
        }
        let result = k.replace(&current, &wanted);
        self.pending = result.is_none();
        mapping::record_result(&mut self.owned, k.id, result)
    }

    fn update(&mut self, app: &str, capture: bool) {
        if self.pending && !self.restore() {
            return;
        }
        if self.failed_app.as_deref() == Some(app) {
            return;
        }
        self.failed_app = None;
        let selected = if app.is_empty() || secure() || standard_mode() {
            Vec::new()
        } else if capture {
            (0x70000003a..=0x700000045).collect()
        } else if record::active() {
            Vec::new()
        } else {
            selected_keys(&self.rules, app)
        };
        if self.active != app || self.selected != selected {
            if !self.restore() {
                log::error!("function keys: 未能恢复，停止应用新规则");
                return;
            }
            self.active = app.to_owned();
            self.selected = selected;
        }
        if self.selected.is_empty() {
            return;
        }
        let Some(devices) = self.client.keyboards() else {
            return;
        };
        for k in &devices {
            if self.seen.insert(k.id) && !self.install(k) {
                log::error!("function keys: 键盘 {} 写入或回读失败，撤销临时映射", k.id);
                self.failed_app = Some(app.to_owned());
                self.restore();
                break;
            }
        }
    }
}

fn selected_keys(rules: &[Rule], app: &str) -> Vec<u64> {
    ROW.iter()
        .enumerate()
        .filter(|(_, key)| {
            rules
                .iter()
                .any(|r| r.app.eq_ignore_ascii_case(app) && r.from.key == **key)
        })
        .map(|(i, _)| 0x70000003a + i as u64)
        .collect()
}

/// 拔出键盘时可能没有抬起事件。仅定时清理已停止连按、且 HID 层确认松开的键。
pub(super) fn check_releases() {
    ENGINE.with_borrow_mut(|slot| {
        if let Some(engine) = slot
            && engine.tap.is_some()
            && engine.rules.iter().all(Rule::standard)
        {
            engine.held.forget_released(|code| {
                CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, code)
            });
        }
    });
}

/// 首条规则录入时也需要设备服务。只复用现有引擎，不创建第二份恢复记录。
pub(super) fn prepare_capture() -> bool {
    if !can_capture() {
        return false;
    }
    ENGINE.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Engine::new();
        }
        let Some(engine) = slot else { return false };
        engine.update(APP_ID, true);
        !engine.pending && engine.failed_app.is_none() && engine.active == APP_ID
    })
}

fn active_app<'a>(rules: &[Rule], front: &'a str, capture: bool) -> &'a str {
    let matches = if capture {
        front == APP_ID
    } else {
        rules.iter().any(|r| r.app.eq_ignore_ascii_case(front))
    };
    if matches { front } else { "" }
}

/// 目标应用处于前台，或尚有恢复、释放操作时才保留定时器。
pub(super) fn reevaluate() -> bool {
    ENGINE.with_borrow_mut(|slot| {
        let Some(engine) = slot else { return false };
        let (front, _) = session::front_rule();
        let capture = record::capturing_function();
        let app = active_app(&engine.rules, &front, capture);
        engine.update(app, capture);
        let custom = engine.rules.iter().any(|rule| !rule.standard());
        let draining = !custom
            && engine.tap.is_some()
            && engine.held.drain(super::accessibility_trusted(false));
        if !custom && !draining {
            engine.tap = None;
        }
        let active = engine.pending || draining || (!app.is_empty() && !LOCKED.get());
        if !active && !capture && engine.rules.is_empty() {
            *slot = None;
        }
        active
    })
}

pub(super) fn lock(locked: bool) {
    LOCKED.set(locked);
}

pub(super) fn release() -> bool {
    ENGINE.with_borrow_mut(|slot| {
        if slot.is_none() {
            match path().try_exists() {
                Ok(false) => return true,
                Ok(true) => *slot = Engine::new(),
                Err(e) => {
                    log::error!("function keys: 不能读取恢复记录 {e}");
                    return false;
                }
            }
        }
        let Some(engine) = slot else { return false };
        // 撤权、暂停或更换配置后，即使清理失败也不能继续处理旧规则。
        engine.rules.clear();
        let draining = engine.held.drain(super::accessibility_trusted(false));
        if !draining {
            engine.tap = None;
        }
        engine.failed_app = None;
        if !engine.restore() {
            log::error!("function keys: 未能完全恢复，保留恢复记录");
            return false;
        }
        if !draining {
            *slot = None;
        }
        true
    })
}

pub(super) fn configure(rules: &[Rule]) {
    if ENGINE.with_borrow(|s| s.as_ref().is_some_and(|e| e.rules == rules)) {
        return;
    }
    if (!release() && ENGINE.with_borrow(Option::is_none)) || rules.is_empty() {
        return;
    }
    ENGINE.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Engine::new();
        }
        let Some(engine) = slot else {
            log::error!("function keys: 无法建立键盘服务");
            return;
        };
        engine.rules = rules.to_vec();
        if engine.tap.is_none() && rules.iter().any(|r| !r.standard()) {
            engine.tap = Tap::new();
            if engine.tap.is_none() {
                log::error!("function keys: 事件拦截不可用，仅启用标准功能键");
                engine.rules.retain(Rule::standard);
            }
        }
    });
}

struct Tap {
    port: CFRetained<CFMachPort>,
    source: CFRetained<CFRunLoopSource>,
}

impl Tap {
    fn new() -> Option<Self> {
        let mask = (1_u64 << CGEventType::KeyDown.0) | (1_u64 << CGEventType::KeyUp.0);
        // SAFETY: 回调是静态函数，没有借用上下文，事件源随本结构销毁。
        let port = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::HeadInsertEventTap,
                CGEventTapOptions::Default,
                mask,
                Some(on_tap),
                std::ptr::null_mut(),
            )?
        };
        let source = CFMachPort::new_run_loop_source(None, Some(&port), 0)?;
        // SAFETY: kCFRunLoopCommonModes 是系统常量。
        CFRunLoop::main()?.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
        Some(Self { port, source })
    }
}
impl Drop for Tap {
    fn drop(&mut self) {
        CGEvent::tap_enable(&self.port, false);
        self.port.invalidate();
        if let Some(main) = CFRunLoop::main() {
            // SAFETY: 与安装使用同一系统常量。
            main.remove_source(Some(&self.source), unsafe { kCFRunLoopCommonModes });
        }
    }
}

fn destination(output: Output) -> Option<(u32, Mods)> {
    Some(match output {
        Output::Shortcut(sc) => (keymap::carbon_keycode(sc.key)?, sc.mods),
        Output::Extended(mods, n) => (keymap::extended_function_code(n)?, mods),
    })
}

fn flags(mods: Mods, key: u32, old: CGEventFlags) -> CGEventFlags {
    let mut value = old & CGEventFlags::MaskAlphaShift;
    for (on, flag) in [
        (mods.ctrl, CGEventFlags::MaskControl),
        (mods.shift, CGEventFlags::MaskShift),
        (mods.alt, CGEventFlags::MaskAlternate),
        (mods.cmd, CGEventFlags::MaskCommand),
        (keymap::is_function_key(key), CGEventFlags::MaskSecondaryFn),
    ] {
        if on {
            value |= flag;
        }
    }
    value
}

fn lookup(rules: &[Rule], front: &str, input: Shortcut) -> Option<Output> {
    rules
        .iter()
        .find(|rule| rule.from == input && rule.app.eq_ignore_ascii_case(front) && !rule.standard())
        .map(|r| r.to)
}

unsafe extern "C-unwind" fn on_tap(
    _: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        ENGINE.with_borrow(|s| {
            if let Some(tap) = s.as_ref().and_then(|e| e.tap.as_ref()) {
                CGEvent::tap_enable(&tap.port, true);
            }
        });
        return pass;
    }
    if !matches!(kind, CGEventType::KeyDown | CGEventType::KeyUp) {
        return pass;
    }
    // SAFETY: 事件只在本次回调中读取和原地修改。不会重新投递而导致循环。
    let e = unsafe { event.as_ref() };
    let code = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventKeycode) as u32;
    let Some(key) = keymap::key_for_carbon(code).filter(|k| ROW.contains(k)) else {
        return pass;
    };
    let old = CGEvent::flags(Some(e));
    let repeat = CGEvent::integer_value_field(Some(e), CGEventField::KeyboardEventAutorepeat) != 0;
    ENGINE.with_borrow_mut(|slot| {
        let Some(engine) = slot else { return pass };
        let output = if kind == CGEventType::KeyUp {
            engine.held.up(code)
        } else if repeat {
            match engine.held.0.get(&code).copied() {
                None => None,
                Some((value, true))
                    if !secure()
                        && !record::active()
                        && engine.active == session::front_rule().0 =>
                {
                    Some(value)
                }
                Some(_) => return std::ptr::null_mut(),
            }
        } else {
            engine.held.up(code);
            if engine.active.is_empty() || secure() || record::active() {
                return pass;
            }
            let (front, _) = session::front_rule();
            if engine.active != front {
                return pass;
            }
            let input = Shortcut {
                key,
                mods: session::mods_of(old),
            };
            let target = lookup(&engine.rules, &front, input);
            if let Some(t) = target {
                engine.held.down(code, t);
            }
            target
        };
        let Some(output) = output else { return pass };
        let Some((target, mods)) = destination(output) else {
            return pass;
        };
        CGEvent::set_integer_value_field(
            Some(e),
            CGEventField::KeyboardEventKeycode,
            i64::from(target),
        );
        CGEvent::set_flags(Some(e), flags(mods, target, old));
        pass
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_only_overrides_the_settings_app() {
        let rules = [Rule::new("org.example.A", "f7", "").unwrap()];
        assert_eq!(active_app(&[], APP_ID, true), APP_ID);
        assert_eq!(active_app(&rules, APP_ID, false), "");
        assert_eq!(active_app(&rules, "org.example.A", true), "");
        assert_eq!(active_app(&rules, "org.example.A", false), "org.example.A");
    }
    #[test]
    fn standard_and_custom_are_scoped() {
        let rules = [
            Rule::new("org.example.A", "f7", "").unwrap(),
            Rule::new("org.example.A", "f4", "f16").unwrap(),
            Rule::new("org.example.A", "shift+f4", "shift+f16").unwrap(),
            Rule::new("org.example.B", "f4", "cmd+shift+right_bracket").unwrap(),
        ];
        assert_eq!(
            selected_keys(&rules, "org.example.a"),
            [0x70000003d, 0x700000040]
        );
        assert!(selected_keys(&rules, "org.example.A.helper").is_empty());
        let action =
            |app, input: &str| lookup(&rules, app, input.parse().unwrap()).and_then(destination);
        assert_eq!(action("org.example.A", "f7"), None);
        assert_eq!(action("org.example.A", "f4"), Some((0x6a, Mods::default())));
        assert_eq!(
            action("org.example.A", "shift+f4"),
            Some((
                0x6a,
                Mods {
                    shift: true,
                    ..Mods::default()
                }
            ))
        );
        assert_eq!(action("org.example.A", "alt+f4"), None);
        assert_eq!(
            action("org.example.B", "f4"),
            Some((
                0x1e,
                Mods {
                    cmd: true,
                    shift: true,
                    ..Mods::default()
                }
            ))
        );
        assert_eq!(action("org.example.C", "f4"), None);
    }
    #[test]
    fn switching_apps_stops_repeats_but_pairs_the_release() {
        let mut held = Presses::default();
        let out = Output::Shortcut("cmd+x".parse().unwrap());
        held.down(118, out);
        assert_eq!(held.0[&118], (out, true));
        assert!(held.drain(true));
        assert_eq!(held.0[&118], (out, false));
        assert_eq!(held.up(118), Some(out));
        assert_eq!(held.up(118), None);
        held.down(118, Output::Extended(Mods::default(), 16));
        assert!(!held.0[&118].1);
        assert!(!held.drain(false));
        assert_eq!(held.up(118), None);
    }

    #[test]
    fn unplugged_keyboard_does_not_keep_the_tap_alive() {
        let mut keys = Presses::default();
        let out = Output::Extended(Mods::default(), 16);
        keys.down(118, out);
        assert!(keys.drain(true));
        keys.forget_released(|code| code == 118);
        assert!(keys.drain(true));
        keys.forget_released(|_| false);
        assert!(!keys.drain(true));
    }

    #[test]
    fn output_modifiers_replace_input() {
        let old = CGEventFlags::MaskAlphaShift
            | CGEventFlags::MaskSecondaryFn
            | CGEventFlags::MaskCommand;
        let mods = Mods {
            shift: true,
            alt: true,
            ctrl: true,
            ..Mods::default()
        };
        let out = flags(mods, 0x7d, old);
        assert_eq!(session::mods_of(out), mods);
        assert!(!out.contains(CGEventFlags::MaskSecondaryFn));
        assert!(out.contains(CGEventFlags::MaskAlphaShift));
    }
}
