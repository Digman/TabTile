//! 切换器控制器：把平台的切换器事件接到 core 的会话状态机、列表构建与最近使用记录上，
//! 并负责浮层的显示时机、图标缓存与资源释放。平台调用经 `SwitcherOps`（读取与写操作）和 `SwitcherUi`（浮层与会话控制）注入，便于测试。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tabtile_core::config::Config;
use tabtile_core::geometry::Display;
use tabtile_core::i18n::{self, Lang};
use tabtile_core::switcher::{
    ActionKey, AppId, Browser, Input, Item, ItemId, ListContext, NavKey, OnRelease, Output,
    OverlayModel, OverlayPosition, QUIT_CONFIRM_MS, Recency, Session, Snapshot, Style, TabRef,
    TabTarget, build_list, columns, icons_view, overlay_display, overlay_model, style_layout,
};
use tabtile_platform::{Bitmap, IconBatch, PlatformError, WindowKey};

mod tabs_mode;

/// 切换器需要的平台读取与写操作；平台实现为 `RealSwitcherOps`。
pub trait SwitcherOps {
    /// 当前窗口快照。
    fn snapshot(&self) -> Snapshot;
    /// 当前显示器列表。
    fn displays(&self) -> Vec<Display>;
    /// 光标所在显示器在 `displays()` 中的下标。
    fn cursor_display(&self) -> Option<usize>;
    /// 切换到列表项。
    fn activate(&self, item: &ItemId) -> Result<(), PlatformError>;
    /// 对列表项执行切换器内的操作。
    fn perform(&self, action: ActionKey, item: &ItemId) -> Result<(), PlatformError>;
    /// 把同一应用的其他窗口 `keys`（从前到后）排到刚切换到的代表窗口 `front` 之后。
    fn raise_behind(&self, front: WindowKey, keys: &[WindowKey]);
    /// 请求一批应用的图标（应用标识与图标路径），完成时平台投递 `IconsReady`。
    fn request_icons(&self, apps: Vec<(AppId, String)>);
    /// 是否已授予屏幕录制权限（缩略图样式截图需要；Windows 恒为 true）。
    fn screen_capture_allowed(&self) -> bool;
    /// 请求读取浏览器 `browser` 各窗口 `windows` 的标签页（`token` 为会话号），结果经 `Event::TabsRead` 投递。
    fn request_tabs(&self, token: u64, browser: Browser, windows: Vec<WindowKey>);
    /// 请求关闭标签页 `target`，结果经 `Event::TabClosed` 投递。
    fn close_tab(&self, token: u64, browser: Browser, target: TabTarget);
    /// 请求切换到标签页 `tab`（`select` 为真时先选中它）；核实成功后平台投递 `Event::TabSwitched`。
    fn switch_tab(&self, token: u64, browser: Browser, tab: TabRef, select: bool);
}

/// 切换器的浮层与会话控制；平台实现为 `tabtile_platform::Control`。
pub trait SwitcherUi {
    /// 显示或更新浮层；返回已可见时刻（`now_ms` 时钟），失败时为 None。
    fn show_overlay(&mut self, m: &OverlayModel, icons: &[Option<Arc<Bitmap>>]) -> Option<u64>;
    /// 隐藏浮层。
    fn hide_overlay(&mut self);
    /// 开始或补充会话期间的窗口变化跟踪。
    fn track_changes(&mut self, pids: &[u32]);
    /// 结束平台侧的会话（停止吞键与变化跟踪）。
    fn end_session(&mut self);
    /// `ms` 毫秒后投递 `Timer(token)`。
    fn after(&mut self, ms: u32, token: u32);
    /// 取消尚未到点的定时器。
    fn cancel(&mut self, token: u32);
    /// 开始缩略图会话 `session` 的预览：`allowed` 为本次是否允许截取。
    fn begin_previews(&mut self, session: u64, allowed: bool);
    /// 结束缩略图会话 `session` 的预览：此后该会话的截取结果一律丢弃。
    fn end_previews(&mut self, session: u64);
}

impl SwitcherUi for tabtile_platform::Control {
    fn show_overlay(&mut self, m: &OverlayModel, icons: &[Option<Arc<Bitmap>>]) -> Option<u64> {
        tabtile_platform::Control::show_overlay(self, m, icons)
    }

    fn hide_overlay(&mut self) {
        tabtile_platform::Control::hide_overlay(self);
    }

    fn track_changes(&mut self, pids: &[u32]) {
        tabtile_platform::Control::track_changes(self, pids);
    }

    fn end_session(&mut self) {
        tabtile_platform::Control::end_session(self);
    }

    fn after(&mut self, ms: u32, token: u32) {
        tabtile_platform::Control::after(self, ms, token);
    }

    fn cancel(&mut self, token: u32) {
        tabtile_platform::Control::cancel(self, token);
    }

    fn begin_previews(&mut self, session: u64, allowed: bool) {
        tabtile_platform::begin_previews(session, allowed);
    }

    fn end_previews(&mut self, session: u64) {
        tabtile_platform::end_previews(session);
    }
}

/// 平台实现的切换器读取与写操作。
pub struct RealSwitcherOps;

impl SwitcherOps for RealSwitcherOps {
    fn snapshot(&self) -> Snapshot {
        tabtile_platform::snapshot()
    }

    fn displays(&self) -> Vec<Display> {
        tabtile_platform::displays()
    }

    fn cursor_display(&self) -> Option<usize> {
        tabtile_platform::cursor_display(&tabtile_platform::displays())
    }

    fn activate(&self, item: &ItemId) -> Result<(), PlatformError> {
        tabtile_platform::activate(item)
    }

    fn raise_behind(&self, front: WindowKey, keys: &[WindowKey]) {
        tabtile_platform::raise_behind(front, keys);
    }

    fn perform(&self, action: ActionKey, item: &ItemId) -> Result<(), PlatformError> {
        tabtile_platform::perform(action, item)
    }

    fn request_icons(&self, apps: Vec<(AppId, String)>) {
        tabtile_platform::request_icons(apps);
    }

    fn screen_capture_allowed(&self) -> bool {
        tabtile_platform::screen_capture_allowed()
    }

    fn request_tabs(&self, token: u64, browser: Browser, windows: Vec<WindowKey>) {
        tabtile_platform::request_tabs(token, browser, windows);
    }

    fn close_tab(&self, token: u64, browser: Browser, target: TabTarget) {
        tabtile_platform::close_tab(token, browser, target);
    }

    fn switch_tab(&self, token: u64, browser: Browser, tab: TabRef, select: bool) {
        tabtile_platform::switch_tab(token, browser, tab, select);
    }
}

/// 浮层显示定时器。
pub const TIMER_SHOW: u32 = 1;
/// Q 提示到期定时器。
pub const TIMER_QUIT_PROMPT: u32 = 2;
/// 标签读取截止定时器（3 属于检查新版本，切换器不登记、不取消）。
pub const TIMER_TABS: u32 = 4;
/// “正在关闭标签页”出现的定时器。
pub const TIMER_TAB_BUSY: u32 = 5;
/// 底部临时提示（部分标签页不可用、回退为窗口列表）到期的定时器。
pub const TIMER_NOTICE: u32 = 6;
/// 标签读取的上限（毫秒）：触发后这么久还没有结果就回退为窗口列表。
pub const TAB_READ_MS: u32 = 400;

/// 进行中的会话与打开时冻结的上下文。
struct Active {
    /// 会话打开时生效的界面语言。
    lang: Lang,
    set: usize,
    session: Session,
    frontmost: Option<AppId>,
    display: Display,
    display_index: usize,
    show_hints: bool,
    /// 本套的样式。
    style: Style,
    at_ms: u64,
    delay: u32,
    shown: bool,
    /// 会话号（每次打开递增，首帧与视口日志、缩略图预览用）。
    id: u64,
    /// 首个可见行（两种新样式的视口）。
    first_row: usize,
    /// 本次会话允许截取（缩略图样式且打开时已授权）。
    capture: bool,
    /// 读不到标签时回退的窗口列表：底部换回退提示与上下箭头，操作键已停用。
    fallback: bool,
    /// 底部临时提示。
    notice: Option<tabs_mode::Notice>,
}

/// 切换器控制器：会话、最近使用记录、图标缓存与快照里的 pid、窗口、应用对应关系。
pub struct SwitcherController {
    recency: Recency,
    icons: HashMap<AppId, Arc<Bitmap>>,
    /// 已请求、尚未返回的图标。
    pending: HashSet<AppId>,
    /// 最近一次快照里的应用（只缓存它们的图标）。
    apps: HashSet<AppId>,
    /// 成为前台时取过快照、却不在快照里的应用（如系统界面）：之后再成为前台不再为它取快照。
    foreground_misses: HashSet<AppId>,
    /// 最近一次快照里的 pid → 应用（含无窗口应用）、窗口 → (pid, 应用)。
    pid_app: HashMap<u32, AppId>,
    window_app: HashMap<WindowKey, (u32, AppId)>,
    enabled: bool,
    locked: bool,
    active: Option<Active>,
    /// 进行中的浏览器标签模式（读取中或标签列表）；与 `active` 至多一个为 Some。
    tabs: Option<tabs_mode::TabsActive>,
    /// 上一个会话号。
    last_session: u64,
    /// 已开始、尚未结束预览的缩略图会话号。
    previews: Option<u64>,
    /// 最近一次收到的当前预览会话的截取许可结果。
    access: Option<bool>,
    /// 已写过权限日志的会话号（0 为没有）。
    noted: u64,
}

impl Default for SwitcherController {
    fn default() -> Self {
        Self::new()
    }
}

/// 写出当前列表与选中项（打开与每次合并刷新后），端到端测试据此读回列表顺序。
fn log_items(s: &Session) {
    let ids: Vec<&ItemId> = s.items().iter().map(|i| &i.id).collect();
    log::info!(
        "switcher: items ids={ids:?} selected={:?}",
        s.items()[s.selected()].id
    );
}

/// 快照里的全部 pid（有窗口的与无窗口应用的），升序去重。
fn pids(snap: &Snapshot) -> Vec<u32> {
    let mut p: Vec<u32> = snap
        .windows
        .iter()
        .map(|w| w.pid)
        .chain(snap.windowless_apps.iter().map(|a| a.pid))
        .collect();
    p.sort_unstable();
    p.dedup();
    p
}

