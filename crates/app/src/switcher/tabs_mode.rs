//! 浏览器标签模式（`SwitcherController` 的一部分）：读取中不显示浮层，结果在截止前到达就进入标签列表，
//! 否则回退为每窗一行、只切换窗口的列表。读取中松开修饰键或按 Enter 会封存本会话的结局，结果到达后直接执行。

use std::cmp::Reverse;
use std::sync::Arc;

use tabtile_core::config::Config;
use tabtile_core::geometry::Display;
use tabtile_core::i18n::{self, Label, Lang};
use tabtile_core::switcher::{
    ActionKey, AppId, Browser, ConfirmKind, Input, Item, ItemId, NavKey, Output, OverlayModel,
    PanelLayout, QUIT_CONFIRM_MS, Session, Snapshot, Style, TabClose, TabOutput, TabRead,
    TabSession, TabStrip, TabsChrome, WindowRecord, tabs_browser, tabs_layout, tabs_overlay_model,
};
use tabtile_platform::{Bitmap, TabClosedData, TabsReadData, WindowKey};

use super::{
    Active, SwitcherController, SwitcherOps, SwitcherUi, TAB_READ_MS, TIMER_NOTICE,
    TIMER_QUIT_PROMPT, TIMER_SHOW, TIMER_TAB_BUSY, TIMER_TABS, log_items, pids,
};

/// 回退与“部分标签页不可用”提示从首次真正显示起保留的时长（毫秒）。
const NOTICE_MS: u32 = 2600;
/// 关闭失败与“这一行不能在这里关闭”提示保留的时长（毫秒）。
const CLOSE_NOTICE_MS: u32 = 3000;
/// 发出关闭后这么久仍无结果才显示“正在关闭标签页…”（毫秒）。
const BUSY_MS: u32 = 180;

/// 底部临时提示：`ms` 为从首次真正显示起保留的时长，`due` 为截止时刻（首次显示时填）。
#[derive(Clone, Copy, Debug)]
pub(super) struct Notice {
    pub(super) label: Label,
    pub(super) ms: u32,
    pub(super) due: Option<u64>,
}

impl Notice {
    /// 尚未显示、保留 `ms` 毫秒的提示。
    pub(super) fn new(label: Label, ms: u32) -> Notice {
        Notice {
            label,
            ms,
            due: None,
        }
    }
}

/// 一帧重画的性质，决定是否推进 W 与导航键的按键时刻下限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Frame {
    /// 纯重画（补图标、提示到期、“正在关闭”、撤销确认、显示器移动）：下限不变。
    Plain,
    /// 操作对象或确认阶段首次可见（选中项改变、滚回可见、确认提示出现）：推进 W 的下限。
    Target,
    /// 关闭结果帧（关掉、已变化、没关掉）：同时推进 W 与 Enter、导航键的下限。
    Result,
}

/// `on_open` 已算好的会话上下文，交给标签模式。
pub(super) struct Opened {
    pub(super) lang: Lang,
    pub(super) set: usize,
    pub(super) reverse: bool,
    pub(super) keep_open: bool,
    pub(super) show_hints: bool,
    pub(super) at_ms: u64,
    pub(super) delay: u32,
    pub(super) id: u64,
    pub(super) display: Display,
    pub(super) display_index: usize,
}

/// 标签模式的会话：公共上下文、捕获是否已结束与当前阶段。
pub(super) struct TabsActive {
    ctx: Ctx,
    /// 封存时已结束平台侧捕获：结束会话时不再调用 `end_session`。
    capture_ended: bool,
    phase: Phase,
}

/// 标签模式会话的公共上下文：打开时冻结，浮层所在显示器随变化通知更新。
struct Ctx {
    lang: Lang,
    set: usize,
    display: Display,
    display_index: usize,
    show_hints: bool,
    at_ms: u64,
    delay: u32,
    id: u64,
    /// 浏览器的应用标识（取图标；回退列表按它作前台应用重建）。
    app: AppId,
}

enum Phase {
    Reading(Reading),
    Tabs(TabList),
}

/// 读取中：等待平台的标签读取结果，不显示浮层。
struct Reading {
    browser: Browser,
    /// 打开时的焦点窗口：决定分段、段名与初选。
    focused: Option<WindowKey>,
    /// 最近的前台窗口（初值同 `focused`），进入标签列表时交给会话。
    focus: Option<WindowKey>,
    reverse: bool,
    keep_open: bool,
    /// 读不到标签时回退的窗口列表（打开时建，窗口变化时重建；允许为空）。
    fallback: Vec<Item>,
    /// 读取中按下的导航键与再次触发，结果到达后依次重放。
    navs: Vec<Input>,
    /// 松开或 Enter 封存了本会话的结局：之后一切输入都忽略，结果到达后直接执行。
    sealed: Option<Seal>,
    /// 截止时刻：`now ≥ deadline` 时结果作废，按超时回退。
    deadline: u64,
}

/// 封存读取中会话的输入。
#[derive(Clone, Copy, Debug)]
enum Seal {
    Release,
    Enter,
}

/// 标签列表。
struct TabList {
    browser: Browser,
    tabs: TabSession,
    shown: bool,
    first_row: usize,
    /// 用户用滚轮把选中项滚出了视口：排布暂不跟随选中项，改选后清除。
    scrolled_off: bool,
    /// W 的按键时刻下限：操作对象或确认阶段首次可见那一帧的可见时刻。
    w_floor: u64,
    /// Enter 与导航键的按键时刻下限：最近一个关闭结果帧的可见时刻。
    result_floor: u64,
    /// 关闭进行中、尚未显示“正在关闭”时，它该出现的时刻。
    busy_at: Option<u64>,
    /// 底部显示“正在关闭标签页…”。
    busy: bool,
    /// 底部临时提示（“已变化”不在这里，由会话是否要求重选推出）。
    notice: Option<Notice>,
    /// 面板上沿（逻辑单位）：首次显示时算出，之后不动，显示器变化时清空重算。
    top: Option<f64>,
}

impl TabsActive {
    /// 标签列表是否已显示。
    pub(super) fn shown(&self) -> bool {
        matches!(&self.phase, Phase::Tabs(l) if l.shown)
    }

    /// 封存时是否已结束平台侧捕获。
    pub(super) fn capture_ended(&self) -> bool {
        self.capture_ended
    }
}

impl Seal {
    /// 结果到达后送给会话的封存输入。
    fn input(self) -> Input {
        match self {
            Seal::Release => Input::HoldReleased,
            Seal::Enter => Input::Key {
                key: NavKey::Enter,
                repeat: false,
                now_ms: 0,
            },
        }
    }
}

/// 本次打开是否改列标签页：该套设置下前台是受支持的浏览器（`tabs_browser`，例外取全部例外应用，不论隐藏与拦截设置），
/// 且原始快照里有它的窗口（不经屏幕、桌面、最小化过滤）。返回浏览器与它的应用标识。
pub(super) fn tabs_target(cfg: &Config, set: usize, snap: &Snapshot) -> Option<(Browser, AppId)> {
    let set_cfg = cfg.switcher.sets.get(set)?;
    let exceptions: Vec<String> = cfg.exceptions.iter().map(|e| e.app.clone()).collect();
    let app = snap.frontmost_app.as_ref()?;
    let browser = tabs_browser(set_cfg, Some(app), &exceptions)?;
    snap.windows
        .iter()
        .any(|w| w.app == *app)
        .then(|| (browser, app.clone()))
}

/// 首次真正显示时给尚未计时的底部提示定截止（可见时刻 `visible` 加它的保留时长），并登记到期通知。
pub(super) fn start_notice(notice: &mut Option<Notice>, visible: u64, ui: &mut impl SwitcherUi) {
    if let Some(n) = notice
        && n.due.is_none()
    {
        n.due = Some(visible + u64::from(n.ms));
        ui.after(n.ms, TIMER_NOTICE);
    }
}

/// 全局序号 `g` 所在的窗口与段内序号（从 0 起），只用于日志。
fn locate(t: &TabSession, g: usize) -> (WindowKey, usize) {
    let mut rest = g;
    t.windows()
        .iter()
        .find_map(|w| {
            if rest < w.tabs.len() {
                Some((w.key, rest))
            } else {
                rest -= w.tabs.len();
                None
            }
        })
        .unwrap_or_default()
}

/// 本帧的标签列表内容（排布前；排布与绘制共用）。要求重选时底部为“标签页已变化”，重选后随之消失。
fn list_model(c: &Ctx, l: &TabList) -> OverlayModel {
    let notice = if l.tabs.needs_reselect() {
        Some(i18n::TABS_CHANGED)
    } else {
        l.notice.map(|n| n.label)
    };
    let chrome = TabsChrome {
        app: &c.app,
        browser: l.browser,
        show_hints: c.show_hints,
        busy: l.busy,
        notice,
        top: l.top,
    };
    tabs_overlay_model(&l.tabs, &chrome, &c.display, c.lang)
}

/// 按本帧内容排布标签列表：首个可见行先加 `scroll` 行再截到有效范围；`follow` 且选中项未被滚开时做最小滚动让它可见。
/// 写回首个可见行，返回内容与排布。
fn arrange_tabs(
    c: &Ctx,
    l: &mut TabList,
    scroll: i32,
    follow: bool,
) -> (OverlayModel, PanelLayout) {
    let m = list_model(c, l);
    let want = l.first_row.saturating_add_signed(scroll as isize);
    let follow = (follow && !l.scrolled_off).then(|| l.tabs.selected());
    let layout = tabs_layout(&m, want, follow);
    if layout.first_row != l.first_row {
        l.first_row = layout.first_row;
        log::info!(
            "switcher: viewport session={} first_row={}",
            c.id,
            l.first_row
        );
    }
    (m, layout)
}

/// 执行标签会话确认后的输出（会话已结束）：切到标签或窗口，其余输出无动作。`at` 为选中行的窗口与段内序号，只用于日志。
fn run_tab_output(
    o: TabOutput,
    id: u64,
    browser: Browser,
    at: (WindowKey, usize),
    ops: &impl SwitcherOps,
) {
    match o {
        TabOutput::Switch { tab, select } => {
            log::info!("switcher: tab switch {}:{} select={select}", at.0, at.1);
            ops.switch_tab(id, browser, tab, select);
        }
        TabOutput::Window(key) => {
            log::info!("switcher: tab window {key}");
            if let Err(e) = ops.activate(&ItemId::Window(key)) {
                log::warn!("switcher: 切换到窗口 {key} 失败：{e}");
            }
        }
        _ => {}
    }
}

