//! 浏览器标签页的读取、切换与关闭（辅助功能）。
//!
//! 在窗口的辅助功能树里广度优先找标签栏（最深 12 层，不进网页与滚动区域），标签为容器子树里按先序收集的
//! `AXRadioButton`（垂直标签栏把标签放在容器内的滚动区域里）；
//! 身份按会话号在 `TABLE` 里以 `CFEqual` 比对发放。关闭、切换在同一后台线程里先预检读取，核实后直接对这次读到的
//! 元素动手。异步版在主线程取窗口元素、后台线程执行、经主队列投递结果；`tabs_begin` 与 `*_blocking` 只供测试驱动
//! 在主线程调用。日志只写窗口号、身份、结果与耗时。

use std::collections::{HashMap, VecDeque};
use std::ptr::NonNull;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFArray, CFBoolean, CFNumber, CFRetained, CFString, CFType, CGPoint};
use tabtile_core::repeat::WindowKey;
use tabtile_core::switcher::{
    Browser, DialogCheck, MEMORY_LABELS, SelectOps, TabClose, TabId, TabInfo, TabRead, TabRef,
    TabTable, TabTarget, checked, clean_tab_title, close_selected, poll_close, preflight,
    switch_index, switched,
};

use super::windows::{self, SendElem};
use super::{ax, event_loop, mainq};
use crate::{Event, TabClosedData, TabsReadData};

/// 遍历的最大深度（窗口为第 0 层）。
const MAX_DEPTH: usize = 12;
/// 在标签栏容器里找标签的最大层数（容器的子元素为第 1 层）；垂直标签栏的标签在容器下第 6、7 层（实测 Chrome、
/// Edge）。
const STRIP_DEPTH: usize = 10;
/// 一次读取（列表读取、预检、每轮回读）的总预算。
const READ_BUDGET: Duration = Duration::from_millis(350);
/// 单次辅助功能调用的超时上限。
const CALL_TIMEOUT: Duration = Duration::from_millis(250);
/// 关闭后两轮回读的间隔。
const POLL: Duration = Duration::from_millis(50);
/// 关闭动作发出后，回读确认的截止时长。
const CLOSE_DEADLINE: Duration = Duration::from_millis(1000);

/// 主线程取到的窗口元素与是否在当前桌面（None 为未知）。
type Located = (SendElem, Option<bool>);

/// 本进程的标签身份表：元素为保留引用的窗口或标签元素，按 `CFEqual` 比对。
static TABLE: Mutex<TabTable<SendElem>> = Mutex::new(TabTable::new());

/// 一次辅助功能调用的失败。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fail {
    /// 元素已失效（`kAXErrorInvalidUIElement`）。
    Invalid,
    /// 调用出错或超时。
    Error,
    /// 本次读取的预算已用完。
    Budget,
}

/// 遍历、读取用到的辅助功能树操作；真实实现每次调用都受超时与预算约束。
trait Tree {
    type Elem: Clone;
    /// 元素数组属性（`AXChildren`、`AXWindows`）；没有该属性或没有值时为空。
    fn elements(&self, e: &Self::Elem, name: &str) -> Result<Vec<Self::Elem>, Fail>;
    /// 字符串属性；没有该属性、没有值或不是字符串时为 None。
    fn text(&self, e: &Self::Elem, name: &str) -> Result<Option<String>, Fail>;
    /// 数值或布尔属性表示的真假（非 0 为真）；没有该属性、没有值或类型不符时为 None。
    fn flag(&self, e: &Self::Elem, name: &str) -> Result<Option<bool>, Fail>;
    /// 元素左上角的屏幕位置 `AXPosition`（x, y）；没有该属性、没有值或类型不符时为 None。
    fn origin(&self, e: &Self::Elem) -> Result<Option<(f64, f64)>, Fail>;
    /// 元素支持的动作名（含自定义动作的完整描述）。
    fn actions(&self, e: &Self::Elem) -> Result<Vec<String>, Fail>;
}

/// 一个窗口里标签栏容器的查找结果：没有、恰好一个（带其标签元素）、多于一个。
#[derive(Debug)]
enum Strip<E> {
    None,
    One(Vec<E>),
    Many,
}

/// 一个窗口的原生读数（领身份之前）：标签为（元素、清理后的标题、是否当前），窗口项为（窗口元素、窗口标题）。
#[derive(Debug)]
enum Raw<E> {
    Tabs(Vec<(E, String, Option<bool>)>),
    Window(E, String),
    Gone,
    Unreadable,
}

/// 标签的关闭控件：按下唯一的子按钮（Chrome、Edge），或对标签执行唯一的关闭自定义动作（Safari）。
#[derive(Debug)]
enum Control<E> {
    Press(E),
    Action(String),
}

/// 自定义动作描述 `name`（`Name:…\nTarget:…\nSelector:…` 格式）是否为 Safari 的关闭标签动作。
fn is_close_action(name: &str) -> bool {
    name.lines().any(|l| l == "Selector:_closeButtonClicked:")
}

/// 标题要去掉的浏览器附加标签：Chrome、Edge 为内存用量标签，Safari 不附加。
fn labels(browser: Browser) -> &'static [&'static str] {
    match browser {
        Browser::Safari => &[],
        Browser::Chrome | Browser::Edge => MEMORY_LABELS,
    }
}

/// 迭代器恰好一项时返回它，否则为 None。
fn only<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

/// 元素 `e`（角色 `role`）是否为浏览器 `browser` 的标签栏容器角色：Chrome、Edge 为 `AXTabGroup`，Safari 为
/// `AXOpaqueProviderGroup/AXOpaqueProviderList`。
fn container_role<T: Tree>(t: &T, e: &T::Elem, role: &str, browser: Browser) -> Result<bool, Fail> {
    Ok(match browser {
        Browser::Safari => {
            role == "AXOpaqueProviderGroup"
                && t.text(e, "AXSubrole")?.as_deref() == Some("AXOpaqueProviderList")
        }
        Browser::Chrome | Browser::Edge => role == "AXTabGroup",
    })
}

