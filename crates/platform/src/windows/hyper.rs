//! Windows 的 Hyper Key：在低级键盘钩子里把选定的键（大写锁定或某个修饰键）当作 Hyper。按住时命中 TabTile 的 ✦ 快捷键就吞掉并投递；
//! 其余按键吞掉后补按 LCtrl、LAlt、LShift、LWin 再注入原键，交给前台应用；松开时放开补按的修饰键，单独点按时按设置补发一次大写锁定。
//! 注入的事件带 `HYPER_MARK`，钩子见到直接放行。例外应用在前台时（规则为“从不”的除外）这次按住原样放行。
//!
//! 策略由主线程写入、钩子线程读取，放在同一把锁里；注入（`SendInput`）一律在锁外进行。

use std::sync::{Mutex, MutexGuard};

use tabtile_core::hyper::{HyperInput, HyperOutput, HyperRules, HyperState, yields};
use tabtile_core::shortcut::Key;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, OpenInputDesktop,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};

use super::hook::{KeyEvent, VK_NOOP, key_for};
use super::{event_loop, hookrt};
use crate::{Event, HyperKey, HyperPolicy, HyperStatus};

/// 注入事件的 `dwExtraInfo`（ASCII “HYPR”）：钩子见到它不做任何判定，直接放行。
pub(crate) const HYPER_MARK: usize = 0x4859_5052;

/// 补按的四个修饰键（按下顺序）：虚拟键码、扫描码、是否扩展键。
const MODS: [(u16, u16, bool); 4] = [
    (0xA2, 0x1D, false),
    (0xA4, 0x38, false),
    (0xA0, 0x2A, false),
    (0x5B, 0x5B, true),
];

/// 大写锁定的虚拟键码与扫描码。
const CAPS: (u16, u16) = (0x14, 0x3A);

/// 一次要注入的按键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stroke {
    vk: u16,
    scan: u16,
    extended: bool,
    up: bool,
}

/// 开启中的 Hyper Key。
struct Hyper {
    key: HyperKey,
    rules: HyperRules,
    state: HyperState,
    /// 这次按下 Hyper 时例外应用在前台：从按下到抬起原样放行。
    yielding: bool,
    /// 已按下的非修饰键（判断自动重复）。
    pressed: Vec<u16>,
    /// 按住期间前台换成过钩子收不到按键的管理员窗口。
    blind: bool,
}

impl Hyper {
    /// 前台换了，`blind` 为新前台是钩子收不到按键的管理员窗口；返回是否要结束这次按住（期间的松开收不到）。
    fn foreground_changed(&mut self, blind: bool) -> bool {
        if blind {
            self.blind |= self.state.held();
            false
        } else {
            std::mem::take(&mut self.blind)
        }
    }
}

static HYPER: Mutex<Option<Hyper>> = Mutex::new(None);

/// 钩子回调对一次按键的处理结果。
pub(crate) enum Filtered {
    /// 不归 Hyper 处理：走原有流程。
    Continue,
    /// 已吞掉（含触发快捷键、转发、点按）：回调返回 1。
    Handled,
    /// 录制中按住 Hyper 按下了能映射的键：以 ✦ + 该键结束录制并吞掉。
    Recorded(Key),
}

fn lock() -> MutexGuard<'static, Option<Hyper>> {
    HYPER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hyper 键的虚拟键码（低级钩子报告区分左右的键码）。
fn hyper_vk(key: HyperKey) -> u16 {
    match key {
        HyperKey::CapsLock => CAPS.0,
        HyperKey::RightCtrl => 0xA3,
        HyperKey::RightAlt => 0xA5,
        HyperKey::RightCmd => 0x5C,
        HyperKey::RightShift => 0xA1,
        HyperKey::LeftCmd => 0x5B,
        HyperKey::LeftAlt => 0xA4,
        HyperKey::LeftCtrl => 0xA2,
        HyperKey::LeftShift => 0xA0,
    }
}

/// 有 AltGr 的键盘布局里，按右 Alt 时系统附带发出的左 Ctrl 的扫描码。
const ALTGR_CTRL_SCAN: u16 = 0x21D;

/// 这次按键是否为选定的 Hyper 键；AltGr 附带的左 Ctrl 不算。
fn is_hyper(key: HyperKey, vk: u16, scan: u16) -> bool {
    vk == hyper_vk(key) && scan != ALTGR_CTRL_SCAN
}

