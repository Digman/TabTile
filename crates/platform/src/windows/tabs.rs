//! 浏览器标签页的读取、切换与关闭（UI Automation）。
//!
//! 每个请求在自己新开的无窗口线程里初始化 MTA、创建 `CUIAutomation8` 并取 `IUIAutomation2`，UIA 元素不跨线程保存。
//! 从窗口元素起用 ControlViewWalker 深度优先找标签栏（最深 12 层，不进网页文档与标签本身），标签为 `Tab` 容器子树里
//! 收集的 `TabItem`（垂直标签栏把标签放在容器内的滚动视图里），按屏幕顺序排（见 `screen_order`）；同一次遍历顺带
//! 收集类名为 `DialogClientView` 的确认框。标签的名称、当前状态与 `RuntimeId` 随遍历的缓存请求取回；身份按会话号在 `TABLE` 里以完整 `RuntimeId`
//! 比对发放。关闭、切换在同一线程里先预检读取，核实后直接对这次读到的元素动手。异步版经 `event_loop::post_job` 投递
//! 结果；`tabs_begin` 与 `*_blocking` 只供测试驱动调用，阻塞版开同样的线程并等待它结束。日志只写窗口号、身份、结果与
//! 耗时。

use std::cell::Cell;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tabtile_core::repeat::WindowKey;
use tabtile_core::switcher::{
    Browser, DialogCheck, MEMORY_LABELS, SelectOps, TabClose, TabId, TabInfo, TabRead, TabRef,
    TabTable, TabTarget, checked, clean_tab_title, close_selected, poll_close, preflight,
    switch_index, switched,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElemsize,
    SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_BOOL, VT_I4};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern, TreeScope,
    TreeScope_Children, TreeScope_Element, UIA_BoundingRectanglePropertyId,
    UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID, UIA_ClassNamePropertyId,
    UIA_ControlTypePropertyId, UIA_DocumentControlTypeId, UIA_E_ELEMENTNOTENABLED,
    UIA_E_NOTSUPPORTED, UIA_InvokePatternId, UIA_NamePropertyId, UIA_RuntimeIdPropertyId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId, UIA_TabControlTypeId,
    UIA_TabItemControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::HRESULT;

use super::event_loop;
use crate::{Event, TabClosedData, TabsReadData};

/// 遍历的最大深度（窗口为第 0 层）。
const MAX_DEPTH: usize = 12;
/// 在标签栏容器里找标签的最大层数（容器的子元素为第 1 层）；垂直标签栏的标签在容器下第 4、7 层（实测 Chrome、
/// Edge）。
const STRIP_DEPTH: usize = 10;
/// 一次读取（含建立 UIA 对象）的总预算。
const READ_BUDGET: Duration = Duration::from_millis(350);
/// 单次跨进程 UIA 调用的超时上限。
const CALL_TIMEOUT: Duration = Duration::from_millis(250);
/// 关闭后回读的间隔。
const POLL: Duration = Duration::from_millis(50);
/// 关闭动作之后回读的截止时长。
const CLOSE_DEADLINE: Duration = Duration::from_millis(1000);
/// Chrome、Edge 离开确认框所在元素的类名。
const DIALOG_CLASS: &str = "DialogClientView";
/// Chrome、Edge 网页区域容器的类名。
const WEB_CONTENTS_CLASS: &str = "MultiContentsView";
/// 浏览器界面里嵌入网页的视图的类名特征（实测见到的是部分版本工具栏里的 `WebUIToolbarWebView`）。
///
/// 取网页区域容器或这些视图下面的子元素，会让浏览器打开网页无障碍模式（Web accessibility 与 Extended properties，
/// 有额外开销），所以遍历都不进入；标签栏与离开确认框都不在其中。
const WEB_VIEW_MARKS: [&str; 2] = ["WebView", "WebUI"];

/// 元素的完整 `RuntimeId`。
type RuntimeId = Vec<i32>;

/// 标签身份表：完整 `RuntimeId` 逐元素相等即同一标签。
static TABLE: Mutex<TabTable<RuntimeId>> = Mutex::new(TabTable::new());

/// 一次 UIA 调用失败的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fail {
    /// 调用出错（含单次超时）。
    Error,
    /// 总预算已用完。
    Budget,
}

/// 遍历用到的元素树操作（测试里用 `Vec` 树代替 UIA）。
trait Tree {
    type Elem: Clone;

    /// 元素 `e` 在控件视图里的全部子元素，按顺序。
    fn children(&self, e: &Self::Elem) -> Result<Vec<Self::Elem>, Fail>;

    /// 元素的控件类型。
    fn control_type(&self, e: &Self::Elem) -> Result<UIA_CONTROLTYPE_ID, Fail>;

    /// 元素的类名。
    fn class_name(&self, e: &Self::Elem) -> Result<String, Fail>;

    /// 元素外框的左上角（x, y）；外框为空（不在屏幕上或读不到）时为 None。
    fn origin(&self, e: &Self::Elem) -> Result<Option<(f64, f64)>, Fail>;
}

/// 标签栏容器的查找结果：没有、恰好一个（带其标签元素，按先序）、多于一个。
enum Strip<E> {
    None,
    One(Vec<E>),
    Many,
}

/// 遍历时所在的标签栏容器：在已见容器里的下标，与容器内元素的层数上限；不在容器里为 None。
type InStrip = Option<(usize, usize)>;

/// 一次遍历的结果：标签栏容器与见到的确认框。
struct Found<E> {
    strip: Strip<E>,
    dialogs: Vec<E>,
}