/// 在窗口 `window` 里广度优先找浏览器 `browser` 的标签栏容器：遇到该浏览器容器角色的元素时，在它的子树里收集标签
/// （见 `strip_tabs`），收集到标签的为标签栏，容器的子树不再另行遍历。容器之外不进入 `AXWebArea`、`AXScrollArea` 与
/// 标签本身的子树，第 12 层的元素不再展开。
///
/// # Errors
/// 任何一次调用失败（含预算用完）都返回失败，不当作“没有容器”；只有窗口本身失效时为 `Fail::Invalid`。
fn find_strip<T: Tree>(t: &T, window: &T::Elem, browser: Browser) -> Result<Strip<T::Elem>, Fail> {
    let nested = |f: Fail| if f == Fail::Invalid { Fail::Error } else { f };
    let mut found = None;
    let mut queue = VecDeque::from([(window.clone(), String::new(), 0)]);
    while let Some((e, role, depth)) = queue.pop_front() {
        if depth > 0 && container_role(t, &e, &role, browser).map_err(nested)? {
            let mut tabs = Vec::new();
            strip_tabs(t, &e, 1, &mut tabs).map_err(nested)?;
            let tabs = screen_order(t, tabs).map_err(nested)?;
            if !tabs.is_empty() && found.replace(tabs).is_some() {
                return Ok(Strip::Many);
            }
            continue;
        }
        if depth == MAX_DEPTH {
            continue;
        }
        let own = |f: Fail| if depth == 0 { f } else { nested(f) };
        for k in t.elements(&e, "AXChildren").map_err(own)? {
            let r = t.text(&k, "AXRole").map_err(nested)?.unwrap_or_default();
            if !matches!(r.as_str(), "AXWebArea" | "AXScrollArea" | "AXRadioButton") {
                queue.push_back((k, r, depth + 1));
            }
        }
    }
    Ok(found.map_or(Strip::None, Strip::One))
}

/// 在标签栏容器里按先序收集标签（`AXRadioButton`）及其所在层，`level` 为 `e` 的子元素所在层（容器的子元素为
/// 第 1 层）：穿过分组与滚动区域（垂直标签栏把标签放在滚动区域里），不进入 `AXWebArea` 与标签本身，第
/// `STRIP_DEPTH` 层的元素不再展开。
fn strip_tabs<T: Tree>(
    t: &T,
    e: &T::Elem,
    level: usize,
    tabs: &mut Vec<(T::Elem, usize)>,
) -> Result<(), Fail> {
    for k in t.elements(e, "AXChildren")? {
        match t.text(&k, "AXRole")?.as_deref() {
            Some("AXRadioButton") => tabs.push((k, level)),
            Some("AXWebArea") => {}
            _ if level < STRIP_DEPTH => strip_tabs(t, &k, level + 1, tabs)?,
            _ => {}
        }
    }
    Ok(())
}

/// 把 `strip_tabs` 收集的标签排成屏幕上的顺序：标签都在同一层时就是先序；分处不同层时（Chrome 垂直标签栏把
/// 标签组的标签放在多套一层的容器里，曾实测到组的容器排在组外标签之后、先序与屏幕顺序不一致）读各标签的位置，
/// 按先上后下、先左后右稳定排序，有标签读不到位置时保持先序。
fn screen_order<T: Tree>(t: &T, tabs: Vec<(T::Elem, usize)>) -> Result<Vec<T::Elem>, Fail> {
    if tabs.windows(2).all(|w| w[0].1 == w[1].1) {
        return Ok(tabs.into_iter().map(|(e, _)| e).collect());
    }
    let mut placed = Vec::with_capacity(tabs.len());
    for (e, _) in &tabs {
        let Some((x, y)) = t.origin(e)? else {
            return Ok(tabs.into_iter().map(|(e, _)| e).collect());
        };
        placed.push((y, x, e.clone()));
    }
    placed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    Ok(placed.into_iter().map(|(_, _, e)| e).collect())
}

/// 读取窗口 `window` 的标签。`listing` 为真时是列表读取：子角色不是 `AXStandardWindow` 的窗口不列出；关闭、切换对
/// 已知窗口的回读不看子角色。窗口失效为 `Gone`；容器多于一个、调用出错或预算用完为读不了；完整走完没有容器为窗口项。
/// 标签的标题读失败记为空，当前状态读失败记为未知。
fn read_window<T: Tree>(t: &T, window: &T::Elem, browser: Browser, listing: bool) -> Raw<T::Elem> {
    let fail = |f: Fail| {
        if f == Fail::Invalid {
            Raw::Gone
        } else {
            Raw::Unreadable
        }
    };
    if listing {
        match t.text(window, "AXSubrole") {
            Ok(Some(s)) if s == "AXStandardWindow" => {}
            Ok(_) => return Raw::Gone,
            Err(f) => return fail(f),
        }
    }
    let elems = match find_strip(t, window, browser) {
        Err(f) => return fail(f),
        Ok(Strip::Many) => return Raw::Unreadable,
        Ok(Strip::None) => {
            return match t.text(window, "AXTitle") {
                Ok(title) => Raw::Window(window.clone(), title.unwrap_or_default()),
                Err(Fail::Error) => Raw::Window(window.clone(), String::new()),
                Err(f) => fail(f),
            };
        }
        Ok(Strip::One(elems)) => elems,
    };
    let mut tabs = Vec::with_capacity(elems.len());
    for e in elems {
        let title = match t.text(&e, "AXTitle") {
            Ok(title) => title.unwrap_or_default(),
            Err(Fail::Budget) => return Raw::Unreadable,
            Err(_) => String::new(),
        };
        let active = match t.flag(&e, "AXValue") {
            Ok(v) => v,
            Err(Fail::Budget) => return Raw::Unreadable,
            Err(_) => None,
        };
        tabs.push((e, clean_tab_title(&title, labels(browser)), active));
    }
    Raw::Tabs(tabs)
}

/// 标签 `tab` 的关闭控件：Chrome、Edge 为唯一的 `AXButton` 子元素，Safari 为唯一的 `_closeButtonClicked:` 自定义
/// 动作；不唯一或读不到时为 None（不动手）。
fn close_control<T: Tree>(t: &T, tab: &T::Elem, browser: Browser) -> Option<Control<T::Elem>> {
    match browser {
        Browser::Safari => {
            let names = t.actions(tab).ok()?;
            only(names.into_iter().filter(|n| is_close_action(n))).map(Control::Action)
        }
        Browser::Chrome | Browser::Edge => {
            let mut buttons = Vec::new();
            for k in t.elements(tab, "AXChildren").ok()? {
                if t.text(&k, "AXRole").ok()?.as_deref() == Some("AXButton") {
                    buttons.push(k);
                }
            }
            only(buttons.into_iter()).map(Control::Press)
        }
    }
}

/// 应用 `app` 里子角色为 `AXDialog` 的窗口。
///
/// # Errors
/// 窗口列表或任一窗口的子角色读不到时返回失败（确认框检查没查完）。
fn dialogs<T: Tree>(t: &T, app: &T::Elem) -> Result<Vec<T::Elem>, Fail> {
    let mut out = Vec::new();
    for w in t.elements(app, "AXWindows")? {
        if t.text(&w, "AXSubrole")?.as_deref() == Some("AXDialog") {
            out.push(w);
        }
    }
    Ok(out)
}