/// 修饰键（Shift / Ctrl / Alt 及左右各键、两个 Win 键）不进 Hyper 判定。
fn is_modifier(vk: u16) -> bool {
    matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

/// 转发一次按键要注入的序列：本次按住第一次转发时先补按四个修饰键，再注入原键。
fn forward_inputs(key: Stroke, first: bool) -> Vec<Stroke> {
    let mods = MODS
        .iter()
        .filter(|_| first)
        .map(|&(vk, scan, extended)| Stroke {
            vk,
            scan,
            extended,
            up: false,
        });
    mods.chain([key]).collect()
}

/// 松开 Hyper 时要注入的序列：转发过则按相反顺序放开四个修饰键；`tap` 时补发一次大写锁定。
fn release_inputs(forwarded: bool, tap: bool) -> Vec<Stroke> {
    let mods = MODS
        .iter()
        .rev()
        .filter(|_| forwarded)
        .map(|&(vk, scan, extended)| Stroke {
            vk,
            scan,
            extended,
            up: true,
        });
    let caps = [false, true].into_iter().filter(|_| tap).map(|up| Stroke {
        vk: CAPS.0,
        scan: CAPS.1,
        extended: false,
        up,
    });
    mods.chain(caps).collect()
}

/// 注入一串按键（带 `HYPER_MARK`）；注入数不足时写警告（如管理员权限窗口在前台时被系统拦下）。
fn inject(strokes: &[Stroke]) {
    if strokes.is_empty() {
        return;
    }
    let inputs: Vec<INPUT> = strokes
        .iter()
        .map(|s| {
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if s.extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if s.up {
                flags |= KEYEVENTF_KEYUP;
            }
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(s.vk),
                        wScan: s.scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: HYPER_MARK,
                    },
                },
            }
        })
        .collect();
    // SAFETY: 有效的 INPUT 数组。
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        event_loop::post_job(move || log::warn!("hyper: 注入 {sent}/{} 个按键", inputs.len()));
    }
}

/// 设置策略（主线程）；`None` 为关闭，返回 true。`Some` 时需要钩子线程在运行：启动不了时仍记下策略（状态报 `HookUnavailable`）
/// 并返回 false，主程序随后把 ✦ 快捷键照常注册。换键时先放开补按的修饰键、清空按住状态。
pub(crate) fn set_policy(policy: Option<HyperPolicy>) -> bool {
    let Some(policy) = policy else {
        reset();
        *lock() = None;
        return true;
    };
    // 启动钩子线程时它会调用 reset()：不能在持锁时启动。
    let running = hookrt::ensure_started();
    if !running {
        log::warn!("hyper: 键盘钩子没能启动，✦ 快捷键改用系统热键");
    }
    if lock().as_ref().is_some_and(|h| h.key != policy.key) {
        reset();
    }
    let rules = HyperRules {
        hotkeys: policy.hotkeys,
        tap_caps_lock: policy.tap_caps_lock,
    };
    let mut guard = lock();
    match guard.as_mut() {
        Some(h) => {
            h.key = policy.key;
            h.rules = rules;
        }
        None => {
            *guard = Some(Hyper {
                key: policy.key,
                rules,
                state: HyperState::default(),
                yielding: false,
                pressed: Vec::new(),
                blind: false,
            })
        }
    }
    running
}

/// 放开补按的修饰键并清空按住状态（关闭、换键、钩子安装与停止、从安全桌面或管理员窗口回来时）。
pub(crate) fn reset() {
    let forwarded = lock().as_mut().is_some_and(|h| {
        let out = h.state.step(HyperInput::HyperUp, &HyperRules::default());
        h.state = HyperState::default();
        h.yielding = false;
        h.pressed.clear();
        h.blind = false;
        matches!(
            out,
            HyperOutput::Released {
                forwarded: true,
                ..
            }
        )
    });
    if forwarded {
        inject(&release_inputs(true, false));
    }
}