/// 从窗口 `root` 起深度优先遍历：遇到 `Tab` 时把它当作标签栏容器，按先序收集它子树里的 `TabItem`（穿过窗格、滚动
/// 视图与嵌套的 `Tab`；垂直标签栏把标签放在容器内的滚动视图里），收集到标签的为标签栏；类名为 `DialogClientView` 的
/// 元素为确认框。容器之外第 12 层的元素仍取子元素、更深不再进入，容器之内只按相对容器的层数 `STRIP_DEPTH` 限制；
/// 都不进入 `Document`、`TabItem`、网页区域容器与界面网页视图的子树。
///
/// # Errors
/// 任何一步读取失败（含预算用完）时整次失败，不当作“没有容器”。
fn scan<T: Tree>(t: &T, root: &T::Elem) -> Result<Found<T::Elem>, Fail> {
    // 各容器收集到的标签及其层数。
    let mut strips: Vec<Vec<(T::Elem, usize)>> = Vec::new();
    let mut dialogs = Vec::new();
    // 待访问的元素：层数、所在容器，以及是否为容器里的标签（出栈时收集，保持先序）。
    let mut stack: Vec<(T::Elem, usize, InStrip, bool)> = vec![(root.clone(), 0, None, false)];
    while let Some((e, depth, inside, item)) = stack.pop() {
        if item {
            if let Some((s, _)) = inside {
                strips[s].push((e, depth));
            }
            continue;
        }
        let mut next = Vec::new();
        for k in t.children(&e)? {
            let kind = t.control_type(&k)?;
            let class = t.class_name(&k)?;
            if class == DIALOG_CLASS {
                dialogs.push(k.clone());
            }
            if kind == UIA_TabItemControlTypeId {
                if inside.is_some() {
                    next.push((k, depth + 1, inside, true));
                }
                continue;
            }
            if kind == UIA_DocumentControlTypeId
                || class == WEB_CONTENTS_CLASS
                || WEB_VIEW_MARKS.iter().any(|m| class.contains(m))
            {
                continue;
            }
            let at = match inside {
                Some((_, limit)) if depth + 1 < limit => inside,
                None if depth < MAX_DEPTH && kind == UIA_TabControlTypeId => {
                    strips.push(Vec::new());
                    Some((strips.len() - 1, depth + 1 + STRIP_DEPTH))
                }
                None if depth < MAX_DEPTH => None,
                _ => continue,
            };
            next.push((k, depth + 1, at, false));
        }
        // 逆序压栈，按子元素顺序深度优先。
        stack.extend(next.into_iter().rev());
    }
    let mut found = strips.into_iter().filter(|tabs| !tabs.is_empty());
    let strip = match (found.next(), found.next()) {
        (None, _) => Strip::None,
        (Some(tabs), None) => Strip::One(screen_order(t, tabs)?),
        _ => Strip::Many,
    };
    Ok(Found { strip, dialogs })
}

/// 把 `scan` 收集的标签排成屏幕上的顺序：标签都在同一层时就是先序；分处不同层时（Chrome 垂直标签栏把标签组的
/// 标签放在多套一层的容器里，macOS 上曾实测到组的容器排在组外标签之后、先序与屏幕顺序不一致）按外框左上角先上后下、
/// 先左后右稳定排序，有标签读不到位置时保持先序。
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

/// 一次确认框检查：现有确认框 `now` 里有不在动作前集合 `before` 中的为新框，没查完为未知。
fn dialog_check(before: &[RuntimeId], now: Result<Vec<RuntimeId>, Fail>) -> DialogCheck {
    match now {
        Err(_) => DialogCheck::Unknown,
        Ok(list) if list.iter().any(|d| !before.contains(d)) => DialogCheck::New,
        Ok(_) => DialogCheck::None,
    }
}

/// 复制一维 4 字节整数安全数组 `psa` 的全部元素（访问后必结束访问）；为空、不是一维 4 字节数组或访问失败时为 None。
///
/// # Safety
/// `psa` 为空或指向有效的安全数组，调用期间不被释放。
unsafe fn ints_of(psa: *const SAFEARRAY) -> Option<Vec<i32>> {
    // SAFETY: 调用方保证数组有效；只在访问期内按元素个数读取。
    unsafe {
        if psa.is_null() || SafeArrayGetDim(psa) != 1 || SafeArrayGetElemsize(psa) != 4 {
            return None;
        }
        let lo = SafeArrayGetLBound(psa, 1).ok()?;
        let hi = SafeArrayGetUBound(psa, 1).ok()?;
        let n = usize::try_from(i64::from(hi) - i64::from(lo) + 1).ok()?;
        if n == 0 {
            return None;
        }
        let mut data = std::ptr::null_mut();
        SafeArrayAccessData(psa, &mut data).ok()?;
        let ints = std::slice::from_raw_parts(data.cast::<i32>(), n).to_vec();
        let _ = SafeArrayUnaccessData(psa);
        Some(ints)
    }
}

/// 守卫：独占 `GetRuntimeId` 返回的裸数组，析构时销毁一次。
struct OwnedArray(*mut SAFEARRAY);

impl Drop for OwnedArray {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: 数组由本守卫独占，只在这里销毁。
            let _ = unsafe { SafeArrayDestroy(self.0) };
        }
    }
}

/// 取得 `GetRuntimeId` 返回的裸数组 `psa` 的所有权，复制出其中的整数后销毁数组。
fn raw_runtime_id(psa: *mut SAFEARRAY) -> Option<RuntimeId> {
    let owned = OwnedArray(psa);
    // SAFETY: 数组由守卫持有，读完才销毁。
    unsafe { ints_of(owned.0) }
}

/// 缓存属性返回的 `RuntimeId`：类型为 `VT_ARRAY | VT_I4` 时借用其中的数组复制整数，否则为 None；数组仍由 `VARIANT`
/// 析构释放。
fn variant_runtime_id(v: &VARIANT) -> Option<RuntimeId> {
    if v.vt() != VT_ARRAY | VT_I4 {
        return None;
    }
    // SAFETY: 类型已核对，`parray` 为该 VARIANT 持有的数组，借用期间 VARIANT 存活。
    unsafe { ints_of(v.Anonymous.Anonymous.Anonymous.parray) }
}

/// 缓存的 `SelectionItem.IsSelected`（取值时忽略默认值）：只认 `VT_BOOL`，其余（含“不支持”的保留值）为 None。
fn selected(v: &VARIANT) -> Option<bool> {
    // SAFETY: 类型为 VT_BOOL 时 `boolVal` 有效。
    (v.vt() == VT_BOOL).then(|| unsafe { v.Anonymous.Anonymous.Anonymous.boolVal.0 != 0 })
}

/// 一个标签的原生读数。
struct RawTab {
    id: RuntimeId,
    title: String,
    active: Option<bool>,
    elem: IUIAutomationElement,
}

/// 一个窗口的原生读数（领身份之前）。
enum Raw {
    Tabs(Vec<RawTab>),
    /// 没有标签栏的窗口项：窗口的 `RuntimeId` 与标题。
    Window(RuntimeId, String),
    Gone,
    Unreadable,
}

/// 本线程的 UIA 对象、缓存请求与条件；每次跨进程调用前把两项超时设为 min(到 `deadline` 的剩余时间, 250 ms)。
struct Uia {
    auto: IUIAutomation2,
    /// 遍历用：元素与它在控件视图里的直接子元素，各带控件类型、类名，以及读标签用的名称、是否当前、`RuntimeId`、
    /// 外框（展开一个元素只要一次跨进程调用，标签的属性随遍历取回）。
    walk: IUIAutomationCacheRequest,
    buttons: IUIAutomationCondition,
    deadline: Cell<Instant>,
}