/// 一次确认框检查：现有确认框 `now` 里有不在动作前集合 `before` 中的（按 `same` 比对身份）为新框，读不全为没查完。
fn dialog_check<E>(
    before: &[E],
    now: Result<Vec<E>, Fail>,
    same: impl Fn(&E, &E) -> bool,
) -> DialogCheck {
    match now {
        Err(_) => DialogCheck::Unknown,
        Ok(list) if list.iter().any(|d| !before.iter().any(|b| same(b, d))) => DialogCheck::New,
        Ok(_) => DialogCheck::None,
    }
}

/// 真实的辅助功能树：每次调用前把该元素的消息超时设为 min(到 `deadline` 的剩余时间, 250 ms)，时间用完不再调用。
struct Ax {
    deadline: Instant,
}

impl Ax {
    /// 从现在起限时 `budget` 的读取。
    fn new(budget: Duration) -> Ax {
        Ax {
            deadline: Instant::now() + budget,
        }
    }

    /// 调用前按剩余时间设该元素的超时。
    ///
    /// # Errors
    /// 剩余不足 1 ms 时返回 `Fail::Budget`。
    fn arm(&self, e: &AXUIElement) -> Result<(), Fail> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left < Duration::from_millis(1) {
            return Err(Fail::Budget);
        }
        // SAFETY: 只设置这个元素自己的消息超时。
        let _ = unsafe { e.set_messaging_timeout(left.min(CALL_TIMEOUT).as_secs_f32()) };
        Ok(())
    }

    /// 把失败的错误码归类：失效、调用期间用完了预算，或其他出错。
    fn fail(&self, err: AXError) -> Fail {
        if err == AXError::InvalidUIElement {
            Fail::Invalid
        } else if Instant::now() >= self.deadline {
            Fail::Budget
        } else {
            Fail::Error
        }
    }

    /// 读属性 `name`：没有该属性或没有值时为 None。
    fn copy(&self, e: &AXUIElement, name: &str) -> Result<Option<CFRetained<CFType>>, Fail> {
        self.arm(e)?;
        let name = CFString::from_str(name);
        let mut value: *const CFType = std::ptr::null();
        // SAFETY: value 指向有效的输出指针；成功时按 Copy 规则返回 +1 引用。
        let err = unsafe { e.copy_attribute_value(&name, NonNull::from(&mut value)) };
        match err {
            // SAFETY: 成功时 value 为空或由调用方持有的 +1 引用。
            AXError::Success => {
                Ok(NonNull::new(value.cast_mut()).map(|v| unsafe { CFRetained::from_raw(v) }))
            }
            AXError::NoValue | AXError::AttributeUnsupported => Ok(None),
            err => Err(self.fail(err)),
        }
    }
}

impl Tree for Ax {
    type Elem = SendElem;

    fn elements(&self, e: &SendElem, name: &str) -> Result<Vec<SendElem>, Fail> {
        let Some(v) = self.copy(&e.0, name)? else {
            return Ok(Vec::new());
        };
        let list = v.downcast::<CFArray>().map_err(|_| Fail::Error)?;
        // SAFETY: AXChildren、AXWindows 的元素都是 AXUIElement。
        let list: &CFArray<AXUIElement> = unsafe { list.cast_unchecked() };
        Ok(list.iter().map(SendElem).collect())
    }

    fn text(&self, e: &SendElem, name: &str) -> Result<Option<String>, Fail> {
        Ok(self
            .copy(&e.0, name)?
            .and_then(|v| v.downcast::<CFString>().ok())
            .map(|s| s.to_string()))
    }

    fn flag(&self, e: &SendElem, name: &str) -> Result<Option<bool>, Fail> {
        let Some(v) = self.copy(&e.0, name)? else {
            return Ok(None);
        };
        Ok(match v.downcast::<CFBoolean>() {
            Ok(b) => Some(b.as_bool()),
            Err(v) => v
                .downcast::<CFNumber>()
                .ok()
                .and_then(|n| n.as_i64())
                .map(|n| n != 0),
        })
    }

    fn origin(&self, e: &SendElem) -> Result<Option<(f64, f64)>, Fail> {
        let Some(v) = self.copy(&e.0, "AXPosition")? else {
            return Ok(None);
        };
        let Ok(v) = v.downcast::<AXValue>() else {
            return Ok(None);
        };
        let mut p = CGPoint::default();
        // SAFETY: p 的类型与 CGPoint 对应，指针在调用期间有效。
        let ok = unsafe { v.value(AXValueType::CGPoint, NonNull::from(&mut p).cast()) };
        Ok(ok.then_some((p.x, p.y)))
    }

    fn actions(&self, e: &SendElem) -> Result<Vec<String>, Fail> {
        self.arm(&e.0)?;
        let mut names: *const CFArray = std::ptr::null();
        // SAFETY: names 指向有效的输出指针；成功时按 Copy 规则返回 +1 引用。
        let err = unsafe { e.0.copy_action_names(NonNull::from(&mut names)) };
        if err != AXError::Success {
            return Err(self.fail(err));
        }
        // SAFETY: 成功时 names 为空或由调用方持有的 +1 引用。
        let Some(list) = NonNull::new(names.cast_mut()).map(|n| unsafe { CFRetained::from_raw(n) })
        else {
            return Ok(Vec::new());
        };
        // SAFETY: 动作名数组的元素都是 CFString。
        let list: &CFArray<CFString> = unsafe { list.cast_unchecked() };
        Ok(list.iter().map(|s| s.to_string()).collect())
    }
}

/// 对元素执行动作 `action`（单次超时 250 ms），返回错误码。
fn act(e: &AXUIElement, action: &str) -> AXError {
    // SAFETY: 只设置这个元素自己的消息超时；动作名为有效 CFString。
    unsafe {
        let _ = e.set_messaging_timeout(CALL_TIMEOUT.as_secs_f32());
        e.perform_action(&CFString::from_str(action))
    }
}

/// 为窗口 `window` 的原生读数领身份并核对（会话号与表不符时为读不了），返回读数与各标签的原生元素（与
/// `TabRead::Tabs` 一一对应，其他情形为空）。只在比对、写表时持锁。
fn identify(token: u64, window: WindowKey, raw: Raw<SendElem>) -> (TabRead, Vec<SendElem>) {
    let same = |a: &SendElem, b: &SendElem| a.0 == b.0;
    let assign = |elems: Vec<SendElem>| {
        TABLE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .assign(token, window, elems, same)
    };
    match raw {
        Raw::Tabs(tabs) => {
            let elems: Vec<SendElem> = tabs.iter().map(|t| t.0.clone()).collect();
            let Some(ids) = assign(elems.clone()) else {
                return (TabRead::Unreadable, Vec::new());
            };
            let infos = tabs
                .into_iter()
                .zip(ids)
                .map(|((_, title, active), id)| TabInfo { id, title, active })
                .collect();
            (checked(infos), elems)
        }
        Raw::Window(e, title) => match assign(vec![e]) {
            Some(ids) => (
                TabRead::Window(TabInfo {
                    id: ids[0],
                    title,
                    active: Some(true),
                }),
                Vec::new(),
            ),
            None => (TabRead::Unreadable, Vec::new()),
        },
        Raw::Gone => (TabRead::Gone, Vec::new()),
        Raw::Unreadable => (TabRead::Unreadable, Vec::new()),
    }
}

