//! 鼠标悬停聚焦：鼠标停在哪个窗口上，就把它提到最前面并获得焦点。
//!
//! 这里只有与平台无关的部分：设置项与默认值、“鼠标动了才计时”的计时规则、检查时的各项判定。
//! 平台把鼠标移动喂给 `Pacer`，按它给的时刻设一次性定时器；到点后读当时的事实交给 `pre_check` 与 `spot_check`。

use crate::geometry::{Display, Rect};
use crate::shortcut::Mods;

/// “等待时间”可选的毫秒数；配置只接受其中之一。
pub const DELAYS_MS: [u32; 5] = [50, 100, 200, 400, 800];

/// 按住时暂停悬停聚焦的键。配置文字依次为 `ctrl`、`alt`（macOS 上即 Option）、`none`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseKey {
    Ctrl,
    Alt,
    Off,
}

impl PauseKey {
    /// 写入配置的文字。
    pub fn name(self) -> &'static str {
        match self {
            PauseKey::Ctrl => "ctrl",
            PauseKey::Alt => "alt",
            PauseKey::Off => "none",
        }
    }

    /// 由配置文字解析；不认识的文字返回 None。
    pub fn parse(s: &str) -> Option<PauseKey> {
        match s {
            "ctrl" => Some(PauseKey::Ctrl),
            "alt" => Some(PauseKey::Alt),
            "none" => Some(PauseKey::Off),
            _ => None,
        }
    }
}

/// 悬停聚焦的设置（配置 `hover_focus` 段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverFocusSettings {
    /// 总开关；默认关闭，由用户自己开启。
    pub enabled: bool,
    /// 鼠标停下满等待时间才切换；关闭时移动途中也会切换。
    pub require_stop: bool,
    /// 等待时间（毫秒），只取 `DELAYS_MS` 之一。
    pub delay_ms: u32,
    /// 只在连接两块及以上显示器时生效。
    pub require_multiple_displays: bool,
    /// 只在光标与焦点窗口不在同一块显示器上时生效。
    pub require_display_change: bool,
    /// 切换桌面后不按光标下的窗口检查；只在 macOS 生效，Windows 上照常读写保留。
    pub ignore_space_change: bool,
    pub pause_key: PauseKey,
    /// 光标下是这些应用的窗口时不切换：macOS 为 bundle id，Windows 为小写可执行文件名；比较不区分大小写。
    pub ignored_apps: Vec<String>,
}

impl Default for HoverFocusSettings {
    fn default() -> Self {
        HoverFocusSettings {
            enabled: false,
            require_stop: true,
            delay_ms: DELAYS_MS[0],
            require_multiple_displays: false,
            require_display_change: false,
            ignore_space_change: false,
            pause_key: PauseKey::Ctrl,
            ignored_apps: Vec::new(),
        }
    }
}

/// 横、纵位移都小于它时不算移动（防手抖）。单位为平台坐标：macOS 为点，Windows 为物理像素。
pub const MOVE_EPSILON: i32 = 2;
/// 切换桌面后至少等这么久再检查：让切换应用引起的前台变化先到达。
pub const SPACE_SETTLE_MS: u64 = 300;
/// TabTile 切换器会话结束与切换桌面相隔不超过它时，视为切换桌面由切换器切换应用引起。
pub const ACTIVATION_WINDOW_MS: u64 = 500;
/// 悬停切换后这么久之内、目标相同的焦点变化，视为悬停自己引起，不算用户切换了窗口。
pub const OWN_RAISE_WINDOW_MS: u64 = 1000;

/// 定时器到点后要做的事：是否检查光标下的窗口，以及是否再设一次定时器（到点时刻）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wake {
    pub check: bool,
    pub next_ms: Option<u64>,
}