impl SwitcherController {
    /// 进入读取中：按焦点优先、再按最近使用排好该浏览器的全部窗口，请求读取标签并登记截止定时器；
    /// 同时建好回退列表、补取浏览器图标、结束已开始的缩略图预览、开始跟踪窗口变化。不显示浮层。
    pub(super) fn open_tabs(
        &mut self,
        cfg: &Config,
        o: Opened,
        (browser, app): (Browser, AppId),
        snap: &Snapshot,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let fallback = self.build(cfg, o.set, snap, Some(&app), o.display_index);
        let focused = snap.focused_window;
        let mut windows: Vec<&WindowRecord> =
            snap.windows.iter().filter(|w| w.app == app).collect();
        // 焦点窗口在前，其余按最近使用从新到旧；相同时保持快照顺序（排序稳定）。
        windows.sort_by_key(|w| {
            (
                Some(w.key) != focused,
                Reverse(self.recency.window_used(w.key)),
            )
        });
        if !self.icons.contains_key(&app)
            && !self.pending.contains(&app)
            && let Some(w) = windows.first()
        {
            self.pending.insert(app.clone());
            ops.request_icons(vec![(app.clone(), w.icon_path.clone())]);
        }
        let keys: Vec<WindowKey> = windows.iter().map(|w| w.key).collect();
        if let Some(s) = self.previews.take() {
            ui.end_previews(s);
        }
        ui.track_changes(&pids(snap));
        log::info!(
            "switcher: tabs read request session={} windows={}",
            o.id,
            keys.len()
        );
        ops.request_tabs(o.id, browser, keys);
        ui.after(TAB_READ_MS, TIMER_TABS);
        self.tabs = Some(TabsActive {
            ctx: Ctx {
                lang: o.lang,
                set: o.set,
                display: o.display,
                display_index: o.display_index,
                show_hints: o.show_hints,
                at_ms: o.at_ms,
                delay: o.delay,
                id: o.id,
                app,
            },
            capture_ended: false,
            phase: Phase::Reading(Reading {
                browser,
                focused,
                focus: focused,
                reverse: o.reverse,
                keep_open: o.keep_open,
                fallback,
                navs: Vec::new(),
                sealed: None,
                deadline: o.at_ms + u64::from(TAB_READ_MS),
            }),
        });
    }

    /// 标签模式进行中又触发切换器。已封存时结束旧会话（捕获已结束，不再通知平台）并返回 true，由调用方照常打开；
    /// 未封存时同一套作为再次触发交给会话，其他套结束会话，都返回 false。
    pub(super) fn reopen_tabs(
        &mut self,
        set: usize,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) -> bool {
        let Some(t) = self.tabs.as_ref() else {
            return true;
        };
        if t.capture_ended {
            log::info!("switcher: 已封存的会话 {} 被新触发替换", t.ctx.id);
            self.end(ui);
            return true;
        }
        if t.ctx.set == set {
            self.tabs_input(Input::Reopen, ops, ui);
        } else {
            log::info!(
                "switcher: 第 {} 套会话进行中又触发第 {set} 套，结束会话",
                t.ctx.set
            );
            self.end(ui);
        }
        false
    }

    /// 标签模式下的会话输入。读取中：导航键与再次触发留待重放，Esc 结束，操作键丢弃，Enter 或松开（非保持打开）
    /// 封存并立即结束捕获，封存后一切输入忽略。标签列表：按按键时刻下限过滤 W、Enter 与导航键后交给标签会话。
    pub(super) fn tabs_input(
        &mut self,
        input: Input,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let Some(t) = self.tabs.as_mut() else {
            return;
        };
        match &mut t.phase {
            Phase::Reading(r) => {
                if r.sealed.is_some() {
                    return;
                }
                let seal = match input {
                    Input::Key {
                        key: NavKey::Escape,
                        ..
                    } => {
                        log::info!("switcher: tabs read cancelled session={}", t.ctx.id);
                        self.end(ui);
                        return;
                    }
                    Input::Key {
                        key: NavKey::Enter, ..
                    } => Seal::Enter,
                    Input::HoldReleased if !r.keep_open => Seal::Release,
                    Input::Key {
                        key: NavKey::Action(_),
                        ..
                    }
                    | Input::HoldReleased => return,
                    Input::Key { .. } | Input::Reopen => {
                        r.navs.push(input);
                        return;
                    }
                    _ => return,
                };
                r.sealed = Some(seal);
                t.capture_ended = true;
                log::info!("switcher: tabs sealed session={} by={seal:?}", t.ctx.id);
                ui.end_session();
            }
            Phase::Tabs(l) => {
                let mut at = 0;
                if let Input::Key { key, now_ms, .. } = &input {
                    at = *now_ms;
                    match key {
                        // W 只认显示之后、且不早于操作对象或确认阶段首次可见那一帧按下的；
                        // 选中项不在当前视口里时这一次只把它滚回可见。
                        NavKey::Action(ActionKey::Close) => {
                            if !l.shown || at < l.w_floor {
                                return;
                            }
                            let view = tabs_layout(&list_model(&t.ctx, l), l.first_row, None);
                            if view
                                .items
                                .get(l.tabs.selected())
                                .is_none_or(Option::is_none)
                            {
                                l.scrolled_off = false;
                                self.show_tabs(ui, Frame::Target);
                                return;
                            }
                        }
                        NavKey::Escape | NavKey::Action(_) => {}
                        // 关闭结果帧之前按下的 Enter 与导航键不交给会话（关闭中不缓存按键）。
                        _ if at < l.result_floor => return,
                        _ => {}
                    }
                }
                let before = (l.tabs.selected(), l.tabs.confirm_deadline());
                let outputs = l.tabs.input(input);
                self.apply_tabs(outputs, before, at, ops, ui);
            }
        }
    }

    /// 执行标签会话的输出：切换或关闭浮层时结束会话；发出关闭时登记“正在关闭”，拒绝关闭时提示。会话仍在时
    /// 按输入前的选中项与确认截止 `before` 判断改选（恢复跟随）与新登记的确认（登记到期通知），需要时重画。
    /// `now` 为这次输入的按键时刻。
    fn apply_tabs(
        &mut self,
        outputs: Vec<TabOutput>,
        before: (usize, Option<u64>),
        now: u64,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let Some(TabsActive {
            ctx,
            phase: Phase::Tabs(l),
            ..
        }) = self.tabs.as_mut()
        else {
            return;
        };
        let (id, browser) = (ctx.id, l.browser);
        let at = locate(&l.tabs, l.tabs.selected());
        let mut redraw = false;
        for o in outputs {
            match o {
                TabOutput::Redraw => redraw = true,
                TabOutput::Switch { .. } | TabOutput::Window(_) => {
                    self.end(ui);
                    run_tab_output(o, id, browser, at, ops);
                    return;
                }
                TabOutput::Close => {
                    self.end(ui);
                    return;
                }
                TabOutput::CloseTab(target) => {
                    log::info!("switcher: tab close {}:{}", at.0, at.1);
                    ops.close_tab(id, browser, target);
                    l.busy_at = Some(now + u64::from(BUSY_MS));
                    ui.after(BUSY_MS, TIMER_TAB_BUSY);
                }
                TabOutput::CloseRefused => {
                    log::info!("switcher: tab close refused {}:{}", at.0, at.1);
                    l.notice = Some(Notice::new(i18n::TAB_CLOSE_UNAVAILABLE, CLOSE_NOTICE_MS));
                    redraw = true;
                }
            }
        }
        let selected = l.tabs.selected();
        let moved = selected != before.0;
        if moved {
            l.scrolled_off = false;
            let (w, i) = locate(&l.tabs, selected);
            log::info!("switcher: tab selected {w}:{i}");
        }
        let confirm = l.tabs.confirm_deadline();
        let confirmed = confirm.is_some() && confirm != before.1;
        if confirmed {
            ui.after((QUIT_CONFIRM_MS + 10) as u32, TIMER_QUIT_PROMPT);
            let kind = match l.tabs.confirm() {
                Some(ConfirmKind::Active) => "active",
                Some(ConfirmKind::WindowLast) => "window",
                Some(ConfirmKind::Final) | None => "final",
            };
            log::info!("switcher: tab confirm {}:{} kind={kind}", at.0, at.1);
        }
        if redraw && l.shown {
            let frame = if moved || confirmed {
                Frame::Target
            } else {
                Frame::Plain
            };
            self.show_tabs(ui, frame);
        }
    }

    /// 标签模式下的定时器：读取截止（早到按剩余时间重登记）；标签列表的延迟显示、底部提示到期、“正在关闭”出现
    /// 与关闭确认到期。其余忽略。
    pub(super) fn tabs_timer(
        &mut self,
        token: u32,
        now_ms: u64,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let Some(t) = self.tabs.as_mut() else {
            return;
        };
        match (&mut t.phase, token) {
            (Phase::Reading(r), TIMER_TABS) => {
                if now_ms < r.deadline {
                    ui.after((r.deadline - now_ms) as u32, TIMER_TABS);
                } else {
                    self.tabs_timeout(now_ms, ops, ui);
                }
            }
            (Phase::Tabs(l), TIMER_SHOW) if !l.shown => {
                let due = t.ctx.at_ms + u64::from(t.ctx.delay);
                if now_ms >= due {
                    self.show_tabs(ui, Frame::Target);
                } else {
                    ui.after((due - now_ms) as u32, TIMER_SHOW);
                }
            }
            (Phase::Tabs(l), TIMER_NOTICE) => {
                let Some(Notice { due: Some(due), .. }) = l.notice else {
                    return;
                };
                if now_ms < due {
                    ui.after((due - now_ms) as u32, TIMER_NOTICE);
                    return;
                }
                l.notice = None;
                if l.shown {
                    self.show_tabs(ui, Frame::Plain);
                }
            }
            // 只认仍在进行的关闭：上一次关闭留下的通知早到时按本次的剩余时间重登记。
            (Phase::Tabs(l), TIMER_TAB_BUSY) => {
                let Some(due) = l.busy_at.filter(|_| l.tabs.closing().is_some()) else {
                    return;
                };
                if now_ms < due {
                    ui.after((due - now_ms) as u32, TIMER_TAB_BUSY);
                    return;
                }
                l.busy = true;
                l.busy_at = None;
                if l.shown {
                    self.show_tabs(ui, Frame::Plain);
                }
            }
            (Phase::Tabs(l), TIMER_QUIT_PROMPT) => {
                let before = (l.tabs.selected(), l.tabs.confirm_deadline());
                let outputs = l.tabs.input(Input::Tick { now_ms });
                // 早到（上一会话残留）时确认仍在：按剩余时间重新登记。
                if let Some(d) = l.tabs.confirm_deadline() {
                    ui.after((d.saturating_sub(now_ms) + 10) as u32, TIMER_QUIT_PROMPT);
                }
                self.apply_tabs(outputs, before, now_ms, ops, ui);
            }
            _ => {}
        }
    }

