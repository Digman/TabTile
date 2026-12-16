//! 浏览器标签页：受支持的浏览器、平台读到的标签与身份，以及关闭、切换前后的核对。

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use crate::repeat::WindowKey;
use crate::switcher::{AppScope, SwitcherSet, app_matches};

/// 能列出标签页的浏览器。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browser {
    Chrome,
    Edge,
    Safari,
}

/// 受支持名单：macOS bundle id 与 Windows 可执行文件名（按 `app_matches` 比对）。
const SUPPORTED: [(&str, Browser); 5] = [
    ("com.google.Chrome", Browser::Chrome),
    ("com.microsoft.edgemac", Browser::Edge),
    ("com.apple.Safari", Browser::Safari),
    ("chrome.exe", Browser::Chrome),
    ("msedge.exe", Browser::Edge),
];

impl Browser {
    /// 标签列表标题与日志里用的显示名。
    pub fn name(self) -> &'static str {
        match self {
            Browser::Chrome => "Google Chrome",
            Browser::Edge => "Microsoft Edge",
            Browser::Safari => "Safari",
        }
    }
}

/// `app`（macOS bundle id，或 Windows 可执行文件的路径或文件名）是哪个受支持的浏览器；不在名单里为 None。
pub fn browser_of(app: &str) -> Option<Browser> {
    SUPPORTED
        .iter()
        .find(|(name, _)| app_matches(app, name))
        .map(|&(_, browser)| browser)
}

/// 这次打开切换器是否改列标签页：该套应用范围为“当前应用”且开着“显示浏览器标签页”，前台应用 `frontmost`
/// 是受支持的浏览器，并且不在例外名单里（`exceptions` 为全部例外应用，不论隐藏与拦截设置）。返回该浏览器。
pub fn tabs_browser(
    set: &SwitcherSet,
    frontmost: Option<&str>,
    exceptions: &[String],
) -> Option<Browser> {
    if set.apps != AppScope::Current || !set.browser_tabs {
        return None;
    }
    let app = frontmost?;
    if exceptions.iter().any(|e| app_matches(app, e)) {
        return None;
    }
    browser_of(app)
}

/// 标签身份：平台在一次会话内发放的序号，不是哈希，也不随标题变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TabId(pub u64);

/// 读到的一个标签页（或窗口项）。`active` 为 None 表示是否当前未知。
#[derive(Clone, PartialEq, Eq)]
pub struct TabInfo {
    pub id: TabId,
    pub title: String,
    pub active: Option<bool>,
}

/// 只输出身份、当前状态与标题字符数，日志里不出现标题内容。
impl fmt::Debug for TabInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TabInfo")
            .field("id", &self.id)
            .field("active", &self.active)
            .field(
                "title",
                &format_args!("<{} chars>", self.title.chars().count()),
            )
            .finish()
    }
}

/// 一个窗口的读取结果。`Window`：没有标签栏的普通窗口（窗口项），`title` 为窗口标题、`active` 恒为 `Some(true)`，
/// 身份由平台以窗口元素领取；`Gone`：窗口已不存在或不列出；`Unreadable`：读不了。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabRead {
    Tabs(Vec<TabInfo>),
    Window(TabInfo),
    Gone,
    Unreadable,
}

/// 标签会话里的一段（一个窗口）；`entry` 为真时 `tabs` 恰好一项（窗口项）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabStrip {
    pub window: WindowKey,
    pub tabs: Vec<TabInfo>,
    pub entry: bool,
}

impl TabStrip {
    /// 由窗口 `window` 的读取结果组成一段：读到标签或窗口项时为 Some，窗口不在或读不了时为 None。
    pub fn from_read(window: WindowKey, read: TabRead) -> Option<TabStrip> {
        match read {
            TabRead::Tabs(tabs) => Some(TabStrip {
                window,
                tabs,
                entry: false,
            }),
            TabRead::Window(tab) => Some(TabStrip {
                window,
                tabs: vec![tab],
                entry: true,
            }),
            TabRead::Gone | TabRead::Unreadable => None,
        }
    }
}

/// 切换目标：窗口与标签身份。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabRef {
    pub window: WindowKey,
    pub id: TabId,
}

/// 关闭目标：只在所在窗口的标签当前已知、且不是窗口项时产生。`index`、`count`、`active` 是显示时的位置、
/// 该窗口标签数与是否当前，动手前的预检按这三项核对。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabTarget {
    pub window: WindowKey,
    pub id: TabId,
    pub index: usize,
    pub count: usize,
    pub active: bool,
}

/// 关闭结果。`Closed` 的载荷是确认关掉时的回读，不会是 `Unreadable`；`Changed` 带预检时的回读，
/// `Changed(Unreadable)` 表示不知道现在的样子；`Failed` 为确定没关掉；`Blocked` 为浏览器弹出了确认框；
/// `Unsure` 为判断不了。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabClose {
    Closed(TabRead),
    Changed(TabRead),
    Failed,
    Blocked,
    Unsure,
}

/// Chrome、Edge 在标签标题后附加的内存用量标签（中英文界面），见 `clean_tab_title`。
pub const MEMORY_LABELS: &[&str] = &[
    "Memory usage",
    "High memory usage",
    "内存用量",
    "内存用量高",
    "内存使用量",
    "内存使用量高",
];

/// 去掉浏览器附加在标题末尾的 ` - <标签> - <其余文字>`（Chrome、Edge 的格式为 `$1 - <标签> - $2`），
/// 标签须是 `labels` 之一；未知后缀原样保留，`labels` 为空时原样返回。
pub fn clean_tab_title(raw: &str, labels: &[&str]) -> String {
    labels
        .iter()
        .filter_map(|label| {
            let pattern = format!(" - {label} - ");
            raw.rfind(&pattern)
                .filter(|&at| at + pattern.len() < raw.len())
        })
        .max()
        .map_or_else(|| raw.to_owned(), |at| raw[..at].to_owned())
}

/// 标签所在的标签组：有名称，或未命名（Chrome；Edge 会给未命名的组自动起名，按有名称处理）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabGroup<'a> {
    Named(&'a str),
    Unnamed,
}

/// Chrome、Edge 在标签标题末尾附加的标签组说明（中英文界面，实测于 Chrome 158、Edge 159）：组名夹在前后两段之间，
/// 后段为空时组名直到末尾。
const GROUP_FORMATS: &[(&str, &str)] = &[
    (" - Part of tab group ", ""),
    (" - Part of group ", ""),
    (" - 属于“", "”群组"),
    (" - 选项卡组 ", " 的一部分"),
];