impl SwitcherController {
    /// 新建：已启用、未锁屏、没有会话。
    pub fn new() -> Self {
        SwitcherController {
            recency: Recency::new(),
            icons: HashMap::new(),
            pending: HashSet::new(),
            apps: HashSet::new(),
            foreground_misses: HashSet::new(),
            pid_app: HashMap::new(),
            window_app: HashMap::new(),
            enabled: true,
            locked: false,
            active: None,
            tabs: None,
            last_session: 0,
            previews: None,
            access: None,
            noted: 0,
        }
    }

    /// 用当前配置及已解析的语言打开会话；同一套再次触发时前进一格。本次会话沿用打开时的语言。
    pub fn on_open(
        &mut self,
        (cfg, lang): (&Config, Lang),
        set: usize,
        reverse: bool,
        at_ms: u64,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        if self.tabs.is_some() && !self.reopen_tabs(set, ops, ui) {
            return;
        }
        if let Some(a) = &self.active {
            if a.set == set {
                self.on_input(cfg, Input::Reopen, ops, ui);
            } else {
                log::info!(
                    "switcher: 第 {} 套会话进行中又触发第 {set} 套，结束会话",
                    a.set
                );
                self.end(ui);
            }
            return;
        }
        let Some(set_cfg) = cfg.switcher.sets.get(set) else {
            log::info!("switcher: 第 {set} 套不存在，结束会话");
            self.end(ui);
            return;
        };
        if !self.enabled || self.locked {
            log::info!(
                "switcher: 未启用或已锁屏（enabled={} locked={}），结束会话",
                self.enabled,
                self.locked
            );
            self.end(ui);
            return;
        }
        self.last_session += 1;
        let id = self.last_session;
        // 缩略图样式先查询权限并通知平台开始本会话的预览，再取快照（平台据此异步请求可截取内容列表）。
        let capture = set_cfg.style == Style::Thumbnails && {
            let allowed = ops.screen_capture_allowed();
            ui.begin_previews(id, allowed);
            self.previews = Some(id);
            if !allowed {
                self.note_denied(id);
            }
            allowed
        };
        let snap = ops.snapshot();
        self.recency.observe(&snap);
        if let Some(k) = snap.focused_window {
            self.recency.touch_window(k);
        }
        self.remember(&snap);
        let displays = ops.displays();
        if displays.is_empty() {
            log::error!("switcher: 没有显示器，结束会话");
            self.end(ui);
            return;
        }
        let pos = cfg.switcher.position;
        // 焦点窗口所在屏取快照里焦点窗口的显示器：不在主线程另读焦点应用的 AX 属性（它可能正无响应）。
        let focused = if pos == OverlayPosition::FocusedWindowScreen {
            snap.focused_window
                .and_then(|k| snap.windows.iter().find(|w| w.key == k))
                .and_then(|w| w.display)
        } else {
            None
        };
        let display_index = overlay_display(pos, ops.cursor_display(), focused, &displays);
        let display = displays[display_index].clone();
        if let Some(target) = tabs_mode::tabs_target(cfg, set, &snap) {
            let opened = tabs_mode::Opened {
                lang,
                set,
                reverse,
                keep_open: set_cfg.on_release == OnRelease::KeepOpen,
                show_hints: set_cfg.show_hints,
                at_ms,
                delay: cfg.switcher.show_delay_ms,
                id,
                display,
                display_index,
            };
            self.open_tabs(cfg, opened, target, &snap, ops, ui);
            return;
        }
        let frontmost = snap.frontmost_app.clone();
        let items = self.build(cfg, set, &snap, frontmost.as_deref(), display_index);
        let cols = columns(&display, items.len());
        let keep_open = set_cfg.on_release == OnRelease::KeepOpen;
        let Some(session) = Session::open(items, reverse, keep_open, cols) else {
            log::info!("switcher: open set={set} 列表为空，结束会话");
            self.end(ui);
            return;
        };
        ui.track_changes(&pids(&snap));
        log::info!(
            "switcher: open set={set} items={} selected={:?}",
            session.items().len(),
            session.items()[session.selected()].id
        );
        log_items(&session);
        let delay = cfg.switcher.show_delay_ms;
        let mut a = Active {
            lang,
            set,
            session,
            frontmost,
            display,
            display_index,
            show_hints: set_cfg.show_hints,
            style: set_cfg.style,
            at_ms,
            delay,
            shown: false,
            id,
            first_row: 0,
            capture,
            fallback: false,
            notice: None,
        };
        Self::arrange(&mut a, 0, true);
        self.active = Some(a);
        if delay == 0 {
            self.show(ui);
        } else {
            ui.after(delay, TIMER_SHOW);
        }
        self.request_missing_icons(ops);
    }

    /// 会话输入（按键、松开按住键、浮层鼠标事件）；没有会话时忽略。
    pub fn on_input(
        &mut self,
        cfg: &Config,
        input: Input,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        if self.tabs.is_some() {
            self.tabs_input(input, ops, ui);
            return;
        }
        let Some(a) = self.active.as_mut() else {
            return;
        };
        let before = (
            Self::selected_id(&a.session),
            a.session.quit_prompt().cloned(),
        );
        // 自动重复的 Q 不算按下（核心会忽略），不重新登记。
        let quit_key = matches!(
            input,
            Input::Key {
                key: NavKey::Action(ActionKey::Quit),
                repeat: false,
                ..
            }
        );
        let outputs = a.session.input(input);
        // 按 Q 开始（或对同一项重新开始）确认时都要登记到期通知。
        if quit_key && a.session.quit_prompt().is_some() {
            ui.after((QUIT_CONFIRM_MS + 10) as u32, TIMER_QUIT_PROMPT);
        }
        // W 关闭成功：立即按新快照刷新，让下一条输入（例如紧接着的松开）看到去掉该窗口后的列表，
        // 不等窗口变化通知。关闭没完成（保存提示等）时快照里仍有它，列表不变。
        if self.apply(outputs, before, ops, ui) {
            self.on_windows_changed(cfg, ops, ui);
        }
    }

    /// 定时器到点：显示浮层、Q 提示到期、标签读取截止或底部临时提示到期。
    pub fn on_timer(
        &mut self,
        cfg: &Config,
        token: u32,
        now_ms: u64,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        if self.tabs.is_some() {
            self.tabs_timer(token, now_ms, ops, ui);
            return;
        }
        match token {
            // 只认本会话到期的显示：上一会话排队未处理的同一 token 不能让浮层提前出现；早到时按剩余时间重新登记。
            TIMER_SHOW => {
                let Some(a) = self.active.as_ref().filter(|a| !a.shown) else {
                    return;
                };
                let due = a.at_ms + u64::from(a.delay);
                if now_ms >= due {
                    self.show(ui);
                } else {
                    ui.after((due - now_ms) as u32, TIMER_SHOW);
                }
            }
            TIMER_QUIT_PROMPT => {
                self.on_input(cfg, Input::Tick { now_ms }, ops, ui);
                // 早到（上一会话残留的到点通知）时提示仍在：按剩余时间重新登记。
                if let Some(d) = self.active.as_ref().and_then(|a| a.session.quit_deadline()) {
                    ui.after((d.saturating_sub(now_ms) + 10) as u32, TIMER_QUIT_PROMPT);
                }
            }
            TIMER_NOTICE => {
                let Some(a) = self.active.as_mut() else {
                    return;
                };
                let Some(tabs_mode::Notice { due: Some(due), .. }) = a.notice else {
                    return;
                };
                if now_ms < due {
                    ui.after((due - now_ms) as u32, TIMER_NOTICE);
                    return;
                }
                a.notice = None;
                // 底部一行让出来：按新排布重算导航行，视口保持。
                Self::arrange(a, 0, false);
                if a.shown {
                    self.show(ui);
                }
            }
            _ => {}
        }
    }

    /// 会话期间窗口有变化：用打开时冻结的上下文重建列表并合并，补充变化跟踪与缺少的图标。
    pub fn on_windows_changed(
        &mut self,
        cfg: &Config,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        if self.tabs.is_some() {
            self.tabs_windows_changed(cfg, ops, ui);
            return;
        }
        let Some((set, frontmost, display_id)) = self
            .active
            .as_ref()
            .map(|a| (a.set, a.frontmost.clone(), a.display.id))
        else {
            return;
        };
        // 浮层所在显示器按 id 重新定位（拔插或重排后下标与坐标都可能变化），已断开时结束会话。
        let displays = ops.displays();
        let Some(display_index) = displays.iter().position(|d| d.id == display_id) else {
            log::info!("switcher: 浮层所在的显示器已断开，结束会话");
            self.end(ui);
            return;
        };
        let display = displays[display_index].clone();
        let snap = ops.snapshot();
        self.recency.observe(&snap);
        self.remember(&snap);
        let items = self.build(cfg, set, &snap, frontmost.as_deref(), display_index);
        let Some(a) = self.active.as_mut() else {
            return;
        };
        a.display_index = display_index;
        let moved = a.display != display;
        a.display = display;
        let before = (
            Self::selected_id(&a.session),
            a.session.quit_prompt().cloned(),
        );
        let mut outputs = a.session.input(Input::Refresh { items });
        // 列表没变但显示器位置、尺寸或缩放变了：按新坐标重画。
        if moved && !outputs.contains(&Output::Redraw) {
            outputs.push(Output::Redraw);
        }
        // 列表或显示器变了：按新排布重算导航行，视口保持（选中项变化时由 apply 跟随）。
        if !a.session.items().is_empty() {
            Self::arrange(a, 0, false);
            log_items(&a.session);
        }
        ui.track_changes(&pids(&snap));
        self.apply(outputs, before, ops, ui);
        self.request_missing_icons(ops);
    }

    /// 一批图标返回：清除请求中的标记，只缓存仍在最近快照里的应用的位图；浮层已显示且本批有当前列表里的应用时重画。
    pub fn on_icons(
        &mut self,
        batch: IconBatch,
        _ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        for app in &batch.requested {
            self.pending.remove(app);
        }
        log::info!(
            "switcher: icons ready got={}/{} session={}",
            batch.icons.len(),
            batch.requested.len(),
            self.active.as_ref().map_or(0, |a| a.id)
        );
        let mut relevant = false;
        for (app, bm) in batch.icons {
            if !self.apps.contains(&app) {
                continue;
            }
            relevant |= self
                .active
                .as_ref()
                .is_some_and(|a| a.session.items().iter().any(|i| i.app == app))
                || self.tabs_use_icon(&app);
            self.icons.insert(app, bm);
        }
        if !relevant {
            return;
        }
        if self.active.as_ref().is_some_and(|a| a.shown) {
            self.show(ui);
        } else if self.tabs_shown() {
            self.show_tabs(ui, tabs_mode::Frame::Plain);
        }
    }