/// 计时状态机：鼠标动了才计时，同一时刻至多要求一个定时器，鼠标不动时不要求定时器。
/// 时间为平台的单调毫秒数，同一实例要用同一时钟。
#[derive(Debug)]
pub struct Pacer {
    require_stop: bool,
    delay_ms: u64,
    /// 最近一次算作移动的光标位置。
    anchor: Option<(i32, i32)>,
    /// 最近一次移动（或切换桌面）的时刻。
    last_move_ms: u64,
    /// 有一次待做的检查。
    pending: bool,
    /// 平台已按要求设了定时器、还没到点。
    armed: bool,
    /// 当前定时器是何时要求的。
    armed_since_ms: u64,
    /// 切换桌面后最早的检查时刻。
    hold_until_ms: Option<u64>,
    /// 移动版本：每次算作移动的移动、切换桌面、作废都加一；平台用它识别检查发起之后是否又有变化。
    version: u64,
    /// 待做的检查由切换桌面触发，之后没有真实移动。
    by_space: bool,
}

impl Pacer {
    /// 按“是否停下才切换”与等待时间新建；初始时没有待做的检查。
    pub fn new(require_stop: bool, delay_ms: u32) -> Pacer {
        Pacer {
            require_stop,
            delay_ms: u64::from(delay_ms),
            anchor: None,
            last_move_ms: 0,
            pending: false,
            armed: false,
            armed_since_ms: 0,
            hold_until_ms: None,
            by_space: false,
            version: 0,
        }
    }

    /// 光标到了 (x, y)。离上次记下的位置横纵都小于 `MOVE_EPSILON` 时不算移动；
    /// 算作移动且没有已设的定时器时，返回应设的到点时刻。
    pub fn moved(&mut self, x: i32, y: i32, now_ms: u64) -> Option<u64> {
        if let Some((ax, ay)) = self.anchor
            && (x - ax).abs() < MOVE_EPSILON
            && (y - ay).abs() < MOVE_EPSILON
        {
            return None;
        }
        self.anchor = Some((x, y));
        self.last_move_ms = now_ms;
        self.pending = true;
        self.by_space = false;
        self.hold_until_ms = None;
        self.version += 1;
        self.arm(now_ms, now_ms + self.delay_ms)
    }

    /// 切换桌面：按一次移动处理（不比较位置），且至少 `SPACE_SETTLE_MS` 之后才检查。
    pub fn space_changed(&mut self, now_ms: u64) -> Option<u64> {
        let hold = now_ms + self.delay_ms.max(SPACE_SETTLE_MS);
        self.last_move_ms = now_ms;
        self.pending = true;
        self.by_space = true;
        self.hold_until_ms = Some(hold);
        self.version += 1;
        self.arm(now_ms, hold)
    }

    /// 定时器到点。
    /// 停下才切换时，静止满等待时间（且过了切换桌面的最早时刻）才检查，否则按剩余时间再设；
    /// 不要求停下时，每次到点都检查，期间又有移动就再设一次，停下后的那次检查之后不再设。
    pub fn fired(&mut self, now_ms: u64) -> Wake {
        self.armed = false;
        if !self.pending {
            return Wake {
                check: false,
                next_ms: None,
            };
        }
        if self.require_stop {
            let due = (self.last_move_ms + self.delay_ms).max(self.hold_until_ms.unwrap_or(0));
            if now_ms >= due {
                self.pending = false;
                return Wake {
                    check: true,
                    next_ms: None,
                };
            }
            return Wake {
                check: false,
                next_ms: self.arm(now_ms, due),
            };
        }
        if let Some(hold) = self.hold_until_ms.filter(|&h| self.by_space && now_ms < h) {
            return Wake {
                check: false,
                next_ms: self.arm(now_ms, hold),
            };
        }
        let next_ms = if self.last_move_ms > self.armed_since_ms {
            self.arm(now_ms, now_ms + self.delay_ms)
        } else {
            self.pending = false;
            None
        };
        Wake {
            check: true,
            next_ms,
        }
    }

    /// 作废待做的检查：用户用其他方式切换了窗口，或按下、松开了鼠标键。已设的定时器到点时不检查；
    /// 之后有新的移动照常计时。
    pub fn cancel(&mut self) {
        self.pending = false;
        self.by_space = false;
        self.hold_until_ms = None;
        self.version += 1;
    }