impl Uia {
    /// 在已初始化 MTA 的本线程创建 UIA 对象，调用截止 `deadline`；任何一步失败（含取不到 `IUIAutomation2`）为 None。
    fn new(deadline: Instant) -> Option<Uia> {
        // SAFETY: 本线程已初始化 MTA；以下都是进程内调用，对象只在本线程使用。
        unsafe {
            let auto: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            let walk = auto.CreateCacheRequest().ok()?;
            walk.SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0))
                .ok()?;
            for id in [
                UIA_ControlTypePropertyId,
                UIA_ClassNamePropertyId,
                UIA_NamePropertyId,
                UIA_SelectionItemIsSelectedPropertyId,
                UIA_RuntimeIdPropertyId,
                UIA_BoundingRectanglePropertyId,
            ] {
                walk.AddProperty(id).ok()?;
            }
            let buttons = auto
                .CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &VARIANT::from(UIA_ButtonControlTypeId.0),
                )
                .ok()?;
            Some(Uia {
                auto,
                walk,
                buttons,
                deadline: Cell::new(deadline),
            })
        }
    }

    /// 按剩余时间设置两项超时；剩余不足 1 ms 为预算用完，设置失败为出错。
    fn arm(&self) -> Result<(), Fail> {
        let left = self
            .deadline
            .get()
            .saturating_duration_since(Instant::now());
        if left < Duration::from_millis(1) {
            return Err(Fail::Budget);
        }
        let ms = u32::try_from(left.min(CALL_TIMEOUT).as_millis()).unwrap_or(u32::MAX);
        // SAFETY: 设置本线程 UIA 对象的超时。
        unsafe {
            self.auto
                .SetConnectionTimeout(ms)
                .and_then(|()| self.auto.SetTransactionTimeout(ms))
        }
        .map_err(|_| Fail::Error)
    }

    /// 一次调用失败：已过截止为预算用完，否则为出错。
    fn fail(&self) -> Fail {
        if Instant::now() >= self.deadline.get() {
            Fail::Budget
        } else {
            Fail::Error
        }
    }

    /// 设好超时后执行一次跨进程调用。
    fn call<R>(&self, f: impl FnOnce() -> windows::core::Result<R>) -> Result<R, Fail> {
        self.arm()?;
        f().map_err(|_| self.fail())
    }

    /// 窗口 `hwnd` 的元素（带遍历用的缓存）。
    fn window(&self, hwnd: HWND) -> Result<IUIAutomationElement, Fail> {
        // SAFETY: 本线程的 UIA 对象与缓存请求。
        self.call(|| unsafe { self.auto.ElementFromHandleBuildCache(hwnd, &self.walk) })
    }

    /// 元素 `e` 的完整 `RuntimeId`（裸数组交给守卫销毁）。
    fn runtime_id(&self, e: &IUIAutomationElement) -> Result<RuntimeId, Fail> {
        // SAFETY: 本线程的元素；返回的数组立即交给守卫。
        let psa = self.call(|| unsafe { e.GetRuntimeId() })?;
        raw_runtime_id(psa).ok_or(Fail::Error)
    }

    /// 没有标签栏的窗口项：标题取窗口名称（读失败记空串，预算用完为失败），身份为窗口的 `RuntimeId`。
    fn window_item(&self, win: &IUIAutomationElement) -> Result<Raw, Fail> {
        // SAFETY: 本线程的元素。
        let title = match self.call(|| unsafe { win.CurrentName() }) {
            Ok(name) => name.to_string(),
            Err(Fail::Budget) => return Err(Fail::Budget),
            Err(Fail::Error) => String::new(),
        };
        Ok(Raw::Window(self.runtime_id(win)?, title))
    }

    /// 读遍历时缓存下来的标签属性：标题去掉内存用量后缀，当前状态读不到记 None，取不到 `RuntimeId` 为失败。
    fn read_tabs(&self, items: Vec<IUIAutomationElement>) -> Result<Raw, Fail> {
        // SAFETY: 读本进程里的缓存属性。
        unsafe {
            let mut tabs = Vec::with_capacity(items.len());
            for elem in items {
                let name = elem.CachedName().map(|s| s.to_string()).unwrap_or_default();
                let active = elem
                    .GetCachedPropertyValueEx(UIA_SelectionItemIsSelectedPropertyId, true)
                    .ok()
                    .and_then(|v| selected(&v));
                let id = elem
                    .GetCachedPropertyValue(UIA_RuntimeIdPropertyId)
                    .ok()
                    .and_then(|v| variant_runtime_id(&v))
                    .ok_or(Fail::Error)?;
                tabs.push(RawTab {
                    id,
                    title: clean_tab_title(&name, MEMORY_LABELS),
                    active,
                    elem,
                });
            }
            Ok(Raw::Tabs(tabs))
        }
    }

    /// 标签 `tab` 下唯一的 `Button` 子元素；不唯一或查找失败为 None。
    fn close_button(&self, tab: &IUIAutomationElement) -> Option<IUIAutomationElement> {
        // SAFETY: 本线程的元素与条件；之后只读本进程里的元素数组。
        unsafe {
            let all = self
                .call(|| tab.FindAll(TreeScope_Children, &self.buttons))
                .ok()?;
            (all.Length().ok()? == 1).then(|| all.GetElement(0).ok())?
        }
    }

    /// 按下关闭按钮 `button`（单次超时 250 ms，不受预检剩余预算影响）。取不到 Invoke 模式（不支持或调用出错）、超时
    /// 设置失败，或 `Invoke` 返回“未启用 / 不支持”时确定没发出，返回 false；其余（成功、超时等）返回 true。
    fn invoke(&self, button: &IUIAutomationElement) -> bool {
        self.deadline.set(Instant::now() + CALL_TIMEOUT);
        // SAFETY: 本线程的元素。
        let Ok(pattern) = self.call(|| unsafe {
            button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
        }) else {
            return false;
        };
        self.deadline.set(Instant::now() + CALL_TIMEOUT);
        if self.arm().is_err() {
            return false;
        }
        // SAFETY: 本线程的模式对象。
        match unsafe { pattern.Invoke() } {
            Ok(()) => true,
            Err(e) => !matches!(
                e.code().0 as u32,
                UIA_E_ELEMENTNOTENABLED | UIA_E_NOTSUPPORTED
            ),
        }
    }

    /// 选中标签 `tab`（单次超时 250 ms）；结果交给回读核实。
    fn select(&self, tab: &IUIAutomationElement) {
        self.deadline.set(Instant::now() + CALL_TIMEOUT);
        // SAFETY: 本线程的元素。
        let pattern = self.call(|| unsafe {
            tab.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        });
        if let Ok(pattern) = pattern {
            self.deadline.set(Instant::now() + CALL_TIMEOUT);
            // SAFETY: 本线程的模式对象。
            let _ = self.call(|| unsafe { pattern.Select() });
        }
    }
}