    /// 浮层滚轮 `rows` 行（正数显示更靠后的行）：只在两种新样式下滚动视口并重画，选中项不变；应用图标样式忽略。
    pub fn on_scroll(&mut self, rows: i32, ui: &mut impl SwitcherUi) {
        if self.tabs.is_some() {
            self.tabs_scroll(rows, ui);
            return;
        }
        let Some(a) = self.active.as_mut().filter(|a| a.style != Style::Icons) else {
            return;
        };
        let before = a.first_row;
        Self::arrange(a, rows, false);
        if a.first_row != before && a.shown {
            self.show(ui);
        }
    }

    /// 平台报告缩略图会话 `session` 的截取许可：只认当前预览会话，记下结果供菜单提示；拒绝时写权限日志（每会话至多一行）。
    pub fn on_capture_access(&mut self, session: u64, granted: bool) {
        if self.previews != Some(session) {
            return;
        }
        self.access = Some(granted);
        if !granted {
            self.note_denied(session);
        }
    }

    /// 菜单是否提示缩略图需要屏幕录制权限：某一套为缩略图，且最近一次截取许可为拒绝或当前未授权。
    pub fn capture_blocked(&self, cfg: &Config, ops: &impl SwitcherOps) -> bool {
        cfg.switcher
            .sets
            .iter()
            .any(|s| s.style == Style::Thumbnails)
            && (self.access == Some(false) || !ops.screen_capture_allowed())
    }

    /// 本会话不能截取：写一行权限日志（每会话至多一行）。
    fn note_denied(&mut self, session: u64) {
        if self.noted != session {
            self.noted = session;
            log::info!("switcher: 缩略图需要屏幕录制权限，按图标显示");
        }
    }

    /// 本帧的浮层内容（排布前；排布与绘制共用）：回退的窗口列表换上回退提示、上下箭头与底部临时提示。
    fn model(a: &Active) -> OverlayModel {
        let mut m = overlay_model(
            &a.session,
            a.show_hints,
            cfg!(windows),
            &a.display,
            a.style,
            a.lang,
        );
        if a.fallback {
            m.hint = a.show_hints.then(|| i18n::FALLBACK_HINT.text(a.lang));
            m.arrows = true;
            m.prompt = a.notice.map(|n| n.label.text(a.lang).to_owned());
        }
        m
    }

    /// 按当前这一帧的排布写入导航行与视口。两种新样式取排布的行：首个可见行先加 `scroll` 行（负数到 0 为止），
    /// 再截到有效范围，`follow` 时做最小滚动让选中项可见；应用图标样式按列数。视口变化时写日志。
    fn arrange(a: &mut Active, scroll: i32, follow: bool) {
        let m = Self::model(a);
        let want = a.first_row.saturating_add_signed(scroll as isize);
        match style_layout(&m, want, follow.then(|| a.session.selected())) {
            Some(l) => {
                a.session.set_rows(&l.rows);
                if l.first_row != a.first_row {
                    a.first_row = l.first_row;
                    log::info!(
                        "switcher: viewport session={} first_row={}",
                        a.id,
                        a.first_row
                    );
                }
            }
            None => a.session.set_columns(m.columns),
        }
    }

    /// 是否启用（已授权且未暂停）；变为 false 时如有会话则走结束流程。
    pub fn set_enabled(&mut self, enabled: bool, ui: &mut impl SwitcherUi) {
        self.enabled = enabled;
        if !enabled && self.is_active() {
            log::info!("switcher: 已停用，结束会话");
            self.end(ui);
        }
    }

    /// 是否有进行中的会话。
    pub fn is_active(&self) -> bool {
        self.active.is_some() || self.tabs.is_some()
    }

    /// 设置已更改：按取消结束进行中的会话，不切换。
    pub fn cancel(&mut self, ui: &mut impl SwitcherUi) {
        if self.is_active() {
            log::info!("switcher: 设置已更改，结束会话");
            self.end(ui);
        }
    }

    /// 平台中断了会话（键盘钩子失效后重装）：结束，不切换。
    pub fn on_aborted(&mut self, ui: &mut impl SwitcherUi) {
        if self.is_active() {
            log::info!("switcher: 会话被平台中断");
            self.end(ui);
        }
    }

    /// 焦点窗口变化：记为最近使用（锁屏期间不记）；标签模式进行中时一并交给它（含未知焦点）。
    pub fn on_focus(&mut self, key: Option<WindowKey>, ui: &mut impl SwitcherUi) {
        if let Some(k) = key
            && !self.locked
        {
            self.recency.touch_window(k);
        }
        self.tabs_focus(key, ui);
    }

    /// 前台应用变化：记为应用最近使用（只用于无窗口应用的排序）；为空时忽略。
    /// 前台应用变化：记入最近使用；它的图标不在缓存里（多半是刚启动的应用）时提前取图标。
    pub fn on_foreground_app(&mut self, app: &str, ops: &impl SwitcherOps) {
        if app.is_empty() {
            return;
        }
        self.recency.touch_app(app);
        if self.icons.contains_key(app)
            || self.pending.contains(app)
            || self.foreground_misses.contains(app)
        {
            return;
        }
        self.prefetch_icons(ops);
        if !self.apps.contains(app) {
            self.foreground_misses.insert(app.to_owned());
        }
    }

    /// 在没有会话时按当前快照为缺图标的应用在后台取图标（常驻程序启动时、前台换到还没有图标的应用时）：
    /// 打开切换器时图标多半已在缓存里，不必先画占位文字。停用或会话进行中不做，会话自己会补取。
    pub fn prefetch_icons(&mut self, ops: &impl SwitcherOps) {
        if !self.enabled || self.is_active() {
            return;
        }
        let snap = ops.snapshot();
        self.remember(&snap);
        let mut want: Vec<(AppId, String)> = Vec::new();
        let records = snap
            .windows
            .iter()
            .map(|w| (&w.app, &w.icon_path))
            .chain(snap.windowless_apps.iter().map(|a| (&a.app, &a.icon_path)));
        for (app, path) in records {
            if !self.icons.contains_key(app)
                && !self.pending.contains(app)
                && !want.iter().any(|(a, _)| a == app)
            {
                want.push((app.clone(), path.clone()));
            }
        }
        if want.is_empty() {
            return;
        }
        log::info!("switcher: icons prefetch n={}", want.len());
        self.pending.extend(want.iter().map(|(app, _)| app.clone()));
        ops.request_icons(want);
    }

    /// 平台报告过的窗口已不存在：删除它的最近使用记录。图标留到应用退出时释放：应用关掉最后一个窗口
    /// 后仍在运行，下次打开切换器不必重新取图标。
    /// 会话列表里有它、或它属于列表里某个合并项的应用时立即按新快照刷新（不等合并的窗口变化通知），
    /// 松开时不会切向或排列已销毁的窗口。
    pub fn on_window_gone(
        &mut self,
        key: WindowKey,
        cfg: &Config,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        // 合并项里不是代表的窗口不在列表项里，按它所属的应用认（窗口数、要排列的窗口都要更新）。
        let app = self.window_app.get(&key).map(|(_, app)| app);
        let listed = self.active.as_ref().is_some_and(|a| {
            a.session
                .items()
                .iter()
                .any(|i| i.id == ItemId::Window(key) || (i.by_app && Some(&i.app) == app))
        });
        self.recency.forget_window(key);
        self.window_app.remove(&key);
        if listed {
            self.on_windows_changed(cfg, ops, ui);
        }
    }

    /// 应用进程退出：删除该 pid 的窗口的最近使用记录；同一应用已没有其他已知 pid 时删除应用记录并释放图标。
    /// 会话列表里有该进程的项（窗口或无窗口应用）时立即按新快照刷新，松开时不会切向已退出的进程。
    pub fn on_app_exited(
        &mut self,
        pid: u32,
        cfg: &Config,
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) {
        let listed = self.active.as_ref().is_some_and(|a| {
            a.session.items().iter().any(|i| match i.id {
                ItemId::App(p) => p == pid,
                ItemId::Window(k) => self.window_app.get(&k).is_some_and(|(p, _)| *p == pid),
            })
        });
        let gone: Vec<WindowKey> = self
            .window_app
            .iter()
            .filter(|(_, (p, _))| *p == pid)
            .map(|(k, _)| *k)
            .collect();
        for k in gone {
            self.recency.forget_window(k);
            self.window_app.remove(&k);
        }
        if let Some(app) = self.pid_app.remove(&pid)
            && !self.pid_app.values().any(|a| *a == app)
        {
            self.recency.forget_app(&app);
            self.icons.remove(&app);
            self.apps.remove(&app);
        }
        if listed {
            self.on_windows_changed(cfg, ops, ui);
        }
    }

    /// 锁屏或解锁；锁屏时结束进行中的会话，不切换。
    pub fn on_screen_locked(&mut self, locked: bool, ui: &mut impl SwitcherUi) {
        self.locked = locked;
        if locked && self.is_active() {
            log::info!("switcher: 锁屏，结束会话");
            self.end(ui);
        }
    }

    /// 记下快照里的应用与 pid、窗口的对应关系（替换上一次的），并释放已不在快照里的应用的图标。
    fn remember(&mut self, snap: &Snapshot) {
        self.apps = snap
            .windows
            .iter()
            .map(|w| w.app.clone())
            .chain(snap.windowless_apps.iter().map(|a| a.app.clone()))
            .collect();
        self.pid_app = snap
            .windows
            .iter()
            .map(|w| (w.pid, w.app.clone()))
            .chain(snap.windowless_apps.iter().map(|a| (a.pid, a.app.clone())))
            .collect();
        self.window_app = snap
            .windows
            .iter()
            .map(|w| (w.key, (w.pid, w.app.clone())))
            .collect();
        // 快照里已没有的应用释放图标（打开与每次刷新都对账）。
        self.icons.retain(|app, _| self.apps.contains(app));
    }