/// 读数的日志摘要（不含标题）。
fn summary(read: &TabRead) -> String {
    match read {
        TabRead::Tabs(tabs) => format!("tabs={}", tabs.len()),
        TabRead::Window(tab) => format!("window id={}", tab.id.0),
        TabRead::Gone => "gone".to_owned(),
        TabRead::Unreadable => "unreadable".to_owned(),
    }
}

/// 在一个 350 ms 总预算内依次按列表读取规则读取各窗口；`elem` 为主线程取到的窗口元素与是否在当前桌面：其他桌面上的
/// 窗口不读、不列出，没有元素的记读不了。
fn read_windows(
    token: u64,
    browser: Browser,
    windows: Vec<(WindowKey, Option<Located>)>,
) -> Vec<(WindowKey, TabRead)> {
    let start = Instant::now();
    let ax = Ax::new(READ_BUDGET);
    let reads: Vec<(WindowKey, TabRead)> = windows
        .into_iter()
        .map(|(w, elem)| {
            let read = match elem {
                None => TabRead::Unreadable,
                Some((_, Some(false))) => TabRead::Gone,
                Some((e, _)) => identify(token, w, read_window(&ax, &e, browser, true)).0,
            };
            log::info!("tabs: read {w} {}", summary(&read));
            (w, read)
        })
        .collect();
    log::info!(
        "tabs: read session={token} windows={} {} ms",
        reads.len(),
        start.elapsed().as_millis()
    );
    reads
}

/// 关闭标签 `target`（窗口元素 `win`）：预检核实后对这次读到的标签动手，按回读与确认框检查判定结果。标签没有关闭
/// 控件时：当前标签为没关掉；其他标签先选中再关闭、然后切回原来的当前标签（见 `close_selected`）。
fn close_with(token: u64, browser: Browser, target: TabTarget, win: Option<SendElem>) -> TabClose {
    let Some(win) = win else {
        return TabClose::Changed(TabRead::Unreadable);
    };
    let ax = Ax::new(READ_BUDGET);
    let (fresh, elems) = identify(token, target.window, read_window(&ax, &win, browser, false));
    if let Err(changed) = preflight(&fresh, &target) {
        return changed;
    }
    let TabRead::Tabs(tabs) = &fresh else {
        return TabClose::Changed(fresh);
    };
    let Some(pid) = ax::pid(&win.0) else {
        return TabClose::Changed(fresh);
    };
    let tab = elems[target.index].clone();
    let control = close_control(&ax, &tab, browser);
    let original = tabs.iter().find(|t| t.active == Some(true)).map(|t| t.id);
    let mut ops = MacOps {
        token,
        browser,
        window: target.window,
        target: target.id,
        win,
        // SAFETY: 为窗口所属进程创建应用元素。
        app: SendElem(unsafe { AXUIElement::new_application(pid) }),
        elems: tabs.iter().map(|t| t.id).zip(elems).collect(),
        start: Instant::now(),
    };
    match (control, original) {
        (Some(control), _) => ops.close((control, tab)),
        (None, Some(original)) if !target.active => {
            log::info!("tabs: close {} select-first", target.window);
            close_selected(&mut ops, &target, original, CLOSE_DEADLINE, POLL)
        }
        (None, _) => TabClose::Failed,
    }
}

/// 一次关闭的平台操作（见 `SelectOps`）：会话号、浏览器、窗口与目标身份、窗口与应用元素、最近一次回读到的各标签
/// 元素（按身份）与起点。
struct MacOps {
    token: u64,
    browser: Browser,
    window: WindowKey,
    target: TabId,
    win: SendElem,
    app: SendElem,
    elems: Vec<(TabId, SendElem)>,
    start: Instant,
}

impl MacOps {
    /// 最近一次回读里身份为 `id` 的标签元素。
    fn elem(&self, id: TabId) -> Option<SendElem> {
        self.elems
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, e)| e.clone())
    }
}

impl SelectOps for MacOps {
    /// 关闭控件与它所属的标签元素（自定义动作要对标签执行）。
    type Control = (Control<SendElem>, SendElem);

    fn read(&mut self) -> TabRead {
        let raw = read_window(&Ax::new(READ_BUDGET), &self.win, self.browser, false);
        let (read, elems) = identify(self.token, self.window, raw);
        if let TabRead::Tabs(tabs) = &read {
            self.elems = tabs.iter().map(|t| t.id).zip(elems).collect();
        }
        read
    }

    fn select(&mut self, id: TabId) {
        if let Some(e) = self.elem(id) {
            act(&e.0, "AXPress");
        }
    }

    fn control(&mut self, id: TabId) -> Option<Self::Control> {
        let tab = self.elem(id)?;
        close_control(&Ax::new(READ_BUDGET), &tab, self.browser).map(|c| (c, tab))
    }