    /// 移动版本：检查发起时记下，结果回来时不同说明期间又有移动、切换桌面或作废。
    pub fn version(&self) -> u64 {
        self.version
    }

    /// 只把位置基准更新到 (x, y)，不排检查：按着鼠标键时的移动用它，松开后在原地的抖动不会被当成移动。
    pub fn track(&mut self, x: i32, y: i32) {
        self.anchor = Some((x, y));
    }

    /// 待做的检查由切换桌面触发，且之后没有真实移动。
    pub fn by_space(&self) -> bool {
        self.by_space
    }

    /// 没有已设的定时器时记下并返回到点时刻 `due`。
    fn arm(&mut self, now_ms: u64, due: u64) -> Option<u64> {
        if self.armed {
            return None;
        }
        self.armed = true;
        self.armed_since_ms = now_ms;
        Some(due)
    }
}

/// 检查时刻的事实（读起来开销小，先于查光标下的窗口判定）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moment {
    /// 当前连接的显示器数。
    pub displays: usize,
    /// 此刻按住的修饰键。
    pub held: Mods,
    pub button_held: bool,
    /// TabTile 切换器会话进行中。
    pub switcher_open: bool,
    /// 鼠标拖动窗口正在监听（按住了拖动用的修饰键）或拖动中。
    pub drag_engaged: bool,
    /// 有菜单或右键菜单打开着。
    pub menu_open: bool,
    /// 这次检查由切换桌面触发，而切换桌面是切换应用引起的。
    pub by_activation: bool,
}

/// 不切换的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    SingleDisplay,
    Paused,
    Button,
    Switcher,
    Drag,
    Menu,
    Activation,
    NotWindow,
    Ignored,
    Focused,
    SameDisplay,
    Covers,
}

impl Skip {
    /// 日志里的写法。
    pub fn as_str(self) -> &'static str {
        match self {
            Skip::SingleDisplay => "single-display",
            Skip::Paused => "paused",
            Skip::Button => "button",
            Skip::Switcher => "switcher",
            Skip::Drag => "drag",
            Skip::Menu => "menu",
            Skip::Activation => "activation",
            Skip::NotWindow => "not-window",
            Skip::Ignored => "ignored",
            Skip::Focused => "focused",
            Skip::SameDisplay => "same-display",
            Skip::Covers => "covers",
        }
    }
}

/// 检查时刻的条件；不满足时返回原因。
///
/// # Errors
/// 按显示器数、暂停键、鼠标键、切换器、鼠标拖动、菜单、切换应用的顺序返回第一条不满足的原因。
pub fn pre_check(s: &HoverFocusSettings, m: &Moment) -> Result<(), Skip> {
    let paused = match s.pause_key {
        PauseKey::Ctrl => m.held.ctrl,
        PauseKey::Alt => m.held.alt,
        PauseKey::Off => false,
    };
    if s.require_multiple_displays && m.displays < 2 {
        Err(Skip::SingleDisplay)
    } else if paused {
        Err(Skip::Paused)
    } else if m.button_held {
        Err(Skip::Button)
    } else if m.switcher_open {
        Err(Skip::Switcher)
    } else if m.drag_engaged {
        Err(Skip::Drag)
    } else if m.menu_open {
        Err(Skip::Menu)
    } else if m.by_activation {
        Err(Skip::Activation)
    } else {
        Ok(())
    }
}

/// 光标下的普通应用窗口，以及当前焦点窗口的位置。
#[derive(Clone, Debug, PartialEq)]
pub struct Spot {
    /// 光标下窗口所属的应用：macOS 为 bundle id，Windows 为小写可执行文件名。
    pub app: String,
    pub frame: Rect,
    /// 光标下的窗口就是当前焦点窗口。
    pub is_focused: bool,
    /// 当前焦点窗口的外框；没有焦点窗口时为 None。
    pub focused_frame: Option<Rect>,
    /// 光标所在显示器的下标。
    pub cursor_display: Option<usize>,
    /// 焦点窗口中心所在显示器的下标。
    pub focused_display: Option<usize>,
}