    /// 读取超时（含截止后才到的结果）：已封存时按回退列表直接执行，否则回退为窗口列表。
    fn tabs_timeout(&mut self, now_ms: u64, ops: &impl SwitcherOps, ui: &mut impl SwitcherUi) {
        let sealed = matches!(
            &self.tabs,
            Some(TabsActive { phase: Phase::Reading(r), .. }) if r.sealed.is_some()
        );
        if sealed {
            self.run_sealed(None, ops, ui);
        } else {
            self.tabs_fallback("timeout", now_ms, ops, ui);
        }
    }

    /// 标签读取结果。只认读取中的本会话（会话号不符或已不在读取中时忽略）；截止时刻及之后到达的结果作废、按超时处理。
    /// 窗口不在的静默丢弃，读不了的记为部分不可用；有标签就进入标签列表（已封存时直接执行），否则回退。
    pub fn on_tabs_read(
        &mut self,
        _cfg: &Config,
        data: TabsReadData,
        now_ms: u64,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let Some(TabsActive {
            ctx,
            phase: Phase::Reading(r),
            ..
        }) = self.tabs.as_mut().filter(|t| t.ctx.id == data.token)
        else {
            return;
        };
        if now_ms >= r.deadline {
            log::info!("switcher: tabs read session={} 晚于截止，作废", ctx.id);
            self.tabs_timeout(now_ms, ops, ui);
            return;
        }
        ui.cancel(TIMER_TABS);
        let windows = data.reads.len();
        let incomplete = data
            .reads
            .iter()
            .any(|(_, read)| matches!(read, TabRead::Unreadable));
        let strips: Vec<TabStrip> = data
            .reads
            .into_iter()
            .filter_map(|(k, read)| TabStrip::from_read(k, read))
            .collect();
        let tabs: usize = strips.iter().map(|s| s.tabs.len()).sum();
        log::info!(
            "switcher: tabs read session={} windows={windows} tabs={tabs} incomplete={incomplete}",
            ctx.id
        );
        let session = TabSession::open(strips, r.focused, r.reverse, r.keep_open).map(|mut s| {
            s.set_focus(r.focus);
            s
        });
        if r.sealed.is_some() {
            self.run_sealed(session, ops, ui);
            return;
        }
        match session {
            Some(s) => self.enter_tabs(s, incomplete, now_ms, ui),
            None => self.tabs_fallback("empty", now_ms, ops, ui),
        }
    }

    /// 已封存的读取有了结局：在标签会话（`tabs`）或回退列表（单列）上重放导航，再送封存输入，结束会话后执行
    /// 切换。不显示浮层，也不再结束捕获。
    fn run_sealed(
        &mut self,
        tabs: Option<TabSession>,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let Some(TabsActive {
            ctx,
            phase: Phase::Reading(r),
            ..
        }) = self.tabs.as_mut()
        else {
            return;
        };
        let Some(seal) = r.sealed else {
            return;
        };
        let (id, browser) = (ctx.id, r.browser);
        let navs = std::mem::take(&mut r.navs);
        match tabs {
            Some(mut s) => {
                for n in navs {
                    s.input(n);
                }
                let at = locate(&s, s.selected());
                let outputs = s.input(seal.input());
                self.end(ui);
                for o in outputs {
                    run_tab_output(o, id, browser, at, ops);
                }
            }
            None => {
                let fallback = std::mem::take(&mut r.fallback);
                let picked =
                    Session::open(fallback, r.reverse, r.keep_open, 1).and_then(|mut s| {
                        for n in navs {
                            s.input(n);
                        }
                        s.input(seal.input()).into_iter().find_map(|o| match o {
                            Output::SwitchTo(item) => Some(item),
                            _ => None,
                        })
                    });
                self.end(ui);
                if let Some(item) = picked {
                    log::info!("switcher: switch to {item:?}");
                    if let Err(e) = ops.activate(&item) {
                        log::warn!("switcher: 切换到 {item:?} 失败：{e}");
                    }
                }
            }
        }
    }

    /// 未封存时进入标签列表：重放读取中的导航，按触发时刻加显示延迟立即显示或登记剩余时间。
    fn enter_tabs(
        &mut self,
        mut s: TabSession,
        incomplete: bool,
        now_ms: u64,
        ui: &mut impl SwitcherUi,
    ) {
        let Some(t) = self.tabs.as_mut() else {
            return;
        };
        let Phase::Reading(r) = &mut t.phase else {
            return;
        };
        for n in std::mem::take(&mut r.navs) {
            s.input(n);
        }
        let browser = r.browser;
        let (w, i) = locate(&s, s.selected());
        log::info!(
            "switcher: tabs mode session={} windows={} tabs={} selected={w}:{i}",
            t.ctx.id,
            s.windows().len(),
            s.tab_count()
        );
        t.phase = Phase::Tabs(TabList {
            browser,
            tabs: s,
            shown: false,
            first_row: 0,
            scrolled_off: false,
            w_floor: 0,
            result_floor: 0,
            busy_at: None,
            busy: false,
            notice: incomplete.then(|| Notice::new(i18n::TABS_PARTIAL, NOTICE_MS)),
            top: None,
        });
        let due = t.ctx.at_ms + u64::from(t.ctx.delay);
        if now_ms >= due {
            self.show_tabs(ui, Frame::Target);
        } else {
            ui.after((due - now_ms) as u32, TIMER_SHOW);
        }
    }

    /// 未封存时回退为窗口列表：单列建会话再重放导航，停用操作键，样式改为标题列表并带回退提示，转成普通会话后
    /// 按触发时刻加显示延迟显示。回退列表为空时结束会话。
    fn tabs_fallback(
        &mut self,
        reason: &str,
        now_ms: u64,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let Some(TabsActive {
            ctx,
            phase: Phase::Reading(r),
            ..
        }) = self.tabs.take_if(|t| matches!(t.phase, Phase::Reading(_)))
        else {
            return;
        };
        ui.cancel(TIMER_TABS);
        log::info!(
            "switcher: tabs fallback session={} reason={reason} windows={}",
            ctx.id,
            r.fallback.len()
        );
        let Some(mut session) = Session::open(r.fallback, r.reverse, r.keep_open, 1) else {
            self.end(ui);
            return;
        };
        for n in r.navs {
            session.input(n);
        }
        session.disable_actions();
        log_items(&session);
        let mut a = Active {
            lang: ctx.lang,
            set: ctx.set,
            session,
            frontmost: Some(ctx.app),
            display: ctx.display,
            display_index: ctx.display_index,
            show_hints: ctx.show_hints,
            style: Style::List,
            at_ms: ctx.at_ms,
            delay: ctx.delay,
            shown: false,
            id: ctx.id,
            first_row: 0,
            capture: false,
            fallback: true,
            notice: Some(Notice::new(i18n::TABS_UNAVAILABLE, NOTICE_MS)),
        };
        Self::arrange(&mut a, 0, true);
        let due = a.at_ms + u64::from(a.delay);
        self.active = Some(a);
        if now_ms >= due {
            self.show(ui);
        } else {
            ui.after((due - now_ms) as u32, TIMER_SHOW);
        }
        self.request_missing_icons(ops);
    }

    /// 标签模式下窗口有变化（封存后不再收到）。按显示器 id 重新定位浮层所在屏，已断开时结束会话；读取中再重建回退列表，
    /// 标签列表只在显示器位置或尺寸变化时重新居中并重画。
    pub(super) fn tabs_windows_changed(
        &mut self,
        cfg: &Config,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let Some(t) = self.tabs.as_ref() else {
            return;
        };
        let reading = match &t.phase {
            Phase::Reading(r) if r.sealed.is_some() => return,
            Phase::Reading(_) => true,
            Phase::Tabs(_) => false,
        };
        let (display_id, set, app) = (t.ctx.display.id, t.ctx.set, t.ctx.app.clone());
        let displays = ops.displays();
        let Some(index) = displays.iter().position(|d| d.id == display_id) else {
            log::info!("switcher: 浮层所在的显示器已断开，结束会话");
            self.end(ui);
            return;
        };
        let fallback = if reading {
            let snap = ops.snapshot();
            self.recency.observe(&snap);
            self.remember(&snap);
            ui.track_changes(&pids(&snap));
            Some(self.build(cfg, set, &snap, Some(&app), index))
        } else {
            None
        };
        let Some(t) = self.tabs.as_mut() else {
            return;
        };
        let display = displays[index].clone();
        let moved = t.ctx.display != display;
        t.ctx.display = display;
        t.ctx.display_index = index;
        match &mut t.phase {
            Phase::Reading(r) => {
                if let Some(f) = fallback {
                    r.fallback = f;
                }
            }
            Phase::Tabs(l) => {
                if moved {
                    l.top = None;
                    if l.shown {
                        self.show_tabs(ui, Frame::Plain);
                    }
                }
            }
        }
    }

    /// 标签模式是否用到应用 `app` 的图标。
    pub(super) fn tabs_use_icon(&self, app: &str) -> bool {
        self.tabs.as_ref().is_some_and(|t| t.ctx.app == app)
    }

    /// 标签列表是否已显示。
    pub(super) fn tabs_shown(&self) -> bool {
        self.tabs.as_ref().is_some_and(TabsActive::shown)
    }

    /// 浮层滚轮 `rows` 行：撤销确认，滚动标签列表的视口并按选中项是否还在视口里更新跟随；视口变了或撤销了确认、
    /// 且已显示时重画（选中项滚回可见的那一帧推进 W 的下限）。
    pub(super) fn tabs_scroll(&mut self, rows: i32, ui: &mut impl SwitcherUi) {
        let Some(TabsActive {
            ctx,
            phase: Phase::Tabs(l),
            ..
        }) = self.tabs.as_mut()
        else {
            return;
        };
        let cancelled = l.tabs.cancel_confirm();
        let (before, was_off) = (l.first_row, l.scrolled_off);
        let (_, layout) = arrange_tabs(ctx, l, rows, false);
        l.scrolled_off = layout
            .items
            .get(l.tabs.selected())
            .is_none_or(Option::is_none);
        if l.shown && (l.first_row != before || cancelled) {
            let frame = if was_off && !l.scrolled_off {
                Frame::Target
            } else {
                Frame::Plain
            };
            self.show_tabs(ui, frame);
        }
    }

    /// 焦点窗口变化：读取中（含已封存）只记下最近的前台窗口；标签列表下交给会话并撤销确认，撤销了就重画。
    pub(super) fn tabs_focus(&mut self, key: Option<WindowKey>, ui: &mut impl SwitcherUi) {
        let Some(t) = self.tabs.as_mut() else {
            return;
        };
        match &mut t.phase {
            Phase::Reading(r) => r.focus = key,
            Phase::Tabs(l) => {
                l.tabs.set_focus(key);
                if l.tabs.cancel_confirm() && l.shown {
                    self.show_tabs(ui, Frame::Plain);
                }
            }
        }
    }