    fn close(&mut self, (control, tab): Self::Control) -> TabClose {
        let same = |a: &SendElem, b: &SendElem| a.0 == b.0;
        // 动作前的确认框没读全时按“没有”记：之后看到的任何确认框都算新出现（让出输入），不会误判为已关闭。
        let before = dialogs(&Ax::new(READ_BUDGET), &self.app).unwrap_or_default();
        let code = match &control {
            Control::Press(button) => act(&button.0, "AXPress"),
            Control::Action(name) => act(&tab.0, name),
        };
        if matches!(code, AXError::ActionUnsupported | AXError::IllegalArgument) {
            return TabClose::Failed;
        }
        let start = Instant::now();
        poll_close(
            self.target,
            CLOSE_DEADLINE,
            POLL,
            || start.elapsed(),
            std::thread::sleep,
            |limit| {
                let ax = Ax {
                    deadline: (Instant::now() + READ_BUDGET).min(start + limit),
                };
                let raw = read_window(&ax, &self.win, self.browser, false);
                let (after, _) = identify(self.token, self.window, raw);
                (after, dialog_check(&before, dialogs(&ax, &self.app), same))
            },
        )
    }

    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// 切到标签 `tab`（窗口元素 `win`）：预检按身份找到它，`select` 时按下这次读到的标签，回读确认它已是当前。
fn switch_with(
    token: u64,
    browser: Browser,
    tab: TabRef,
    select: bool,
    win: Option<SendElem>,
) -> bool {
    let Some(win) = win else {
        return false;
    };
    let (fresh, elems) = identify(
        token,
        tab.window,
        read_window(&Ax::new(READ_BUDGET), &win, browser, false),
    );
    let Some(i) = switch_index(&fresh, tab.id) else {
        return false;
    };
    if select {
        act(&elems[i].0, "AXPress");
    }
    let (after, _) = identify(
        token,
        tab.window,
        read_window(&Ax::new(READ_BUDGET), &win, browser, false),
    );
    switched(&after, tab.id)
}

/// 主线程取的窗口元素来源：缓存命中时为元素与桌面归属；未命中（例如上次打开切换器之后新开的窗口，补扫还没完成）
/// 时为进程号与窗口号，由后台线程在该进程的公开窗口列表里查找；窗口已不在窗口列表里时为 `Missing`。
enum Win {
    Cached(Located),
    Lookup(i32, u32),
    Missing,
}

/// 后台线程：把各窗口的来源换成元素与桌面归属。需要查找的按进程合并，每个进程只读一次公开窗口列表，合计在
/// `CALL_TIMEOUT` 内完成，找到即在当前桌面；有查找时记一行耗时。
fn resolve(jobs: Vec<(WindowKey, Win)>) -> Vec<(WindowKey, Option<Located>)> {
    let start = Instant::now();
    let deadline = start + CALL_TIMEOUT;
    let mut wanted: HashMap<i32, Vec<u32>> = HashMap::new();
    for (_, win) in &jobs {
        if let Win::Lookup(pid, wid) = win {
            wanted.entry(*pid).or_default().push(*wid);
        }
    }
    let count: usize = wanted.values().map(Vec::len).sum();
    let found: HashMap<u32, SendElem> = wanted
        .into_iter()
        .flat_map(|(pid, wids)| windows::find_public_windows(pid, &wids, deadline))
        .collect();
    if count > 0 {
        log::info!(
            "tabs: lookup windows={count} found={} {} ms",
            found.len(),
            start.elapsed().as_millis()
        );
    }
    jobs.into_iter()
        .map(|(w, win)| {
            let located = match win {
                Win::Cached(l) => Some(l),
                Win::Lookup(_, wid) => found.get(&wid).map(|e| (e.clone(), Some(true))),
                Win::Missing => None,
            };
            (w, located)
        })
        .collect()
}

/// 后台线程：单个窗口的元素（见 `resolve`）。
fn resolve_one(window: WindowKey, win: Win) -> Option<SendElem> {
    resolve(vec![(window, win)])
        .pop()
        .and_then(|(_, l)| l)
        .map(|(e, _)| e)
}

/// 主线程：窗口 `window` 的元素来源（只查缓存与窗口列表，不做跨进程调用）。
fn locate(window: WindowKey) -> Win {
    let Ok(wid) = u32::try_from(window) else {
        return Win::Missing;
    };
    match windows::cached_element(wid) {
        Some(l) => Win::Cached(l),
        None => windows::window_pid(wid).map_or(Win::Missing, |pid| Win::Lookup(pid, wid)),
    }
}

/// 主线程：窗口 `window` 的元素，缓存里没有时先阻塞补扫该进程。
fn scanned(window: WindowKey) -> Option<Located> {
    let wid = u32::try_from(window).ok()?;
    windows::window_pid(wid).and_then(|pid| windows::window_element(wid, pid))
}

/// 读取浏览器 `browser` 各窗口 `windows` 的标签页：在主线程换表、取窗口元素来源（见 `locate`），后台线程补查缺的元素
/// 后读取，结果经 `Event::TabsRead` 异步投递，每次请求恰好一次，`token`（会话号）原样带回。必须在主线程调用。
pub fn request_tabs(token: u64, browser: Browser, windows: Vec<WindowKey>) {
    TABLE.lock().unwrap_or_else(|e| e.into_inner()).begin(token);
    let jobs: Vec<_> = windows.into_iter().map(|w| (w, locate(w))).collect();
    std::thread::spawn(move || {
        let reads = read_windows(token, browser, resolve(jobs));
        mainq::run(move || event_loop::dispatch(Event::TabsRead(TabsReadData { token, reads })));
    });
}

/// 关闭标签页 `target`：后台线程预检、动手并回读，结果经 `Event::TabClosed` 异步投递，每次请求恰好一次。
/// 必须在主线程调用。
pub fn close_tab(token: u64, browser: Browser, target: TabTarget) {
    let win = locate(target.window);
    std::thread::spawn(move || {
        let start = Instant::now();
        let result = close_with(token, browser, target, resolve_one(target.window, win));
        log::info!(
            "tabs: close {}:{} -> {} {} ms",
            target.window,
            target.id.0,
            close_kind(&result),
            start.elapsed().as_millis()
        );
        mainq::run(move || {
            event_loop::dispatch(Event::TabClosed(TabClosedData {
                token,
                target,
                result,
            }))
        });
    });
}

/// 切换到标签页 `tab`（`select` 为真时先在浏览器里选中它）：后台线程预检、动手并回读，核实成功后投递
/// `Event::TabSwitched`。必须在主线程调用。
pub fn switch_tab(token: u64, browser: Browser, tab: TabRef, select: bool) {
    let win = locate(tab.window);
    std::thread::spawn(move || {
        let start = Instant::now();
        let ok = switch_with(token, browser, tab, select, resolve_one(tab.window, win));
        log::info!(
            "tabs: switch {}:{} select={select} ok={ok} {} ms",
            tab.window,
            tab.id.0,
            start.elapsed().as_millis()
        );
        if ok {
            mainq::run(move || event_loop::dispatch(Event::TabSwitched(tab.window)));
        }
    });
}

/// 关闭结果的日志名。
fn close_kind(result: &TabClose) -> &'static str {
    match result {
        TabClose::Closed(_) => "closed",
        TabClose::Changed(_) => "changed",
        TabClose::Failed => "failed",
        TabClose::Blocked => "blocked",
        TabClose::Unsure => "unsure",
    }
}

/// 测试驱动用：换成会话 `token` 的空身份表。
pub fn tabs_begin(token: u64) {
    TABLE.lock().unwrap_or_else(|e| e.into_inner()).begin(token);
}

/// 测试驱动用：按列表读取规则阻塞读取窗口 `window`。必须在主线程调用（窗口元素缓存属于主线程，缓存里没有时补扫）。
pub fn tabs_blocking(token: u64, browser: Browser, window: WindowKey) -> TabRead {
    read_windows(token, browser, vec![(window, scanned(window))])
        .remove(0)
        .1
}