    /// 用第 `set` 套设置与冻结的上下文建列表；`hidden_apps` 取 `hide = true` 的例外。
    fn build(
        &self,
        cfg: &Config,
        set: usize,
        snap: &Snapshot,
        frontmost: Option<&str>,
        display_index: usize,
    ) -> Vec<Item> {
        let Some(set_cfg) = cfg.switcher.sets.get(set) else {
            return Vec::new();
        };
        let hidden: Vec<String> = cfg
            .exceptions
            .iter()
            .filter(|e| e.hide)
            .map(|e| e.app.clone())
            .collect();
        let ctx = ListContext {
            frontmost_app: frontmost,
            switcher_display: Some(display_index),
            hidden_apps: &hidden,
        };
        build_list(snap, set_cfg, &ctx, &self.recency)
    }

    /// 当前选中项的标识。
    fn selected_id(s: &Session) -> ItemId {
        s.items()[s.selected()].id.clone()
    }

    /// 执行会话输出；会话仍在时记录选中变化，需要时重画。返回会话仍在且其中有 W 关闭成功（调用方随即刷新列表）。
    fn apply(
        &mut self,
        outputs: Vec<Output>,
        before: (ItemId, Option<ItemId>),
        ops: &impl SwitcherOps,
        ui: &mut impl SwitcherUi,
    ) -> bool {
        let mut redraw = false;
        let mut closed = false;
        for o in outputs {
            match o {
                Output::Redraw => redraw = true,
                Output::SwitchTo(id) => {
                    // 合并项：切换成功后把同一应用的其他窗口排到它后面；结束会话前先取出（鼠标点的项可能不是选中项）。
                    let behind = self
                        .active
                        .as_ref()
                        .and_then(|a| a.session.items().iter().find(|i| i.id == id))
                        .map(|i| i.raise_also.clone())
                        .unwrap_or_default();
                    self.end(ui);
                    log::info!("switcher: switch to {id:?}");
                    match ops.activate(&id) {
                        Err(e) => log::warn!("switcher: 切换到 {id:?} 失败：{e}"),
                        Ok(()) => {
                            if let ItemId::Window(front) = id
                                && !behind.is_empty()
                            {
                                ops.raise_behind(front, &behind);
                            }
                        }
                    }
                    return false;
                }
                Output::Close => {
                    self.end(ui);
                    return false;
                }
                Output::Perform(action, id) => {
                    let r = ops.perform(action, &id);
                    log::info!("switcher: perform {action:?} {id:?} → {r:?}");
                    closed |= action == ActionKey::Close && r.is_ok();
                }
            }
        }
        let Some(a) = self.active.as_mut() else {
            return false;
        };
        let selected = Self::selected_id(&a.session);
        let moved = selected != before.0;
        if moved {
            log::info!("switcher: selected {selected:?}");
        }
        // 选中项变化时让它可见；Q 提示出现或消失改变底部占位，按新排布重算导航行（视口保持）。
        if moved || a.session.quit_prompt() != before.1.as_ref() {
            Self::arrange(a, 0, moved);
        }
        if redraw && a.shown {
            self.show(ui);
        }
        closed
    }

    /// 显示或重画浮层；第一次显示时把触发到可见的耗时（`shown_ms`，以及拆开的 `prep_ms`、`draw_ms`）写进日志。
    fn show(&mut self, ui: &mut impl SwitcherUi) {
        let SwitcherController { active, icons, .. } = self;
        let Some(a) = active.as_mut() else { return };
        let mut model = Self::model(a);
        model.layout = style_layout(&model, a.first_row, None);
        model.capture = a.capture;
        let tile_icons: Vec<Option<Arc<Bitmap>>> = model
            .tiles
            .iter()
            .map(|t| icons.get(&t.app).cloned())
            .collect();
        let submit = tabtile_platform::now_ms();
        let Some(visible) = ui.show_overlay(&model, &tile_icons) else {
            // 用户看不到浮层时不能继续会话（松开或按键会在看不到选中项的情况下切换或执行操作）。
            log::error!("switcher: 浮层显示失败，结束会话");
            self.end(ui);
            return;
        };
        tabs_mode::start_notice(&mut a.notice, visible, ui);
        if !a.shown {
            a.shown = true;
            let base = a.at_ms + u64::from(a.delay);
            let style = match a.style {
                Style::Icons => "icons",
                Style::Thumbnails => "thumbnails",
                Style::List => "list",
            };
            let n = model.tiles.len();
            let (rows, first, last) = match &model.layout {
                Some(l) => (
                    l.rows.len(),
                    l.items.iter().position(Option::is_some).unwrap_or(0),
                    l.items.iter().rposition(Option::is_some).unwrap_or(0),
                ),
                // 应用图标样式放不下全部行时只显示其中一页，日志记实际可见的项。
                None => {
                    let (first_row, visible) = icons_view(&model);
                    let last = ((first_row + visible) * model.columns).min(n) - 1;
                    (n.div_ceil(model.columns), first_row * model.columns, last)
                }
            };
            log::info!(
                "switcher: shown shown_ms={} prep_ms={} draw_ms={} session={} style={style} rows={rows} visible={first}..{last}",
                visible.saturating_sub(base),
                submit.saturating_sub(base),
                visible.saturating_sub(submit),
                a.id
            );
        }
    }

    /// 为当前列表里缺图标、且不在请求中的应用合并发起一次取图标请求。
    fn request_missing_icons(&mut self, ops: &impl SwitcherOps) {
        let Some(a) = self.active.as_ref() else {
            return;
        };
        let mut want: Vec<(AppId, String)> = Vec::new();
        for it in a.session.items() {
            if !self.icons.contains_key(&it.app)
                && !self.pending.contains(&it.app)
                && !want.iter().any(|(app, _)| *app == it.app)
            {
                want.push((it.app.clone(), it.icon_path.clone()));
            }
        }
        if want.is_empty() {
            return;
        }
        // 缓存缺图标时浮层先画占位文字，这行与 `icons ready` 的时间差即占位显示的时长。
        log::info!("switcher: icons request n={} session={}", want.len(), a.id);
        self.pending.extend(want.iter().map(|(app, _)| app.clone()));
        ops.request_icons(want);
    }

    /// 结束流程（窗口列表与标签模式共用）：取消切换器的定时器（不碰检查新版本的 3），已显示时隐藏浮层，
    /// 结束平台侧会话。没有会话时（例如拒绝打开）同样通知平台结束；标签模式封存时已结束过捕获，不再通知。
    fn end(&mut self, ui: &mut impl SwitcherUi) {
        let a = self.active.take();
        let t = self.tabs.take();
        if a.is_some() || t.is_some() {
            log::info!("switcher: end session");
        }
        let shown = a.is_some_and(|a| a.shown) || t.as_ref().is_some_and(|t| t.shown());
        for token in [
            TIMER_SHOW,
            TIMER_QUIT_PROMPT,
            TIMER_TABS,
            TIMER_TAB_BUSY,
            TIMER_NOTICE,
        ] {
            ui.cancel(token);
        }
        if shown {
            ui.hide_overlay();
        }
        if let Some(s) = self.previews.take() {
            ui.end_previews(s);
        }
        if !t.is_some_and(|t| t.capture_ended()) {
            ui.end_session();
        }
    }

    /// 诊断与测试：缓存的图标数。
    pub fn icon_cache_len(&self) -> usize {
        self.icons.len()
    }

    /// 诊断与测试：最近使用记录的条数。
    pub fn recency_len(&self) -> usize {
        self.recency.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeSwitcherOps, FakeUi, display};
    use tabtile_core::switcher::{AppRecord, NavKey, OnRelease, ScreenScope, WindowRecord};

    /// 窗口记录：标题为 `t{key}`，在第 0 屏、当前桌面。
    fn wr(key: u64, pid: u32, app: &str) -> WindowRecord {
        WindowRecord {
            key,
            pid,
            app: app.into(),
            app_name: app.to_uppercase(),
            icon_path: format!("/{app}"),
            title: format!("t{key}"),
            minimized: false,
            fullscreen: false,
            app_hidden: false,
            on_current_desktop: Some(true),
            display: Some(0),
            size: (0, 0),
        }
    }

    fn snap(windows: Vec<WindowRecord>) -> Snapshot {
        Snapshot {
            windows,
            ..Default::default()
        }
    }

    /// 默认配置：显示延迟 0、松开即切换。
    fn cfg() -> Config {
        Config::default()
    }

    fn cfg_with(delay: u32, keep_open: bool) -> Config {
        let mut c = Config::default();
        c.switcher.show_delay_ms = delay;
        if keep_open {
            c.switcher.sets[0].on_release = OnRelease::KeepOpen;
        }
        c
    }

    /// 按 `order`（最近使用在前）设置最近使用记录。
    fn touch(c: &mut SwitcherController, order: &[u64]) {
        for k in order.iter().rev() {
            c.on_focus(Some(*k), &mut FakeUi::default());
        }
    }

    fn key(k: NavKey, now_ms: u64) -> Input {
        Input::Key {
            key: k,
            repeat: false,
            now_ms,
        }
    }

    fn three() -> Snapshot {
        snap(vec![wr(1, 10, "a"), wr(2, 20, "b"), wr(3, 30, "c")])
    }