    /// 显示或重画标签列表：先带上本帧的底部行再排布（跟随选中项），首次显示时定下面板上沿并写首帧日志；
    /// 给尚未计时的底部提示起算截止，按 `frame` 的性质（首帧总算操作对象可见）推进按键时刻下限。
    pub(super) fn show_tabs(&mut self, ui: &mut impl SwitcherUi, frame: Frame) {
        let SwitcherController { tabs, icons, .. } = self;
        let Some(TabsActive {
            ctx,
            phase: Phase::Tabs(l),
            ..
        }) = tabs.as_mut()
        else {
            return;
        };
        let (mut model, layout) = arrange_tabs(ctx, l, 0, true);
        // 上沿按逻辑单位居中（Windows 的显示器坐标是物理像素）。
        let top = *l.top.get_or_insert_with(|| {
            ((f64::from(model.screen.h) / model.scale - layout.height) / 2.0).floor()
        });
        model.top = Some(top);
        let rows = layout.rows.len();
        let first = layout.items.iter().position(Option::is_some).unwrap_or(0);
        let last = layout.items.iter().rposition(Option::is_some).unwrap_or(0);
        model.layout = Some(layout);
        let tile_icons: Vec<Option<Arc<Bitmap>>> = model
            .tiles
            .iter()
            .map(|t| icons.get(&t.app).cloned())
            .collect();
        let submit = tabtile_platform::now_ms();
        let Some(visible) = ui.show_overlay(&model, &tile_icons) else {
            log::error!("switcher: 浮层显示失败，结束会话");
            self.end(ui);
            return;
        };
        start_notice(&mut l.notice, visible, ui);
        if !l.shown || frame != Frame::Plain {
            l.w_floor = visible;
        }
        if frame == Frame::Result {
            l.result_floor = visible;
        }
        if !l.shown {
            l.shown = true;
            let base = ctx.at_ms + u64::from(ctx.delay);
            log::info!(
                "switcher: shown shown_ms={} prep_ms={} draw_ms={} session={} style=list rows={rows} visible={first}..{last}",
                visible.saturating_sub(base),
                submit.saturating_sub(base),
                visible.saturating_sub(submit),
                ctx.id
            );
        }
    }

    /// 关闭标签页的结果。只认本会话标签列表里进行中的那次关闭（否则无任何副作用）；去掉“正在关闭”，没关掉时提示
    /// 3 秒，关掉或已变化时更新列表（已变化的提示由要求重选推出）。结果帧推进全部按键时刻下限；弹出确认框或判断
    /// 不了时结束会话一次、让出输入，不激活窗口。
    pub fn on_tab_closed(
        &mut self,
        _cfg: &Config,
        data: TabClosedData,
        _now_ms: u64,
        _ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let Some(TabsActive {
            phase: Phase::Tabs(l),
            ..
        }) = self.tabs.as_mut().filter(|t| t.ctx.id == data.token)
        else {
            return;
        };
        if l.tabs.closing() != Some(data.target) {
            return;
        }
        let (w, i) = (data.target.window, data.target.index);
        let kind = match &data.result {
            TabClose::Closed(_) => "closed",
            TabClose::Changed(_) => "changed",
            TabClose::Failed => "failed",
            TabClose::Blocked => "blocked",
            TabClose::Unsure => "unsure",
        };
        log::info!("switcher: tab close result {w}:{i} {kind}");
        l.busy = false;
        l.busy_at = None;
        ui.cancel(TIMER_TAB_BUSY);
        match &data.result {
            TabClose::Failed => {
                l.notice = Some(Notice::new(i18n::TAB_CLOSE_FAILED, CLOSE_NOTICE_MS));
            }
            TabClose::Closed(_) | TabClose::Changed(_) => l.notice = None,
            TabClose::Blocked | TabClose::Unsure => {}
        }
        let before = l.tabs.selected();
        let outputs = l.tabs.closed(&data.target, data.result);
        if outputs.contains(&TabOutput::Close) {
            self.end(ui);
            return;
        }
        let selected = l.tabs.selected();
        if selected != before {
            l.scrolled_off = false;
            let (w, i) = locate(&l.tabs, selected);
            log::info!("switcher: tab selected {w}:{i}");
        }
        if outputs.contains(&TabOutput::Redraw) && l.shown {
            self.show_tabs(ui, Frame::Result);
        }
    }

    /// 平台核实已切到目标标签：没有会话时激活它所在的窗口（失败只记日志）；有会话时忽略，
    /// 不在新打开的浮层下面换前台。
    pub fn on_tab_switched(&mut self, key: WindowKey, ops: &impl SwitcherOps) {
        if self.is_active() {
            log::info!("switcher: tab switched window={key} 会话进行中，忽略");
            return;
        }
        log::info!("switcher: tab switched window={key}");
        if let Err(e) = ops.activate(&ItemId::Window(key)) {
            log::warn!("switcher: 切换到窗口 {key} 失败：{e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeSwitcherOps, FakeUi, display};
    use crate::switcher::{
        TIMER_NOTICE, TIMER_QUIT_PROMPT, TIMER_SHOW, TIMER_TAB_BUSY, TIMER_TABS,
    };
    use tabtile_core::geometry::{Display, Rect};
    use tabtile_core::i18n::{self, Label, Lang};
    use tabtile_core::switcher::{
        ActionKey, Browser, Exception, Input, NavKey, NoIntercept, OnRelease, ScreenScope,
        Snapshot, Style, TabClose, TabId, TabInfo, TabLine, TabRead, TabTarget, WindowRecord,
    };

    /// 第三套：⌘`、当前应用、默认开着“显示浏览器标签页”。
    const SET: usize = 2;

    /// 测试用浏览器的应用标识（按平台取受支持名单里的写法）。
    fn chrome() -> &'static str {
        if cfg!(windows) {
            "chrome.exe"
        } else {
            "com.google.Chrome"
        }
    }

    /// 浏览器窗口 `key`，在第 `screen` 块屏、当前桌面。
    fn win(key: u64, screen: usize) -> WindowRecord {
        WindowRecord {
            key,
            pid: 100,
            app: chrome().into(),
            app_name: "Google Chrome".into(),
            icon_path: "/chrome".into(),
            title: format!("t{key}"),
            minimized: false,
            fullscreen: false,
            app_hidden: false,
            on_current_desktop: Some(true),
            display: Some(screen),
            size: (0, 0),
        }
    }

    /// 前台为浏览器、焦点为第一个窗口的快照。
    fn snap_with(windows: Vec<WindowRecord>) -> Snapshot {
        Snapshot {
            focused_window: windows.first().map(|w| w.key),
            frontmost_app: Some(chrome().into()),
            windows,
            ..Default::default()
        }
    }

    /// 窗口 10（焦点，主屏）与 11（副屏）。
    fn chrome_snap() -> Snapshot {
        snap_with(vec![win(10, 0), win(11, 1)])
    }

    /// 两块屏（主屏 id 0、副屏 id 1000），光标在主屏。
    fn ops_with(snaps: Vec<Snapshot>) -> FakeSwitcherOps {
        let ops = FakeSwitcherOps::new(snaps);
        *ops.displays.borrow_mut() = vec![display(0, 1000), display(1000, 1000)];
        ops
    }

    fn cfg() -> Config {
        Config::default()
    }

    fn cfg_delay(delay: u32) -> Config {
        let mut c = cfg();
        c.switcher.show_delay_ms = delay;
        c
    }

    /// 第三套只列切换器所在屏、光标在没有窗口的副屏：回退列表为空。
    fn empty_fallback() -> (Config, FakeSwitcherOps) {
        let mut c = cfg();
        c.switcher.sets[SET].screens = ScreenScope::SwitcherScreen;
        let mut ops = ops_with(vec![snap_with(vec![win(10, 0), win(11, 0)])]);
        ops.cursor = Some(1);
        (c, ops)
    }

    fn open(
        c: &mut SwitcherController,
        cfg: &Config,
        at: u64,
        ops: &FakeSwitcherOps,
        ui: &mut FakeUi,
    ) {
        c.on_open((cfg, Lang::Zh), SET, false, at, ops, ui);
    }

    fn tab(id: u64, active: bool) -> TabInfo {
        TabInfo {
            id: TabId(id),
            title: format!("p{id}"),
            active: Some(active),
        }
    }

    /// 窗口 10 有标签 1（当前）、2，窗口 11 有标签 3（当前）、4。打开后初选为 10 的标签 2。
    fn reads() -> Vec<(WindowKey, TabRead)> {
        vec![
            (10, TabRead::Tabs(vec![tab(1, true), tab(2, false)])),
            (11, TabRead::Tabs(vec![tab(3, true), tab(4, false)])),
        ]
    }

    fn data(token: u64, reads: Vec<(WindowKey, TabRead)>) -> TabsReadData {
        TabsReadData { token, reads }
    }

    fn key(k: NavKey) -> Input {
        Input::Key {
            key: k,
            repeat: false,
            now_ms: 0,
        }
    }

    fn count(ui: &FakeUi, call: &str) -> usize {
        ui.calls.iter().filter(|c| *c == call).count()
    }

    fn has(ui: &FakeUi, call: &str) -> bool {
        count(ui, call) > 0
    }

    /// 打开并在 50 ms 读到 `reads()`：标签列表已显示。
    fn shown_list(cfg: &Config, ops: &FakeSwitcherOps, ui: &mut FakeUi) -> SwitcherController {
        let mut c = SwitcherController::new();
        open(&mut c, cfg, 0, ops, ui);
        c.on_tabs_read(cfg, data(1, reads()), 50, ops, ui);
        c
    }

    #[test]
    fn browser_current_set_reads_tabs_before_showing() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        assert_eq!(ops.tab_requests(), vec![(1, Browser::Chrome, vec![10, 11])]);
        assert!(has(&ui, "after(400,4)"), "{:?}", ui.calls);
        assert!(!has(&ui, "show"), "{:?}", ui.calls);
    }

    #[test]
    fn reads_even_when_filtered_list_empty() {
        let (cfg, ops) = empty_fallback();
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        assert_eq!(ops.tab_requests(), vec![(1, Browser::Chrome, vec![10, 11])]);
        assert!(c.is_active());
    }

    #[test]
    fn cold_icon_requested_on_entry() {
        let (cfg, ops) = empty_fallback();
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        assert!(
            ops.icon_requests().contains(&vec![chrome().to_owned()]),
            "{:?}",
            ops.icon_requests()
        );
    }

    #[test]
    fn non_browser_or_switch_off_or_other_scope_uses_windows() {
        // 前台不是浏览器。
        let mut other = snap_with(vec![win(10, 0), win(11, 0)]);
        for w in &mut other.windows {
            w.app = "a".into();
        }
        other.frontmost_app = Some("a".into());
        let mut off = cfg();
        off.switcher.sets[SET].browser_tabs = false;
        for (cfg, set, snap) in [
            (cfg(), SET, other),
            (off, SET, chrome_snap()),
            (cfg(), 0, chrome_snap()),
        ] {
            let ops = ops_with(vec![snap]);
            let mut ui = FakeUi::default();
            let mut c = SwitcherController::new();
            c.on_open((&cfg, Lang::Zh), set, false, 0, &ops, &mut ui);
            assert!(ops.tab_requests().is_empty(), "set={set}");
            let m = ui.shown.last().expect("窗口列表立即显示");
            assert!(m.tabs.is_none());
        }
    }

    #[test]
    fn exception_without_hide_uses_windows() {
        let mut cfg = cfg();
        cfg.exceptions = vec![Exception {
            app: chrome().into(),
            hide: false,
            no_intercept: NoIntercept::Fullscreen,
        }];
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        assert!(ops.tab_requests().is_empty());
        let m = ui.shown.last().expect("窗口列表立即显示");
        assert!(m.tabs.is_none());
        assert_ne!(m.hint, Some(i18n::TABS_HINT.text(Lang::Zh)));
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(11))"]);
    }