/// 测试驱动用：阻塞执行 `close_tab` 的同一实现并返回结果。必须在主线程调用（同 `tabs_blocking`）。
pub fn close_tab_blocking(token: u64, browser: Browser, target: TabTarget) -> TabClose {
    close_with(
        token,
        browser,
        target,
        scanned(target.window).map(|(e, _)| e),
    )
}

/// 测试驱动用：阻塞执行 `switch_tab` 的同一实现，返回是否已核实切换。必须在主线程调用（同 `tabs_blocking`）。
pub fn switch_tab_blocking(token: u64, browser: Browser, tab: TabRef, select: bool) -> bool {
    switch_with(
        token,
        browser,
        tab,
        select,
        scanned(tab.window).map(|(e, _)| e),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// 测试树的一个节点：角色、子角色、标题、`AXValue`、自定义动作名与子节点下标；`broken` 时取子元素出错；
    /// `at` 为 `AXPosition`。
    #[derive(Default)]
    struct Node {
        role: &'static str,
        sub: &'static str,
        title: &'static str,
        value: Option<bool>,
        actions: Vec<&'static str>,
        kids: Vec<usize>,
        broken: bool,
        at: Option<(f64, f64)>,
    }

    /// 用下标表示元素的辅助功能树，记下每次取子元素的节点。
    #[derive(Default)]
    struct Fake {
        nodes: Vec<Node>,
        visited: RefCell<Vec<usize>>,
    }

    impl Fake {
        /// 新的普通窗口（子角色 `sub`），返回窗口下标。
        fn window(sub: &'static str) -> (Fake, usize) {
            let mut f = Fake::default();
            let w = f.push(None, "AXWindow", sub);
            f.nodes[w].title = "win";
            (f, w)
        }

        fn push(&mut self, parent: Option<usize>, role: &'static str, sub: &'static str) -> usize {
            self.nodes.push(Node {
                role,
                sub,
                ..Node::default()
            });
            let at = self.nodes.len() - 1;
            if let Some(p) = parent {
                self.nodes[p].kids.push(at);
            }
            at
        }

        /// 在 `parent` 下接一串 `n` 个 `AXGroup`，返回最末一个（`n` 为 0 时返回 `parent`）。
        fn groups(&mut self, parent: usize, n: usize) -> usize {
            (0..n).fold(parent, |p, _| self.push(Some(p), "AXGroup", ""))
        }

        /// 在 `parent` 下加 `n` 个标签（`AXRadioButton`，各带一个关闭按钮），第一个为当前。
        fn tabs(&mut self, parent: usize, n: usize) -> Vec<usize> {
            (0..n)
                .map(|i| {
                    let t = self.push(Some(parent), "AXRadioButton", "AXTabButton");
                    self.nodes[t].title = "tt-tab - Memory usage - 14.7 MB";
                    self.nodes[t].value = Some(i == 0);
                    self.push(Some(t), "AXButton", "");
                    t
                })
                .collect()
        }

        /// Chrome 形：`W>AXGroup×6>AXTabGroup`，标签栏里另有一个新建按钮。
        fn chrome(n: usize) -> (Fake, usize) {
            let (mut f, w) = Fake::window("AXStandardWindow");
            let g = f.groups(w, 6);
            let strip = f.push(Some(g), "AXTabGroup", "");
            f.tabs(strip, n);
            f.push(Some(strip), "AXButton", "");
            (f, w)
        }

        /// Edge 嵌套形：`W>AXGroup×4>AXTabGroup>AXGroup>AXTabGroup`，只有内层直接含标签。
        fn edge(n: usize) -> (Fake, usize) {
            let (mut f, w) = Fake::window("AXStandardWindow");
            let g = f.groups(w, 4);
            let outer = f.push(Some(g), "AXTabGroup", "");
            let mid = f.push(Some(outer), "AXGroup", "");
            let inner = f.push(Some(mid), "AXTabGroup", "");
            f.tabs(inner, n);
            (f, w)
        }

        /// 垂直标签栏里只有当前标签（第一个）带关闭按钮。
        fn vertical_tabs(&mut self, parent: usize, n: usize) -> Vec<usize> {
            let tabs = self.tabs(parent, n);
            for t in &tabs[1..] {
                self.nodes[*t].kids.clear();
            }
            tabs
        }

        /// Chrome 垂直形（实测 158）：`W>AXGroup×5>AXTabGroup>AXGroup>AXGroup>AXScrollArea(固定标签区)、
        /// AXScrollArea>AXGroup>AXGroup>标签`，标签栏里另有折叠、新建等按钮。
        fn chrome_vertical(n: usize) -> (Fake, usize) {
            let (mut f, w) = Fake::window("AXStandardWindow");
            let g = f.groups(w, 5);
            let strip = f.push(Some(g), "AXTabGroup", "");
            let top = f.push(Some(strip), "AXGroup", "");
            f.push(Some(top), "AXButton", "");
            let body = f.push(Some(strip), "AXGroup", "");
            f.push(Some(body), "AXGroup", "");
            let lists = f.push(Some(body), "AXGroup", "");
            let pinned = f.push(Some(lists), "AXScrollArea", "");
            f.groups(pinned, 2);
            let unpinned = f.push(Some(lists), "AXScrollArea", "");
            let inner = f.groups(unpinned, 2);
            f.vertical_tabs(inner, n);
            f.push(Some(unpinned), "AXGroup", "");
            f.push(Some(strip), "AXSlider", "");
            (f, w)
        }

        /// Edge 垂直形（实测 159）：`W>AXGroup×4>AXTabGroup>AXGroup>AXGroup>AXTabGroup>AXScrollArea>AXGroup>AXGroup>
        /// 标签`，标签位于窗口下第 12 层。
        fn edge_vertical(n: usize) -> (Fake, usize) {
            let (mut f, w) = Fake::window("AXStandardWindow");
            let g = f.groups(w, 4);
            let outer = f.push(Some(g), "AXTabGroup", "");
            let pane = f.push(Some(outer), "AXGroup", "");
            let top = f.push(Some(pane), "AXGroup", "");
            f.push(Some(top), "AXPopUpButton", "");
            let mid = f.push(Some(pane), "AXGroup", "");
            let inner = f.push(Some(mid), "AXTabGroup", "");
            let scroll = f.push(Some(inner), "AXScrollArea", "");
            let list = f.groups(scroll, 2);
            f.vertical_tabs(list, n);
            f.push(Some(pane), "AXButton", "");
            (f, w)
        }

        /// Safari 形：`W>AXOpaqueProviderGroup/AXOpaqueProviderList`，标签没有子按钮。
        fn safari(n: usize) -> (Fake, usize) {
            let (mut f, w) = Fake::window("AXStandardWindow");
            let strip = f.push(Some(w), "AXOpaqueProviderGroup", "AXOpaqueProviderList");
            for t in f.tabs(strip, n) {
                f.nodes[t].kids.clear();
            }
            (f, w)
        }
    }

    impl Tree for Fake {
        type Elem = usize;

        fn elements(&self, e: &usize, _name: &str) -> Result<Vec<usize>, Fail> {
            self.visited.borrow_mut().push(*e);
            let n = &self.nodes[*e];
            if n.broken {
                return Err(Fail::Error);
            }
            Ok(n.kids.clone())
        }

        fn text(&self, e: &usize, name: &str) -> Result<Option<String>, Fail> {
            let n = &self.nodes[*e];
            let v = match name {
                "AXRole" => n.role,
                "AXSubrole" => n.sub,
                "AXTitle" => n.title,
                _ => "",
            };
            Ok((!v.is_empty()).then(|| v.to_owned()))
        }

        fn flag(&self, e: &usize, _name: &str) -> Result<Option<bool>, Fail> {
            Ok(self.nodes[*e].value)
        }

        fn origin(&self, e: &usize) -> Result<Option<(f64, f64)>, Fail> {
            Ok(self.nodes[*e].at)
        }

        fn actions(&self, e: &usize) -> Result<Vec<String>, Fail> {
            Ok(self.nodes[*e]
                .actions
                .iter()
                .map(|a| a.to_string())
                .collect())
        }
    }

    fn strip_len(f: &Fake, w: usize, b: Browser) -> Option<usize> {
        match find_strip(f, &w, b) {
            Ok(Strip::One(tabs)) => Some(tabs.len()),
            other => {
                assert!(matches!(other, Ok(Strip::None)), "{other:?}");
                None
            }
        }
    }

    #[test]
    fn safari_close_action_matched_by_selector() {
        assert!(is_close_action(
            "Name:close tab\nTarget:0x600001234\nSelector:_closeButtonClicked:"
        ));
        assert!(is_close_action(
            "Name:关闭标签页\nTarget:0x1\nSelector:_closeButtonClicked:"
        ));
        assert!(!is_close_action(
            "Name:pin tab\nTarget:0x1\nSelector:_pinTab:"
        ));
    }

    #[test]
    fn strip_search_finds_one_container() {
        let (f, w) = Fake::chrome(3);
        assert_eq!(strip_len(&f, w, Browser::Chrome), Some(3));
        let (f, w) = Fake::edge(4);
        assert_eq!(strip_len(&f, w, Browser::Edge), Some(4));
        let (f, w) = Fake::safari(2);
        assert_eq!(strip_len(&f, w, Browser::Safari), Some(2));
        // Safari 只认 AXOpaqueProviderGroup/AXOpaqueProviderList。
        let (f, w) = Fake::chrome(3);
        assert_eq!(strip_len(&f, w, Browser::Safari), None);
    }

    #[test]
    fn strip_search_finds_vertical_tabs() {
        let (f, w) = Fake::chrome_vertical(4);
        assert_eq!(strip_len(&f, w, Browser::Chrome), Some(4));
        let (f, w) = Fake::edge_vertical(30);
        assert_eq!(strip_len(&f, w, Browser::Edge), Some(30));
        match read_window(&f, &w, Browser::Edge, true) {
            Raw::Tabs(tabs) => {
                assert_eq!(tabs.len(), 30);
                assert_eq!(tabs[0].2, Some(true));
                assert!(tabs[1..].iter().all(|t| t.2 == Some(false)));
            }
            other => panic!("应读到标签：{other:?}"),
        }
    }

    /// 标签组的标签多套一层、先序排在组外标签之后时，按屏幕位置（先上后下）重排；同一层的标签不读位置。
    #[test]
    fn strip_tabs_mixed_levels_in_screen_order() {
        let (mut f, w) = Fake::window("AXStandardWindow");
        let strip = f.push(Some(w), "AXTabGroup", "");
        let loose = f.tabs(strip, 2);
        let group = f.push(Some(strip), "AXGroup", "");
        let inner = f.tabs(group, 2);
        for (t, y) in [
            (loose[0], 107.0),
            (inner[0], 175.0),
            (inner[1], 207.0),
            (loose[1], 241.0),
        ] {
            f.nodes[t].at = Some((34.0, y));
        }
        match find_strip(&f, &w, Browser::Chrome) {
            Ok(Strip::One(tabs)) => assert_eq!(tabs, vec![loose[0], inner[0], inner[1], loose[1]]),
            other => panic!("应找到一个标签栏：{other:?}"),
        }
        let (mut f, w) = Fake::chrome(3);
        let flat: Vec<usize> = (0..f.nodes.len())
            .filter(|&k| f.nodes[k].role == "AXRadioButton")
            .collect();
        for (k, &t) in flat.iter().enumerate() {
            f.nodes[t].at = Some((300.0 - 100.0 * k as f64, 52.0));
        }
        match find_strip(&f, &w, Browser::Chrome) {
            Ok(Strip::One(tabs)) => assert_eq!(tabs, flat),
            other => panic!("应找到一个标签栏：{other:?}"),
        }
    }

    #[test]
    fn strip_tabs_in_document_order() {
        // 放在嵌套分组里的标签与分组外的交错排列：按先序收集。
        let (mut f, w) = Fake::window("AXStandardWindow");
        let strip = f.push(Some(w), "AXTabGroup", "");
        let a = f.tabs(strip, 1)[0];
        let group = f.push(Some(strip), "AXGroup", "");
        let b = f.tabs(group, 2);
        let c = f.tabs(strip, 1)[0];
        match find_strip(&f, &w, Browser::Chrome) {
            Ok(Strip::One(tabs)) => assert_eq!(tabs, vec![a, b[0], b[1], c]),
            other => panic!("应找到一个标签栏：{other:?}"),
        }
    }

    #[test]
    fn strip_tabs_depth_limit_below_container() {
        // 标签栏容器下第 STRIP_DEPTH 层的标签仍能找到，再深一层不再进入；网页区域里的单选按钮不算标签。
        for (levels, found) in [(STRIP_DEPTH, Some(2)), (STRIP_DEPTH + 1, None)] {
            let (mut f, w) = Fake::window("AXStandardWindow");
            let strip = f.push(Some(w), "AXTabGroup", "");
            let g = f.groups(strip, levels - 1);
            f.tabs(g, 2);
            assert_eq!(strip_len(&f, w, Browser::Chrome), found, "levels={levels}");
        }
        let (mut f, w) = Fake::window("AXStandardWindow");
        let strip = f.push(Some(w), "AXTabGroup", "");
        let web = f.push(Some(strip), "AXWebArea", "");
        f.tabs(web, 2);
        assert_eq!(strip_len(&f, w, Browser::Chrome), None);
        assert!(!f.visited.borrow().contains(&web));
    }

    #[test]
    fn strip_search_respects_boundaries() {
        let (mut f, w) = Fake::window("AXStandardWindow");
        let web = f.push(Some(w), "AXWebArea", "");
        let scroll = f.push(Some(w), "AXScrollArea", "");
        for p in [web, scroll] {
            let strip = f.push(Some(p), "AXTabGroup", "");
            f.tabs(strip, 2);
        }
        assert_eq!(strip_len(&f, w, Browser::Chrome), None);
        let visited = f.visited.borrow();
        assert!(!visited.contains(&web) && !visited.contains(&scroll));
        drop(visited);

        // 容器在第 12 层仍能找到，第 13 层不再深入。
        for (depth, found) in [(12, Some(2)), (13, None)] {
            let (mut f, w) = Fake::window("AXStandardWindow");
            let g = f.groups(w, depth - 1);
            let strip = f.push(Some(g), "AXTabGroup", "");
            f.tabs(strip, 2);
            assert_eq!(strip_len(&f, w, Browser::Chrome), found, "depth={depth}");
            assert_eq!(f.visited.borrow().contains(&strip), found.is_some());
        }
    }

    #[test]
    fn strip_search_none_and_many() {
        let (mut f, w) = Fake::window("AXStandardWindow");
        let g = f.push(Some(w), "AXGroup", "");
        f.push(Some(g), "AXButton", "");
        assert_eq!(strip_len(&f, w, Browser::Chrome), None);
        assert!(
            matches!(read_window(&f, &w, Browser::Chrome, true), Raw::Window(e, t) if e == w && t == "win")
        );

        let (mut f, w) = Fake::window("AXStandardWindow");
        let g = f.push(Some(w), "AXGroup", "");
        for _ in 0..2 {
            let strip = f.push(Some(g), "AXTabGroup", "");
            f.tabs(strip, 2);
        }
        assert!(matches!(
            find_strip(&f, &w, Browser::Chrome),
            Ok(Strip::Many)
        ));
        assert!(matches!(
            read_window(&f, &w, Browser::Chrome, true),
            Raw::Unreadable
        ));
    }

    #[test]
    fn strip_search_error_is_unreadable_not_window() {
        let (mut f, w) = Fake::window("AXStandardWindow");
        let g = f.push(Some(w), "AXGroup", "");
        f.nodes[g].broken = true;
        assert!(matches!(
            read_window(&f, &w, Browser::Chrome, true),
            Raw::Unreadable
        ));
        assert!(matches!(
            read_window(&f, &w, Browser::Chrome, false),
            Raw::Unreadable
        ));
    }

    #[test]
    fn plain_radio_group_not_a_tab_strip() {
        let (mut f, w) = Fake::window("AXStandardWindow");
        let g = f.push(Some(w), "AXGroup", "");
        f.tabs(g, 2);
        assert_eq!(strip_len(&f, w, Browser::Chrome), None);
        assert_eq!(strip_len(&f, w, Browser::Safari), None);

        let (mut f, w) = Fake::chrome(3);
        let g = f.push(Some(w), "AXGroup", "");
        f.tabs(g, 2);
        assert_eq!(strip_len(&f, w, Browser::Chrome), Some(3));
    }

    #[test]
    fn known_window_readback_ignores_subrole() {
        let (mut f, w) = Fake::chrome(3);
        f.nodes[w].sub = "AXDialog";
        assert!(matches!(
            read_window(&f, &w, Browser::Chrome, true),
            Raw::Gone
        ));
        match read_window(&f, &w, Browser::Chrome, false) {
            Raw::Tabs(tabs) => {
                assert_eq!(tabs.len(), 3);
                assert_eq!(tabs[0].1, "tt-tab");
                assert_eq!(tabs[0].2, Some(true));
                assert_eq!(tabs[1].2, Some(false));
            }
            other => panic!("应读到标签：{other:?}"),
        }
    }

    #[test]
    fn safari_titles_kept_as_is() {
        let (f, w) = Fake::safari(2);
        match read_window(&f, &w, Browser::Safari, true) {
            Raw::Tabs(tabs) => assert_eq!(tabs[0].1, "tt-tab - Memory usage - 14.7 MB"),
            other => panic!("应读到标签：{other:?}"),
        }
    }

    #[test]
    fn close_button_must_be_unique() {
        let (mut f, w) = Fake::window("AXStandardWindow");
        let strip = f.push(Some(w), "AXTabGroup", "");
        let tabs = f.tabs(strip, 2);
        let button = f.nodes[tabs[0]].kids[0];
        assert!(
            matches!(close_control(&f, &tabs[0], Browser::Chrome), Some(Control::Press(b)) if b == button)
        );
        f.push(Some(tabs[0]), "AXButton", "");
        assert!(close_control(&f, &tabs[0], Browser::Chrome).is_none());
        f.nodes[tabs[1]].kids.clear();
        assert!(close_control(&f, &tabs[1], Browser::Edge).is_none());

        let close = "Name:close tab\nTarget:0x1\nSelector:_closeButtonClicked:";
        f.nodes[tabs[1]].actions =
            vec!["AXPress", close, "Name:pin\nTarget:0x1\nSelector:_pinTab:"];
        assert!(
            matches!(close_control(&f, &tabs[1], Browser::Safari), Some(Control::Action(a)) if a == close)
        );
        f.nodes[tabs[1]].actions.push(close);
        assert!(close_control(&f, &tabs[1], Browser::Safari).is_none());
    }

    #[test]
    fn dialog_check_by_identity() {
        let (mut f, app) = Fake::window("");
        let a = f.push(Some(app), "AXWindow", "AXStandardWindow");
        let b = f.push(Some(app), "AXWindow", "AXDialog");
        let same = |x: &usize, y: &usize| x == y;
        let before = dialogs(&f, &app).expect("读得到窗口列表");
        assert_eq!(before, vec![b]);
        assert_eq!(
            dialog_check(&before, dialogs(&f, &app), same),
            DialogCheck::None
        );
        // 原有窗口子角色翻成 AXDialog 也算新出现的确认框。
        f.nodes[a].sub = "AXDialog";
        assert_eq!(
            dialog_check(&before, dialogs(&f, &app), same),
            DialogCheck::New
        );
        f.nodes[app].broken = true;
        assert_eq!(
            dialog_check(&before, dialogs(&f, &app), same),
            DialogCheck::Unknown
        );
    }
}