/// Chrome 未命名标签组的说明（中英文界面）。
const UNNAMED_GROUP_SUFFIXES: &[&str] = &[" - Part of unnamed group", " - 属于未命名群组"];

/// 拆出标题末尾的标签组说明（见 `GROUP_FORMATS`，须在去掉内存用量之后调用）：返回去掉说明后的标题与所在的组；
/// 没有说明、组名为空或说明之后还有别的文字时原样返回、组为 None。浏览器只把说明写进标签的辅助功能名称，
/// 这里是取得分组的唯一来源。
pub fn split_group(title: &str) -> (&str, Option<TabGroup<'_>>) {
    if let Some(s) = UNNAMED_GROUP_SUFFIXES.iter().find(|s| title.ends_with(*s)) {
        return (&title[..title.len() - s.len()], Some(TabGroup::Unnamed));
    }
    GROUP_FORMATS
        .iter()
        .filter_map(|(head, tail)| {
            let body = title.strip_suffix(tail)?;
            let at = body.rfind(head)?;
            let name = &body[at + head.len()..];
            (!name.is_empty()).then_some((at, name))
        })
        .max_by_key(|&(at, _)| at)
        .map_or((title, None), |(at, name)| {
            (&title[..at], Some(TabGroup::Named(name)))
        })
}

/// 核对一个窗口读到的标签：为空、身份重复或没有一个是当前（读不全）时读不了；当前状态有未知或为真的多于一个时，
/// 全部记为当前未知后照常列出；其余原样返回。
pub fn checked(tabs: Vec<TabInfo>) -> TabRead {
    let mut ids = HashSet::new();
    if tabs.is_empty()
        || !tabs.iter().all(|t| ids.insert(t.id))
        || tabs.iter().all(|t| t.active == Some(false))
    {
        return TabRead::Unreadable;
    }
    let actives = tabs.iter().filter(|t| t.active == Some(true)).count();
    if actives > 1 || tabs.iter().any(|t| t.active.is_none()) {
        return TabRead::Tabs(
            tabs.into_iter()
                .map(|t| TabInfo { active: None, ..t })
                .collect(),
        );
    }
    TabRead::Tabs(tabs)
}

/// 关闭前的预检（只在目标所在窗口当前已知时调用）：回读 `fresh` 的标签数、目标位置上的身份与当前状态都与
/// 显示时相同才放行；否则（含窗口项、窗口没了、读不了）返回 `Changed`，带上这次回读。
///
/// # Errors
/// 回读与目标不符时返回 `TabClose::Changed(fresh)`。
pub fn preflight(fresh: &TabRead, target: &TabTarget) -> Result<(), TabClose> {
    if in_place(fresh, target).is_some_and(|t| t.active == Some(target.active)) {
        Ok(())
    } else {
        Err(TabClose::Changed(fresh.clone()))
    }
}

/// 回读 `fresh` 是标签列表、页数与 `target` 记下的相同且原位仍是目标时，返回原位的标签；否则为 None。
fn in_place<'a>(fresh: &'a TabRead, target: &TabTarget) -> Option<&'a TabInfo> {
    match fresh {
        TabRead::Tabs(tabs) if tabs.len() == target.count => {
            tabs.get(target.index).filter(|t| t.id == target.id)
        }
        _ => None,
    }
}

/// 切换前：身份 `id` 在回读 `fresh` 里的位置（按身份找，不要求在原位）；不是标签列表或找不到为 None。
pub fn switch_index(fresh: &TabRead, id: TabId) -> Option<usize> {
    match fresh {
        TabRead::Tabs(tabs) => tabs.iter().position(|t| t.id == id),
        _ => None,
    }
}

/// 切换后：身份 `id` 在回读 `after` 里已是当前（`Some(true)`）；当前未知或不在都为假。
pub fn switched(after: &TabRead, id: TabId) -> bool {
    match after {
        TabRead::Tabs(tabs) => tabs.iter().any(|t| t.id == id && t.active == Some(true)),
        _ => false,
    }
}

/// 关闭后的回读 `after` 是否确认目标 `target` 已关掉：标签列表里没有它、窗口项不是它、窗口已不存在时返回该回读；
/// 读不了或目标仍在为 None。
pub fn close_confirmed(target: TabId, after: &TabRead) -> Option<TabRead> {
    let gone = match after {
        TabRead::Tabs(tabs) => tabs.iter().all(|t| t.id != target),
        TabRead::Window(tab) => tab.id != target,
        TabRead::Gone => true,
        TabRead::Unreadable => false,
    };
    gone.then(|| after.clone())
}

/// 一次确认框检查的结果：发现动作前没有的新框 / 完整查过没有 / 没查完（超时、出错）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogCheck {
    New,
    None,
    Unknown,
}

/// 关闭后的一轮回读：先看目标是否已消失（`Closed`），再看是否弹出了新的确认框（`Blocked`）；两者都不是时为 None，
/// 继续轮询。
pub fn close_step(target: TabId, after: &TabRead, dialog: DialogCheck) -> Option<TabClose> {
    match close_confirmed(target, after) {
        Some(read) => Some(TabClose::Closed(read)),
        None => (dialog == DialogCheck::New).then_some(TabClose::Blocked),
    }
}

/// 回读截止仍未确认时的结论：最后一次回读完整读到目标仍在、且最后一次确认框检查完整走完没有发现，为确定没关掉
/// （`Failed`）；其余判断不了（`Unsure`）。
pub fn close_outcome(target: TabId, last: &TabRead, last_dialog: DialogCheck) -> TabClose {
    let still = matches!(last, TabRead::Tabs(tabs) if tabs.iter().any(|t| t.id == target));
    if still && last_dialog == DialogCheck::None {
        TabClose::Failed
    } else {
        TabClose::Unsure
    }
}

/// 关闭动作之后的回读轮询（两平台共用）：每轮先等 `poll`，再发起一轮回读（`round` 收到截止 `limit`，返回这一轮的
/// 读数与确认框检查），判定成立（见 [`close_step`]）即返回。剩余时间不够再等一次并完成一轮（按上一轮实际用时估计）
/// 时，按上一轮的完整证据收口；某一轮结束时已到截止，按这一轮收口（见 [`close_outcome`]）。`now` 为起点以来的时长，
/// `sleep` 用于等待。
pub fn poll_close(
    target: TabId,
    limit: Duration,
    poll: Duration,
    mut now: impl FnMut() -> Duration,
    mut sleep: impl FnMut(Duration),
    mut round: impl FnMut(Duration) -> (TabRead, DialogCheck),
) -> TabClose {
    let mut last: Option<(TabRead, DialogCheck, Duration)> = None;
    loop {
        let left = limit.saturating_sub(now());
        if let Some((after, dialog, took)) = &last
            && left < poll + *took
        {
            return close_outcome(target, after, *dialog);
        }
        sleep(poll.min(left));
        let started = now();
        let (after, dialog) = round(limit);
        if let Some(result) = close_step(target, &after, dialog) {
            return result;
        }
        let ended = now();
        if ended >= limit {
            return close_outcome(target, &after, dialog);
        }
        last = Some((after, dialog, ended.saturating_sub(started)));
    }
}