/// 输入桌面切换后（主线程）：回到本会话能访问的桌面时，结束安全桌面（管理员授权框、锁屏）期间钩子收不到抬起的按住，
/// 放开补按的修饰键，免得之后打字都带着修饰键。切到安全桌面时打不开输入桌面，不处理：那时注入按键不会生效。
pub(crate) fn desktop_switched() {
    if lock().is_none() {
        return;
    }
    // SAFETY: 只试着打开当前输入桌面，打开了随即关闭。
    let ours = unsafe {
        OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0))
            .map(|desk| CloseDesktop(desk))
            .is_ok()
    };
    log::info!("hyper: 输入桌面切换 back={ours}");
    if ours {
        reset();
    }
}

/// 主线程：前台换成了进程 `pid` 的窗口。本程序没以管理员身份运行时，管理员窗口在前台期间钩子收不到任何按键，
/// 这期间松开 Hyper 键会被漏掉：按住时换成这样的窗口就记下，换回普通窗口时结束按住并放开补按的修饰键
/// （若其实还按着，这次按住剩下的自动重复与松开都放行，见 `filter`）。
pub(crate) fn foreground_changed(pid: u32) {
    if !lock().as_ref().is_some_and(|h| h.state.held() || h.blind) {
        return;
    }
    let blind = !hookrt::self_elevated() && hookrt::elevated(pid);
    let missed = lock().as_mut().is_some_and(|h| h.foreground_changed(blind));
    if missed {
        log::info!("hyper: 按住期间管理员窗口在前台，回来后结束按住");
        reset();
    }
}

/// 运行状态：未开启为 `Off`；钩子线程没在运行为 `HookUnavailable`；否则 `Active`。
pub(crate) fn health() -> HyperStatus {
    if lock().is_none() {
        HyperStatus::Off
    } else if hookrt::running() {
        HyperStatus::Active
    } else {
        HyperStatus::HookUnavailable
    }
}