impl Tree for Uia {
    type Elem = IUIAutomationElement;

    fn children(&self, e: &IUIAutomationElement) -> Result<Vec<IUIAutomationElement>, Fail> {
        // SAFETY: 本线程的元素与缓存请求。
        let fresh = self.call(|| unsafe { e.BuildUpdatedCache(&self.walk) })?;
        // SAFETY: 读本进程里的缓存子元素；没有子元素时接口返回空指针（错误码为 0）。
        let kids = match unsafe { fresh.GetCachedChildren() } {
            Ok(kids) => kids,
            Err(err) if err.code() == HRESULT(0) => return Ok(Vec::new()),
            Err(_) => return Err(Fail::Error),
        };
        // SAFETY: 读本进程里的元素数组。
        unsafe {
            let n = kids.Length().map_err(|_| Fail::Error)?;
            (0..n)
                .map(|i| kids.GetElement(i).map_err(|_| Fail::Error))
                .collect()
        }
    }

    fn control_type(&self, e: &IUIAutomationElement) -> Result<UIA_CONTROLTYPE_ID, Fail> {
        // SAFETY: 读本进程里的缓存属性。
        unsafe { e.CachedControlType() }.map_err(|_| Fail::Error)
    }

    fn class_name(&self, e: &IUIAutomationElement) -> Result<String, Fail> {
        // SAFETY: 读本进程里的缓存属性。
        unsafe { e.CachedClassName() }
            .map(|s| s.to_string())
            .map_err(|_| Fail::Error)
    }

    fn origin(&self, e: &IUIAutomationElement) -> Result<Option<(f64, f64)>, Fail> {
        // SAFETY: 读本进程里的缓存属性。
        let r = unsafe { e.CachedBoundingRectangle() }.map_err(|_| Fail::Error)?;
        Ok((r.right > r.left && r.bottom > r.top).then_some((f64::from(r.left), f64::from(r.top))))
    }
}

/// 窗口键对应的句柄。
fn handle(window: WindowKey) -> HWND {
    HWND(window as usize as *mut _)
}

/// 读失败时的结论：窗口句柄已失效为不列出，否则为读不了。
fn lost(hwnd: HWND) -> Raw {
    // SAFETY: 只读查询句柄是否有效。
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        Raw::Unreadable
    } else {
        Raw::Gone
    }
}

/// 读窗口 `hwnd` 一次：返回读数，以及同一次遍历见到的确认框身份（遍历或读身份没完成时为失败）。
fn pass(u: &Uia, hwnd: HWND) -> (Raw, Result<Vec<RuntimeId>, Fail>) {
    let scanned = u
        .window(hwnd)
        .and_then(|win| scan(u, &win).map(|found| (win, found)));
    let (win, found) = match scanned {
        Ok(v) => v,
        Err(fail) => return (lost(hwnd), Err(fail)),
    };
    let dialogs = found.dialogs.iter().map(|d| u.runtime_id(d)).collect();
    let raw = match found.strip {
        Strip::Many => Ok(Raw::Unreadable),
        Strip::None => u.window_item(&win),
        Strip::One(items) => u.read_tabs(items),
    };
    (raw.unwrap_or_else(|_| lost(hwnd)), dialogs)
}