    #[test]
    fn display_removed_during_read_ends_once() {
        let mut ops = ops_with(vec![chrome_snap()]);
        ops.cursor = Some(1);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        assert_eq!(ops.tab_requests().len(), 1);
        *ops.displays.borrow_mut() = vec![display(0, 1000)];
        c.on_windows_changed(&cfg(), &ops, &mut ui);
        assert_eq!(count(&ui, "end"), 1);
        assert!(!c.is_active());
        c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui);
        assert!(!has(&ui, "show"), "{:?}", ui.calls);
        assert_eq!(count(&ui, "end"), 1);
    }

    #[test]
    fn tabs_arrive_show_tab_list() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let _c = shown_list(&cfg(), &ops, &mut ui);
        let m = ui.shown.last().expect("读到后显示标签列表");
        assert!(m.tabs.is_some());
        assert_eq!(m.style, Style::List);
        assert_eq!(m.selected, 1);
        assert!(has(&ui, "cancel(4)"), "{:?}", ui.calls);
    }

    #[test]
    fn stale_or_late_tabs_read_ignored() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        let before = (ui.calls.clone(), ui.shown.len());
        c.on_tabs_read(&cfg(), data(99, reads()), 50, &ops, &mut ui);
        assert_eq!((ui.calls.clone(), ui.shown.len()), before);
        c.on_timer(&cfg(), TIMER_TABS, 400, &ops, &mut ui);
        assert!(ui.shown.last().is_some_and(|m| m.tabs.is_none()));
        let before = (ui.calls.clone(), ui.shown.len());
        c.on_tabs_read(&cfg(), data(1, reads()), 450, &ops, &mut ui);
        assert_eq!((ui.calls.clone(), ui.shown.len()), before);
        assert!(ops.calls().is_empty());
    }

    #[test]
    fn read_at_deadline_falls_back() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_tabs_read(&cfg(), data(1, reads()), 399, &ops, &mut ui);
        assert!(ui.shown.last().is_some_and(|m| m.tabs.is_some()));

        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_tabs_read(&cfg(), data(1, reads()), 400, &ops, &mut ui);
        let m = ui.shown.last().expect("截止时刻到达按超时回退");
        assert!(m.tabs.is_none());
        assert_eq!(
            m.prompt.as_deref(),
            Some(i18n::TABS_UNAVAILABLE.text(Lang::Zh))
        );
    }

    #[test]
    fn timeout_falls_back_to_window_list() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_TABS, 400, &ops, &mut ui);
        let m = ui.shown.last().expect("超时显示回退列表");
        assert!(m.tabs.is_none());
        assert_eq!(m.style, Style::List);
        assert_eq!(
            m.prompt.as_deref(),
            Some(i18n::TABS_UNAVAILABLE.text(Lang::Zh))
        );
        assert_eq!(m.hint, Some(i18n::FALLBACK_HINT.text(Lang::Zh)));
        assert!(m.arrows);
    }

    #[test]
    fn early_tabs_timer_rearms() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_TABS, 100, &ops, &mut ui);
        assert!(has(&ui, "after(300,4)"), "{:?}", ui.calls);
        assert!(!has(&ui, "show"));
        c.on_tabs_read(&cfg(), data(1, reads()), 150, &ops, &mut ui);
        assert!(ui.shown.last().is_some_and(|m| m.tabs.is_some()));
    }

    #[test]
    fn empty_fallback_ends_on_timeout() {
        let (cfg, ops) = empty_fallback();
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        c.on_timer(&cfg, TIMER_TABS, 400, &ops, &mut ui);
        assert!(!has(&ui, "show"), "{:?}", ui.calls);
        assert_eq!(count(&ui, "end"), 1);
        assert!(!c.is_active());
    }

    #[test]
    fn partial_read_shows_tabs_with_notice() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        let partial = vec![
            (10, TabRead::Tabs(vec![tab(1, true), tab(2, false)])),
            (11, TabRead::Unreadable),
        ];
        c.on_tabs_read(&cfg(), data(1, partial), 50, &ops, &mut ui);
        let m = ui.shown.last().expect("部分可用照样显示");
        assert!(m.tabs.is_some());
        assert_eq!(m.prompt.as_deref(), Some("部分标签页不可用"));
    }

    #[test]
    fn notice_timer_starts_at_first_visible_frame() {
        let cfg = cfg_delay(200);
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        let partial = vec![
            (10, TabRead::Tabs(vec![tab(1, true), tab(2, false)])),
            (11, TabRead::Unreadable),
        ];
        c.on_tabs_read(&cfg, data(1, partial), 50, &ops, &mut ui);
        assert!(has(&ui, "after(150,1)"), "{:?}", ui.calls);
        assert!(!has(&ui, "after(2600,6)"));
        ui.push_frame_time(210);
        c.on_timer(&cfg, TIMER_SHOW, 200, &ops, &mut ui);
        let show = ui.calls.iter().position(|c| c == "show").expect("到点显示");
        let notice = ui
            .calls
            .iter()
            .position(|c| c == "after(2600,6)")
            .expect("显示后登记提示到期");
        assert!(show < notice, "{:?}", ui.calls);
        // 截止为可见时刻 210 + 2600：早到时按剩余时间重登记，到点后提示消失。
        c.on_timer(&cfg, TIMER_NOTICE, 2809, &ops, &mut ui);
        assert!(has(&ui, "after(1,6)"), "{:?}", ui.calls);
        assert!(ui.shown.last().is_some_and(|m| m.prompt.is_some()));
        c.on_timer(&cfg, TIMER_NOTICE, 2810, &ops, &mut ui);
        assert_eq!(ui.shown.last().and_then(|m| m.prompt.clone()), None);
    }

    #[test]
    fn release_during_read_switches_to_initial_tab_without_show() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert_eq!(count(&ui, "end"), 1);
        c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["switch_tab(10,2,true)"]);
        assert!(!has(&ui, "show"), "{:?}", ui.calls);
        assert_eq!(count(&ui, "end"), 1);
        assert!(!c.is_active());
    }

    #[test]
    fn release_seals_navs_and_ends_capture_once() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Next), &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Enter), &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["switch_tab(10,2,true)"]);
        assert_eq!(count(&ui, "end"), 1);
    }

    #[test]
    fn release_during_read_stops_capture_then_timeout_switches_window() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_TABS, 400, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(11))"]);
        assert!(!has(&ui, "show"), "{:?}", ui.calls);
        assert_eq!(count(&ui, "end"), 1);
        assert!(!c.is_active());
    }

    #[test]
    fn release_then_empty_fallback_ends_quietly() {
        let (cfg, ops) = empty_fallback();
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        c.on_timer(&cfg, TIMER_TABS, 400, &ops, &mut ui);
        assert!(ops.calls().is_empty(), "{:?}", ops.calls());
        assert!(!has(&ui, "show"));
        assert_eq!(count(&ui, "end"), 1);
        assert!(!c.is_active());
    }

    #[test]
    fn release_then_new_open_replaces_pending_read() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        open(&mut c, &cfg(), 100, &ops, &mut ui);
        assert_eq!(count(&ui, "end"), 1, "{:?}", ui.calls);
        let requests = ops.tab_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].0, 2);
        c.on_tabs_read(&cfg(), data(1, reads()), 150, &ops, &mut ui);
        assert!(ops.calls().is_empty(), "{:?}", ops.calls());
        assert!(!has(&ui, "show"));
        c.on_tabs_read(&cfg(), data(2, reads()), 160, &ops, &mut ui);
        assert!(ui.shown.last().is_some_and(|m| m.tabs.is_some()));
    }

    #[test]
    fn keep_open_release_ignored_enter_seals() {
        let mut cfg = cfg();
        cfg.switcher.sets[SET].on_release = OnRelease::KeepOpen;
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(count(&ui, "end"), 0);
        c.on_input(&cfg, key(NavKey::Enter), &ops, &mut ui);
        assert_eq!(count(&ui, "end"), 1);
        c.on_tabs_read(&cfg, data(1, reads()), 50, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["switch_tab(10,2,true)"]);
        assert!(!has(&ui, "show"));
    }

    #[test]
    fn reopen_and_nav_during_read_replayed_in_order() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        // 初选 1：Reopen → 2，Down → 3，Reopen 回绕 → 0，Up 不回绕仍为 0；换序结果不同。
        open(&mut c, &cfg(), 10, &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Down), &ops, &mut ui);
        open(&mut c, &cfg(), 20, &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Up), &ops, &mut ui);
        assert_eq!(ops.tab_requests().len(), 1);
        c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(0));
    }

    #[test]
    fn escape_during_read_ends_without_switch() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Escape), &ops, &mut ui);
        assert_eq!(count(&ui, "end"), 1);
        assert!(!c.is_active());
        c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui);
        assert!(ops.calls().is_empty());
        assert!(!has(&ui, "show"));
    }

    #[test]
    fn w_during_read_dropped() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Action(ActionKey::Close)), &ops, &mut ui);
        c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(1));
        assert!(ops.calls().is_empty(), "{:?}", ops.calls());
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["switch_tab(10,2,true)"]);
    }

    #[test]
    fn fallback_ignores_action_keys() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_TABS, 400, &ops, &mut ui);
        for action in [
            ActionKey::Close,
            ActionKey::Minimize,
            ActionKey::Fullscreen,
            ActionKey::Quit,
            ActionKey::Hide,
        ] {
            c.on_input(&cfg(), key(NavKey::Action(action)), &ops, &mut ui);
        }
        assert!(ops.calls().is_empty(), "{:?}", ops.calls());
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(11))"]);
    }

    #[test]
    fn fallback_end_cancels_notice_timer() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_TABS, 400, &ops, &mut ui);
        assert!(has(&ui, "after(2600,6)"), "{:?}", ui.calls);
        c.on_input(&cfg(), key(NavKey::Escape), &ops, &mut ui);
        assert!(has(&ui, "cancel(6)"), "{:?}", ui.calls);
        assert!(!c.is_active());
    }

    #[test]
    fn thumbnail_set_ends_previews_once() {
        let mut cfg = cfg();
        cfg.switcher.sets[SET].style = Style::Thumbnails;
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        let ends = |ui: &FakeUi| {
            ui.journal
                .borrow()
                .iter()
                .filter(|e| *e == "end(1)")
                .count()
        };
        assert_eq!(ends(&ui), 1, "{:?}", ui.journal.borrow());
        c.on_timer(&cfg, TIMER_TABS, 400, &ops, &mut ui);
        c.on_input(&cfg, key(NavKey::Escape), &ops, &mut ui);
        assert_eq!(ends(&ui), 1, "{:?}", ui.journal.borrow());
    }

    #[test]
    fn show_delay_counts_from_trigger_after_read() {
        let cfg = cfg_delay(200);
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        c.on_tabs_read(&cfg, data(1, reads()), 50, &ops, &mut ui);
        assert!(has(&ui, "after(150,1)"), "{:?}", ui.calls);
        assert!(!has(&ui, "show"));

        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        c.on_tabs_read(&cfg, data(1, reads()), 300, &ops, &mut ui);
        assert!(has(&ui, "show"), "{:?}", ui.calls);
    }

    #[test]
    fn panel_top_logical_with_scale() {
        let ops = ops_with(vec![snap_with(vec![win(10, 0), win(11, 0)])]);
        let frame = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        *ops.displays.borrow_mut() = vec![Display {
            id: 7,
            frame,
            work: frame,
            scale: 1.5,
        }];
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        let four = |base: u64| {
            TabRead::Tabs(vec![
                tab(base, true),
                tab(base + 1, false),
                tab(base + 2, false),
                tab(base + 3, false),
            ])
        };
        c.on_tabs_read(
            &cfg(),
            data(1, vec![(10, four(1)), (11, four(5))]),
            50,
            &ops,
            &mut ui,
        );
        let m = ui.shown.last().expect("显示标签列表");
        assert_eq!(m.layout.as_ref().map(|l| l.height), Some(516.0));
        assert_eq!(m.top, Some(102.0));
        c.on_input(&cfg(), key(NavKey::Next), &ops, &mut ui);
        assert_eq!(ui.shown.len(), 2);
        assert_eq!(ui.shown.last().and_then(|m| m.top), Some(102.0));
    }

    #[test]
    fn tab_switched_event_activates_window() {
        let ops = FakeSwitcherOps::new(vec![]);
        let mut c = SwitcherController::new();
        c.on_tab_switched(11, &ops);
        assert_eq!(ops.calls(), vec!["activate(Window(11))"]);
    }

    #[test]
    fn late_tab_switched_during_session_ignored() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_tab_switched(11, &ops);
        assert!(ops.calls().is_empty(), "{:?}", ops.calls());
    }

    #[test]
    fn entry_confirm_activates_window() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        let entry = TabInfo {
            id: TabId(9),
            title: String::new(),
            active: None,
        };
        let with_entry = vec![
            (10, TabRead::Tabs(vec![tab(1, true), tab(2, false)])),
            (11, TabRead::Window(entry)),
        ];
        c.on_tabs_read(&cfg(), data(1, with_entry), 50, &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Next), &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(11))"]);
    }

    #[test]
    fn reading_starts_change_tracking() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        assert_eq!(count(&ui, "track"), 1);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        c.on_windows_changed(&cfg(), &ops, &mut ui);
        c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui);
        assert_eq!(count(&ui, "track"), 1, "{:?}", ui.calls);
    }

    /// 三个窗口都在主屏，应用图标样式一行放得下。
    fn three_ops() -> FakeSwitcherOps {
        ops_with(vec![snap_with(vec![win(10, 0), win(11, 0), win(12, 0)])])
    }

    #[test]
    fn fallback_down_release_uses_single_column() {
        let ops = three_ops();
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Down), &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_TABS, 400, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(12))"]);
    }

    #[test]
    fn fallback_up_enter_and_held_first_frame_single_column() {
        let ops = three_ops();
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Up), &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Enter), &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_TABS, 400, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(10))"]);
        assert_eq!(count(&ui, "end"), 1);

        let ops = three_ops();
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), key(NavKey::Down), &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_TABS, 400, &ops, &mut ui);
        let m = ui.shown.last().expect("持键等到回退首帧");
        let l = m.layout.as_ref().expect("标题列表有排布");
        assert_eq!(l.rows, vec![1, 1, 1]);
        assert_eq!(m.selected, 2);
        assert!(l.items[m.selected].is_some());
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(12))"]);
        assert_eq!(count(&ui, "end"), 1);
    }

    #[test]
    fn icons_during_delay_not_shown() {
        let cfg = cfg_delay(200);
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        c.on_tabs_read(&cfg, data(1, reads()), 50, &ops, &mut ui);
        c.on_icons(ops.batch(&[chrome()], &[chrome()]), &ops, &mut ui);
        assert!(!has(&ui, "show"), "{:?}", ui.calls);
        assert_eq!(c.icon_cache_len(), 1);
        c.on_timer(&cfg, TIMER_SHOW, 200, &ops, &mut ui);
        assert!(has(&ui, "show"));
    }

    #[test]
    fn session_gates_cover_tabs_mode() {
        type Entry = fn(&mut SwitcherController, &mut FakeUi);
        let entries: [Entry; 4] = [
            |c, ui| c.cancel(ui),
            |c, ui| c.on_aborted(ui),
            |c, ui| c.set_enabled(false, ui),
            |c, ui| c.on_screen_locked(true, ui),
        ];
        for (i, entry) in entries.into_iter().enumerate() {
            let ops = ops_with(vec![chrome_snap()]);
            let mut ui = FakeUi::default();
            let mut c = SwitcherController::new();
            open(&mut c, &cfg(), 0, &ops, &mut ui);
            assert!(c.is_active());
            let requests = ops.icon_requests().len();
            c.prefetch_icons(&ops);
            assert_eq!(ops.icon_requests().len(), requests);
            entry(&mut c, &mut ui);
            assert!(!c.is_active(), "入口 {i}");
            assert_eq!(count(&ui, "end"), 1, "入口 {i}：{:?}", ui.calls);
        }
    }

    #[test]
    fn sealed_read_then_reload_no_switch() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        c.cancel(&mut ui);
        c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui);
        assert!(ops.calls().is_empty(), "{:?}", ops.calls());
        assert_eq!(count(&ui, "end"), 1);
    }

    #[test]
    fn tabs_mode_ends_on_disable_lock_reload_hook_stop() {
        type Entry = fn(&mut SwitcherController, &mut FakeUi);
        let entries: [Entry; 4] = [
            |c, ui| c.set_enabled(false, ui),
            |c, ui| c.on_screen_locked(true, ui),
            |c, ui| c.cancel(ui),
            |c, ui| c.on_aborted(ui),
        ];
        for state in ["reading", "sealed", "shown"] {
            for (i, entry) in entries.into_iter().enumerate() {
                let ops = ops_with(vec![chrome_snap()]);
                let mut ui = FakeUi::default();
                let mut c = SwitcherController::new();
                open(&mut c, &cfg(), 0, &ops, &mut ui);
                match state {
                    "sealed" => c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui),
                    "shown" => c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui),
                    _ => {}
                }
                let ends = count(&ui, "end");
                entry(&mut c, &mut ui);
                assert!(!c.is_active(), "{state} 入口 {i}");
                let added = count(&ui, "end") - ends;
                let want = usize::from(state != "sealed");
                assert_eq!(added, want, "{state} 入口 {i}：{:?}", ui.calls);
                assert!(!has(&ui, "cancel(3)"), "{state} 入口 {i}");
                if state == "shown" {
                    assert!(has(&ui, "hide"), "{state} 入口 {i}");
                }
            }
        }
    }

    #[test]
    fn tabs_end_never_touches_update_timer() {
        let paths: [&[&str]; 4] = [
            &["esc"],
            &["release", "read"],
            &["timeout", "esc"],
            &["read", "esc"],
        ];
        for path in paths {
            let ops = ops_with(vec![chrome_snap()]);
            let mut ui = FakeUi::default();
            let mut c = SwitcherController::new();
            open(&mut c, &cfg(), 0, &ops, &mut ui);
            for step in path {
                match *step {
                    "esc" => c.on_input(&cfg(), key(NavKey::Escape), &ops, &mut ui),
                    "release" => c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui),
                    "read" => c.on_tabs_read(&cfg(), data(1, reads()), 50, &ops, &mut ui),
                    _ => c.on_timer(&cfg(), TIMER_TABS, 400, &ops, &mut ui),
                }
            }
            assert!(!c.is_active(), "{path:?}");
            assert!(!has(&ui, "cancel(3)"), "{path:?}：{:?}", ui.calls);
            for t in ["cancel(4)", "cancel(5)", "cancel(6)"] {
                assert!(has(&ui, t), "{path:?} 缺 {t}：{:?}", ui.calls);
            }
        }
    }

    #[test]
    fn scroll_away_holds_viewport_until_reselect() {
        let ops = ops_with(vec![snap_with(vec![win(10, 0)])]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg(), 0, &ops, &mut ui);
        let many: Vec<TabInfo> = (1..=40).map(|i| tab(i, i == 1)).collect();
        c.on_tabs_read(
            &cfg(),
            data(1, vec![(10, TabRead::Tabs(many))]),
            50,
            &ops,
            &mut ui,
        );
        assert_eq!(
            ui.shown
                .last()
                .and_then(|m| m.layout.as_ref())
                .map(|l| l.first_row),
            Some(0)
        );
        c.on_scroll(20, &mut ui);
        let first = |ui: &FakeUi| {
            ui.shown
                .last()
                .and_then(|m| m.layout.as_ref())
                .map(|l| l.first_row)
        };
        assert_eq!(first(&ui), Some(20));
        // 选中项已滚出视口：补图标的重画不把视口拉回去。
        c.on_icons(ops.batch(&[chrome()], &[chrome()]), &ops, &mut ui);
        assert_eq!(first(&ui), Some(20));
        // 改选后恢复跟随：选中项回到视口。
        c.on_input(&cfg(), key(NavKey::Next), &ops, &mut ui);
        let m = ui.shown.last().expect("改选重画");
        assert_eq!(m.selected, 2);
        assert!(m.layout.as_ref().is_some_and(|l| l.items[2].is_some()));
    }

    // ---- 关闭标签页、提示与定时器、失焦 ----

    /// 窗口 10 有标签 1（当前）、3、6，窗口 11 有标签 4（当前）、5；打开后选中 10 的后台页 3。
    fn bg_reads() -> Vec<(WindowKey, TabRead)> {
        vec![
            (
                10,
                TabRead::Tabs(vec![tab(1, true), tab(3, false), tab(6, false)]),
            ),
            (11, TabRead::Tabs(vec![tab(4, true), tab(5, false)])),
        ]
    }

    /// 选中 10 的后台页 3 时 W 发出的关闭目标。
    fn bg_target() -> TabTarget {
        tgt(10, 3, 1, 3, false)
    }

    fn tgt(window: WindowKey, id: u64, index: usize, count: usize, active: bool) -> TabTarget {
        TabTarget {
            window,
            id: TabId(id),
            index,
            count,
            active,
        }
    }

    fn key_at(k: NavKey, at: u64) -> Input {
        Input::Key {
            key: k,
            repeat: false,
            now_ms: at,
        }
    }

    fn w(at: u64) -> Input {
        key_at(NavKey::Action(ActionKey::Close), at)
    }

    fn closes(ops: &FakeSwitcherOps) -> usize {
        ops.calls()
            .iter()
            .filter(|c| c.starts_with("close_tab"))
            .count()
    }

    fn prompt(ui: &FakeUi) -> Option<String> {
        ui.shown.last().and_then(|m| m.prompt.clone())
    }

    fn text(l: Label) -> Option<String> {
        Some(l.text(Lang::Zh).to_owned())
    }

    /// 打开并在 50 ms 读到 `reads`，标签列表已显示。
    fn list_with(
        cfg: &Config,
        reads: Vec<(WindowKey, TabRead)>,
        ops: &FakeSwitcherOps,
        ui: &mut FakeUi,
    ) -> SwitcherController {
        let mut c = SwitcherController::new();
        open(&mut c, cfg, 0, ops, ui);
        c.on_tabs_read(cfg, data(1, reads), 50, ops, ui);
        assert!(ui.shown.last().is_some_and(|m| m.tabs.is_some()));
        c
    }

    fn result(
        c: &mut SwitcherController,
        target: TabTarget,
        r: TabClose,
        ops: &FakeSwitcherOps,
        ui: &mut FakeUi,
    ) {
        c.on_tab_closed(
            &cfg(),
            TabClosedData {
                token: 1,
                target,
                result: r,
            },
            0,
            ops,
            ui,
        );
    }

    #[test]
    fn w_before_shown_ignored() {
        let cfg = cfg_delay(200);
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        open(&mut c, &cfg, 0, &ops, &mut ui);
        c.on_tabs_read(&cfg, data(1, bg_reads()), 50, &ops, &mut ui);
        c.on_input(&cfg, w(60), &ops, &mut ui);
        assert_eq!(closes(&ops), 0);
        c.on_timer(&cfg, TIMER_SHOW, 200, &ops, &mut ui);
        c.on_input(&cfg, w(210), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)"]);
    }

    #[test]
    fn w_pressed_before_visible_frame_ignored() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        ui.push_frame_time(100);
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(90), &ops, &mut ui);
        assert_eq!(closes(&ops), 0);
        c.on_input(&cfg(), w(110), &ops, &mut ui);
        assert_eq!(closes(&ops), 1);
    }

    #[test]
    fn second_w_before_confirm_frame_ignored() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Prev, 10), &ops, &mut ui);
        ui.push_frame_time(300);
        c.on_input(&cfg(), w(200), &ops, &mut ui);
        assert_eq!(prompt(&ui), text(i18n::CONFIRM_ACTIVE_TAB));
        c.on_input(&cfg(), w(295), &ops, &mut ui);
        assert_eq!(closes(&ops), 0);
        assert_eq!(prompt(&ui), text(i18n::CONFIRM_ACTIVE_TAB));
        c.on_input(&cfg(), w(305), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,1)"]);
    }

    #[test]
    fn w_pressed_while_closing_dequeued_after_result_ignored() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(closes(&ops), 1);
        ui.push_frame_time(420);
        let after = TabRead::Tabs(vec![tab(1, true), tab(6, false)]);
        result(&mut c, bg_target(), TabClose::Closed(after), &ops, &mut ui);
        c.on_input(&cfg(), w(400), &ops, &mut ui);
        assert_eq!(closes(&ops), 1, "{:?}", ops.calls());
        c.on_input(&cfg(), w(430), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)", "close_tab(10,6)"]);
    }

    #[test]
    fn enter_pressed_while_closing_dequeued_after_result_ignored() {
        let mut cfg = cfg();
        cfg.switcher.sets[SET].on_release = OnRelease::KeepOpen;
        let ops = ops_with(vec![snap_with(vec![win(10, 0), win(11, 0), win(12, 0)])]);
        let mut ui = FakeUi::default();
        let reads = vec![
            (10, TabRead::Tabs(vec![tab(1, true), tab(2, false)])),
            (11, TabRead::Tabs(vec![tab(3, true)])),
            (12, TabRead::Tabs(vec![tab(4, true), tab(5, false)])),
        ];
        let mut c = list_with(&cfg, reads, &ops, &mut ui);
        c.on_input(&cfg, key_at(NavKey::Next, 10), &ops, &mut ui);
        c.on_input(&cfg, w(100), &ops, &mut ui);
        c.on_input(&cfg, w(200), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(11,3)"]);
        ui.push_frame_time(420);
        result(
            &mut c,
            tgt(11, 3, 0, 1, true),
            TabClose::Closed(TabRead::Gone),
            &ops,
            &mut ui,
        );
        c.on_input(&cfg, key_at(NavKey::Enter, 400), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(11,3)"]);
        assert!(c.is_active());
        c.on_input(&cfg, key_at(NavKey::Enter, 500), &ops, &mut ui);
        assert_eq!(
            ops.calls(),
            vec!["close_tab(11,3)", "switch_tab(12,4,false)"]
        );
    }

    #[test]
    fn nav_before_changed_frame_does_not_unlock() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(closes(&ops), 1);
        ui.push_frame_time(420);
        let fresh = TabRead::Tabs(vec![tab(1, true), tab(3, false), tab(7, false)]);
        result(&mut c, bg_target(), TabClose::Changed(fresh), &ops, &mut ui);
        assert_eq!(prompt(&ui), text(i18n::TABS_CHANGED));
        c.on_input(&cfg(), key_at(NavKey::Next, 400), &ops, &mut ui);
        c.on_input(&cfg(), w(450), &ops, &mut ui);
        assert_eq!(closes(&ops), 1);
        assert_eq!(prompt(&ui), text(i18n::TABS_CHANGED));
        c.on_input(&cfg(), key_at(NavKey::Next, 500), &ops, &mut ui);
        assert_eq!(prompt(&ui), None);
        c.on_input(&cfg(), w(510), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)", "close_tab(10,7)"]);
    }

    #[test]
    fn queued_w_after_failed_result_ignored() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        ui.push_frame_time(420);
        result(&mut c, bg_target(), TabClose::Failed, &ops, &mut ui);
        c.on_input(&cfg(), w(400), &ops, &mut ui);
        assert_eq!(closes(&ops), 1);
        c.on_input(&cfg(), w(500), &ops, &mut ui);
        assert_eq!(closes(&ops), 2);
    }

    #[test]
    fn confirm_prompt_keeps_selected_visible_when_hints_off() {
        let mut cfg = cfg();
        cfg.switcher.sets[SET].show_hints = false;
        let ops = ops_with(vec![snap_with(vec![win(10, 0)])]);
        let frame = Rect {
            x: 0,
            y: 0,
            w: 1000,
            h: 1000,
        };
        *ops.displays.borrow_mut() = vec![Display {
            id: 0,
            frame,
            work: frame,
            scale: 1.0,
        }];
        let mut ui = FakeUi::default();
        let many: Vec<TabInfo> = (1..=17).map(|i| tab(i, i == 17)).collect();
        let mut c = list_with(&cfg, vec![(10, TabRead::Tabs(many))], &ops, &mut ui);
        c.on_input(&cfg, key_at(NavKey::Prev, 10), &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(16));
        c.on_input(&cfg, w(20), &ops, &mut ui);
        let m = ui.shown.last().expect("确认提示帧");
        assert_eq!(m.prompt, text(i18n::CONFIRM_ACTIVE_TAB));
        let l = m.layout.as_ref().expect("有排布");
        assert_eq!(l.first_row, 1);
        assert!(l.items[16].is_some());
        c.on_input(&cfg, w(30), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,17)"]);
    }

    #[test]
    fn w_background_tab_requests_close() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)"]);
        assert!(has(&ui, "after(180,5)"), "{:?}", ui.calls);
    }

    #[test]
    fn w_refused_shows_unavailable_notice() {
        let unknown = |id| TabInfo {
            id: TabId(id),
            title: format!("p{id}"),
            active: None,
        };
        let entry = TabInfo {
            id: TabId(9),
            title: String::new(),
            active: None,
        };
        for read in [
            TabRead::Tabs(vec![unknown(1), unknown(2)]),
            TabRead::Window(entry),
        ] {
            let ops = ops_with(vec![snap_with(vec![win(10, 0)])]);
            let mut ui = FakeUi::default();
            let mut c = list_with(&cfg(), vec![(10, read)], &ops, &mut ui);
            c.on_input(&cfg(), w(100), &ops, &mut ui);
            assert_eq!(closes(&ops), 0);
            assert_eq!(prompt(&ui), text(i18n::TAB_CLOSE_UNAVAILABLE));
            assert!(has(&ui, "after(3000,6)"), "{:?}", ui.calls);
        }
    }

    #[test]
    fn w_after_icon_redraw_accepted() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        ui.push_frame_time(100);
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        ui.push_frame_time(130);
        c.on_icons(ops.batch(&[chrome()], &[chrome()]), &ops, &mut ui);
        assert_eq!(ui.shown.len(), 2);
        c.on_input(&cfg(), w(120), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)"]);
    }

    #[test]
    fn second_w_after_icon_redraw_confirms() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Prev, 10), &ops, &mut ui);
        ui.push_frame_time(300);
        c.on_input(&cfg(), w(200), &ops, &mut ui);
        ui.push_frame_time(320);
        c.on_icons(ops.batch(&[chrome()], &[chrome()]), &ops, &mut ui);
        assert_eq!(prompt(&ui), text(i18n::CONFIRM_ACTIVE_TAB));
        c.on_input(&cfg(), w(310), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,1)"]);
    }

    #[test]
    fn busy_prompt_after_180ms() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(1000), &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_TAB_BUSY, 1179, &ops, &mut ui);
        assert!(has(&ui, "after(1,5)"), "{:?}", ui.calls);
        assert_eq!(prompt(&ui), None);
        c.on_timer(&cfg(), TIMER_TAB_BUSY, 1180, &ops, &mut ui);
        assert_eq!(prompt(&ui).as_deref(), Some("正在关闭标签页…"));
    }

    #[test]
    fn stale_busy_timer_ignored() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        result(&mut c, bg_target(), TabClose::Failed, &ops, &mut ui);
        c.on_input(&cfg(), w(1000), &ops, &mut ui);
        assert_eq!(closes(&ops), 2);
        let before = (prompt(&ui), ui.shown.len());
        c.on_timer(&cfg(), TIMER_TAB_BUSY, 300, &ops, &mut ui);
        assert_eq!((prompt(&ui), ui.shown.len()), before);
        assert!(has(&ui, "after(880,5)"), "{:?}", ui.calls);
    }

    #[test]
    fn closed_result_updates_list_and_cancels_busy() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let reads = vec![
            (
                10,
                TabRead::Tabs(vec![
                    tab(1, true),
                    tab(2, false),
                    tab(3, false),
                    tab(4, false),
                ]),
            ),
            (11, TabRead::Tabs(vec![tab(5, true), tab(6, false)])),
        ];
        let mut c = list_with(&cfg(), reads, &ops, &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Next, 10), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)"]);
        let after = TabRead::Tabs(vec![tab(1, true), tab(2, false), tab(4, false)]);
        result(
            &mut c,
            tgt(10, 3, 2, 4, false),
            TabClose::Closed(after),
            &ops,
            &mut ui,
        );
        let m = ui.shown.last().expect("结果重画");
        let v = m.tabs.as_ref().expect("标签列表");
        assert_eq!(v.position, "3 / 5");
        match &v.lines[0] {
            TabLine::Section { count, .. } => assert_eq!(count, "3 个标签页"),
            other => panic!("首行应为段头：{other:?}"),
        }
        assert!(has(&ui, "cancel(5)"), "{:?}", ui.calls);
    }

    #[test]
    fn failed_result_shows_notice_for_3s() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        ui.push_frame_time(500);
        result(&mut c, bg_target(), TabClose::Failed, &ops, &mut ui);
        assert_eq!(prompt(&ui), text(i18n::TAB_CLOSE_FAILED));
        assert!(has(&ui, "after(3000,6)"), "{:?}", ui.calls);
        c.on_timer(&cfg(), TIMER_NOTICE, 3499, &ops, &mut ui);
        assert!(has(&ui, "after(1,6)"), "{:?}", ui.calls);
        c.on_timer(&cfg(), TIMER_NOTICE, 3500, &ops, &mut ui);
        assert_eq!(prompt(&ui), None);
    }

    #[test]
    fn changed_result_notice_until_reselect() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        let fresh = TabRead::Tabs(vec![tab(1, true), tab(3, false), tab(7, false)]);
        result(&mut c, bg_target(), TabClose::Changed(fresh), &ops, &mut ui);
        assert_eq!(prompt(&ui), text(i18n::TABS_CHANGED));
        // 没有截止：补图标重画与到期通知都不让它消失，也不登记到期。
        c.on_icons(ops.batch(&[chrome()], &[chrome()]), &ops, &mut ui);
        c.on_timer(&cfg(), TIMER_NOTICE, 10_000, &ops, &mut ui);
        assert_eq!(prompt(&ui), text(i18n::TABS_CHANGED));
        assert!(
            !ui.calls
                .iter()
                .any(|c| c.starts_with("after(") && c.ends_with(",6)")),
            "{:?}",
            ui.calls
        );
        c.on_input(&cfg(), key_at(NavKey::Next, 500), &ops, &mut ui);
        assert_eq!(prompt(&ui), None);
    }

    #[test]
    fn blocked_result_yields_without_activate() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        let shown = ui.shown.len();
        result(&mut c, bg_target(), TabClose::Blocked, &ops, &mut ui);
        assert_eq!(count(&ui, "end"), 1);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)"]);
        assert_eq!(ui.shown.len(), shown);
        assert!(!c.is_active());
    }

    #[test]
    fn unsure_result_yields_without_activate() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        result(&mut c, bg_target(), TabClose::Unsure, &ops, &mut ui);
        assert_eq!(count(&ui, "end"), 1);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)"]);
        assert!(has(&ui, "hide"));
    }

    #[test]
    fn result_for_other_target_has_no_side_effects() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(closes(&ops), 1);
        let before = (ui.calls.clone(), ui.shown.len());
        result(
            &mut c,
            tgt(10, 99, 1, 3, false),
            TabClose::Failed,
            &ops,
            &mut ui,
        );
        assert_eq!((ui.calls.clone(), ui.shown.len()), before);
        result(&mut c, bg_target(), TabClose::Failed, &ops, &mut ui);
        assert!(has(&ui, "cancel(5)"));
    }

    #[test]
    fn confirm_prompt_and_expiry() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Prev, 10), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(prompt(&ui).as_deref(), Some("再按 W 关闭当前标签页"));
        assert!(has(&ui, "after(1510,2)"), "{:?}", ui.calls);
        c.on_timer(&cfg(), TIMER_QUIT_PROMPT, 1599, &ops, &mut ui);
        assert!(prompt(&ui).is_some());
        assert!(has(&ui, "after(11,2)"), "{:?}", ui.calls);
        c.on_timer(&cfg(), TIMER_QUIT_PROMPT, 1600, &ops, &mut ui);
        assert_eq!(prompt(&ui), None);
    }

    #[test]
    fn w_when_selected_scrolled_out_only_scrolls() {
        let ops = ops_with(vec![snap_with(vec![win(10, 0)])]);
        let mut ui = FakeUi::default();
        let many: Vec<TabInfo> = (1..=40).map(|i| tab(i, i == 1)).collect();
        let mut c = list_with(&cfg(), vec![(10, TabRead::Tabs(many))], &ops, &mut ui);
        let row = |ui: &FakeUi| {
            ui.shown
                .last()
                .and_then(|m| m.layout.as_ref())
                .map(|l| (l.first_row, l.items[1].is_some()))
        };
        c.on_scroll(20, &mut ui);
        assert_eq!(row(&ui), Some((20, false)));
        c.on_icons(ops.batch(&[chrome()], &[chrome()]), &ops, &mut ui);
        assert_eq!(row(&ui), Some((20, false)));
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(closes(&ops), 0);
        assert_eq!(prompt(&ui), None);
        assert!(row(&ui).is_some_and(|(first, seen)| first <= 1 && seen));
        c.on_input(&cfg(), w(200), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,2)"]);
    }

    #[test]
    fn scroll_clears_confirm() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Prev, 10), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert!(prompt(&ui).is_some());
        c.on_scroll(1, &mut ui);
        assert_eq!(prompt(&ui), None);
        c.on_input(&cfg(), w(200), &ops, &mut ui);
        assert_eq!(closes(&ops), 0, "撤销后第一次 W 重新确认");
    }

    #[test]
    fn focus_change_clears_confirm_and_redraws() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Prev, 10), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert!(prompt(&ui).is_some());
        c.on_focus(Some(11), &mut ui);
        assert_eq!(prompt(&ui), None);
    }

    #[test]
    fn focus_moved_during_read_then_confirm_original_switches() {
        let mut cfg = cfg();
        cfg.switcher.sets[SET].on_release = OnRelease::KeepOpen;
        let entry = TabInfo {
            id: TabId(9),
            title: String::new(),
            active: None,
        };
        let entry_reads = || {
            vec![
                (10, TabRead::Window(entry.clone())),
                (11, TabRead::Tabs(vec![tab(4, true), tab(5, false)])),
            ]
        };
        // (读取前焦点换到 11, 读取结果, 期望)
        let cases = [
            (true, bg_reads(), vec!["switch_tab(10,1,false)"]),
            (true, entry_reads(), vec!["activate(Window(10))"]),
            (false, bg_reads(), vec![]),
        ];
        for (moved, reads, want) in cases {
            let ops = ops_with(vec![chrome_snap()]);
            let mut ui = FakeUi::default();
            let mut c = SwitcherController::new();
            open(&mut c, &cfg, 0, &ops, &mut ui);
            if moved {
                c.on_focus(Some(11), &mut ui);
            }
            c.on_tabs_read(&cfg, data(1, reads), 50, &ops, &mut ui);
            c.on_input(&cfg, key_at(NavKey::Prev, 60), &ops, &mut ui);
            assert_eq!(ui.shown.last().map(|m| m.selected), Some(0));
            c.on_input(&cfg, key_at(NavKey::Enter, 70), &ops, &mut ui);
            assert_eq!(ops.calls(), want, "moved={moved}");
        }
    }

    #[test]
    fn focus_moved_then_confirm_original_active_switches() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), reads(), &ops, &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Next, 10), &ops, &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Next, 20), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(11,4)"]);
        let after = TabRead::Tabs(vec![tab(3, true)]);
        result(
            &mut c,
            tgt(11, 4, 1, 2, false),
            TabClose::Closed(after),
            &ops,
            &mut ui,
        );
        c.on_focus(Some(11), &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Prev, 200), &ops, &mut ui);
        c.on_input(&cfg(), key_at(NavKey::Prev, 210), &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(0));
        c.on_input(&cfg(), key_at(NavKey::Enter, 220), &ops, &mut ui);
        assert_eq!(
            ops.calls(),
            vec!["close_tab(11,4)", "switch_tab(10,1,false)"]
        );
    }

    #[test]
    fn last_tab_closed_ends_session() {
        let ops = ops_with(vec![snap_with(vec![win(10, 0)])]);
        let mut ui = FakeUi::default();
        let mut c = list_with(
            &cfg(),
            vec![(10, TabRead::Tabs(vec![tab(1, true)]))],
            &ops,
            &mut ui,
        );
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        c.on_input(&cfg(), w(200), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,1)"]);
        result(
            &mut c,
            tgt(10, 1, 0, 1, true),
            TabClose::Closed(TabRead::Gone),
            &ops,
            &mut ui,
        );
        assert!(has(&ui, "hide") && has(&ui, "end"), "{:?}", ui.calls);
        assert!(!c.is_active());
    }

    #[test]
    fn release_while_closing_ends_without_switch() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(closes(&ops), 1);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)"]);
        assert_eq!(count(&ui, "end"), 1);
        assert!(!c.is_active());
    }

    #[test]
    fn late_close_result_after_end_ignored() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(closes(&ops), 1);
        c.on_input(&cfg(), key(NavKey::Escape), &ops, &mut ui);
        assert!(!c.is_active());
        let before = (ui.calls.clone(), ui.shown.len());
        result(&mut c, bg_target(), TabClose::Failed, &ops, &mut ui);
        assert_eq!((ui.calls.clone(), ui.shown.len()), before);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)"]);
    }

    #[test]
    fn windows_changed_keeps_tab_list() {
        let ops = ops_with(vec![chrome_snap()]);
        let mut ui = FakeUi::default();
        let mut c = list_with(&cfg(), bg_reads(), &ops, &mut ui);
        c.on_windows_changed(&cfg(), &ops, &mut ui);
        assert!(c.is_active());
        assert_eq!(count(&ui, "end"), 0);
        c.on_input(&cfg(), w(100), &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["close_tab(10,3)"]);
    }
}