/// 钩子线程：在录制与切换器判定之前处理一次按键（带 `HYPER_MARK` 的注入事件不会进来）。
/// `extended` 为扩展键标志，`recording` 为录制进行中，`was_down` 为这次按键之前系统是否已记着该键按下。
pub(crate) fn filter(ev: KeyEvent, extended: bool, recording: bool, was_down: bool) -> Filtered {
    let out = {
        let mut guard = lock();
        let Some(h) = guard.as_mut() else {
            return Filtered::Continue;
        };
        let input = if is_hyper(h.key, ev.vk, ev.scan) {
            if ev.down && !h.state.held() && !h.yielding {
                // 系统已记着它按下，说明这是钩子没收到按下的那次按住的自动重复：吞掉的话松开后会一直卡住。
                h.yielding = was_down || hookrt::front_rule().is_some_and(|(_, rule)| yields(rule));
            }
            if h.yielding {
                h.yielding = ev.down;
                return Filtered::Continue;
            }
            // 没经过钩子的按下（如管理员窗口在前台时按的），系统记着它按下了：抬起放行，否则会一直卡住。
            if !ev.down && !h.state.held() {
                return Filtered::Continue;
            }
            if ev.down {
                HyperInput::HyperDown
            } else {
                HyperInput::HyperUp
            }
        } else {
            // 切换器与健康探测注入的无操作键同修饰键一样走原有流程。
            if is_modifier(ev.vk) || ev.vk == VK_NOOP {
                return Filtered::Continue;
            }
            let repeat = h.pressed.contains(&ev.vk);
            if !ev.down {
                h.pressed.retain(|&vk| vk != ev.vk);
            } else if !repeat {
                h.pressed.push(ev.vk);
            }
            let key = key_for(ev.vk, ev.scan);
            if recording && ev.down && h.state.held() {
                // 录制吞掉这次按键：映射不了的键同录制原有规则一样吞掉继续等，都不算点按。
                h.state.mark_used();
                return key.map_or(Filtered::Handled, Filtered::Recorded);
            }
            HyperInput::Key {
                code: ev.vk,
                key,
                down: ev.down,
                repeat: ev.down && repeat,
            }
        };
        h.state.step(input, &h.rules)
    };
    match out {
        HyperOutput::Pass => Filtered::Continue,
        HyperOutput::Swallow => Filtered::Handled,
        HyperOutput::Hotkey(id) => {
            event_loop::post_job(move || event_loop::dispatch(Event::Hotkey(id)));
            Filtered::Handled
        }
        HyperOutput::Forward { first } => {
            let key = Stroke {
                vk: ev.vk,
                scan: ev.scan,
                extended,
                up: !ev.down,
            };
            inject(&forward_inputs(key, first));
            Filtered::Handled
        }
        HyperOutput::Released { tap, forwarded } => {
            inject(&release_inputs(forwarded, tap));
            Filtered::Handled
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 选定 `key`、没有按住的初始状态。
    fn hyper(key: HyperKey) -> Hyper {
        Hyper {
            key,
            rules: HyperRules::default(),
            state: HyperState::default(),
            yielding: false,
            pressed: Vec::new(),
            blind: false,
        }
    }

    /// 只比较虚拟键码与是否抬起。
    fn pairs(strokes: &[Stroke]) -> Vec<(u16, bool)> {
        strokes.iter().map(|s| (s.vk, s.up)).collect()
    }

    #[test]
    fn hyper_vk_for_key() {
        assert_eq!(
            HyperKey::choices(true)
                .iter()
                .map(|&k| hyper_vk(k))
                .collect::<Vec<_>>(),
            [0x14, 0xA3, 0xA1, 0xA2, 0xA4, 0xA0, 0x5B]
        );
    }

    /// 有 AltGr 的键盘布局里按右 Alt 时系统附带的左 Ctrl 不算按下 Hyper，否则选左 Ctrl 后 AltGr 打不出字符。
    #[test]
    fn altgr_companion_ctrl_is_not_hyper() {
        assert!(is_hyper(HyperKey::LeftCtrl, 0xA2, 0x1D));
        assert!(!is_hyper(HyperKey::LeftCtrl, 0xA2, 0x21D));
        assert!(!is_hyper(HyperKey::LeftCtrl, 0xA3, 0x1D));
    }

    /// 没经过钩子的按下（管理员窗口在前台时按下、按住期间切到普通窗口），之后的自动重复与抬起都放行：
    /// 吞掉的话系统会一直当它按着。松开后再按照常当作 Hyper。
    #[test]
    fn press_missed_by_hook_passes_until_release() {
        *lock() = Some(hyper(HyperKey::LeftAlt));
        let step = |down, was_down| {
            let ev = KeyEvent {
                vk: 0xA4,
                scan: 0x38,
                down,
                time: 0,
                now_ms: 0,
            };
            matches!(filter(ev, false, false, was_down), Filtered::Continue)
        };
        assert!(step(false, true), "直接松开");
        assert!(step(true, true), "自动重复");
        assert!(step(true, true), "再次自动重复");
        assert!(step(false, true), "自动重复之后松开");
        assert!(!step(true, false), "重新按下当作 Hyper");
        *lock() = None;
    }

    /// 按住时前台换成管理员窗口（钩子收不到它的按键），换回普通窗口时结束按住；没按住时不记。
    #[test]
    fn hold_across_elevated_foreground_ends_on_return() {
        let mut h = hyper(HyperKey::CapsLock);
        assert!(!h.foreground_changed(true));
        assert!(!h.foreground_changed(false));
        h.state.step(HyperInput::HyperDown, &h.rules);
        assert!(!h.foreground_changed(false));
        assert!(!h.foreground_changed(true));
        assert!(!h.foreground_changed(true));
        assert!(h.foreground_changed(false));
        assert!(!h.foreground_changed(false));
    }

    #[test]
    fn forward_inputs_order() {
        let key = Stroke {
            vk: 0x48,
            scan: 0x23,
            extended: false,
            up: false,
        };
        let first = forward_inputs(key, true);
        assert_eq!(
            pairs(&first),
            [
                (0xA2, false),
                (0xA4, false),
                (0xA0, false),
                (0x5B, false),
                (0x48, false)
            ]
        );
        // 原键保留扫描码与扩展键标志；左 Win 是扩展键。
        assert_eq!(first.last(), Some(&key));
        assert!(first[3].extended);
        let up = Stroke { up: true, ..key };
        assert_eq!(forward_inputs(up, false), [up]);
    }

    #[test]
    fn release_inputs_order() {
        assert_eq!(
            pairs(&release_inputs(true, false)),
            [(0x5B, true), (0xA0, true), (0xA4, true), (0xA2, true)]
        );
        assert_eq!(
            pairs(&release_inputs(false, true)),
            [(0x14, false), (0x14, true)]
        );
        assert!(release_inputs(false, false).is_empty());
        assert_eq!(release_inputs(true, true).len(), 6);
    }
}