/// 关闭没有关闭控件的标签时用到的平台操作（垂直标签栏、标签很多时的横向标签栏只给当前标签显示关闭按钮）。实现
/// 记下每次回读到的各标签元素，按身份动手。
pub trait SelectOps {
    /// 标签的关闭控件。
    type Control;
    /// 回读该窗口（每次自带新的读取预算），并记下这次读到的标签元素。
    fn read(&mut self) -> TabRead;
    /// 选中已记下的身份为 `id` 的标签，不把浏览器窗口带到前台。
    fn select(&mut self, id: TabId);
    /// 最近一次回读里身份为 `id` 的标签唯一的关闭控件。
    fn control(&mut self, id: TabId) -> Option<Self::Control>;
    /// 按下关闭控件 `control`，按回读与确认框检查轮询出关闭结论（见 [`poll_close`]）。
    fn close(&mut self, control: Self::Control) -> TabClose;
    /// 起点以来的时长。
    fn now(&self) -> Duration;
    /// 等待 `d`。
    fn sleep(&mut self, d: Duration);
}

/// 关闭没有关闭控件的后台标签 `target`（预检时记下的位置与页数）：先选中它，等它成为当前并露出关闭控件后关闭，
/// 再切回原来的当前标签 `original`。两段等待各以 `limit` 为限（自各自开始起算），每轮先等 `poll` 再回读。
///
/// 等待中的回读按预检的标准核对：页数或目标位置变了（含窗口已关）就不动手，按已变化交回这次回读，免得在变化后的
/// 窗口里关错页或连最后一页一起关掉；读不了时继续等。
///
/// 没关掉时（等到期仍没有关闭控件，什么也不发；或按下关闭控件后确定没关掉，此时再回读一次）按最后一次回读决定
/// 是否切回：浏览器还停在目标上（例如固定标签）才切回，原来的标签仍是当前（选中没生效或已被切回）直接按没关掉
/// 结束，页数或目标位置变了、当前标签已换成别的或读不了时按已变化交回这次回读，不把当前标签再切走，也不凭记下的
/// 旧元素动作。切回没能确认时同样按已变化交回最后一次回读。
///
/// 弹出确认框（`Blocked`）时留给用户处理，判断不了（`Unsure`）时不再动它。关掉后只在原来的标签仍在且不是当前时
/// 切回；切回得到确认时，已关闭的结论改用切回后的回读（列表里的当前标签与浏览器一致，下次预检才对得上），没能
/// 确认时仍用关闭时的回读。
pub fn close_selected<O: SelectOps>(
    ops: &mut O,
    target: &TabTarget,
    original: TabId,
    limit: Duration,
    poll: Duration,
) -> TabClose {
    /// 选中后等到的结果：可以关闭（带关闭控件），或窗口已与预检时不同。
    enum Ready<C> {
        Close(C),
        Changed,
    }
    ops.select(target.id);
    let (ready, last) = wait_read(ops, limit, poll, |ops, read| match read {
        TabRead::Unreadable => None,
        _ if in_place(read, target).is_none() => Some(Ready::Changed),
        _ if switched(read, target.id) => ops.control(target.id).map(Ready::Close),
        _ => None,
    });
    let (result, last) = match ready {
        Some(Ready::Close(c)) => match ops.close(c) {
            TabClose::Failed => (TabClose::Failed, ops.read()),
            result => (result, last),
        },
        Some(Ready::Changed) => return TabClose::Changed(last),
        None => (TabClose::Failed, last),
    };
    let back = match &result {
        TabClose::Closed(TabRead::Tabs(tabs)) => tabs
            .iter()
            .any(|t| t.id == original && t.active != Some(true)),
        TabClose::Failed if in_place(&last, target).is_none() => return TabClose::Changed(last),
        TabClose::Failed if switched(&last, target.id) => true,
        TabClose::Failed if switched(&last, original) => return TabClose::Failed,
        TabClose::Failed => return TabClose::Changed(last),
        _ => false,
    };
    if !back {
        return result;
    }
    ops.select(original);
    let (restored, last) = wait_read(ops, limit, poll, |_, read| {
        switched(read, original).then(|| read.clone())
    });
    match (result, restored) {
        (TabClose::Closed(read), Some(after)) => {
            TabClose::Closed(close_confirmed(target.id, &after).unwrap_or(read))
        }
        (TabClose::Failed, None) => TabClose::Changed(last),
        (result, _) => result,
    }
}

/// 每轮先等 `poll` 再回读，`check` 对这次回读给出结果即返回；自调用起过了 `limit` 仍没有时为 None。都带上最后一次
/// 回读。
fn wait_read<O: SelectOps, R>(
    ops: &mut O,
    limit: Duration,
    poll: Duration,
    mut check: impl FnMut(&mut O, &TabRead) -> Option<R>,
) -> (Option<R>, TabRead) {
    let deadline = ops.now() + limit;
    loop {
        ops.sleep(poll);
        let read = ops.read();
        if let Some(r) = check(ops, &read) {
            return (Some(r), read);
        }
        if ops.now() >= deadline {
            return (None, read);
        }
    }
}

/// 平台的标签身份表：会话号、每个窗口已发过号的元素，以及下一个序号。表只增不删，换会话时清空映射，序号继续递增。
pub struct TabTable<E> {
    token: u64,
    next: u64,
    windows: Vec<(WindowKey, Vec<(TabId, E)>)>,
}

impl<E> TabTable<E> {
    /// 空表（会话号 0），可放进 `static Mutex`。
    pub const fn new() -> Self {
        TabTable {
            token: 0,
            next: 0,
            windows: Vec::new(),
        }
    }

    /// 换成会话 `token` 的空表；只由 `request_tabs`（测试为 `tabs_begin`）在发起读取前调用。
    pub fn begin(&mut self, token: u64) {
        self.token = token;
        self.windows.clear();
    }