/// 光标下窗口的条件；`spot` 为 None 表示光标下不是普通应用窗口。不满足时返回原因。
///
/// # Errors
/// 按不是窗口、忽略的应用、已是焦点、同一显示器、会压住焦点窗口的顺序返回第一条不满足的原因。
pub fn spot_check(s: &HoverFocusSettings, spot: Option<&Spot>) -> Result<(), Skip> {
    let Some(spot) = spot else {
        return Err(Skip::NotWindow);
    };
    let covers = spot.focused_frame.is_some_and(|f| {
        f.x >= spot.frame.x
            && f.y >= spot.frame.y
            && f.right() <= spot.frame.right()
            && f.bottom() <= spot.frame.bottom()
    });
    if s.ignored_apps
        .iter()
        .any(|a| a.eq_ignore_ascii_case(&spot.app))
    {
        Err(Skip::Ignored)
    } else if spot.is_focused {
        Err(Skip::Focused)
    } else if s.require_display_change
        && spot.cursor_display.is_some()
        && spot.cursor_display == spot.focused_display
    {
        Err(Skip::SameDisplay)
    } else if covers {
        Err(Skip::Covers)
    } else {
        Ok(())
    }
}

/// 点 (x, y) 所在显示器的下标（按整块屏幕，右边与下边不含）；不在任何显示器上时为 None。
pub fn display_at(displays: &[Display], x: i32, y: i32) -> Option<usize> {
    displays.iter().position(|d| {
        x >= d.frame.x && x < d.frame.right() && y >= d.frame.y && y < d.frame.bottom()
    })
}

/// 悬停切到前台后还要把键盘焦点交给光标下终端分屏的应用（包标识）。这类应用只在自身已激活时收到鼠标事件
/// 才切换分屏；悬停聚焦激活它时鼠标已经停下，键盘焦点会留在原来的分屏。
const PANE_FOCUS_APPS: &[&str] = &["com.cmuxterm.app"];

/// 悬停把 `app`（包标识）的窗口切到前台后，是否还要把键盘焦点交给光标下的分屏。
pub fn focus_pane_after_raise(app: &str) -> bool {
    PANE_FOCUS_APPS.contains(&app)
}

/// 焦点变化是否由悬停自己的切换引起：`raised` 为最近一次悬停切换的目标与时刻，`changed` 为焦点变到的目标，
/// 两者相同且相隔不超过 `OWN_RAISE_WINDOW_MS`。目标的含义由平台定（窗口号、窗口句柄或进程号），双方一致即可。
pub fn caused_by_raise(raised: Option<(u64, u64)>, changed: u64, now_ms: u64) -> bool {
    raised.is_some_and(|(target, at)| {
        target == changed && now_ms.saturating_sub(at) <= OWN_RAISE_WINDOW_MS
    })
}

/// 最近一次悬停切换的目标：用来认出它引起的焦点变化（同一目标、`OWN_RAISE_WINDOW_MS` 内），每条记录只认一次。
/// 目标的含义由平台定（窗口号、窗口句柄或进程号），记录与比较一致即可。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnRaise {
    last: Option<(u64, u64)>,
}

impl OwnRaise {
    /// 没有记录（可用于静态初始化）。
    pub const fn new() -> OwnRaise {
        OwnRaise { last: None }
    }

    /// 记下即将切到的目标与时刻（切换写入之前调用）。
    pub fn note(&mut self, target: u64, now_ms: u64) {
        self.last = Some((target, now_ms));
    }

    /// 焦点变到 `changed`：是这次切换引起的返回 true。无论是否匹配都清掉记录：匹配的只认一次，
    /// 不匹配说明焦点已经转到别处，之后再回到同一目标也不再算悬停引起的。
    pub fn take(&mut self, changed: u64, now_ms: u64) -> bool {
        caused_by_raise(self.last.take(), changed, now_ms)
    }

    /// 切换没有发出或失败时清掉记录。
    pub fn clear(&mut self) {
        self.last = None;
    }
}