    #[test]
    fn opens_with_second_selected() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        touch(&mut c, &[1, 2, 3]);
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        let m = ui.shown.last().expect("显示延迟 0 时立即显示");
        assert_eq!(m.selected, 1);
        assert_eq!(m.title, "t2");
    }

    #[test]
    fn quick_tap_switches_without_showing() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        touch(&mut c, &[1, 2, 3]);
        let cfg = cfg_with(200, false);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert!(ui.calls.contains(&"after(200,1)".to_owned()));
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(2))"]);
        assert!(ui.shown.is_empty());
        for call in ["cancel(1)", "cancel(2)", "end"] {
            assert!(
                ui.calls.contains(&call.to_owned()),
                "{call} in {:?}",
                ui.calls
            );
        }
    }

    #[test]
    fn open_touches_focused_window_first() {
        let mut s = snap(vec![wr(1, 10, "a"), wr(2, 20, "b")]);
        s.focused_window = Some(2);
        let ops = FakeSwitcherOps::new(vec![s]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        let apps: Vec<&str> = ui.shown[0].tiles.iter().map(|t| t.app.as_str()).collect();
        assert_eq!(apps, ["b", "a"]);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(1))"]);
    }

    #[test]
    fn track_changes_on_open_and_refresh() {
        let more = snap(vec![
            wr(1, 10, "a"),
            wr(2, 20, "b"),
            wr(3, 30, "c"),
            wr(4, 40, "d"),
        ]);
        let ops = FakeSwitcherOps::new(vec![three(), more]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(ui.tracked, vec![vec![10, 20, 30]]);
        c.on_windows_changed(&cfg, &ops, &mut ui);
        assert_eq!(ui.tracked.last().unwrap(), &vec![10, 20, 30, 40]);
    }

    #[test]
    fn lock_during_session_ends() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg_with(0, true), Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_screen_locked(true, &mut ui);
        assert!(ui.calls.contains(&"end".to_owned()) && ui.calls.contains(&"hide".to_owned()));
        assert!(ops.calls().is_empty());
    }

    #[test]
    fn release_before_open_handled() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        touch(&mut c, &[1, 2, 3]);
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(2))"]);
        assert!(ui.calls.contains(&"end".to_owned()) && ui.calls.contains(&"hide".to_owned()));
    }

    #[test]
    fn keep_open_with_delay_shows_after_release() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(200, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert!(ops.calls().is_empty() && ui.shown.is_empty());
        c.on_timer(&cfg, TIMER_SHOW, 200, &ops, &mut ui);
        assert_eq!(ui.shown.len(), 1);
    }

    #[test]
    fn rejected_open_ends_session() {
        // 快照为空。
        let ops = FakeSwitcherOps::new(vec![snap(vec![])]);
        let mut ui = FakeUi::default();
        SwitcherController::new().on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert!(ui.calls.contains(&"end".to_owned()) && ui.shown.is_empty());
        // 锁屏。
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_screen_locked(true, &mut ui);
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert!(ui.calls.contains(&"end".to_owned()) && ui.shown.is_empty());
        // 不存在的套号。
        let mut ui = FakeUi::default();
        SwitcherController::new().on_open((&cfg(), Lang::Zh), 5, false, 0, &ops, &mut ui);
        assert!(ui.calls.contains(&"end".to_owned()) && ui.shown.is_empty());
    }

    #[test]
    fn reopen_same_set_steps_forward() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        touch(&mut c, &[1, 2, 3]);
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_open((&cfg, Lang::Zh), 0, false, 10, &ops, &mut ui);
        assert_eq!(ui.shown.last().unwrap().selected, 2);
    }

    #[test]
    fn refresh_updates_titles_and_keeps_selection() {
        let mut changed = snap(vec![wr(1, 10, "a"), wr(2, 20, "b")]);
        changed.windows[1].title = "新标题".into();
        let ops = FakeSwitcherOps::new(vec![three(), changed]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        touch(&mut c, &[1, 2, 3]);
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_windows_changed(&cfg, &ops, &mut ui);
        let m = ui.shown.last().unwrap();
        assert_eq!(
            (m.tiles.len(), m.selected, m.title.as_str()),
            (2, 1, "新标题")
        );
    }

    #[test]
    fn aborted_session_cleans_up() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_aborted(&mut ui);
        for call in ["cancel(1)", "cancel(2)", "hide", "end"] {
            assert!(
                ui.calls.contains(&call.to_owned()),
                "{call} in {:?}",
                ui.calls
            );
        }
        assert!(ops.calls().is_empty());
        // 会话已结束：之后的松开不切换。
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert!(ops.calls().is_empty());
    }

    #[test]
    fn quit_prompt_timer() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Quit), 1000),
            &ops,
            &mut ui,
        );
        assert!(ui.calls.contains(&format!(
            "after({},{TIMER_QUIT_PROMPT})",
            QUIT_CONFIRM_MS + 10
        )));
        assert!(ui.shown.last().unwrap().prompt.is_some());
        c.on_timer(
            &cfg,
            TIMER_QUIT_PROMPT,
            1000 + QUIT_CONFIRM_MS + 10,
            &ops,
            &mut ui,
        );
        assert!(ui.shown.last().unwrap().prompt.is_none());
        assert!(ops.calls().is_empty(), "提示到期不退出应用");
    }

    #[test]
    fn icon_batch_clears_pending_even_on_failure() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(ops.icon_requests(), vec![vec!["a", "b", "c"]]);
        c.on_icons(ops.batch(&["a", "b", "c"], &["a"]), &ops, &mut ui);
        assert_eq!(c.icon_cache_len(), 1);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(ops.icon_requests().last().unwrap(), &vec!["b", "c"]);
    }

    #[test]
    fn late_icon_for_exited_app_dropped() {
        // 退出后的快照里已没有进程 20（会话中退出会立即刷新）。
        let after = snap(vec![wr(1, 10, "a"), wr(3, 30, "c")]);
        let ops = FakeSwitcherOps::new(vec![three(), after]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_app_exited(20, &cfg(), &ops, &mut ui);
        c.on_icons(ops.batch(&["a", "b", "c"], &["a", "b"]), &ops, &mut ui);
        assert_eq!(c.icon_cache_len(), 1, "已退出的 b 的图标不缓存");
    }

    #[test]
    fn icon_cache_released_on_app_exit() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_icons(ops.batch(&["a", "b", "c"], &["a", "b"]), &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert_eq!(c.icon_cache_len(), 2);
        c.on_app_exited(10, &cfg(), &ops, &mut ui);
        assert_eq!(c.icon_cache_len(), 1);
    }

    #[test]
    fn app_exit_keeps_shared_app_resources() {
        let ops = FakeSwitcherOps::new(vec![snap(vec![wr(1, 10, "x"), wr(2, 20, "x")])]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_icons(ops.batch(&["x"], &["x"]), &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        let before = c.recency_len();
        c.on_app_exited(10, &cfg(), &ops, &mut ui);
        assert_eq!((c.recency_len(), c.icon_cache_len()), (before - 1, 1));
        c.on_app_exited(20, &cfg(), &ops, &mut ui);
        assert_eq!(c.icon_cache_len(), 0);
    }

    #[test]
    fn app_exit_with_windowless_survivor() {
        for order in [[10u32, 20], [20, 10]] {
            let mut s = snap(vec![wr(1, 10, "x")]);
            s.windowless_apps = vec![AppRecord {
                pid: 20,
                app: "x".into(),
                app_name: "X".into(),
                icon_path: "/x".into(),
            }];
            let ops = FakeSwitcherOps::new(vec![s]);
            let mut ui = FakeUi::default();
            let mut c = SwitcherController::new();
            c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
            c.on_icons(ops.batch(&["x"], &["x"]), &ops, &mut ui);
            c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
            c.on_app_exited(order[0], &cfg(), &ops, &mut ui);
            assert_eq!(c.icon_cache_len(), 1, "{order:?}");
            c.on_app_exited(order[1], &cfg(), &ops, &mut ui);
            assert_eq!(c.icon_cache_len(), 0, "{order:?}");
        }
    }

    #[test]
    fn refresh_drops_window_moved_to_other_screen() {
        let mut moved = three();
        moved.windows[2].display = Some(1);
        let mut ops = FakeSwitcherOps::new(vec![three(), moved]);
        *ops.displays.borrow_mut() = vec![display(0, 1000), display(1000, 1000)];
        ops.cursor = Some(0);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        touch(&mut c, &[1, 2, 3]);
        let mut cfg = cfg_with(0, true);
        cfg.switcher.sets[0].screens = ScreenScope::SwitcherScreen;
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(ui.shown[0].tiles.len(), 3);
        c.on_windows_changed(&cfg, &ops, &mut ui);
        let m = ui.shown.last().unwrap();
        assert_eq!((m.tiles.len(), m.title.as_str()), (2, "t2"));
    }

    #[test]
    fn icon_for_new_app_requested_on_refresh_and_redrawn() {
        let more = snap(vec![
            wr(1, 10, "a"),
            wr(2, 20, "b"),
            wr(3, 30, "c"),
            wr(4, 40, "x"),
        ]);
        let ops = FakeSwitcherOps::new(vec![three(), more]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_icons(ops.batch(&["a", "b", "c"], &["a", "b", "c"]), &ops, &mut ui);
        c.on_windows_changed(&cfg, &ops, &mut ui);
        assert_eq!(ops.icon_requests().last().unwrap(), &vec!["x"]);
        let (shows, selected) = (ui.shown.len(), ui.shown.last().unwrap().selected);
        c.on_icons(ops.batch(&["x"], &["x"]), &ops, &mut ui);
        assert_eq!(ui.shown.len(), shows + 1);
        assert_eq!(ui.shown.last().unwrap().selected, selected);
    }

    #[test]
    fn open_while_disabled_ends_session() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.set_enabled(false, &mut ui);
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert!(
            ui.calls.contains(&"end".to_owned()) && ui.shown.is_empty() && ops.calls().is_empty()
        );
    }

    #[test]
    fn disable_during_session_ends() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg_with(0, true), Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.set_enabled(false, &mut ui);
        assert!(ui.calls.contains(&"end".to_owned()) && ui.calls.contains(&"hide".to_owned()));
        assert!(ops.calls().is_empty());
    }

    #[test]
    fn window_gone_forgets_recency() {
        let mut c = SwitcherController::new();
        touch(&mut c, &[1, 2]);
        assert_eq!(c.recency_len(), 2);
        let ops = FakeSwitcherOps::new(vec![three()]);
        c.on_window_gone(1, &cfg(), &ops, &mut FakeUi::default());
        assert_eq!(c.recency_len(), 1);
    }

    #[test]
    fn icon_kept_when_last_window_gone() {
        // 图标在应用退出时才释放；应用关掉最后一个窗口仍在运行，下次打开不应再先画占位文字。
        let ops = FakeSwitcherOps::new(vec![snap(vec![
            wr(1, 10, "x"),
            wr(2, 10, "x"),
            wr(3, 30, "y"),
        ])]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_icons(ops.batch(&["x", "y"], &["x", "y"]), &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        c.on_window_gone(1, &cfg(), &ops, &mut ui);
        c.on_window_gone(2, &cfg(), &ops, &mut ui);
        assert_eq!(c.icon_cache_len(), 2);
        c.on_app_exited(10, &cfg(), &ops, &mut ui);
        assert_eq!(c.icon_cache_len(), 1, "应用退出才释放");
    }

    #[test]
    fn prefetch_requests_missing_icons_once() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.prefetch_icons(&ops);
        assert_eq!(ops.icon_requests(), vec![vec!["a", "b", "c"]]);
        c.prefetch_icons(&ops);
        assert_eq!(ops.icon_requests().len(), 1, "请求中的不再重复请求");
        c.on_icons(ops.batch(&["a", "b", "c"], &["a", "b", "c"]), &ops, &mut ui);
        assert_eq!(c.icon_cache_len(), 3);
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(ops.icon_requests().len(), 1, "打开时图标已在缓存里");
    }

    #[test]
    fn foreground_uncached_app_prefetches() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.prefetch_icons(&ops);
        c.on_icons(ops.batch(&["a", "b", "c"], &["a", "b", "c"]), &ops, &mut ui);
        let shots = || {
            ops.journal
                .borrow()
                .iter()
                .filter(|j| *j == "snapshot")
                .count()
        };
        c.on_foreground_app("b", &ops);
        assert_eq!(shots(), 1, "已缓存的应用不取快照");
        // 新启动的应用 d 成为前台：取快照并补取它的图标。
        ops.snaps.borrow_mut().push_back(snap(vec![
            wr(1, 10, "a"),
            wr(2, 20, "b"),
            wr(3, 30, "c"),
            wr(4, 40, "d"),
        ]));
        c.on_foreground_app("d", &ops);
        assert_eq!(shots(), 2);
        assert_eq!(ops.icon_requests().last().unwrap(), &vec!["d"]);
        // 不在快照里的前台应用（如系统界面）只查一次。
        c.on_foreground_app("z", &ops);
        c.on_foreground_app("z", &ops);
        assert_eq!(shots(), 3);
    }

    #[test]
    fn stale_show_timer_ignored() {
        // 上一会话排队的显示通知（同一 token）不能让新会话在延迟到期前显示。
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(300, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 1000, &ops, &mut ui);
        c.on_timer(&cfg, TIMER_SHOW, 1001, &ops, &mut ui);
        assert!(ui.shown.is_empty(), "延迟未到不显示");
        assert!(
            ui.calls.contains(&"after(299,1)".to_owned()),
            "早到时按剩余时间重设：{:?}",
            ui.calls
        );
        c.on_timer(&cfg, TIMER_SHOW, 1300, &ops, &mut ui);
        assert_eq!(ui.shown.len(), 1);
    }

    #[test]
    fn show_failure_ends_session() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi {
            fail_show: true,
            ..Default::default()
        };
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert!(ui.calls.contains(&"end".to_owned()), "{:?}", ui.calls);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        assert!(ops.calls().is_empty(), "看不到浮层时不切换、不执行操作");
    }

    #[test]
    fn display_reorder_follows_id_and_removal_ends() {
        let on = |d: usize| {
            let mut s = three();
            for w in &mut s.windows {
                w.display = Some(d);
            }
            s
        };
        // 打开时浮层在 id=1000 的屏（下标 1）；刷新时两屏顺序互换，窗口都在新下标 0 上。
        let mut ops = FakeSwitcherOps::new(vec![on(1), on(0), on(0)]);
        *ops.displays.borrow_mut() = vec![display(0, 1000), display(1000, 1000)];
        ops.cursor = Some(1);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let mut cfg = cfg_with(0, true);
        cfg.switcher.sets[0].screens = ScreenScope::SwitcherScreen;
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(ui.shown[0].screen.x, 1000);
        *ops.displays.borrow_mut() = vec![display(1000, 1000), display(0, 1000)];
        c.on_windows_changed(&cfg, &ops, &mut ui);
        assert!(!ui.calls.contains(&"end".to_owned()), "{:?}", ui.calls);
        assert_eq!(
            ui.shown.last().unwrap().tiles.len(),
            3,
            "按显示器 id 重新定位后列表不变"
        );
        // 该屏被拔掉：结束会话。
        *ops.displays.borrow_mut() = vec![display(0, 1000)];
        c.on_windows_changed(&cfg, &ops, &mut ui);
        assert!(ui.calls.contains(&"end".to_owned()) && ui.calls.contains(&"hide".to_owned()));
        assert!(ops.calls().is_empty());
    }

    #[test]
    fn late_icon_after_last_window_gone_kept() {
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(&cfg(), Input::HoldReleased, &ops, &mut ui);
        c.on_window_gone(1, &cfg(), &ops, &mut ui);
        c.on_icons(ops.batch(&["a", "b", "c"], &["a", "b"]), &ops, &mut ui);
        assert_eq!(
            c.icon_cache_len(),
            2,
            "a 没有窗口但仍在运行，迟到的图标照常缓存"
        );
    }

    #[test]
    fn refresh_releases_icons_of_vanished_apps() {
        let ops = FakeSwitcherOps::new(vec![three(), snap(vec![wr(1, 10, "a"), wr(2, 20, "b")])]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_icons(ops.batch(&["a", "b", "c"], &["a", "b", "c"]), &ops, &mut ui);
        c.on_windows_changed(&cfg, &ops, &mut ui);
        assert_eq!(c.icon_cache_len(), 2);
    }

    #[test]
    fn requit_same_item_rearms_prompt_timer() {
        // 第一次提示已过期但 Tick 尚未处理时再按 Q：重新开始确认，并重新登记到期通知。
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Quit), 1000),
            &ops,
            &mut ui,
        );
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Quit), 2600),
            &ops,
            &mut ui,
        );
        let arm = format!("after({},{TIMER_QUIT_PROMPT})", QUIT_CONFIRM_MS + 10);
        assert_eq!(
            ui.calls.iter().filter(|c| **c == arm).count(),
            2,
            "{:?}",
            ui.calls
        );
        assert!(ops.calls().is_empty());
    }

    #[test]
    fn display_geometry_change_redraws() {
        let ops = FakeSwitcherOps::new(vec![three(), three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(ui.shown.last().unwrap().screen.x, 0);
        // 同一块显示器（id 不变）移到 x=500：列表不变也要按新位置重画。
        let mut moved = display(0, 1000);
        moved.frame.x = 500;
        moved.work.x = 500;
        *ops.displays.borrow_mut() = vec![moved];
        c.on_windows_changed(&cfg, &ops, &mut ui);
        assert_eq!(ui.shown.last().unwrap().screen.x, 500);
    }

    #[test]
    fn early_quit_tick_rearms() {
        // 上一会话残留的到点通知早到：提示未过期，按剩余时间重新登记，提示不会一直留着。
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Quit), 1000),
            &ops,
            &mut ui,
        );
        c.on_timer(&cfg, TIMER_QUIT_PROMPT, 1200, &ops, &mut ui);
        let rearm = format!(
            "after({},{TIMER_QUIT_PROMPT})",
            1000 + QUIT_CONFIRM_MS + 10 - 1200
        );
        assert!(ui.calls.contains(&rearm), "{:?}", ui.calls);
        assert!(c.active.as_ref().unwrap().session.quit_prompt().is_some());
    }

    #[test]
    fn held_q_repeat_keeps_prompt_deadline() {
        // 按住 Q 的自动重复被忽略：不重新登记到期通知，提示按第一次按下的时限消失。
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Quit), 1000),
            &ops,
            &mut ui,
        );
        let repeat = Input::Key {
            key: NavKey::Action(ActionKey::Quit),
            repeat: true,
            now_ms: 1400,
        };
        c.on_input(&cfg, repeat, &ops, &mut ui);
        let arms = ui
            .calls
            .iter()
            .filter(|c| c.ends_with(&format!(",{TIMER_QUIT_PROMPT})")))
            .count();
        assert_eq!(arms, 1, "{:?}", ui.calls);
    }

    #[test]
    fn focused_screen_uses_snapshot_focus() {
        // 焦点窗口所在屏：直接用快照里焦点窗口的显示器，不在主线程另读焦点应用（它可能无响应）。
        let mut snap = three();
        snap.windows[1].display = Some(1);
        snap.focused_window = Some(snap.windows[1].key);
        let mut ops = FakeSwitcherOps::new(vec![snap]);
        *ops.displays.borrow_mut() = vec![display(0, 1000), display(1000, 1000)];
        ops.cursor = Some(0);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let mut cfg = cfg_with(0, true);
        cfg.switcher.position = OverlayPosition::FocusedWindowScreen;
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(ui.shown.last().unwrap().screen.x, 1000);
    }

    #[test]
    fn confirmed_quit_clears_prompt_on_overlay() {
        // 应用拒绝退出、窗口还在：确认后的浮层不能停在退出提示上。
        let ops = FakeSwitcherOps::new(vec![three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Quit), 1000),
            &ops,
            &mut ui,
        );
        assert!(ui.shown.last().unwrap().prompt.is_some());
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Quit), 1100),
            &ops,
            &mut ui,
        );
        assert!(ops.calls().iter().any(|c| c.starts_with("perform(Quit")));
        assert!(ui.shown.last().unwrap().prompt.is_none());
    }

    #[test]
    fn close_then_immediate_release_skips_closed_window() {
        // 按 W 关掉选中的 2 后立即松开（窗口变化通知还没到）：要切到 3，不能切向刚关闭的 2。
        let after = snap(vec![wr(1, 10, "a"), wr(3, 30, "c")]);
        let ops = FakeSwitcherOps::new(vec![three(), after]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg();
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Close), 100),
            &ops,
            &mut ui,
        );
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(
            ops.calls(),
            vec!["perform(Close,Window(2))", "activate(Window(3))"]
        );
    }

    #[test]
    fn window_gone_during_session_moves_selection() {
        // Windows 的 W 是异步关闭：关闭后的即时快照仍有 2；随后平台报告 2 已销毁，此时松开要切到 3。
        let after = snap(vec![wr(1, 10, "a"), wr(3, 30, "c")]);
        let ops = FakeSwitcherOps::new(vec![three(), three(), after]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg();
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Close), 100),
            &ops,
            &mut ui,
        );
        c.on_window_gone(2, &cfg, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(
            ops.calls(),
            vec!["perform(Close,Window(2))", "activate(Window(3))"]
        );
    }

    /// 应用 a 的窗口 1、2 与应用 c 的窗口 3。
    fn grouped_snap() -> Snapshot {
        snap(vec![wr(1, 10, "a"), wr(2, 10, "a"), wr(3, 30, "c")])
    }

    /// 第一套开启“同一应用的窗口合并为一项”。
    fn grouped_cfg() -> Config {
        let mut c = cfg();
        c.switcher.sets[0].group_by_app = true;
        c
    }

    /// 打开第一套并选中第一项（默认选中第二项，退一项）。
    fn open_first(
        c: &mut SwitcherController,
        cfg: &Config,
        ops: &FakeSwitcherOps,
        ui: &mut FakeUi,
    ) {
        c.on_open((cfg, Lang::Zh), 0, false, 0, ops, ui);
        c.on_input(cfg, key(NavKey::Prev, 50), ops, ui);
    }

    #[test]
    fn switch_to_group_activates_then_raises_behind() {
        let ops = FakeSwitcherOps::new(vec![grouped_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = grouped_cfg();
        open_first(&mut c, &cfg, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(
            ops.calls(),
            vec!["activate(Window(1))", "raise_behind(1,[2])"]
        );
    }

    #[test]
    fn switch_to_plain_item_does_not_raise() {
        let ops = FakeSwitcherOps::new(vec![grouped_snap()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg();
        open_first(&mut c, &cfg, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(1))"]);
    }

    #[test]
    fn failed_activate_skips_raise() {
        let ops = FakeSwitcherOps::new(vec![grouped_snap()]);
        ops.fail_activate.set(true);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = grouped_cfg();
        open_first(&mut c, &cfg, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(1))"]);
    }

    #[test]
    fn close_representative_keeps_group_selected() {
        // 在合并项上按 W 关掉代表窗口 1 后立即松开：合并项留在原位、改由 2 代表，切到 2。
        let after = snap(vec![wr(2, 10, "a"), wr(3, 30, "c")]);
        let ops = FakeSwitcherOps::new(vec![grouped_snap(), after]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = grouped_cfg();
        open_first(&mut c, &cfg, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Close), 100),
            &ops,
            &mut ui,
        );
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(
            ops.calls(),
            vec!["perform(Close,Window(1))", "activate(Window(2))"]
        );
    }

    #[test]
    fn window_gone_keeps_group_selected() {
        // Windows 的 W 是异步关闭：即时快照仍有 1，随后收到 1 的销毁通知，再松开切到 2。
        let after = snap(vec![wr(2, 10, "a"), wr(3, 30, "c")]);
        let ops = FakeSwitcherOps::new(vec![grouped_snap(), grouped_snap(), after]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = grouped_cfg();
        open_first(&mut c, &cfg, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Close), 100),
            &ops,
            &mut ui,
        );
        c.on_window_gone(1, &cfg, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(
            ops.calls(),
            vec!["perform(Close,Window(1))", "activate(Window(2))"]
        );
    }

    #[test]
    fn window_gone_of_group_member_refreshes() {
        // 合并项里不是代表的窗口 2 在别处被关掉：要按新快照刷新，松开时不再排列已不在的 2。
        let after = snap(vec![wr(1, 10, "a"), wr(3, 30, "c")]);
        let ops = FakeSwitcherOps::new(vec![grouped_snap(), after]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = grouped_cfg();
        open_first(&mut c, &cfg, &ops, &mut ui);
        c.on_window_gone(2, &cfg, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(1))"]);
    }

    #[test]
    fn close_pending_keeps_item() {
        // 关闭还没完成（保存提示等）：快照里仍有 2、也没有销毁通知，松开照常切到 2。
        let ops = FakeSwitcherOps::new(vec![three(), three()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg();
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(
            &cfg,
            key(NavKey::Action(ActionKey::Close), 100),
            &ops,
            &mut ui,
        );
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(
            ops.calls(),
            vec!["perform(Close,Window(2))", "activate(Window(2))"]
        );
    }

    #[test]
    fn last_window_gone_ends_session() {
        let only = snap(vec![wr(1, 10, "a")]);
        let ops = FakeSwitcherOps::new(vec![only, Snapshot::default()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_window_gone(1, &cfg, &ops, &mut ui);
        assert!(ui.calls.contains(&"end".to_owned()), "{:?}", ui.calls);
    }

    #[test]
    fn app_exit_during_session_moves_selection() {
        // 双 Q 退出选中的 2（进程 20）后，平台报告进程退出，随即松开：切到 3，不激活已退出进程的窗口。
        let after = snap(vec![wr(1, 10, "a"), wr(3, 30, "c")]);
        let ops = FakeSwitcherOps::new(vec![three(), after]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg();
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_app_exited(20, &cfg, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(3))"]);
    }

    #[test]
    fn windowless_app_exit_during_session_moves_selection() {
        let mut s = snap(vec![wr(1, 10, "a")]);
        s.windowless_apps = vec![
            AppRecord {
                pid: 20,
                app: "b".into(),
                app_name: "B".into(),
                icon_path: "/b".into(),
            },
            AppRecord {
                pid: 30,
                app: "c".into(),
                app_name: "C".into(),
                icon_path: "/c".into(),
            },
        ];
        let mut after = s.clone();
        after.windowless_apps.remove(0);
        let ops = FakeSwitcherOps::new(vec![s, after]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg();
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_app_exited(20, &cfg, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(App(30))"]);
    }

    #[test]
    fn unselected_app_exit_keeps_selection() {
        let after = snap(vec![wr(1, 10, "a"), wr(2, 20, "b")]);
        let ops = FakeSwitcherOps::new(vec![three(), after]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg();
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_app_exited(30, &cfg, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        assert_eq!(ops.calls(), vec!["activate(Window(2))"]);
    }

    #[test]
    fn last_app_exit_ends_session() {
        let ops = FakeSwitcherOps::new(vec![snap(vec![wr(1, 10, "a")]), Snapshot::default()]);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = cfg_with(0, true);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_app_exited(10, &cfg, &ops, &mut ui);
        assert!(ui.calls.contains(&"end".to_owned()), "{:?}", ui.calls);
    }

    /// 1440×900、缩放 1 的显示器。
    fn wide() -> Display {
        let frame = tabtile_core::geometry::Rect {
            x: 0,
            y: 0,
            w: 1440,
            h: 900,
        };
        Display {
            id: 0,
            frame,
            work: frame,
            scale: 1.0,
        }
    }

    /// `n` 个 1600×1000（宽高比 1.6）的窗口，各属一个应用 `a{k}`。
    fn many(n: u64) -> Snapshot {
        snap(
            (1..=n)
                .map(|k| {
                    let mut w = wr(k, k as u32 * 10, &format!("a{k}"));
                    w.size = (1600, 1000);
                    w
                })
                .collect(),
        )
    }

    /// 第一套为 `style`、显示延迟 `delay` 的配置。
    fn styled(style: Style, delay: u32) -> Config {
        let mut c = cfg_with(delay, false);
        c.switcher.sets[0].style = style;
        c
    }

    /// 按脚本返回 `snap` 的平台替身，显示器为 1440×900。
    fn wide_ops(snap: Snapshot) -> FakeSwitcherOps {
        let ops = FakeSwitcherOps::new(vec![snap]);
        *ops.displays.borrow_mut() = vec![wide()];
        ops
    }

    /// 最后一帧的排布。
    fn last_layout(ui: &FakeUi) -> tabtile_core::switcher::PanelLayout {
        ui.shown
            .last()
            .and_then(|m| m.layout.clone())
            .expect("新样式的每一帧都带排布")
    }

    /// 替身日志里 `item` 出现的次数。
    fn count(journal: &[String], item: &str) -> usize {
        journal.iter().filter(|j| *j == item).count()
    }

    #[test]
    fn rows_ready_before_first_frame() {
        let ops = wide_ops(many(6));
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = styled(Style::Thumbnails, 200);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert!(ui.shown.is_empty());
        c.on_input(&cfg, key(NavKey::Down, 10), &ops, &mut ui);
        c.on_timer(&cfg, TIMER_SHOW, 200, &ops, &mut ui);
        let m = ui.shown.last().expect("到点显示");
        assert_eq!(m.selected, 5, "按 rows [4,2] 移动，不是图标列数");
        assert_eq!(last_layout(&ui).rows, vec![4, 2]);
    }

    #[test]
    fn refresh_without_redraw_keeps_style_rows() {
        let ops = wide_ops(many(6));
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = styled(Style::List, 0);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(&cfg, key(NavKey::Prev, 10), &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(0));
        let frames = ui.shown.len();
        c.on_windows_changed(&cfg, &ops, &mut ui);
        assert_eq!(ui.shown.len(), frames, "列表不变的刷新不重画");
        c.on_input(&cfg, key(NavKey::Down, 20), &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(1));
    }

    #[test]
    fn prompt_changes_rows() {
        // 窗口取 1720×1000：无底部行时预览高 146、每行 3 个；出现提示行后预览高 136、每行 4 个。
        let mut wins = many(8);
        for w in &mut wins.windows {
            w.size = (1720, 1000);
        }
        let ops = wide_ops(wins);
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let mut cfg = styled(Style::Thumbnails, 0);
        cfg.switcher.sets[0].show_hints = false;
        let quit = NavKey::Action(ActionKey::Quit);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(last_layout(&ui).rows, vec![3, 3, 2]);
        c.on_input(&cfg, key(quit, 10), &ops, &mut ui);
        assert!(ui.shown.last().is_some_and(|m| m.prompt.is_some()));
        assert_eq!(last_layout(&ui).rows, vec![4, 4]);
        c.on_input(&cfg, key(NavKey::Down, 20), &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(5));
        c.on_input(&cfg, key(NavKey::Escape, 30), &ops, &mut ui);
        // 另一会话：提示超时后行回到无底部占位时的排布。
        c.on_open((&cfg, Lang::Zh), 0, false, 100, &ops, &mut ui);
        c.on_input(&cfg, key(quit, 110), &ops, &mut ui);
        assert_eq!(last_layout(&ui).rows, vec![4, 4]);
        c.on_timer(
            &cfg,
            TIMER_QUIT_PROMPT,
            110 + QUIT_CONFIRM_MS,
            &ops,
            &mut ui,
        );
        assert!(ui.shown.last().is_some_and(|m| m.prompt.is_none()));
        assert_eq!(last_layout(&ui).rows, vec![3, 3, 2]);
        c.on_input(&cfg, key(NavKey::Down, 2000), &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(4));
    }

    #[test]
    fn icons_page_stable_under_hover_and_click() {
        // 回归场景：1020×692、11 项、每行 4 个、每页 2 行，键盘选到第 8 项（最后一页）。
        // 悬停任何可见项、Q 提示出现又因悬停消失，可见行都不变；点击可见项切到的就是该项。
        // 按键提示开、关各走一遍：关闭时底部一行只在 Q 提示期间出现。
        let frame = tabtile_core::geometry::Rect {
            x: 0,
            y: 0,
            w: 1020,
            h: 692,
        };
        for hints in [true, false] {
            let ops = FakeSwitcherOps::new(vec![many(11)]);
            *ops.displays.borrow_mut() = vec![Display {
                id: 0,
                frame,
                work: frame,
                scale: 1.0,
            }];
            let mut ui = FakeUi::default();
            let mut c = SwitcherController::new();
            let mut cfg = cfg_with(0, true);
            cfg.switcher.sets[0].show_hints = hints;
            c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
            for t in 0..7 {
                c.on_input(&cfg, key(NavKey::Next, 10 + t), &ops, &mut ui);
            }
            let m = ui.shown.last().expect("已显示").clone();
            assert_eq!((m.selected, m.columns), (8, 4));
            let view = icons_view(&m);
            let rows = view.0..view.0 + view.1;
            let in_view: Vec<usize> = (0..11).filter(|i| rows.contains(&(i / 4))).collect();
            assert!(in_view.contains(&8), "hints={hints}");
            c.on_input(&cfg, Input::MouseMoved, &ops, &mut ui);
            for &i in &in_view {
                c.on_input(&cfg, Input::Hover(i), &ops, &mut ui);
                let m = ui.shown.last().expect("已显示");
                assert_eq!(
                    (m.selected, icons_view(m)),
                    (i, view),
                    "hints={hints} 悬停第 {i} 项"
                );
            }
            // Q 提示出现，再悬停到另一项（提示消失）。
            let last = *in_view.last().expect("至少一项");
            c.on_input(
                &cfg,
                key(NavKey::Action(ActionKey::Quit), 100),
                &ops,
                &mut ui,
            );
            let m = ui.shown.last().expect("已显示");
            assert!(m.prompt.is_some());
            assert_eq!(icons_view(m), view, "hints={hints} Q 提示出现");
            let target = in_view[0];
            c.on_input(&cfg, Input::Hover(target), &ops, &mut ui);
            let m = ui.shown.last().expect("已显示").clone();
            assert!(m.prompt.is_none() && last != target);
            assert_eq!(
                (m.selected, icons_view(&m)),
                (target, view),
                "hints={hints} 提示消失"
            );
            // 指针不动，原地点击：切到的是指针下这一项。
            let want = m.tiles[target].window.expect("窗口项");
            c.on_input(&cfg, Input::Click(target), &ops, &mut ui);
            assert_eq!(ops.calls(), vec![format!("activate(Window({want}))")]);
        }
    }

    #[test]
    fn list_follows_keyboard_selection() {
        let ops = wide_ops(many(30));
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = styled(Style::List, 0);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        for t in 0..19 {
            c.on_input(&cfg, key(NavKey::Next, 10 + t), &ops, &mut ui);
        }
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(20));
        assert_eq!(last_layout(&ui).first_row, 10);
    }

    #[test]
    fn wheel_keeps_viewport_until_keyboard() {
        let ops = wide_ops(many(30));
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        let cfg = styled(Style::List, 0);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(&cfg, key(NavKey::Prev, 10), &ops, &mut ui);
        c.on_scroll(5, &mut ui);
        assert_eq!(last_layout(&ui).first_row, 5);
        assert_eq!(ui.shown.last().map(|m| m.selected), Some(0));
        let frames = ui.shown.len();
        c.on_icons(ops.batch(&["a1"], &["a1"]), &ops, &mut ui);
        assert_eq!(ui.shown.len(), frames + 1, "图标回包重画一次");
        assert_eq!(last_layout(&ui).first_row, 5, "只更新图标的重画保持视口");
        c.on_input(&cfg, key(NavKey::Next, 20), &ops, &mut ui);
        assert_eq!(last_layout(&ui).first_row, 1, "键盘移动把选中项带回可视区");
        c.on_scroll(-3, &mut ui);
        assert_eq!(last_layout(&ui).first_row, 0);
        c.on_scroll(99, &mut ui);
        assert_eq!(last_layout(&ui).first_row, 19, "截到 30 − 11");
    }

    #[test]
    fn icons_style_ignores_scroll() {
        let ops = wide_ops(many(6));
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open((&cfg(), Lang::Zh), 0, false, 0, &ops, &mut ui);
        let m = ui.shown.last().expect("显示");
        assert_eq!((m.layout.is_none(), m.capture), (true, false));
        let frames = ui.shown.len();
        c.on_scroll(3, &mut ui);
        assert_eq!(ui.shown.len(), frames);
    }

    #[test]
    fn capture_permission_per_open() {
        crate::fakes::capture_logs();
        let notes = || {
            crate::fakes::logged()
                .iter()
                .filter(|l| l.as_str() == "switcher: 缩略图需要屏幕录制权限，按图标显示")
                .count()
        };
        let ops = wide_ops(many(3));
        ops.capture_allowed.set(false);
        let mut ui = FakeUi {
            journal: ops.journal.clone(),
            ..Default::default()
        };
        let mut c = SwitcherController::new();
        let cfg = styled(Style::Thumbnails, 0);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.capture), Some(false));
        assert_eq!(
            ops.journal.borrow()[..3],
            ["allowed", "begin(1,false)", "snapshot"]
        );
        assert_eq!(notes(), 1);
        c.on_input(&cfg, key(NavKey::Escape, 10), &ops, &mut ui);
        c.on_open((&cfg, Lang::Zh), 0, false, 100, &ops, &mut ui);
        assert_eq!(notes(), 2, "每次打开各写一行");
        c.on_input(&cfg, key(NavKey::Escape, 110), &ops, &mut ui);
        ops.capture_allowed.set(true);
        let from = ops.journal.borrow().len();
        c.on_open((&cfg, Lang::Zh), 0, false, 200, &ops, &mut ui);
        assert_eq!(ui.shown.last().map(|m| m.capture), Some(true));
        assert_eq!(
            ops.journal.borrow()[from..from + 3],
            ["allowed", "begin(3,true)", "snapshot"]
        );
        assert_eq!(notes(), 2, "已授权时不写权限日志");
    }

    #[test]
    fn begin_then_empty_list_ends_once() {
        let cfg = styled(Style::Thumbnails, 0);
        // 快照过滤后列表为空。
        let ops = wide_ops(Snapshot::default());
        let mut ui = FakeUi {
            journal: ops.journal.clone(),
            ..Default::default()
        };
        let mut c = SwitcherController::new();
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        let j = ops.journal.borrow().clone();
        assert_eq!(j, ["allowed", "begin(1,true)", "snapshot", "end(1)"]);
        // 没有显示器。
        let ops = FakeSwitcherOps::new(vec![many(3)]);
        ops.displays.borrow_mut().clear();
        let mut ui = FakeUi {
            journal: ops.journal.clone(),
            ..Default::default()
        };
        let mut c = SwitcherController::new();
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        let j = ops.journal.borrow().clone();
        assert_eq!(j, ["allowed", "begin(1,true)", "snapshot", "end(1)"]);
    }

    #[test]
    fn every_session_end_calls_end_previews() {
        let ops = wide_ops(many(3));
        let mut ui = FakeUi {
            journal: ops.journal.clone(),
            ..Default::default()
        };
        let mut c = SwitcherController::new();
        let cfg = styled(Style::Thumbnails, 0);
        c.on_open((&cfg, Lang::Zh), 0, false, 0, &ops, &mut ui);
        c.on_input(&cfg, Input::HoldReleased, &ops, &mut ui);
        c.on_open((&cfg, Lang::Zh), 0, false, 100, &ops, &mut ui);
        c.on_input(&cfg, key(NavKey::Escape, 110), &ops, &mut ui);
        c.on_open((&cfg, Lang::Zh), 0, false, 200, &ops, &mut ui);
        c.on_input(&cfg, Input::ClickOutside, &ops, &mut ui);
        // 首帧前取消。
        let late = styled(Style::Thumbnails, 200);
        let frames = ui.shown.len();
        c.on_open((&late, Lang::Zh), 0, false, 300, &ops, &mut ui);
        c.on_input(&late, key(NavKey::Escape, 310), &ops, &mut ui);
        assert_eq!(ui.shown.len(), frames, "首帧前取消不显示");
        let j = ops.journal.borrow().clone();
        for s in 1..=4 {
            assert_eq!(count(&j, &format!("begin({s},true)")), 1, "{j:?}");
            assert_eq!(count(&j, &format!("end({s})")), 1, "{j:?}");
        }
    }

    /// 与 itest `shown_values` 相同的解析规则：取 `shown_ms=`、`prep_ms=`、`draw_ms=` 后的第一个数。
    fn shown_values(line: &str) -> Option<(u64, u64, u64)> {
        let v = |k: &str| {
            line.split_once(k)?
                .1
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        };
        Some((v("shown_ms=")?, v("prep_ms=")?, v("draw_ms=")?))
    }

    #[test]
    fn session_log_reports_style() {
        crate::fakes::capture_logs();
        let ops = wide_ops(many(6));
        let mut ui = FakeUi::default();
        let mut c = SwitcherController::new();
        c.on_open(
            (&styled(Style::Thumbnails, 0), Lang::Zh),
            0,
            false,
            0,
            &ops,
            &mut ui,
        );
        let logs = crate::fakes::logged();
        let line = logs
            .iter()
            .find_map(|l| l.strip_prefix("switcher: shown "))
            .expect("首帧日志");
        let fields: Vec<&str> = line.split_whitespace().collect();
        assert!(fields[0].starts_with("shown_ms="), "{line}");
        assert!(fields[1].starts_with("prep_ms="), "{line}");
        assert!(fields[2].starts_with("draw_ms="), "{line}");
        assert_eq!(
            fields[3..],
            ["session=1", "style=thumbnails", "rows=2", "visible=0..5"]
        );
        assert!(shown_values(line).is_some(), "{line}");
    }
}