    /// 为窗口 `window` 一次读到的元素 `elems` 发放身份，与 `elems` 一一对应。`token` 与表不符时返回 None，不改表。
    /// 与该窗口表中元素 `same` 的沿用原号，否则发新号并追加；同一次读取里互相 `same` 的元素因此领同一个号，
    /// 只追加第一个。
    pub fn assign(
        &mut self,
        token: u64,
        window: WindowKey,
        elems: Vec<E>,
        same: impl Fn(&E, &E) -> bool,
    ) -> Option<Vec<TabId>> {
        if token != self.token {
            return None;
        }
        let at = match self.windows.iter().position(|(w, _)| *w == window) {
            Some(at) => at,
            None => {
                self.windows.push((window, Vec::new()));
                self.windows.len() - 1
            }
        };
        let known = &mut self.windows[at].1;
        let mut ids = Vec::with_capacity(elems.len());
        for elem in elems {
            let id = match known.iter().find(|(_, e)| same(e, &elem)) {
                Some(&(id, _)) => id,
                None => {
                    self.next += 1;
                    let id = TabId(self.next);
                    known.push((id, elem));
                    id
                }
            };
            ids.push(id);
        }
        Some(ids)
    }
}

impl<E> Default for TabTable<E> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::switcher::AppScope;
    use crate::switcher::tests::set_with;

    fn t(id: u64, title: &str, active: Option<bool>) -> TabInfo {
        TabInfo {
            id: TabId(id),
            title: title.into(),
            active,
        }
    }

    fn target(id: u64, index: usize, count: usize, active: bool) -> TabTarget {
        TabTarget {
            window: 7,
            id: TabId(id),
            index,
            count,
            active,
        }
    }

    /// 发放的身份按序号列出。
    fn n(ids: Option<Vec<TabId>>) -> Vec<u64> {
        ids.expect("会话号相符").into_iter().map(|t| t.0).collect()
    }

    fn same(a: &Vec<i32>, b: &Vec<i32>) -> bool {
        a == b
    }

    #[test]
    fn browser_of_matches_bundle_ids_and_exe_names() {
        assert_eq!(browser_of("com.google.Chrome"), Some(Browser::Chrome));
        assert_eq!(browser_of("com.microsoft.edgemac"), Some(Browser::Edge));
        assert_eq!(browser_of("com.apple.Safari"), Some(Browser::Safari));
        assert_eq!(
            browser_of(r"c:\program files\google\chrome\application\chrome.exe"),
            Some(Browser::Chrome)
        );
        assert_eq!(browser_of(r"c:\x\msedge.exe"), Some(Browser::Edge));
        assert_eq!(browser_of("com.google.Chrome.canary"), None);
        assert_eq!(browser_of("org.mozilla.firefox"), None);
        assert_eq!(Browser::Chrome.name(), "Google Chrome");
        assert_eq!(Browser::Edge.name(), "Microsoft Edge");
        assert_eq!(Browser::Safari.name(), "Safari");
    }

    #[test]
    fn tabs_browser_needs_current_scope_switch_and_not_excepted() {
        let mut set = set_with("cmd+grave");
        set.apps = AppScope::Current;
        set.browser_tabs = true;
        let chrome = Some("com.google.Chrome");
        assert_eq!(tabs_browser(&set, chrome, &[]), Some(Browser::Chrome));
        assert_eq!(
            tabs_browser(&set, Some(r"c:\x\msedge.exe"), &[]),
            Some(Browser::Edge)
        );
        assert_eq!(
            tabs_browser(&set, chrome, &["com.google.chrome".to_owned()]),
            None
        );
        assert_eq!(
            tabs_browser(&set, Some(r"c:\x\msedge.exe"), &["msedge.exe".to_owned()]),
            None
        );
        assert_eq!(tabs_browser(&set, None, &[]), None);
        assert_eq!(tabs_browser(&set, Some("com.apple.TextEdit"), &[]), None);
        set.browser_tabs = false;
        assert_eq!(tabs_browser(&set, chrome, &[]), None);
        set.browser_tabs = true;
        set.apps = AppScope::All;
        assert_eq!(tabs_browser(&set, chrome, &[]), None);
        set.apps = AppScope::Others;
        assert_eq!(tabs_browser(&set, chrome, &[]), None);
    }

    #[test]
    fn tab_info_debug_hides_title() {
        let s = format!(
            "{:?}",
            TabClose::Closed(TabRead::Tabs(vec![t(1, "tt-secret-title", Some(true))]))
        );
        assert!(!s.contains("tt-secret") && s.contains("15 chars"), "{s}");
        assert!(s.contains("TabId(1)") && s.contains("Some(true)"), "{s}");
    }

    #[test]
    fn clean_tab_title_strips_only_listed_suffix() {
        assert_eq!(
            clean_tab_title("Example - Memory usage - 14.5 MB", MEMORY_LABELS),
            "Example"
        );
        assert_eq!(
            clean_tab_title("示例 - 内存用量高 - 1.2 GB", MEMORY_LABELS),
            "示例"
        );
        assert_eq!(
            clean_tab_title("示例 - 内存使用量 - 80 MB", MEMORY_LABELS),
            "示例"
        );
        assert_eq!(
            clean_tab_title("发布包 - Linux - 120 MB", MEMORY_LABELS),
            "发布包 - Linux - 120 MB"
        );
        assert_eq!(
            clean_tab_title("X - Memory usage - 1 GB", &[]),
            "X - Memory usage - 1 GB"
        );
    }

    /// 实测原文（去掉内存用量之后）：Chrome、Edge 的中英文界面，有名称与未命名的组都拆出标题与组。
    #[test]
    fn split_group_reads_measured_suffixes() {
        use TabGroup::{Named, Unnamed};
        for (raw, title, group) in [
            ("GP-2 - Part of group Work", "GP-2", Some(Named("Work"))),
            ("GP-5 - Part of unnamed group", "GP-5", Some(Unnamed)),
            ("GP-2 - 属于“工作”群组", "GP-2", Some(Named("工作"))),
            ("GP-5 - 属于未命名群组", "GP-5", Some(Unnamed)),
            ("GP-2 - Part of tab group Work", "GP-2", Some(Named("Work"))),
            (
                "GP-5 - Part of tab group Group 2",
                "GP-5",
                Some(Named("Group 2")),
            ),
            ("GP-2 - 选项卡组 工作 的一部分", "GP-2", Some(Named("工作"))),
            ("GP-5 - 选项卡组 2 组 的一部分", "GP-5", Some(Named("2 组"))),
        ] {
            assert_eq!(split_group(raw), (title, group), "{raw}");
        }
    }

    /// 没有组说明、组名为空或说明不在末尾时原样返回；标题里的“ - ”不影响拆分。
    #[test]
    fn split_group_keeps_other_titles() {
        for raw in [
            "需求文档 - 飞书",
            "GP-2 - Part of group ",
            "GP-2 - 选项卡组  的一部分",
            "GP-2 - Part of unnamed group - Audio playing",
            "",
        ] {
            assert_eq!(split_group(raw), (raw, None), "{raw}");
        }
        assert_eq!(
            split_group("A - B - Part of group C - D"),
            ("A - B", Some(TabGroup::Named("C - D")))
        );
        assert_eq!(
            split_group(" - Part of unnamed group"),
            ("", Some(TabGroup::Unnamed))
        );
    }

    #[test]
    fn checked_unreadable_on_empty_or_duplicate_ids() {
        assert_eq!(checked(vec![]), TabRead::Unreadable);
        assert_eq!(
            checked(vec![t(1, "a", Some(true)), t(1, "b", Some(false))]),
            TabRead::Unreadable
        );
    }

    #[test]
    fn checked_zero_active_is_unreadable() {
        assert_eq!(
            checked(vec![t(1, "a", Some(false)), t(2, "b", Some(false))]),
            TabRead::Unreadable
        );
    }

    #[test]
    fn checked_unknown_active_keeps_tabs() {
        let unknown = TabRead::Tabs(vec![t(1, "a", None), t(2, "b", None), t(3, "c", None)]);
        assert_eq!(
            checked(vec![
                t(1, "a", Some(true)),
                t(2, "b", Some(true)),
                t(3, "c", Some(false))
            ]),
            unknown
        );
        assert_eq!(
            checked(vec![
                t(1, "a", Some(true)),
                t(2, "b", None),
                t(3, "c", Some(false))
            ]),
            unknown
        );
        let fine = vec![t(1, "a", Some(false)), t(2, "b", Some(true))];
        assert_eq!(checked(fine.clone()), TabRead::Tabs(fine));
    }

    #[test]
    fn strip_from_read() {
        let s = TabStrip::from_read(7, TabRead::Window(t(9, "Settings", Some(true)))).unwrap();
        assert_eq!((s.window, s.entry, s.tabs.len()), (7, true, 1));
        let s = TabStrip::from_read(
            7,
            TabRead::Tabs(vec![t(1, "a", Some(true)), t(2, "b", Some(false))]),
        )
        .unwrap();
        assert_eq!((s.window, s.entry, s.tabs.len()), (7, false, 2));
        assert_eq!(TabStrip::from_read(7, TabRead::Gone), None);
        assert_eq!(TabStrip::from_read(7, TabRead::Unreadable), None);
    }

    /// 显示时的三页：A 为当前，B、C 同名。
    fn shown() -> Vec<TabInfo> {
        vec![
            t(1, "a", Some(true)),
            t(2, "y", Some(false)),
            t(3, "y", Some(false)),
        ]
    }

    #[test]
    fn preflight_accepts_same_position_count_and_active() {
        assert_eq!(
            preflight(&TabRead::Tabs(shown()), &target(2, 1, 3, false)),
            Ok(())
        );
        assert_eq!(
            preflight(&TabRead::Tabs(shown()), &target(1, 0, 3, true)),
            Ok(())
        );
    }

    #[test]
    fn preflight_rejects_true_swap() {
        let fresh = TabRead::Tabs(vec![
            t(1, "a", Some(true)),
            t(3, "y", Some(false)),
            t(2, "y", Some(false)),
        ]);
        assert_eq!(
            preflight(&fresh, &target(2, 1, 3, false)),
            Err(TabClose::Changed(fresh.clone()))
        );
    }

    #[test]
    fn preflight_rejects_same_title_replacement() {
        let fresh = TabRead::Tabs(vec![
            t(1, "a", Some(true)),
            t(4, "y", Some(false)),
            t(3, "y", Some(false)),
        ]);
        assert_eq!(
            preflight(&fresh, &target(2, 1, 3, false)),
            Err(TabClose::Changed(fresh.clone()))
        );
    }

    #[test]
    fn preflight_rejects_protection_upgrade() {
        let upgraded = TabRead::Tabs(vec![
            t(1, "a", Some(false)),
            t(2, "y", Some(true)),
            t(3, "y", Some(false)),
        ]);
        assert_eq!(
            preflight(&upgraded, &target(2, 1, 3, false)),
            Err(TabClose::Changed(upgraded.clone()))
        );
        let last = TabRead::Tabs(vec![t(2, "y", Some(true))]);
        assert_eq!(
            preflight(&last, &target(2, 1, 3, false)),
            Err(TabClose::Changed(last.clone()))
        );
        let unknown = TabRead::Tabs(vec![t(1, "a", None), t(2, "y", None), t(3, "y", None)]);
        assert_eq!(
            preflight(&unknown, &target(2, 1, 3, false)),
            Err(TabClose::Changed(unknown.clone()))
        );
    }

    #[test]
    fn preflight_window_gone_and_unreadable() {
        for fresh in [
            TabRead::Window(t(2, "y", Some(true))),
            TabRead::Gone,
            TabRead::Unreadable,
        ] {
            assert_eq!(
                preflight(&fresh, &target(2, 1, 3, false)),
                Err(TabClose::Changed(fresh.clone()))
            );
        }
    }

    #[test]
    fn preflight_unreadable_is_changed() {
        assert_eq!(
            preflight(&TabRead::Unreadable, &target(1, 0, 3, true)),
            Err(TabClose::Changed(TabRead::Unreadable))
        );
    }

    #[test]
    fn switch_index_and_switched() {
        let fresh = TabRead::Tabs(vec![
            t(1, "a", Some(true)),
            t(3, "c", Some(false)),
            t(2, "b", Some(false)),
        ]);
        assert_eq!(switch_index(&fresh, TabId(2)), Some(2));
        assert_eq!(switch_index(&fresh, TabId(9)), None);
        assert_eq!(
            switch_index(&TabRead::Window(t(2, "b", Some(true))), TabId(2)),
            None
        );
        assert_eq!(switch_index(&TabRead::Unreadable, TabId(2)), None);
        let after = |active| TabRead::Tabs(vec![t(1, "a", Some(false)), t(2, "b", active)]);
        assert!(switched(&after(Some(true)), TabId(2)));
        assert!(!switched(&after(Some(false)), TabId(2)));
        assert!(!switched(&after(None), TabId(2)));
        assert!(!switched(&after(Some(true)), TabId(9)));
        assert!(!switched(&TabRead::Gone, TabId(2)));
    }

    #[test]
    fn close_confirmed_by_identity() {
        let tabs = |ids: &[u64]| {
            TabRead::Tabs(
                ids.iter()
                    .enumerate()
                    .map(|(i, &id)| t(id, "x", Some(i == 0)))
                    .collect(),
            )
        };
        let after = tabs(&[1, 3]);
        assert_eq!(close_confirmed(TabId(2), &after), Some(after.clone()));
        let after = tabs(&[1, 3, 9]);
        assert_eq!(close_confirmed(TabId(2), &after), Some(after.clone()));
        assert_eq!(close_confirmed(TabId(2), &tabs(&[2, 3])), None);
        assert_eq!(close_confirmed(TabId(2), &TabRead::Unreadable), None);
        assert_eq!(
            close_confirmed(TabId(2), &TabRead::Gone),
            Some(TabRead::Gone)
        );
        let single = TabRead::Window(t(9, "only", Some(true)));
        assert_eq!(close_confirmed(TabId(2), &single), Some(single.clone()));
        let same = TabRead::Window(t(2, "only", Some(true)));
        assert_eq!(close_confirmed(TabId(2), &same), None);
    }

    #[test]
    fn close_step_order() {
        let still = TabRead::Tabs(vec![t(1, "a", Some(true)), t(2, "b", Some(false))]);
        assert_eq!(
            close_step(TabId(2), &still, DialogCheck::New),
            Some(TabClose::Blocked)
        );
        assert_eq!(
            close_step(TabId(2), &TabRead::Gone, DialogCheck::New),
            Some(TabClose::Closed(TabRead::Gone))
        );
        let gone = TabRead::Tabs(vec![t(1, "a", Some(true))]);
        assert_eq!(
            close_step(TabId(2), &gone, DialogCheck::New),
            Some(TabClose::Closed(gone.clone()))
        );
        assert_eq!(close_step(TabId(2), &still, DialogCheck::None), None);
        assert_eq!(close_step(TabId(2), &still, DialogCheck::Unknown), None);
        assert_eq!(
            close_step(TabId(2), &TabRead::Unreadable, DialogCheck::New),
            Some(TabClose::Blocked)
        );
        assert_eq!(
            close_step(TabId(2), &TabRead::Unreadable, DialogCheck::None),
            None
        );
    }

    #[test]
    fn close_outcome_classifies_evidence() {
        let still = TabRead::Tabs(vec![t(1, "a", Some(true)), t(2, "b", Some(false))]);
        assert_eq!(
            close_outcome(TabId(2), &still, DialogCheck::None),
            TabClose::Failed
        );
        assert_eq!(
            close_outcome(TabId(2), &still, DialogCheck::Unknown),
            TabClose::Unsure
        );
        assert_eq!(
            close_outcome(TabId(2), &TabRead::Unreadable, DialogCheck::None),
            TabClose::Unsure
        );
    }

    /// 假时钟下跑 `poll_close`：第 n 轮（从 0 起）用时与读数由 `script(n)` 给出；返回结论与每轮开始时距截止的剩余。
    fn run_poll(
        script: impl Fn(usize) -> (Duration, TabRead, DialogCheck),
    ) -> (TabClose, Vec<Duration>) {
        let limit = Duration::from_millis(1000);
        let clock = std::cell::Cell::new(Duration::ZERO);
        let starts = std::cell::RefCell::new(Vec::new());
        let result = poll_close(
            TabId(2),
            limit,
            Duration::from_millis(50),
            || clock.get(),
            |d| clock.set(clock.get() + d),
            |_| {
                let n = starts.borrow().len();
                starts.borrow_mut().push(limit.saturating_sub(clock.get()));
                let (cost, read, dialog) = script(n);
                clock.set(clock.get() + cost);
                (read, dialog)
            },
        );
        (result, starts.into_inner())
    }

    fn still() -> TabRead {
        TabRead::Tabs(vec![t(1, "a", Some(true)), t(2, "b", Some(false))])
    }

    #[test]
    fn poll_close_ends_with_last_full_round() {
        let ms = Duration::from_millis;
        let (result, starts) = run_poll(|_| (ms(10), still(), DialogCheck::None));
        assert_eq!(result, TabClose::Failed);
        assert!(starts.len() > 2);
        assert!(starts.iter().all(|left| *left >= ms(10)), "{starts:?}");
    }

    #[test]
    fn poll_close_last_round_timeout_is_unsure() {
        let ms = Duration::from_millis;
        let (result, starts) = run_poll(|n| {
            if n < 3 {
                (ms(10), still(), DialogCheck::None)
            } else {
                (ms(2000), TabRead::Unreadable, DialogCheck::Unknown)
            }
        });
        assert_eq!(result, TabClose::Unsure);
        assert_eq!(starts.len(), 4);
    }

    #[test]
    fn poll_close_new_dialog_blocks() {
        let ms = Duration::from_millis;
        let (result, starts) = run_poll(|n| {
            let dialog = if n == 2 {
                DialogCheck::New
            } else {
                DialogCheck::None
            };
            (ms(10), still(), dialog)
        });
        assert_eq!(result, TabClose::Blocked);
        assert_eq!(starts.len(), 3);
    }

    #[test]
    fn poll_close_target_gone_closes() {
        let ms = Duration::from_millis;
        let left = TabRead::Tabs(vec![t(1, "a", Some(true))]);
        let (result, starts) = run_poll(|n| {
            let read = if n == 1 { left.clone() } else { still() };
            (ms(10), read, DialogCheck::None)
        });
        assert_eq!(result, TabClose::Closed(left.clone()));
        assert_eq!(starts.len(), 2);
    }

    /// 回读时发生在浏览器里的变化：关掉某页（它是当前时浏览器改选剩下的第一页）、某页被点成当前、之后都读不了
    /// （例如会话被换掉）。
    #[derive(Clone, Copy)]
    enum Event {
        Drop(u64),
        Pick(u64),
        Lost,
    }

    /// 模拟的浏览器窗口：标签 1、2、3，`active` 为当前；第一次 `select` 在 `apply` 为真时生效，之后的在 `restore`
    /// 为真时生效（模拟选不中、切不回去），关闭按 `outcome` 给出结论（"closed" 时关掉目标、浏览器改选 3；"gone"
    /// 时窗口随之关闭）。每次回读耗时 10 ms，第 n 次回读前先发生 `script` 里排在 n 的变化。
    struct FakeOps {
        clock: Duration,
        tabs: Vec<u64>,
        active: u64,
        control: bool,
        outcome: &'static str,
        apply: bool,
        restore: bool,
        script: Vec<(usize, Event)>,
        reads: usize,
        lost: bool,
        selects: Vec<TabId>,
        closes: usize,
    }

    impl FakeOps {
        fn new(control: bool, outcome: &'static str, restore: bool) -> FakeOps {
            FakeOps {
                clock: Duration::ZERO,
                tabs: vec![1, 2, 3],
                active: 1,
                control,
                outcome,
                apply: true,
                restore,
                script: Vec::new(),
                reads: 0,
                lost: false,
                selects: Vec::new(),
                closes: 0,
            }
        }

        fn view(&self, active: u64) -> TabRead {
            TabRead::Tabs(
                self.tabs
                    .iter()
                    .map(|&i| t(i, "x", Some(i == active)))
                    .collect(),
            )
        }
    }

    impl SelectOps for FakeOps {
        type Control = ();

        fn read(&mut self) -> TabRead {
            self.clock += Duration::from_millis(10);
            self.reads += 1;
            for (n, event) in self.script.clone() {
                if n != self.reads {
                    continue;
                }
                match event {
                    Event::Drop(i) => {
                        self.tabs.retain(|&x| x != i);
                        if self.active == i {
                            self.active = self.tabs[0];
                        }
                    }
                    Event::Pick(i) => self.active = i,
                    Event::Lost => self.lost = true,
                }
            }
            if self.lost {
                TabRead::Unreadable
            } else {
                self.view(self.active)
            }
        }

        fn select(&mut self, id: TabId) {
            let applies = if self.selects.is_empty() {
                self.apply
            } else {
                self.restore
            };
            if applies {
                self.active = id.0;
            }
            self.selects.push(id);
        }

        fn control(&mut self, id: TabId) -> Option<()> {
            (self.control && self.active == id.0).then_some(())
        }

        fn close(&mut self, (): ()) -> TabClose {
            self.closes += 1;
            match self.outcome {
                "closed" => {
                    self.tabs.retain(|&i| i != 2);
                    self.active = 3;
                    TabClose::Closed(self.view(3))
                }
                "gone" => TabClose::Closed(TabRead::Gone),
                "failed" => TabClose::Failed,
                // 关闭期间当前标签换成了第 3 页，关闭没生效。
                "picked3" => {
                    self.active = 3;
                    TabClose::Failed
                }
                // 关闭期间当前标签换回了第 1 页，关闭没生效。
                "picked1" => {
                    self.active = 1;
                    TabClose::Failed
                }
                "blocked" => TabClose::Blocked,
                _ => TabClose::Unsure,
            }
        }

        fn now(&self) -> Duration {
            self.clock
        }

        fn sleep(&mut self, d: Duration) {
            self.clock += d;
        }
    }

    fn run_selected(ops: &mut FakeOps) -> TabClose {
        let ms = Duration::from_millis;
        let count = ops.tabs.len();
        close_selected(ops, &target(2, 1, count, false), TabId(1), ms(1000), ms(50))
    }

    #[test]
    fn close_selected_closes_then_restores_original() {
        let mut ops = FakeOps::new(true, "closed", true);
        let result = run_selected(&mut ops);
        assert_eq!(ops.selects, vec![TabId(2), TabId(1)]);
        assert_eq!(ops.closes, 1);
        // 结论用切回之后的回读：原来的当前标签 1 已是当前，目标 2 已不在。
        assert_eq!(
            result,
            TabClose::Closed(TabRead::Tabs(vec![
                t(1, "x", Some(true)),
                t(3, "x", Some(false))
            ]))
        );
        assert!(ops.clock < Duration::from_millis(500), "{:?}", ops.clock);
    }

    #[test]
    fn close_selected_without_control_restores_and_fails() {
        let mut ops = FakeOps::new(false, "closed", true);
        assert_eq!(run_selected(&mut ops), TabClose::Failed);
        assert_eq!(ops.selects, vec![TabId(2), TabId(1)]);
        assert_eq!(ops.closes, 0);
        assert!(ops.clock >= Duration::from_millis(1000), "{:?}", ops.clock);
    }

    #[test]
    fn close_selected_dialog_or_unsure_does_not_restore() {
        for (outcome, want) in [("blocked", TabClose::Blocked), ("unsure", TabClose::Unsure)] {
            let mut ops = FakeOps::new(true, outcome, true);
            assert_eq!(run_selected(&mut ops), want);
            assert_eq!(ops.selects, vec![TabId(2)], "{outcome}");
        }
    }

    #[test]
    fn close_selected_failed_restores_original() {
        let mut ops = FakeOps::new(true, "failed", true);
        assert_eq!(run_selected(&mut ops), TabClose::Failed);
        assert_eq!(ops.selects, vec![TabId(2), TabId(1)]);
    }

    #[test]
    fn close_selected_failed_after_pick_does_not_restore() {
        // 按下关闭控件后没关掉，期间当前标签换成了别的：按关闭后的回读决定，不把当前标签再切走。换成第 3 页时
        // 按已变化交回这次回读；已经回到原来的第 1 页时按没关掉结束。两种都不再选。
        let mut ops = FakeOps::new(true, "picked3", true);
        let result = run_selected(&mut ops);
        assert_eq!(result, TabClose::Changed(ops.view(3)));
        assert_eq!(ops.selects, vec![TabId(2)]);
        let mut ops = FakeOps::new(true, "picked1", true);
        assert_eq!(run_selected(&mut ops), TabClose::Failed);
        assert_eq!(ops.selects, vec![TabId(2)]);
    }

    #[test]
    fn close_selected_last_left_is_changed_without_close() {
        // 两页 1、2，1 为当前；选中 2 后 1 被关掉，回读只剩 2：不按关闭（那会连窗口一起关掉），交回这次回读。
        let mut ops = FakeOps::new(true, "closed", true);
        ops.tabs = vec![1, 2];
        ops.script = vec![(1, Event::Drop(1))];
        assert_eq!(
            run_selected(&mut ops),
            TabClose::Changed(TabRead::Tabs(vec![t(2, "x", Some(true))]))
        );
        assert_eq!(ops.closes, 0);
        assert_eq!(ops.selects, vec![TabId(2)]);
    }

    #[test]
    fn close_selected_other_pick_is_changed_without_restore() {
        // 选中 2 后没有关闭控件，等待期间当前标签换成了 3：不切回 1，按已变化交回最后一次回读。
        let mut ops = FakeOps::new(false, "closed", true);
        ops.script = vec![(3, Event::Pick(3))];
        let result = run_selected(&mut ops);
        assert_eq!(result, TabClose::Changed(ops.view(3)));
        assert_eq!(ops.selects, vec![TabId(2)]);
    }

    #[test]
    fn close_selected_target_gone_is_changed() {
        // 等待期间目标 2 自己没了：交回这次回读让列表跟上，不切回。
        let mut ops = FakeOps::new(false, "closed", true);
        ops.script = vec![(2, Event::Drop(2))];
        assert_eq!(
            run_selected(&mut ops),
            TabClose::Changed(TabRead::Tabs(vec![
                t(1, "x", Some(true)),
                t(3, "x", Some(false))
            ]))
        );
        assert_eq!(ops.selects, vec![TabId(2)]);
    }

    #[test]
    fn close_selected_unreadable_does_not_restore() {
        // 选中后回读一直读不了（例如会话被换掉）：不凭记下的旧元素切回，交回读不了。
        let mut ops = FakeOps::new(false, "closed", true);
        ops.script = vec![(1, Event::Lost)];
        assert_eq!(
            run_selected(&mut ops),
            TabClose::Changed(TabRead::Unreadable)
        );
        assert_eq!(ops.selects, vec![TabId(2)]);
    }

    #[test]
    fn close_selected_selection_not_applied_fails_without_restore() {
        // 选中没有生效，原来的 1 仍是当前：浏览器没被改动，按没关掉结束，不再切回。
        let mut ops = FakeOps::new(false, "closed", true);
        ops.apply = false;
        assert_eq!(run_selected(&mut ops), TabClose::Failed);
        assert_eq!(ops.selects, vec![TabId(2)]);
    }

    #[test]
    fn close_selected_window_gone_skips_restore() {
        // 关掉后窗口也没了：没有可切回的标签，不再选、不再等。
        let mut ops = FakeOps::new(true, "gone", true);
        assert_eq!(run_selected(&mut ops), TabClose::Closed(TabRead::Gone));
        assert_eq!(ops.selects, vec![TabId(2)]);
        assert!(ops.clock < Duration::from_millis(500), "{:?}", ops.clock);
    }

    #[test]
    fn close_selected_unconfirmed_restore() {
        // 没关掉、也没能切回：列表与浏览器不一致，按已变化交回最后一次回读（目标 2 仍是当前）。
        let mut ops = FakeOps::new(true, "failed", false);
        let still = ops.view(2);
        assert_eq!(run_selected(&mut ops), TabClose::Changed(still));
        // 关掉了但没能切回：保留切回之前的回读（浏览器改选的 3 为当前）。
        let mut ops = FakeOps::new(true, "closed", false);
        let result = run_selected(&mut ops);
        assert_eq!(
            result,
            TabClose::Closed(TabRead::Tabs(vec![
                t(1, "x", Some(false)),
                t(3, "x", Some(true))
            ]))
        );
        assert!(ops.clock >= Duration::from_millis(1000), "{:?}", ops.clock);
    }

    #[test]
    fn tab_table_assigns_by_equality() {
        let (a, b, c, d) = (vec![1, 1], vec![2], vec![3, 3, 3], vec![4]);
        let mut table: TabTable<Vec<i32>> = TabTable::new();
        table.begin(1);
        assert_eq!(
            n(table.assign(1, 7, vec![a.clone(), b.clone(), c.clone()], same)),
            [1, 2, 3]
        );
        assert_eq!(
            n(table.assign(1, 7, vec![a.clone(), c.clone(), b.clone()], same)),
            [1, 3, 2]
        );
        // 关 b 后在原位新开 d：新号。
        assert_eq!(
            n(table.assign(1, 7, vec![a.clone(), d.clone(), c.clone()], same)),
            [1, 4, 3]
        );
        // 前缀相同、长度不同的数组不是同一个元素。
        assert_eq!(n(table.assign(1, 7, vec![vec![1, 1, 1]], same)), [5]);
        table.begin(2);
        assert_eq!(n(table.assign(2, 7, vec![a, b, c], same)), [6, 7, 8]);
    }

    #[test]
    fn duplicate_elements_in_one_read_share_id() {
        let (a, b) = (vec![1], vec![2]);
        let mut table: TabTable<Vec<i32>> = TabTable::new();
        table.begin(1);
        let ids = table
            .assign(1, 7, vec![a.clone(), a.clone(), b.clone()], same)
            .unwrap();
        assert_eq!(ids[0], ids[1]);
        assert_ne!(ids[0], ids[2]);
        let tabs = ids
            .iter()
            .map(|&id| TabInfo {
                id,
                title: "x".into(),
                active: Some(id == ids[2]),
            })
            .collect();
        assert_eq!(checked(tabs), TabRead::Unreadable);
        // 重复的 a 没有追加：表里只有 a、b 两个元素。
        assert_eq!(table.windows[0].1.len(), 2);
        assert_eq!(
            table.assign(1, 7, vec![a, b], same).unwrap(),
            vec![ids[0], ids[2]]
        );
    }

    #[test]
    fn invalid_read_keeps_live_ids() {
        let (ea, eb) = (vec![1], vec![2]);
        let mut table: TabTable<Vec<i32>> = TabTable::new();
        table.begin(1);
        assert_eq!(
            n(table.assign(1, 7, vec![ea.clone(), eb.clone()], same)),
            [1, 2]
        );
        // 中间帧只读到 A，且 A 不是当前：读不全，继续轮询。
        assert_eq!(n(table.assign(1, 7, vec![ea.clone()], same)), [1]);
        let mid = checked(vec![t(1, "A", Some(false))]);
        assert_eq!(mid, TabRead::Unreadable);
        assert_eq!(close_step(TabId(2), &mid, DialogCheck::None), None);
        // 恢复帧仍是 1、2：B 没有换号，不得判为已关闭。
        assert_eq!(n(table.assign(1, 7, vec![ea.clone(), eb], same)), [1, 2]);
        let back = checked(vec![t(1, "A", Some(false)), t(2, "B", Some(true))]);
        assert_eq!(close_step(TabId(2), &back, DialogCheck::None), None);
        // 正例：只剩 A 且 A 为当前。
        assert_eq!(n(table.assign(1, 7, vec![ea], same)), [1]);
        let only = checked(vec![t(1, "A", Some(true))]);
        assert!(matches!(
            close_step(TabId(2), &only, DialogCheck::None),
            Some(TabClose::Closed(_))
        ));
    }

    #[test]
    fn stale_assign_leaves_table() {
        let (a, b, c) = (vec![1], vec![2], vec![3]);
        let mut table: TabTable<Vec<i32>> = TabTable::new();
        table.begin(1);
        assert_eq!(
            n(table.assign(1, 7, vec![a.clone(), b.clone(), c.clone()], same)),
            [1, 2, 3]
        );
        table.begin(2);
        assert_eq!(
            n(table.assign(2, 7, vec![a.clone(), b.clone(), c.clone()], same)),
            [4, 5, 6]
        );
        assert_eq!(
            table.assign(1, 7, vec![vec![7], vec![8], vec![9]], same),
            None
        );
        assert_eq!(n(table.assign(2, 7, vec![a, c, b], same)), [4, 6, 5]);
    }
}