/// 为窗口 `window` 的原生读数领身份并核对（会话号与表不符时为读不了），返回读数与各标签的元素（与
/// `TabRead::Tabs` 一一对应，其他情形为空）。只在比对、写表时持锁。
fn identify(token: u64, window: WindowKey, raw: Raw) -> (TabRead, Vec<IUIAutomationElement>) {
    let assign = |ids: Vec<RuntimeId>| {
        TABLE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .assign(token, window, ids, |a, b| a == b)
    };
    match raw {
        Raw::Tabs(tabs) => {
            let Some(ids) = assign(tabs.iter().map(|t| t.id.clone()).collect()) else {
                return (TabRead::Unreadable, Vec::new());
            };
            let (infos, elems): (Vec<TabInfo>, Vec<IUIAutomationElement>) = tabs
                .into_iter()
                .zip(ids)
                .map(|(t, id)| {
                    let info = TabInfo {
                        id,
                        title: t.title,
                        active: t.active,
                    };
                    (info, t.elem)
                })
                .unzip();
            (checked(infos), elems)
        }
        Raw::Window(rid, title) => match assign(vec![rid]) {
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

/// 在本线程初始化 MTA 后运行 `f`（`f` 里创建的接口都在其中释放），之后释放 COM。
fn on_mta<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: 只在为单个请求新开的线程里调用；`f` 返回前释放全部接口。
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let out = f();
    if com {
        // SAFETY: 与上面成功的 CoInitializeEx 配对，接口都已释放。
        unsafe { CoUninitialize() };
    }
    out
}

/// 在新开的 MTA 线程里运行 `f` 并等待结果（阻塞版用）。
fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::spawn(move || on_mta(f))
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// 在一个总预算内（从 `start` 起算，含建立 UIA 对象）依次读取各窗口。
fn read_windows(token: u64, windows: Vec<WindowKey>, start: Instant) -> Vec<(WindowKey, TabRead)> {
    let uia = Uia::new(start + READ_BUDGET);
    if uia.is_none() {
        log::warn!("tabs: UIA 不可用");
    }
    let reads: Vec<(WindowKey, TabRead)> = windows
        .into_iter()
        .map(|w| {
            let read = match &uia {
                Some(u) => identify(token, w, pass(u, handle(w)).0).0,
                None => TabRead::Unreadable,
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

/// 关闭标签 `target`：预检（从 `start` 起算预算）核实后关掉 AutoSetFocus（之后的选中、按下都不把浏览器带到前台），
/// 按下这次读到的标签的关闭按钮，按回读与确认框检查判定结果。标签没有关闭按钮时：当前标签为没关掉；其他标签先选中
/// 再关闭、然后切回原来的当前标签（见 `close_selected`）。
fn close_with(token: u64, target: TabTarget, start: Instant) -> TabClose {
    let Some(u) = Uia::new(start + READ_BUDGET) else {
        return TabClose::Changed(TabRead::Unreadable);
    };
    let hwnd = handle(target.window);
    let (raw, dialogs) = pass(&u, hwnd);
    let (fresh, elems) = identify(token, target.window, raw);
    if let Err(changed) = preflight(&fresh, &target) {
        return changed;
    }
    let TabRead::Tabs(tabs) = &fresh else {
        return TabClose::Changed(fresh);
    };
    let button = u.close_button(&elems[target.index]);
    let original = tabs.iter().find(|t| t.active == Some(true)).map(|t| t.id);
    // SAFETY: 本线程的 UIA 对象。
    if unsafe { u.auto.SetAutoSetFocus(false) }.is_err() {
        return TabClose::Failed;
    }
    let mut ops = WinOps {
        u: &u,
        token,
        window: target.window,
        target: target.id,
        hwnd,
        elems: tabs.iter().map(|t| t.id).zip(elems).collect(),
        dialogs,
        start: Instant::now(),
    };
    match (button, original) {
        (Some(button), _) => ops.close(button),
        (None, Some(original)) if !target.active => {
            log::info!("tabs: close {} select-first", target.window);
            close_selected(&mut ops, &target, original, CLOSE_DEADLINE, POLL)
        }
        (None, _) => TabClose::Failed,
    }
}

/// 一次关闭的平台操作（见 `SelectOps`）：UIA 对象、会话号、窗口与目标身份、窗口句柄、最近一次回读到的各标签元素
/// （按身份）与确认框，以及起点。
struct WinOps<'a> {
    u: &'a Uia,
    token: u64,
    window: WindowKey,
    target: TabId,
    hwnd: HWND,
    elems: Vec<(TabId, IUIAutomationElement)>,
    dialogs: Result<Vec<RuntimeId>, Fail>,
    start: Instant,
}

impl WinOps<'_> {
    /// 最近一次回读里身份为 `id` 的标签元素。
    fn elem(&self, id: TabId) -> Option<&IUIAutomationElement> {
        self.elems.iter().find(|(i, _)| *i == id).map(|(_, e)| e)
    }
}

impl SelectOps for WinOps<'_> {
    /// 关闭按钮。
    type Control = IUIAutomationElement;

    fn read(&mut self) -> TabRead {
        self.u.deadline.set(Instant::now() + READ_BUDGET);
        let (raw, dialogs) = pass(self.u, self.hwnd);
        let (read, elems) = identify(self.token, self.window, raw);
        if let TabRead::Tabs(tabs) = &read {
            self.elems = tabs.iter().map(|t| t.id).zip(elems).collect();
        }
        self.dialogs = dialogs;
        read
    }

    fn select(&mut self, id: TabId) {
        if let Some(e) = self.elem(id) {
            self.u.select(e);
        }
    }

    fn control(&mut self, id: TabId) -> Option<IUIAutomationElement> {
        self.u.deadline.set(Instant::now() + READ_BUDGET);
        self.u.close_button(self.elem(id)?)
    }

    fn close(&mut self, button: IUIAutomationElement) -> TabClose {
        // 动作前的确认框没读全时按“没有”记：之后看到的任何确认框都算新出现（让出输入），不会误判为已关闭。
        let before = std::mem::replace(&mut self.dialogs, Ok(Vec::new())).unwrap_or_default();
        if !self.u.invoke(&button) {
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
                self.u
                    .deadline
                    .set((Instant::now() + READ_BUDGET).min(start + limit));
                let (raw, dialogs) = pass(self.u, self.hwnd);
                let (after, _) = identify(self.token, self.window, raw);
                (after, dialog_check(&before, dialogs))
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

/// 切到标签 `tab`：预检（从 `start` 起算预算）按身份找到它，`select` 时选中这次读到的标签，回读确认它已是当前。
fn switch_with(token: u64, tab: TabRef, select: bool, start: Instant) -> bool {
    let Some(u) = Uia::new(start + READ_BUDGET) else {
        return false;
    };
    let hwnd = handle(tab.window);
    let (fresh, elems) = identify(token, tab.window, pass(&u, hwnd).0);
    let Some(i) = switch_index(&fresh, tab.id) else {
        return false;
    };
    if select {
        u.select(&elems[i]);
    }
    u.deadline.set(Instant::now() + READ_BUDGET);
    let (after, _) = identify(token, tab.window, pass(&u, hwnd).0);
    switched(&after, tab.id)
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

/// 读取各窗口 `windows` 的标签页（Windows 上与浏览器种类无关）：在调用线程换表，新开的 MTA 线程读取，结果经
/// `Event::TabsRead` 异步投递，每次请求恰好一次，`token`（会话号）原样带回。必须在主线程调用。
pub fn request_tabs(token: u64, _browser: Browser, windows: Vec<WindowKey>) {
    let start = Instant::now();
    TABLE.lock().unwrap_or_else(|e| e.into_inner()).begin(token);
    std::thread::spawn(move || {
        let reads = on_mta(|| read_windows(token, windows, start));
        let posted = event_loop::post_job(move || {
            event_loop::dispatch(Event::TabsRead(TabsReadData { token, reads }))
        });
        if !posted {
            log::warn!("switcher: 标签页读取结果投递失败");
        }
    });
}

/// 关闭标签页 `target`：新开的 MTA 线程预检、动手并回读，结果经 `Event::TabClosed` 异步投递，每次请求恰好一次。
pub fn close_tab(token: u64, _browser: Browser, target: TabTarget) {
    let start = Instant::now();
    std::thread::spawn(move || {
        let result = on_mta(|| close_with(token, target, start));
        log::info!(
            "tabs: close {}:{} -> {} {} ms",
            target.window,
            target.id.0,
            close_kind(&result),
            start.elapsed().as_millis()
        );
        let posted = event_loop::post_job(move || {
            event_loop::dispatch(Event::TabClosed(TabClosedData {
                token,
                target,
                result,
            }))
        });
        if !posted {
            log::warn!("switcher: 关闭标签页结果投递失败");
        }
    });
}

/// 切换到标签页 `tab`（`select` 为真时先在浏览器里选中它）：新开的 MTA 线程预检、动手并回读，核实成功后投递
/// `Event::TabSwitched`。
pub fn switch_tab(token: u64, _browser: Browser, tab: TabRef, select: bool) {
    let start = Instant::now();
    std::thread::spawn(move || {
        let ok = on_mta(|| switch_with(token, tab, select, start));
        log::info!(
            "tabs: switch {}:{} select={select} ok={ok} {} ms",
            tab.window,
            tab.id.0,
            start.elapsed().as_millis()
        );
        if ok && !event_loop::post_job(move || event_loop::dispatch(Event::TabSwitched(tab.window)))
        {
            log::warn!("switcher: 切换标签页结果投递失败");
        }
    });
}

/// 测试驱动用：换成会话 `token` 的空身份表。
pub fn tabs_begin(token: u64) {
    TABLE.lock().unwrap_or_else(|e| e.into_inner()).begin(token);
}

/// 测试驱动用：按列表读取规则阻塞读取窗口 `window`（在新开的 MTA 线程里执行并等待，可在任意线程调用）。
pub fn tabs_blocking(token: u64, _browser: Browser, window: WindowKey) -> TabRead {
    let start = Instant::now();
    blocking(move || read_windows(token, vec![window], start).remove(0).1)
}

/// 测试驱动用：阻塞执行 `close_tab` 的同一实现并返回结果（同 `tabs_blocking`）。
pub fn close_tab_blocking(token: u64, _browser: Browser, target: TabTarget) -> TabClose {
    let start = Instant::now();
    blocking(move || close_with(token, target, start))
}

/// 测试驱动用：阻塞执行 `switch_tab` 的同一实现，返回是否已核实切换（同 `tabs_blocking`）。
pub fn switch_tab_blocking(token: u64, _browser: Browser, tab: TabRef, select: bool) -> bool {
    let start = Instant::now();
    blocking(move || switch_with(token, tab, select, start))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::mem::ManuallyDrop;

    use windows::Win32::System::Com::SAFEARRAY;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Ole::{
        SafeArrayAccessData, SafeArrayCreateVector, SafeArrayUnaccessData,
    };
    use windows::Win32::System::Variant::{
        VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_ARRAY, VT_I4, VT_UI4,
    };
    use windows::Win32::UI::Accessibility::{
        UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID, UIA_DocumentControlTypeId,
        UIA_PaneControlTypeId, UIA_TabControlTypeId, UIA_TabItemControlTypeId,
        UIA_WindowControlTypeId,
    };

    use super::*;

    /// 测试用的元素树节点：控件类型、类名、子节点；`broken` 时取子元素失败；`at` 为外框左上角。
    struct Node {
        kind: UIA_CONTROLTYPE_ID,
        class: &'static str,
        kids: Vec<usize>,
        broken: bool,
        at: Option<(f64, f64)>,
    }

    /// 用 `Vec` 表示的元素树（0 号为窗口），记下取过子元素的节点。
    struct Fake {
        nodes: Vec<Node>,
        expanded: RefCell<Vec<usize>>,
    }

    impl Fake {
        fn window() -> Fake {
            Fake {
                nodes: vec![Node {
                    kind: UIA_WindowControlTypeId,
                    class: "Chrome_WidgetWin_1",
                    kids: Vec::new(),
                    broken: false,
                    at: None,
                }],
                expanded: RefCell::new(Vec::new()),
            }
        }

        fn push(&mut self, parent: usize, kind: UIA_CONTROLTYPE_ID, class: &'static str) -> usize {
            self.nodes.push(Node {
                kind,
                class,
                kids: Vec::new(),
                broken: false,
                at: None,
            });
            let id = self.nodes.len() - 1;
            self.nodes[parent].kids.push(id);
            id
        }

        /// 在 `parent` 下连续套 `n` 层 `Pane`，返回最内层。
        fn panes(&mut self, parent: usize, n: usize) -> usize {
            (0..n).fold(parent, |at, _| self.push(at, UIA_PaneControlTypeId, ""))
        }

        /// 在 `parent` 下建一个含 `n` 个标签（各带一个关闭按钮）的 `Tab` 容器，返回容器。
        fn strip(&mut self, parent: usize, n: usize) -> usize {
            let tab = self.push(parent, UIA_TabControlTypeId, "");
            for _ in 0..n {
                let item = self.push(tab, UIA_TabItemControlTypeId, "");
                self.push(item, UIA_ButtonControlTypeId, "");
            }
            tab
        }

        /// 容器 `strip` 下直接的标签。
        fn items(&self, strip: usize) -> Vec<usize> {
            self.nodes[strip]
                .kids
                .iter()
                .copied()
                .filter(|k| self.nodes[*k].kind == UIA_TabItemControlTypeId)
                .collect()
        }

        /// 在 `parent` 下加 `n` 个标签，只有第一个（当前）带关闭按钮（垂直标签栏）。
        fn vertical_items(&mut self, parent: usize, n: usize) -> Vec<usize> {
            (0..n)
                .map(|i| {
                    let item = self.push(parent, UIA_TabItemControlTypeId, "");
                    if i == 0 {
                        self.push(item, UIA_ButtonControlTypeId, "");
                    }
                    item
                })
                .collect()
        }

        /// Edge 垂直形（实测）：`W>Pane×4>Tab>Pane>Pane[EdgeTabStrip]>Tab>Pane[ScrollView]>Pane[Viewport]>Pane>标签`，
        /// 网页区域与标签栏是兄弟。
        fn edge_vertical(n: usize) -> (Fake, Vec<usize>) {
            let mut f = Fake::window();
            let view = f.panes(0, 4);
            f.push(view, UIA_PaneControlTypeId, "MultiContentsView");
            let outer = f.push(view, UIA_TabControlTypeId, "EdgeVerticalTabContainerView");
            let bg = f.push(outer, UIA_PaneControlTypeId, "ContentsBackgroundView");
            let top = f.push(bg, UIA_PaneControlTypeId, "View");
            f.push(top, UIA_ButtonControlTypeId, "");
            let strip = f.push(bg, UIA_PaneControlTypeId, "EdgeTabStrip");
            let inner = f.push(strip, UIA_TabControlTypeId, "EdgeTabContainerImpl");
            let scroll = f.push(inner, UIA_PaneControlTypeId, "ScrollView");
            let port = f.push(scroll, UIA_PaneControlTypeId, "ScrollView::Viewport");
            let list = f.push(port, UIA_PaneControlTypeId, "View");
            let items = f.vertical_items(list, n);
            f.push(scroll, UIA_PaneControlTypeId, "ScrollView::Viewport");
            f.push(bg, UIA_ButtonControlTypeId, "EdgeNewTabButton");
            (f, items)
        }

        /// Chrome 垂直形（实测）：`W>Pane×6>Tab[TabStripView]>Pane[ScrollView]>Pane[Viewport]>Pane[固定标签]`，
        /// 另一个 `Pane[ScrollView]>Pane[Viewport]>Pane[其余标签]>标签`。
        fn chrome_vertical(pinned: usize, n: usize) -> (Fake, Vec<usize>) {
            let mut f = Fake::window();
            let region = f.panes(0, 6);
            let strip = f.push(region, UIA_TabControlTypeId, "TabStripView");
            let mut items = Vec::new();
            for (class, count) in [
                ("PinnedTabContainerView", pinned),
                ("UnpinnedTabContainerView", n),
            ] {
                let scroll = f.push(strip, UIA_PaneControlTypeId, "ScrollView");
                let port = f.push(scroll, UIA_PaneControlTypeId, "ScrollView::Viewport");
                let list = f.push(port, UIA_PaneControlTypeId, class);
                items.extend(f.vertical_items(list, count));
                f.push(scroll, UIA_PaneControlTypeId, "ScrollView::Viewport");
            }
            (f, items)
        }

        fn expanded(&self, id: usize) -> bool {
            self.expanded.borrow().contains(&id)
        }
    }

    impl Tree for Fake {
        type Elem = usize;

        fn children(&self, e: &usize) -> Result<Vec<usize>, Fail> {
            self.expanded.borrow_mut().push(*e);
            let node = &self.nodes[*e];
            if node.broken {
                return Err(Fail::Error);
            }
            Ok(node.kids.clone())
        }

        fn control_type(&self, e: &usize) -> Result<UIA_CONTROLTYPE_ID, Fail> {
            Ok(self.nodes[*e].kind)
        }

        fn class_name(&self, e: &usize) -> Result<String, Fail> {
            Ok(self.nodes[*e].class.to_owned())
        }

        fn origin(&self, e: &usize) -> Result<Option<(f64, f64)>, Fail> {
            Ok(self.nodes[*e].at)
        }
    }

    fn strip_of(f: &Fake) -> Option<Vec<usize>> {
        match scan(f, &0).ok()?.strip {
            Strip::One(tabs) => Some(tabs),
            _ => None,
        }
    }

    /// 在自己的 MTA 工作线程里运行 `f`。
    fn mta<R: Send>(f: impl FnOnce() -> R + Send) -> R {
        std::thread::scope(|s| {
            s.spawn(|| {
                // SAFETY: 新线程初始化 COM，`f` 里的对象在释放 COM 之前析构。
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                let out = f();
                if com {
                    // SAFETY: 与上面成功的 CoInitializeEx 配对。
                    unsafe { CoUninitialize() };
                }
                out
            })
            .join()
            .expect("MTA 线程")
        })
    }

    /// 新建一维 `VT_I4` 安全数组并写入 `values`；调用方负责交给唯一的所有者释放。
    fn int_array(values: &[i32]) -> *mut SAFEARRAY {
        // SAFETY: 新建数组后在访问期内按长度写入整数，随即结束访问。
        unsafe {
            let psa = SafeArrayCreateVector(VT_I4, 0, values.len() as u32);
            let mut data = std::ptr::null_mut();
            SafeArrayAccessData(psa, &mut data).expect("访问数组");
            std::ptr::copy_nonoverlapping(values.as_ptr(), data.cast::<i32>(), values.len());
            SafeArrayUnaccessData(psa).expect("结束访问");
            psa
        }
    }

    /// 装着安全数组 `psa`、类型为 `vt` 的 VARIANT（数组由 VARIANT 析构释放）。
    fn array_variant(vt: VARENUM, psa: *mut SAFEARRAY) -> VARIANT {
        VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                    vt,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 { parray: psa },
                }),
            },
        }
    }

    #[test]
    fn walk_finds_tab_with_tabitem_children() {
        // Chrome：W>Pane×3>Tab>TabItem；网页区里的同形结构不进入。
        let mut chrome = Fake::window();
        let top = chrome.panes(0, 3);
        let tab = chrome.strip(top, 3);
        let doc = chrome.push(0, UIA_DocumentControlTypeId, "");
        let inner = chrome.panes(doc, 1);
        chrome.strip(inner, 2);
        assert_eq!(strip_of(&chrome), Some(chrome.items(tab)));
        assert!(!chrome.expanded(doc), "不进入 Document 子树");
        let item = chrome.nodes[tab].kids[0];
        assert!(!chrome.expanded(item), "不进入标签的子树");

        // Edge：Tab>Pane>Tab>TabItem，外层容器收集到内层的标签。
        let mut edge = Fake::window();
        let outer = edge.push(0, UIA_TabControlTypeId, "");
        let pane = edge.push(outer, UIA_PaneControlTypeId, "EdgeTabStrip");
        let inner = edge.strip(pane, 2);
        assert_eq!(strip_of(&edge), Some(edge.items(inner)));

        // 第 12 层的容器能找到；第 13 层不再深入。
        let mut deep = Fake::window();
        let at11 = deep.panes(0, 11);
        let c12 = deep.strip(at11, 1);
        assert_eq!(strip_of(&deep), Some(deep.items(c12)));
        let mut deeper = Fake::window();
        let at12 = deeper.panes(0, 12);
        let c13 = deeper.strip(at12, 1);
        assert_eq!(strip_of(&deeper), None);
        assert!(!deeper.expanded(c13), "第 13 层不取子元素");

        // 没有容器为无，两个为多个。
        let mut none = Fake::window();
        let p = none.panes(0, 2);
        none.push(p, UIA_ButtonControlTypeId, "");
        assert!(matches!(scan(&none, &0).map(|f| f.strip), Ok(Strip::None)));
        let mut many = Fake::window();
        many.strip(0, 2);
        let p = many.panes(0, 1);
        many.strip(p, 1);
        assert!(matches!(scan(&many, &0).map(|f| f.strip), Ok(Strip::Many)));
    }

    #[test]
    fn walk_finds_vertical_tabs() {
        let (f, items) = Fake::edge_vertical(30);
        assert_eq!(items.len(), 30);
        assert_eq!(strip_of(&f), Some(items.clone()));
        assert!(!f.expanded(items[0]), "不进入标签的子树");
        let (f, items) = Fake::chrome_vertical(0, 4);
        assert_eq!(strip_of(&f), Some(items));
        // 固定标签区在其余标签之前（实测结构），其中的标签排在前面。
        let (f, items) = Fake::chrome_vertical(2, 3);
        assert_eq!(items.len(), 5);
        assert_eq!(strip_of(&f), Some(items));
    }

    /// 标签组的标签多套一层、先序排在组外标签之后时：层数不一时按屏幕位置（先上后下）重排；都在同一层时不读位置，
    /// 保持先序。
    #[test]
    fn walk_mixed_depth_tabs_in_screen_order() {
        let (mut f, items) = Fake::chrome_vertical(0, 2);
        let parent = (0..f.nodes.len())
            .find(|&k| f.nodes[k].kids.contains(&items[0]))
            .unwrap();
        let group = f.push(parent, UIA_PaneControlTypeId, "TabGroupView");
        let inner = f.vertical_items(group, 2);
        for (t, y) in [
            (items[0], 100.0),
            (inner[0], 170.0),
            (inner[1], 200.0),
            (items[1], 240.0),
        ] {
            f.nodes[t].at = Some((12.0, y));
        }
        assert_eq!(
            strip_of(&f),
            Some(vec![items[0], inner[0], inner[1], items[1]])
        );
        // 有标签读不到位置：保持先序。
        f.nodes[inner[1]].at = None;
        assert_eq!(
            strip_of(&f),
            Some(vec![items[0], items[1], inner[0], inner[1]])
        );
        let (mut f, items) = Fake::chrome_vertical(0, 3);
        for (k, &t) in items.iter().enumerate() {
            f.nodes[t].at = Some((12.0, 300.0 - 100.0 * k as f64));
        }
        assert_eq!(strip_of(&f), Some(items));
    }

    #[test]
    fn walk_tabs_in_document_order() {
        // 放在嵌套分组里的标签与分组外的交错排列：按先序收集。
        let mut f = Fake::window();
        let strip = f.push(0, UIA_TabControlTypeId, "");
        let a = f.vertical_items(strip, 1);
        let group = f.push(strip, UIA_PaneControlTypeId, "");
        let b = f.vertical_items(group, 2);
        let c = f.vertical_items(strip, 1);
        assert_eq!(strip_of(&f), Some([a, b, c].concat()));
    }

    #[test]
    fn walk_tabs_depth_limit_below_container() {
        // 容器下第 STRIP_DEPTH 层的标签仍能找到，再深一层不再进入；容器在第 12 层时也按容器起算。
        for (top, levels, found) in [
            (1, STRIP_DEPTH, true),
            (1, STRIP_DEPTH + 1, false),
            (12, STRIP_DEPTH, true),
        ] {
            let mut f = Fake::window();
            let at = f.panes(0, top - 1);
            let strip = f.push(at, UIA_TabControlTypeId, "");
            let list = f.panes(strip, levels - 1);
            let items = f.vertical_items(list, 2);
            assert_eq!(
                strip_of(&f),
                found.then_some(items),
                "top={top} levels={levels}"
            );
        }
        // 容器里的网页文档与网页视图同样不进入。
        let mut f = Fake::window();
        let strip = f.push(0, UIA_TabControlTypeId, "");
        let doc = f.push(strip, UIA_DocumentControlTypeId, "");
        f.vertical_items(doc, 2);
        let web = f.push(strip, UIA_PaneControlTypeId, "WebUIToolbarWebView");
        f.vertical_items(web, 2);
        assert_eq!(strip_of(&f), None);
        assert!(!f.expanded(doc) && !f.expanded(web));
    }

    #[test]
    fn walk_error_is_not_window_item() {
        // 中途取子元素失败：整次遍历失败（读不了），不能当成“没有容器”的窗口项。
        let mut f = Fake::window();
        let p = f.panes(0, 2);
        f.nodes[p].broken = true;
        f.strip(0, 2);
        assert!(scan(&f, &0).is_err());
    }

    #[test]
    fn walk_collects_dialogs_outside_documents() {
        let mut f = Fake::window();
        let top = f.panes(0, 2);
        f.strip(top, 2);
        let host = f.panes(0, 3);
        let dialog = f.push(host, UIA_PaneControlTypeId, "DialogClientView");
        let doc = f.push(0, UIA_DocumentControlTypeId, "");
        f.push(doc, UIA_PaneControlTypeId, "DialogClientView");
        let found = scan(&f, &0).expect("遍历");
        assert_eq!(found.dialogs, vec![dialog]);
    }

    #[test]
    fn walk_skips_web_contents_container() {
        let mut f = Fake::window();
        let view = f.panes(0, 2);
        let contents = f.push(view, UIA_PaneControlTypeId, "MultiContentsView");
        let inner = f.panes(contents, 1);
        f.strip(inner, 2);
        let strip = f.strip(view, 3);
        assert_eq!(strip_of(&f), Some(f.items(strip)));
        assert!(!f.expanded(contents));
    }

    #[test]
    fn walk_skips_web_views_in_browser_ui() {
        let mut f = Fake::window();
        let toolbar = f.panes(0, 3);
        let toolbar_web = f.push(toolbar, UIA_PaneControlTypeId, "WebUIToolbarWebView");
        f.panes(toolbar_web, 2);
        // 假设的类名，只用来覆盖“含 WebUI”这条规则。
        let side = f.push(0, UIA_PaneControlTypeId, "PanelWebUIView");
        f.panes(side, 1);
        let strip = f.strip(toolbar, 2);
        assert_eq!(strip_of(&f), Some(f.items(strip)));
        assert!(!f.expanded(toolbar_web));
        assert!(!f.expanded(side));
    }

    #[test]
    fn dialog_check_by_runtime_id() {
        let before = vec![vec![42, 7, 1]];
        assert_eq!(
            dialog_check(&before, Ok(vec![vec![42, 7, 1]])),
            DialogCheck::None
        );
        assert_eq!(
            dialog_check(&before, Ok(vec![vec![42, 7, 1], vec![42, 7, 2]])),
            DialogCheck::New
        );
        assert_eq!(
            dialog_check(&before, Err(Fail::Budget)),
            DialogCheck::Unknown
        );
    }

    #[test]
    fn runtime_id_from_raw_array() {
        mta(|| {
            let ids = [42, 0x0012_3456, 4, 0, 0, 7];
            // 所有权交给守卫：读完即销毁，之后不再访问该数组。
            assert_eq!(raw_runtime_id(int_array(&ids)), Some(ids.to_vec()));
        });
    }

    #[test]
    fn runtime_id_from_variant() {
        mta(|| {
            let ids = [42, 99, 4, 0, 0, 3];
            let v = array_variant(VT_ARRAY | VT_I4, int_array(&ids));
            assert_eq!(variant_runtime_id(&v), Some(ids.to_vec()));
            drop(v);
            // 类型不符时提前返回 None；数组照样只由 VARIANT 析构释放一次。
            // SAFETY: 新建的空数组交给 VARIANT 持有。
            let wrong = array_variant(VT_ARRAY | VT_UI4, unsafe {
                SafeArrayCreateVector(VT_UI4, 0, 2)
            });
            assert_eq!(variant_runtime_id(&wrong), None);
            assert_eq!(variant_runtime_id(&VARIANT::from(5i32)), None);
        });
    }

    #[test]
    fn is_selected_only_real_bool() {
        assert_eq!(selected(&VARIANT::from(true)), Some(true));
        assert_eq!(selected(&VARIANT::from(false)), Some(false));
        assert_eq!(selected(&VARIANT::default()), None);
        assert_eq!(selected(&VARIANT::from(1i32)), None);
    }
}