/// 查询结束时是否立即再检查一次：查询期间有检查到点（`recheck` 为当时的策略代号与移动版本），策略代号未变；
/// 停下才切换时还要求之后没有新的移动、切换桌面或作废（有的话交给新的计时，不能绕过停稳等待）。
pub fn recheck_due(
    recheck: Option<(u64, u64)>,
    generation: u64,
    require_stop: bool,
    version: u64,
) -> bool {
    recheck.is_some_and(|(g, v)| g == generation && (!require_stop || v == version))
}

/// 切换桌面是否由切换应用引起：当时按着 ⌘（⌘Tab 等），TabTile 切换器会话进行中，
/// 或会话在切换桌面前后 `ACTIVATION_WINDOW_MS` 内结束。
pub fn space_by_activation(
    space_ms: u64,
    cmd_held: bool,
    session_active: bool,
    session_end_ms: Option<u64>,
) -> bool {
    cmd_held
        || session_active
        || session_end_ms.is_some_and(|end| end.abs_diff(space_ms) <= ACTIVATION_WINDOW_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 勾选停下才切换：每次移动都推后检查，静止满等待时间才检查一次；没有新移动时不再检查。
    #[test]
    fn pacer_waits_for_stop() {
        let mut p = Pacer::new(true, 50);
        assert_eq!(p.moved(0, 0, 1000), Some(1050));
        assert_eq!(p.moved(10, 0, 1020), None);
        assert_eq!(
            p.fired(1050),
            Wake {
                check: false,
                next_ms: Some(1070)
            }
        );
        assert_eq!(
            p.fired(1070),
            Wake {
                check: true,
                next_ms: None
            }
        );
        assert_eq!(
            p.fired(1200),
            Wake {
                check: false,
                next_ms: None
            }
        );
    }

    /// 横纵位移都小于 MOVE_EPSILON 的抖动不算移动。
    #[test]
    fn pacer_ignores_jitter() {
        let mut p = Pacer::new(true, 50);
        assert_eq!(p.moved(0, 0, 1000), Some(1050));
        assert!(p.fired(1050).check);
        assert_eq!(p.moved(1, 1, 1100), None);
        assert_eq!(p.moved(5, 0, 1100), Some(1150));
    }

    /// 不勾选停下才切换：移动途中每隔等待时间检查一次，停下后再检查最后一次。
    #[test]
    fn pacer_checks_while_moving_without_stop() {
        let mut p = Pacer::new(false, 100);
        assert_eq!(p.moved(0, 0, 0), Some(100));
        assert_eq!(p.moved(10, 0, 50), None);
        assert_eq!(
            p.fired(100),
            Wake {
                check: true,
                next_ms: Some(200)
            }
        );
        assert_eq!(
            p.fired(200),
            Wake {
                check: true,
                next_ms: None
            }
        );
    }

    /// 切换桌面按一次移动处理，但至少等 SPACE_SETTLE_MS；之后有真实移动时不再算由切换桌面触发。
    #[test]
    fn pacer_space_change_waits_settle() {
        let mut p = Pacer::new(true, 50);
        assert_eq!(p.space_changed(1000), Some(1300));
        assert!(p.by_space());
        assert_eq!(
            p.fired(1300),
            Wake {
                check: true,
                next_ms: None
            }
        );
        let mut p = Pacer::new(true, 50);
        p.space_changed(1000);
        assert_eq!(p.moved(50, 50, 1100), None);
        assert!(!p.by_space());
        assert_eq!(
            p.fired(1300),
            Wake {
                check: true,
                next_ms: None
            }
        );
    }

    /// 作废待做的检查（手动切换了窗口、松开或按下鼠标键）：到点不再检查；之后有新移动照常计时。
    #[test]
    fn pacer_cancel_drops_pending_check() {
        let mut p = Pacer::new(true, 50);
        assert_eq!(p.moved(0, 0, 1000), Some(1050));
        p.cancel();
        assert_eq!(
            p.fired(1050),
            Wake {
                check: false,
                next_ms: None
            }
        );
        assert_eq!(p.moved(10, 0, 1100), Some(1150));
        assert!(p.fired(1150).check);
    }

    /// 按着鼠标键时的移动只更新位置基准，不排检查；松开后在原地的抖动不算移动。
    #[test]
    fn pacer_track_updates_anchor_only() {
        let mut p = Pacer::new(true, 50);
        p.track(100, 100);
        assert_eq!(
            p.fired(1000),
            Wake {
                check: false,
                next_ms: None
            }
        );
        assert_eq!(p.moved(101, 101, 1000), None);
        assert_eq!(p.moved(110, 100, 1000), Some(1050));
    }

    /// 移动版本：算作移动的移动、切换桌面、作废都使它变化，原地抖动与只更新基准不变。
    #[test]
    fn pacer_version_tracks_moves() {
        let mut p = Pacer::new(true, 50);
        let v0 = p.version();
        p.moved(0, 0, 1000);
        let v1 = p.version();
        assert_ne!(v1, v0);
        p.moved(1, 1, 1010);
        p.track(1, 1);
        assert_eq!(p.version(), v1);
        p.space_changed(1100);
        let v2 = p.version();
        assert_ne!(v2, v1);
        p.cancel();
        assert_ne!(p.version(), v2);
    }

    /// 焦点变化是否由悬停自己的切换引起：目标相同且在时间窗内。
    #[test]
    fn caused_by_raise_matches_target_in_window() {
        assert!(caused_by_raise(Some((7, 1000)), 7, 1500));
        assert!(!caused_by_raise(Some((7, 1000)), 8, 1500));
        assert!(!caused_by_raise(
            Some((7, 1000)),
            7,
            1000 + OWN_RAISE_WINDOW_MS + 1
        ));
        assert!(!caused_by_raise(None, 7, 1500));
    }

    /// 切到前台后要把焦点交给光标下分屏的应用只有 cmux：名单外与空标识都不做。
    #[test]
    fn pane_focus_only_for_listed_apps() {
        assert!(focus_pane_after_raise("com.cmuxterm.app"));
        assert!(!focus_pane_after_raise("com.apple.Terminal"));
        assert!(!focus_pane_after_raise(
            "io.github.jason213.tabtile.testhost"
        ));
        assert!(!focus_pane_after_raise(""));
    }

    /// 自身切换的记录只认一次；不是它引起的焦点变化会清掉记录；过期的不认。
    #[test]
    fn own_raise_is_taken_once() {
        let mut o = OwnRaise::default();
        o.note(7, 1000);
        assert!(o.take(7, 1200));
        assert!(!o.take(7, 1300));
        o.note(7, 2000);
        assert!(!o.take(8, 2100));
        assert!(!o.take(7, 2200));
        o.note(7, 3000);
        assert!(!o.take(7, 3000 + OWN_RAISE_WINDOW_MS + 1));
        o.note(7, 5000);
        o.clear();
        assert!(!o.take(7, 5100));
    }

    /// 查询结束时立即重查的条件：同一策略代号；停下才切换时移动版本也要没变。
    #[test]
    fn recheck_due_respects_generation_and_version() {
        assert!(recheck_due(Some((3, 10)), 3, true, 10));
        assert!(!recheck_due(Some((3, 10)), 3, true, 11));
        assert!(recheck_due(Some((3, 10)), 3, false, 11));
        assert!(!recheck_due(Some((2, 10)), 3, false, 10));
        assert!(!recheck_due(None, 3, false, 10));
    }

    /// 检查时刻的各条件按设置生效。
    #[test]
    fn pre_check_conditions() {
        let mut s = HoverFocusSettings {
            enabled: true,
            require_multiple_displays: true,
            ..Default::default()
        };
        let m = Moment {
            displays: 2,
            ..Default::default()
        };
        assert_eq!(
            pre_check(&s, &Moment { displays: 1, ..m }),
            Err(Skip::SingleDisplay)
        );
        assert_eq!(pre_check(&s, &m), Ok(()));
        let ctrl = Mods {
            ctrl: true,
            ..Default::default()
        };
        assert_eq!(
            pre_check(&s, &Moment { held: ctrl, ..m }),
            Err(Skip::Paused)
        );
        s.pause_key = PauseKey::Off;
        assert_eq!(pre_check(&s, &Moment { held: ctrl, ..m }), Ok(()));
        s.pause_key = PauseKey::Alt;
        let alt = Mods {
            alt: true,
            ..Default::default()
        };
        assert_eq!(pre_check(&s, &Moment { held: alt, ..m }), Err(Skip::Paused));
        assert_eq!(
            pre_check(
                &s,
                &Moment {
                    button_held: true,
                    ..m
                }
            ),
            Err(Skip::Button)
        );
        assert_eq!(
            pre_check(
                &s,
                &Moment {
                    switcher_open: true,
                    ..m
                }
            ),
            Err(Skip::Switcher)
        );
        assert_eq!(
            pre_check(
                &s,
                &Moment {
                    drag_engaged: true,
                    ..m
                }
            ),
            Err(Skip::Drag)
        );
        assert_eq!(
            pre_check(
                &s,
                &Moment {
                    menu_open: true,
                    ..m
                }
            ),
            Err(Skip::Menu)
        );
        assert_eq!(
            pre_check(
                &s,
                &Moment {
                    by_activation: true,
                    ..m
                }
            ),
            Err(Skip::Activation)
        );
    }

    /// 光标下窗口的各条件：不是窗口、忽略、已是焦点、同一显示器、会压住焦点窗口。
    #[test]
    fn spot_check_conditions() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        let mut s = HoverFocusSettings {
            enabled: true,
            ignored_apps: vec!["com.a".into()],
            ..Default::default()
        };
        let spot = Spot {
            app: "com.b".into(),
            frame: r(0, 0, 500, 500),
            is_focused: false,
            focused_frame: Some(r(400, 0, 300, 300)),
            cursor_display: Some(1),
            focused_display: Some(1),
        };
        assert_eq!(spot_check(&s, None), Err(Skip::NotWindow));
        assert_eq!(
            spot_check(
                &s,
                Some(&Spot {
                    app: "COM.A".into(),
                    ..spot.clone()
                })
            ),
            Err(Skip::Ignored)
        );
        assert_eq!(
            spot_check(
                &s,
                Some(&Spot {
                    is_focused: true,
                    ..spot.clone()
                })
            ),
            Err(Skip::Focused)
        );
        assert_eq!(spot_check(&s, Some(&spot)), Ok(()));
        s.require_display_change = true;
        assert_eq!(spot_check(&s, Some(&spot)), Err(Skip::SameDisplay));
        assert_eq!(
            spot_check(
                &s,
                Some(&Spot {
                    focused_display: Some(0),
                    ..spot.clone()
                })
            ),
            Ok(())
        );
        assert_eq!(
            spot_check(
                &s,
                Some(&Spot {
                    focused_frame: None,
                    focused_display: None,
                    ..spot.clone()
                })
            ),
            Ok(())
        );
        s.require_display_change = false;
        assert_eq!(
            spot_check(
                &s,
                Some(&Spot {
                    focused_frame: Some(r(10, 10, 100, 100)),
                    ..spot.clone()
                })
            ),
            Err(Skip::Covers)
        );
    }

    /// 点所在的显示器；切换桌面是否由切换应用引起。
    #[test]
    fn display_at_and_activation() {
        let d = |x| Display {
            id: x as u64,
            frame: Rect {
                x,
                y: 0,
                w: 100,
                h: 100,
            },
            work: Rect {
                x,
                y: 0,
                w: 100,
                h: 100,
            },
            scale: 1.0,
        };
        let ds = [d(0), d(100)];
        assert_eq!(display_at(&ds, 150, 10), Some(1));
        assert_eq!(display_at(&ds, 250, 10), None);
        assert!(space_by_activation(1000, true, false, None));
        assert!(space_by_activation(1000, false, true, None));
        assert!(space_by_activation(1000, false, false, Some(700)));
        assert!(!space_by_activation(1000, false, false, Some(400)));
        assert!(!space_by_activation(1000, false, false, None));
    }
}
