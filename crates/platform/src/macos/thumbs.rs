//! macOS 缩略图：按窗口号的 LRU 缓存与每个会话的预览状态机，以及基于 ScreenCaptureKit 的截取后端。
//! 打开会话时先异步请求可截取内容，首帧不等待；没有屏幕录制权限或请求失败时整个会话画图标。状态机经 `Capturer` 与后端分开，单元测试用可控的假实现。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// 缓存上限（字节）：空闲常驻实测约 12.9MB，加满缓存仍低于 50MB 的内存目标。
pub(crate) const CACHE_BYTES: usize = 16 * 1024 * 1024;
/// 每批的截止时间：批次产生后 1 秒。
pub(crate) const BATCH_DEADLINE: Duration = Duration::from_secs(1);

/// 像素宽高。
pub(crate) type Px = (usize, usize);

/// 按窗口号的 LRU 缓存，上限按字节计。
pub(crate) struct ThumbCache<T> {
    cap: usize,
    used: usize,
    tick: u64,
    entries: HashMap<u32, Entry<T>>,
}

/// 缓存条目：图像、字节数与最近使用序号。
struct Entry<T> {
    image: T,
    bytes: usize,
    last: u64,
}

/// 截取后端：真实实现调用 ScreenCaptureKit，单元测试用可控的假实现。两者都异步返回，结果由调用方交回 `Previews`。
pub(crate) trait Capturer {
    /// 取可截取内容列表（含其他桌面），结果（名单里的窗口号）交回 `Previews::on_content`；会话中可再次调用以补取。
    fn fetch_content(&mut self, session: u64);
    /// 截一张 `px` 像素的窗口图，结果交回 `Previews::on_result`。
    fn capture(&mut self, session: u64, wid: u32, px: Px);
}

/// 一项预览的当前目标：项下标、窗口号、像素尺寸。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub index: usize,
    pub wid: u32,
    pub px: Px,
}

/// 内容列表或截图的结果。
pub(crate) enum Outcome<T> {
    Ok(T),
    Denied,
    Failed,
}

/// 一次调用后平台要做的事。
pub(crate) struct Effects<T> {
    /// 需要改画的项：Some 画图，None 画图标。`update` 给出全部目标的当前状态，其余调用只给出变化。
    pub draw: Vec<(usize, Option<T>)>,
    /// 当前会话首次得知授权结果：Some(true) 内容列表成功，Some(false) 拒绝；平台据此发 `Event::CaptureAccess`。
    pub access: Option<bool>,
    /// 本次产生了新批次：平台据此排一个截止时间后调用 `poll` 的一次性定时器。
    pub batch: bool,
}

impl<T> Effects<T> {
    /// 什么也不做。
    fn none() -> Self {
        Effects {
            draw: Vec::new(),
            access: None,
            batch: false,
        }
    }
}

/// 预览框逻辑尺寸按目标屏幕倍率换算成截图像素尺寸（四舍五入）。
pub(crate) fn pixels(w: f64, h: f64, scale: f64) -> Px {
    ((w * scale).round() as usize, (h * scale).round() as usize)
}

/// 缓存里的一张图：截取时的会话号与像素尺寸。
#[derive(Clone)]
struct Cached<T> {
    image: T,
    session: u64,
    px: Px,
}

/// 一张显示中的预览：图像，以及它是本会话哪个像素尺寸的新图（上一会话的旧图过渡时为 None）。
struct Shown<T> {
    image: T,
    fresh: Option<Px>,
}

/// 会话所处阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// 内容列表尚未返回。
    Waiting,
    /// 已有名单，可截图。
    Listed,
    /// 内容列表普通失败：本会话全部画图标，不再截图。
    Failed,
    /// 打开时不允许或得知拒绝：终止状态。
    Revoked,
}

/// 批次成员的结果。
#[derive(Clone, Copy, Debug)]
enum Res {
    Pending,
    Ready(Instant),
    Fallback,
}

/// 批次成员：一个可见目标（窗口号 + 像素尺寸）。
struct Member {
    wid: u32,
    px: Px,
    res: Res,
}

/// 一批新出现的可见目标，收口时写一行报告。
struct Batch {
    id: u32,
    members: Vec<Member>,
    deadline: Instant,
}

/// 当前会话的预览状态。
struct Live<T> {
    id: u64,
    phase: Phase,
    /// 内容列表里的窗口号。
    names: HashSet<u32>,
    /// 补取名单在途；等待补取结果的、已触发过补取的、确认不在名单里的窗口号。
    fetching: bool,
    awaiting: HashSet<u32>,
    refetched: HashSet<u32>,
    missing: HashSet<u32>,
    /// 最近一次 `update` 的可见目标，以及列表里全部可截取的窗口（含离屏的）与它们当前的预览像素尺寸。
    targets: Vec<Target>,
    capturable: HashMap<u32, Px>,
    /// 可见项正在显示的图（只为可见项持有）。
    shown: HashMap<u32, Shown<T>>,
    in_flight: HashSet<(u32, Px)>,
    failed: HashSet<(u32, Px)>,
    /// 已归入某一批的目标。
    seen: HashSet<(u32, Px)>,
    batches: Vec<Batch>,
    next_batch: u32,
    first_frame: Option<Instant>,
    /// 已报告过的授权结果。
    granted: bool,
    denied: bool,
}

/// 预览状态机：缓存、当前会话与已收口批次的报告。
pub(crate) struct Previews<T, C: Capturer> {
    cache: ThumbCache<Cached<T>>,
    capturer: C,
    clock: Box<dyn Fn() -> Instant>,
    live: Option<Live<T>>,
    reports: Vec<String>,
}
impl<T: Clone> ThumbCache<T> {
    /// 上限 `cap_bytes` 字节的空缓存。
    pub fn new(cap_bytes: usize) -> Self {
        ThumbCache {
            cap: cap_bytes,
            used: 0,
            tick: 0,
            entries: HashMap::new(),
        }
    }

    /// 取窗口 `wid` 的图；命中即记为最近使用。
    pub fn get(&mut self, wid: u32) -> Option<T> {
        self.tick += 1;
        let e = self.entries.get_mut(&wid)?;
        e.last = self.tick;
        Some(e.image.clone())
    }

    /// 存入窗口 `wid` 的图（替换旧图）；超限时淘汰最久未用的条目，单张超过上限的不存。
    pub fn put(&mut self, wid: u32, image: T, bytes: usize) {
        self.remove(wid);
        if bytes > self.cap {
            return;
        }
        while self.used + bytes > self.cap {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last)
                .map(|(w, _)| *w)
            else {
                break;
            };
            self.remove(oldest);
        }
        self.tick += 1;
        self.used += bytes;
        self.entries.insert(
            wid,
            Entry {
                image,
                bytes,
                last: self.tick,
            },
        );
    }

    /// 只保留 `keep` 为真的窗口。
    pub fn retain(&mut self, keep: impl Fn(u32) -> bool) {
        let dead: Vec<u32> = self.entries.keys().copied().filter(|w| !keep(*w)).collect();
        for w in dead {
            self.remove(w);
        }
    }

    /// 清空。
    pub fn clear(&mut self) {
        self.entries.clear();
        self.used = 0;
    }

    /// 已用字节数（测试核对上限用）。
    #[cfg(test)]
    pub fn used_bytes(&self) -> usize {
        self.used
    }

    /// 移除窗口 `wid` 的条目。
    fn remove(&mut self, wid: u32) {
        if let Some(e) = self.entries.remove(&wid) {
            self.used -= e.bytes;
        }
    }
}

impl<T> Live<T> {
    /// 新会话：允许截取时等待内容列表，否则直接处于终止状态。
    fn new(id: u64, allowed: bool) -> Self {
        Live {
            id,
            phase: if allowed {
                Phase::Waiting
            } else {
                Phase::Revoked
            },
            names: HashSet::new(),
            fetching: false,
            awaiting: HashSet::new(),
            refetched: HashSet::new(),
            missing: HashSet::new(),
            targets: Vec::new(),
            capturable: HashMap::new(),
            shown: HashMap::new(),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            seen: HashSet::new(),
            batches: Vec::new(),
            next_batch: 0,
            first_frame: None,
            granted: false,
            denied: false,
        }
    }

    /// 把未决的批次成员 (wid, px) 记为 `res`。
    fn resolve(&mut self, wid: u32, px: Px, res: Res) {
        for b in &mut self.batches {
            if let Some(m) = b
                .members
                .iter_mut()
                .find(|m| m.wid == wid && m.px == px && matches!(m.res, Res::Pending))
            {
                m.res = res;
                return;
            }
        }
    }

    /// 收口：`force` 为真（撤权、内容列表失败）或已到截止时间的批次，未决成员记为回退；
    /// 全部有结果的批次写一行报告（时间相对首帧）并移除。
    fn settle(&mut self, now: Instant, force: bool, reports: &mut Vec<String>) {
        let (id, first) = (self.id, self.first_frame.unwrap_or(now));
        let ms = |t: Instant| t.saturating_duration_since(first).as_millis();
        self.batches.retain_mut(|b| {
            if force || now >= b.deadline {
                for m in &mut b.members {
                    if matches!(m.res, Res::Pending) {
                        m.res = Res::Fallback;
                    }
                }
            }
            if b.members.iter().any(|m| matches!(m.res, Res::Pending)) {
                return true;
            }
            let ready_at: Vec<Instant> = b
                .members
                .iter()
                .filter_map(|m| match m.res {
                    Res::Ready(t) => Some(t),
                    _ => None,
                })
                .collect();
            let ids = |ready: bool| {
                b.members
                    .iter()
                    .filter(|m| matches!(m.res, Res::Ready(_)) == ready)
                    .map(|m| m.wid.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            };
            reports.push(format!(
                "switcher: previews pid={} session={id} batch={} targets={} ready={} fallback={} ready_ids={} fallback_ids={} first_ms={} all_ms={}",
                std::process::id(),
                b.id,
                b.members.len(),
                ready_at.len(),
                b.members.len() - ready_at.len(),
                ids(true),
                ids(false),
                ready_at
                    .iter()
                    .min()
                    .map_or_else(|| "-".to_owned(), |t| ms(*t).to_string()),
                ms(now)
            ));
            false
        });
    }
}

impl<T: Clone, C: Capturer> Previews<T, C> {
    /// 以截取后端、缓存上限与时钟创建；时钟用于批次截止与报告里的时间（测试用假时钟）。
    pub fn new(capturer: C, cap_bytes: usize, clock: Box<dyn Fn() -> Instant>) -> Self {
        Previews {
            cache: ThumbCache::new(cap_bytes),
            capturer,
            clock,
            live: None,
            reports: Vec::new(),
        }
    }

    /// 开始会话 `session`（替换上一会话）：允许时请求内容列表，首帧不等待它；不允许时清空缓存，本会话全部画图标。
    pub fn begin(&mut self, session: u64, allowed: bool) {
        self.live = Some(Live::new(session, allowed));
        if allowed {
            self.capturer.fetch_content(session);
        } else {
            self.cache.clear();
        }
    }

    /// 结束会话 `session`：未收口的批次就此收口（未决项记为回退），此后该会话的结果一律丢弃，显示中的图随之释放。
    pub fn end(&mut self, session: u64) {
        if let Some(mut l) = self.live.take_if(|l| l.id == session) {
            l.settle((self.clock)(), true, &mut self.reports);
        }
    }

    /// 平台收到会话 `session` 的内容列表时先问：该会话仍是当前会话且在等名单（未撤权、未失败）才接受，
    /// 否则平台丢弃这份名单及其原生窗口对象，不覆盖当前会话的。
    pub fn wants_content(&self, session: u64) -> bool {
        self.live
            .as_ref()
            .is_some_and(|l| l.id == session && matches!(l.phase, Phase::Waiting | Phase::Listed))
    }

    /// 每次重画调用：记下可见目标与列表里全部可截取的窗口及其当前像素尺寸 `capturable`，释放离屏项的图，新出现的目标归入新批次，
    /// 按需挂缓存图与发起截图。返回全部目标的当前状态。
    pub fn update(&mut self, targets: &[Target], capturable: &HashMap<u32, Px>) -> Effects<T> {
        let now = (self.clock)();
        let mut fx = Effects::none();
        let Some(l) = self.live.as_mut() else {
            return fx;
        };
        l.first_frame.get_or_insert(now);
        let visible: HashSet<u32> = targets.iter().map(|t| t.wid).collect();
        l.shown.retain(|w, _| visible.contains(w));
        l.targets = targets.to_vec();
        l.capturable = capturable.clone();
        if matches!(l.phase, Phase::Waiting | Phase::Listed) {
            let members: Vec<Member> = targets
                .iter()
                .filter(|t| l.seen.insert((t.wid, t.px)))
                .map(|t| Member {
                    wid: t.wid,
                    px: t.px,
                    res: Res::Pending,
                })
                .collect();
            if !members.is_empty() {
                l.batches.push(Batch {
                    id: l.next_batch,
                    members,
                    deadline: now + BATCH_DEADLINE,
                });
                l.next_batch += 1;
                fx.batch = true;
            }
        }
        service(l, &mut self.cache, &mut self.capturer, &mut Vec::new());
        l.settle(now, false, &mut self.reports);
        fx.draw = targets
            .iter()
            .map(|t| (t.index, l.shown.get(&t.wid).map(|s| s.image.clone())))
            .collect();
        fx
    }

    /// 内容列表返回。成功：名单里的可见目标挂上缓存图并发起截图，首次报告授权；补取的结果补上等待的目标。
    /// 拒绝：撤权。普通失败：首次请求失败时本会话全部画图标，补取失败时等待的目标记为回退。
    pub fn on_content(&mut self, session: u64, outcome: Outcome<HashSet<u32>>) -> Effects<T> {
        let now = (self.clock)();
        let mut fx = Effects::none();
        let Some(l) = self
            .live
            .as_mut()
            .filter(|l| l.id == session && matches!(l.phase, Phase::Waiting | Phase::Listed))
        else {
            return fx;
        };
        match outcome {
            Outcome::Ok(names) => {
                if l.phase == Phase::Waiting {
                    l.phase = Phase::Listed;
                    for t in &l.targets {
                        if !names.contains(&t.wid) {
                            l.missing.insert(t.wid);
                        }
                    }
                    if !l.granted {
                        l.granted = true;
                        fx.access = Some(true);
                    }
                } else {
                    l.fetching = false;
                    for w in std::mem::take(&mut l.awaiting) {
                        if !names.contains(&w) {
                            l.missing.insert(w);
                        }
                    }
                }
                l.names = names;
                service(l, &mut self.cache, &mut self.capturer, &mut fx.draw);
            }
            Outcome::Denied => revoke(l, &mut self.cache, &mut fx, now, &mut self.reports),
            Outcome::Failed if l.phase == Phase::Waiting => {
                l.phase = Phase::Failed;
                l.settle(now, true, &mut self.reports);
            }
            Outcome::Failed => {
                l.fetching = false;
                l.missing.extend(std::mem::take(&mut l.awaiting));
                service(l, &mut self.cache, &mut self.capturer, &mut fx.draw);
            }
        }
        l.settle(now, false, &mut self.reports);
        fx
    }

    /// 截图结果到达。先按截止时刻结算批次（截止后才到的结果不再计入已收口的批次）。会话有效、该窗口仍在列表里且可截取时
    /// 写缓存并计为就绪，若它在可视区且像素尺寸相同再画上（离屏的结果留待滚回时复用）；可见但尺寸已变、或已不可截取的丢弃。
    /// 失败时该项画图标；拒绝时撤权。
    pub fn on_result(
        &mut self,
        session: u64,
        wid: u32,
        px: Px,
        outcome: Outcome<(T, usize)>,
    ) -> Effects<T> {
        let now = (self.clock)();
        let mut fx = Effects::none();
        let Some(l) = self
            .live
            .as_mut()
            .filter(|l| l.id == session && l.phase == Phase::Listed)
        else {
            return fx;
        };
        l.settle(now, false, &mut self.reports);
        l.in_flight.remove(&(wid, px));
        let target = l
            .targets
            .iter()
            .find(|t| t.wid == wid && t.px == px)
            .copied();
        match outcome {
            // 仍可截取且尺寸等于该窗口当前的预览尺寸（可见与离屏的同样核对）才写缓存。
            Outcome::Ok((image, bytes)) if l.capturable.get(&wid) == Some(&px) => {
                self.cache.put(
                    wid,
                    Cached {
                        image: image.clone(),
                        session,
                        px,
                    },
                    bytes,
                );
                if let Some(t) = target {
                    l.shown.insert(
                        wid,
                        Shown {
                            image: image.clone(),
                            fresh: Some(px),
                        },
                    );
                    fx.draw.push((t.index, Some(image)));
                }
                l.resolve(wid, px, Res::Ready(now));
            }
            Outcome::Ok(_) => l.resolve(wid, px, Res::Fallback),
            Outcome::Failed => {
                l.failed.insert((wid, px));
                l.resolve(wid, px, Res::Fallback);
                if let Some(t) = target
                    && l.shown.remove(&wid).is_some()
                {
                    fx.draw.push((t.index, None));
                }
            }
            Outcome::Denied => revoke(l, &mut self.cache, &mut fx, now, &mut self.reports),
        }
        l.settle(now, false, &mut self.reports);
        fx
    }

    /// 到达截止时间的批次收口（平台在每批产生时排一个截止后的一次性定时器调用它）。
    pub fn poll(&mut self, now: Instant) {
        if let Some(l) = self.live.as_mut() {
            l.settle(now, false, &mut self.reports);
        }
    }

    /// 取走已收口批次的报告行。
    pub fn take_reports(&mut self) -> Vec<String> {
        std::mem::take(&mut self.reports)
    }

    /// 缓存只保留 `keep` 为真的窗口（窗口从快照消失、应用退出时）。
    pub fn retain(&mut self, keep: impl Fn(u32) -> bool) {
        self.cache.retain(keep);
    }
}

/// 名单已知时处理每个可见目标：不在名单里的触发一次补取（同一窗口至多一次）或记为回退；
/// 在名单里且没有失败过的，没有图时挂缓存图（上一会话的旧图作过渡）；本会话同尺寸的新图既不在图层上也不在缓存里、
/// 且没有在途请求、没有失败过时发起截图。挂上的图记入 `delta`。
fn service<T: Clone, C: Capturer>(
    l: &mut Live<T>,
    cache: &mut ThumbCache<Cached<T>>,
    capturer: &mut C,
    delta: &mut Vec<(usize, Option<T>)>,
) {
    if l.phase != Phase::Listed {
        return;
    }
    for t in l.targets.clone() {
        let key = (t.wid, t.px);
        if !l.names.contains(&t.wid) {
            if l.missing.contains(&t.wid) {
                l.resolve(t.wid, t.px, Res::Fallback);
            } else if l.refetched.insert(t.wid) {
                l.awaiting.insert(t.wid);
                if !l.fetching {
                    l.fetching = true;
                    capturer.fetch_content(l.id);
                }
            }
            continue;
        }
        let fresh = |s: Option<&Shown<T>>| s.is_some_and(|s| s.fresh == Some(t.px));
        // 本会话对它截图失败过的不再挂缓存旧图（否则重画会把已回退为图标的项又画成过期画面）。
        if !fresh(l.shown.get(&t.wid))
            && !l.failed.contains(&key)
            && let Some(c) = cache.get(t.wid)
        {
            let c_fresh = c.session == l.id && c.px == t.px;
            if c_fresh || !l.shown.contains_key(&t.wid) {
                delta.push((t.index, Some(c.image.clone())));
                l.shown.insert(
                    t.wid,
                    Shown {
                        image: c.image,
                        fresh: c_fresh.then_some(c.px),
                    },
                );
            }
        }
        if !fresh(l.shown.get(&t.wid)) && !l.in_flight.contains(&key) && !l.failed.contains(&key) {
            l.in_flight.insert(key);
            capturer.capture(l.id, t.wid, t.px);
        }
    }
}

/// 撤权（本会话的终止状态）：清空缓存，已显示的图全部撤回为图标，未收口批次记为回退并收口，首次时报告拒绝。
fn revoke<T: Clone>(
    l: &mut Live<T>,
    cache: &mut ThumbCache<Cached<T>>,
    fx: &mut Effects<T>,
    now: Instant,
    reports: &mut Vec<String>,
) {
    l.phase = Phase::Revoked;
    cache.clear();
    for t in &l.targets {
        if l.shown.contains_key(&t.wid) {
            fx.draw.push((t.index, None));
        }
    }
    l.shown.clear();
    l.in_flight.clear();
    l.settle(now, true, reports);
    if !l.denied {
        l.denied = true;
        fx.access = Some(false);
    }
}

// ---- 平台接线：真实的 ScreenCaptureKit 后端与主线程上的状态机实例 ----

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::NSError;
use objc2_screen_capture_kit::{
    SCContentFilter, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
    SCStreamErrorCode, SCStreamErrorDomain, SCWindow,
};

use super::{event_loop, mainq, overlay};
use crate::Event;

/// 平台上的预览图。
pub(crate) type Image = CFRetained<CGImage>;

thread_local! {
    static PREVIEWS: RefCell<Option<Previews<Image, Sck>>> = const { RefCell::new(None) };
    /// 当前会话内容列表里的窗口（原生 `SCWindow` 由后端持有，截图时按窗口号取用）。
    static WINDOWS: RefCell<(u64, HashMap<u32, Retained<SCWindow>>)> = RefCell::new((0, HashMap::new()));
}

/// 累计发起的截图数（诊断）。
static CAPTURES: AtomicU64 = AtomicU64::new(0);

/// 内容列表里的窗口，从系统队列交回主线程。
struct Listed(Vec<(u32, Retained<SCWindow>)>);
// SAFETY: SCWindow 是不可变的窗口描述对象；只在主线程上读取并交给 SCContentFilter。
unsafe impl Send for Listed {}

/// ScreenCaptureKit 后端：异步请求，结果经主队列交回状态机。
struct Sck;

impl Capturer for Sck {
    fn fetch_content(&mut self, session: u64) {
        fetch(Some(session));
    }

    fn capture(&mut self, session: u64, wid: u32, px: Px) {
        let window =
            WINDOWS.with_borrow(|(s, m)| (*s == session).then(|| m.get(&wid).cloned()).flatten());
        let Some(window) = window else {
            // 名单里应有它；取不到时按失败异步交回（状态机此刻正被借用，不能同步回调）。
            mainq::run(move || result_arrived(session, wid, px, Outcome::Failed));
            return;
        };
        CAPTURES.fetch_add(1, Ordering::Relaxed);
        log::debug!(
            "thumbs: capture session={session} wid={wid} px={}x{}",
            px.0,
            px.1
        );
        let block = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
            // SAFETY: 回调期间 image、error 有效；image 非空时 retain 后由本进程持有。
            let outcome = match unsafe { NonNullImage::retain(image) } {
                Some(img) => {
                    let bytes = CGImage::bytes_per_row(Some(&img)) * CGImage::height(Some(&img));
                    Outcome::Ok((img, bytes))
                }
                None => classify(error),
            };
            mainq::run(move || result_arrived(session, wid, px, outcome));
        });
        // SAFETY: 用有效的 SCWindow 建过滤器与配置；回调在系统队列上执行。
        unsafe {
            let filter = SCContentFilter::initWithDesktopIndependentWindow(
                SCContentFilter::alloc(),
                &window,
            );
            let config = SCStreamConfiguration::new();
            config.setWidth(px.0);
            config.setHeight(px.1);
            config.setShowsCursor(false);
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &filter,
                &config,
                Some(&block),
            );
        }
    }
}

/// 从裸指针 retain 一张 CGImage。
struct NonNullImage;

impl NonNullImage {
    /// SAFETY: `image` 为空或在调用期间有效。
    unsafe fn retain(image: *mut CGImage) -> Option<Image> {
        std::ptr::NonNull::new(image).map(|p| unsafe { CFRetained::retain(p) })
    }
}

/// 系统错误映射为结果：用户拒绝（`SCStreamErrorUserDeclined`）为 `Denied`，其余为 `Failed`。
fn classify<T>(error: *mut NSError) -> Outcome<T> {
    // SAFETY: 回调期间 error 为空或有效；SCStreamErrorDomain 是系统常量。
    let declined = unsafe { error.as_ref() }.is_some_and(|e| {
        e.code() == SCStreamErrorCode::UserDeclined.0
            && *e.domain() == *unsafe { SCStreamErrorDomain }
    });
    if declined {
        Outcome::Denied
    } else {
        Outcome::Failed
    }
}

/// 取可截取内容列表（含其他桌面上的窗口）；`session` 为 None 时只为预热，结果丢弃。
fn fetch(session: Option<u64>) {
    let block = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let Some(session) = session else { return };
            // SAFETY: 回调期间 content 为空或有效；读取它的窗口列表与窗口号。
            let result = match unsafe { content.as_ref() } {
                Some(c) => Ok(Listed(
                    unsafe { c.windows() }
                        .iter()
                        .map(|w| (unsafe { w.windowID() }, w))
                        .collect(),
                )),
                None => Err(classify::<()>(error)),
            };
            mainq::run(move || content_arrived(session, result));
        },
    );
    // SAFETY: 回调为有效 block，在系统队列上执行。
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(true, false, &block)
    };
}

/// 在主线程的状态机上执行 `f`（第一次使用时创建），把收口的报告写进日志。
fn with<R>(f: impl FnOnce(&mut Previews<Image, Sck>) -> R) -> R {
    PREVIEWS.with_borrow_mut(|slot| {
        let p = slot.get_or_insert_with(|| Previews::new(Sck, CACHE_BYTES, Box::new(Instant::now)));
        let r = f(p);
        for line in p.take_reports() {
            log::info!("{line}");
        }
        r
    })
}

/// 有新批次时排一个截止后的收口。
fn schedule_poll(batch: bool) {
    if batch {
        mainq::after(BATCH_DEADLINE.as_millis() as u64 + 10, || {
            with(|p| p.poll(Instant::now()))
        });
    }
}

/// 执行异步结果带来的事：改画浮层、新批次排收口、首次得知授权结果时通知处理者；得知拒绝时释放该会话的原生窗口对象。
fn apply(session: u64, fx: Effects<Image>) {
    overlay::set_previews(&fx.draw);
    schedule_poll(fx.batch);
    if fx.access == Some(false) {
        WINDOWS.with_borrow_mut(|(s, m)| {
            if *s == session {
                m.clear();
            }
        });
    }
    if let Some(granted) = fx.access {
        event_loop::dispatch(Event::CaptureAccess { session, granted });
    }
}

/// 内容列表回到主线程。会话已结束、已换成别的会话或已撤权时整份丢弃，不覆盖当前会话的原生窗口表。
fn content_arrived(session: u64, result: Result<Listed, Outcome<()>>) {
    if !with(|p| p.wants_content(session)) {
        return;
    }
    let outcome = match result {
        Ok(Listed(list)) => {
            let ids = list.iter().map(|(w, _)| *w).collect();
            WINDOWS.set((session, list.into_iter().collect()));
            Outcome::Ok(ids)
        }
        Err(Outcome::Denied) => Outcome::Denied,
        Err(_) => Outcome::Failed,
    };
    let fx = with(|p| p.on_content(session, outcome));
    apply(session, fx);
}

/// 截图结果回到主线程。
fn result_arrived(session: u64, wid: u32, px: Px, outcome: Outcome<(Image, usize)>) {
    let fx = with(|p| p.on_result(session, wid, px, outcome));
    apply(session, fx);
}

/// 开始会话的预览（转调状态机）。
pub(crate) fn begin(session: u64, allowed: bool) {
    WINDOWS.set((session, HashMap::new()));
    with(|p| p.begin(session, allowed));
}

/// 结束会话的预览，释放本会话的原生窗口对象。
pub(crate) fn end(session: u64) {
    with(|p| p.end(session));
    WINDOWS.with_borrow_mut(|(s, m)| {
        if *s == session {
            m.clear();
        }
    });
}

/// 浮层重画时调用：`targets` 为可见目标，`capturable` 为列表里全部可截取的窗口及其当前预览像素尺寸；返回全部目标的当前状态，新批次排收口。
/// 必须在主线程调用。
pub(crate) fn update(
    targets: &[Target],
    capturable: &HashMap<u32, Px>,
) -> Vec<(usize, Option<Image>)> {
    let fx = with(|p| p.update(targets, capturable));
    schedule_poll(fx.batch);
    fx.draw
}

/// 缓存只保留存活的窗口（快照、应用退出时）。
pub(crate) fn retain(keep: impl Fn(u32) -> bool) {
    with(|p| p.retain(keep));
}

/// 后台取一次可截取内容列表，预热 ScreenCaptureKit。
pub(crate) fn prewarm() {
    fetch(None);
}

/// 诊断：累计发起的截图数。
pub(crate) fn capture_count() -> u64 {
    CAPTURES.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    const PX: Px = (100, 60);

    /// 记录调用的假后端：结果由测试按需交回。
    #[derive(Default)]
    struct Fake {
        fetches: Vec<u64>,
        captures: Vec<(u64, u32, Px)>,
    }

    impl Capturer for Fake {
        fn fetch_content(&mut self, session: u64) {
            self.fetches.push(session);
        }

        fn capture(&mut self, session: u64, wid: u32, px: Px) {
            self.captures.push((session, wid, px));
        }
    }

    type P = Previews<Rc<String>, Fake>;

    /// 缓存上限 `cap` 字节的状态机与它的假时钟。
    fn previews(cap: usize) -> (P, Rc<Cell<Instant>>) {
        let t = Rc::new(Cell::new(Instant::now()));
        let clock = {
            let t = t.clone();
            Box::new(move || t.get())
        };
        (Previews::new(Fake::default(), cap, clock), t)
    }

    fn img(name: &str) -> Rc<String> {
        Rc::new(name.to_owned())
    }

    /// 第 `index` 项、窗口 `wid` 的目标，像素尺寸为 PX。
    fn t(index: usize, wid: u32) -> Target {
        Target { index, wid, px: PX }
    }

    fn names(ids: &[u32]) -> Outcome<HashSet<u32>> {
        Outcome::Ok(ids.iter().copied().collect())
    }

    fn ok(name: &str) -> Outcome<(Rc<String>, usize)> {
        Outcome::Ok((img(name), 10))
    }

    /// 改画内容：(项下标, 图名或 None)，按下标排序。
    fn drawn(fx: &Effects<Rc<String>>) -> Vec<(usize, Option<String>)> {
        let mut v: Vec<_> = fx
            .draw
            .iter()
            .map(|(i, d)| (*i, d.as_ref().map(|s| s.to_string())))
            .collect();
        v.sort();
        v
    }

    /// 窗口 `wid` 被请求截图的次数。
    fn asked(p: &P, wid: u32) -> usize {
        p.capturer.captures.iter().filter(|c| c.1 == wid).count()
    }

    /// 重画：可见目标即列表里全部可截取的窗口。
    fn up(p: &mut P, targets: &[Target]) -> Effects<Rc<String>> {
        let all: HashMap<u32, Px> = targets.iter().map(|t| (t.wid, t.px)).collect();
        p.update(targets, &all)
    }

    /// 打开会话 `s`，显示 `targets`，内容列表返回 `listed`。
    fn open(p: &mut P, s: u64, targets: &[Target], listed: &[u32]) {
        p.begin(s, true);
        up(p, targets);
        p.on_content(s, names(listed));
    }

    #[test]
    fn thumb_cache_lru_by_bytes() {
        let mut c = ThumbCache::new(100);
        c.put(1, "a", 40);
        c.put(2, "b", 40);
        c.put(3, "c", 40);
        assert_eq!(c.get(1), None);
        assert_eq!(c.used_bytes(), 80);
        assert_eq!(c.get(2), Some("b"));
        c.put(4, "d", 40);
        assert_eq!(c.get(3), None, "最久未用的 c 被淘汰");
        assert_eq!((c.get(2), c.get(4)), (Some("b"), Some("d")));
    }

    #[test]
    fn oversize_not_stored() {
        let mut c = ThumbCache::new(100);
        c.put(1, "big", 150);
        assert_eq!((c.get(1), c.used_bytes()), (None, 0));
    }

    #[test]
    fn retain_drops_dead() {
        let mut c = ThumbCache::new(100);
        c.put(1, "a", 30);
        c.put(2, "b", 30);
        c.retain(|w| w != 2);
        assert_eq!((c.get(2), c.used_bytes()), (None, 30));
        assert_eq!(c.get(1), Some("a"));
    }

    #[test]
    fn denied_at_open_issues_nothing() {
        let (mut p, _) = previews(1000);
        p.cache.put(
            1,
            Cached {
                image: img("old"),
                session: 0,
                px: PX,
            },
            10,
        );
        p.begin(1, false);
        let fx = up(&mut p, &[t(0, 1), t(1, 2)]);
        assert_eq!(drawn(&fx), vec![(0, None), (1, None)]);
        assert_eq!(
            (p.capturer.fetches.len(), p.capturer.captures.len()),
            (0, 0)
        );
        assert_eq!(p.cache.used_bytes(), 0, "已有缓存被清空");
    }

    #[test]
    fn cache_shown_only_after_content_ok() {
        let (mut p, _) = previews(1000);
        p.cache.put(
            1,
            Cached {
                image: img("W"),
                session: 1,
                px: PX,
            },
            10,
        );
        p.cache.put(
            2,
            Cached {
                image: img("V"),
                session: 1,
                px: PX,
            },
            10,
        );
        p.begin(2, true);
        let fx = up(&mut p, &[t(0, 1), t(1, 2)]);
        assert_eq!(
            drawn(&fx),
            vec![(0, None), (1, None)],
            "内容列表返回前不挂缓存"
        );
        let fx = p.on_content(2, names(&[1]));
        assert_eq!(drawn(&fx), vec![(0, Some("W".into()))]);
        assert_eq!(fx.access, Some(true));
        assert_eq!(p.capturer.captures, vec![(2, 1, PX)]);
        p.end(2);
        p.begin(3, true);
        up(&mut p, &[t(0, 1), t(1, 2)]);
        let fx = p.on_content(3, names(&[2]));
        assert_eq!(drawn(&fx), vec![(1, Some("V".into()))]);
        assert_eq!(p.capturer.captures.last(), Some(&(3, 2, PX)));
        assert_eq!(asked(&p, 1), 1, "会话 3 的 w 不在名单里，不截");
    }

    #[test]
    fn new_window_in_session_fetches_once() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1)], &[1]);
        p.on_result(1, 1, PX, ok("a1"));
        up(&mut p, &[t(0, 1), t(1, 2)]);
        assert_eq!(
            p.capturer.fetches.len(),
            2,
            "新出现的 b 不在名单里，补取一次"
        );
        p.on_content(1, names(&[1, 2]));
        assert_eq!((asked(&p, 1), asked(&p, 2)), (1, 1));
        let fx = p.on_result(1, 2, PX, ok("b1"));
        assert_eq!(drawn(&fx), vec![(1, Some("b1".into()))]);
        let reports = p.take_reports();
        assert!(
            reports
                .iter()
                .any(|r| r.contains("batch=1 targets=1 ready=1 fallback=0 ready_ids=2 ")),
            "{reports:?}"
        );
        up(&mut p, &[t(0, 1), t(1, 2)]);
        up(&mut p, &[t(0, 1), t(1, 2)]);
        assert_eq!(p.capturer.fetches.len(), 2);
        assert_eq!((asked(&p, 1), asked(&p, 2)), (1, 1));
    }

    #[test]
    fn missing_after_refetch_is_fallback() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1)], &[1]);
        p.on_result(1, 1, PX, ok("a1"));
        up(&mut p, &[t(0, 1), t(1, 2)]);
        p.on_content(1, names(&[1]));
        assert_eq!(asked(&p, 2), 0);
        let reports = p.take_reports();
        assert!(
            reports
                .iter()
                .any(|r| r
                    .contains("batch=1 targets=1 ready=0 fallback=1 ready_ids= fallback_ids=2 ")),
            "{reports:?}"
        );
        up(&mut p, &[t(0, 1), t(1, 2)]);
        assert_eq!(p.capturer.fetches.len(), 2, "同一窗口至多触发一次补取");
    }

    #[test]
    fn second_open_replaces_cached_image() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1)], &[1]);
        p.on_result(1, 1, PX, ok("A"));
        p.end(1);
        p.take_reports();
        p.begin(2, true);
        up(&mut p, &[t(0, 1)]);
        let fx = p.on_content(2, names(&[1]));
        assert_eq!(drawn(&fx), vec![(0, Some("A".into()))], "旧图过渡");
        assert_eq!(
            p.capturer.captures.last(),
            Some(&(2, 1, PX)),
            "仍为本会话截新图"
        );
        let fx = p.on_result(2, 1, PX, ok("B"));
        assert_eq!(drawn(&fx), vec![(0, Some("B".into()))]);
        let reports = p.take_reports();
        assert!(
            reports
                .iter()
                .any(|r| r.contains("session=2 batch=0 targets=1 ready=1 fallback=0")),
            "{reports:?}"
        );
    }

    #[test]
    fn size_change_with_cache_hit_requests_once() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1)], &[1]);
        p.on_result(1, 1, PX, ok("A"));
        let big = Target {
            index: 0,
            wid: 1,
            px: (200, 120),
        };
        let fx = up(&mut p, &[big]);
        assert_eq!(
            drawn(&fx),
            vec![(0, Some("A".into()))],
            "旧尺寸的图过渡显示"
        );
        up(&mut p, &[big]);
        up(&mut p, &[big]);
        let at_big = p
            .capturer
            .captures
            .iter()
            .filter(|c| c.2 == (200, 120))
            .count();
        assert_eq!((at_big, asked(&p, 1)), (1, 2));
    }

    #[test]
    fn ok_after_denied_is_ignored() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1), t(1, 2)], &[1, 2]);
        let fx = p.on_result(1, 1, PX, Outcome::Denied);
        assert_eq!(fx.access, Some(false));
        let fx = p.on_result(1, 2, PX, ok("b"));
        assert!(fx.draw.is_empty());
        assert_eq!((fx.access, p.cache.used_bytes()), (None, 0));
    }

    #[test]
    fn denied_after_display_reverts_all() {
        let (mut p, _) = previews(1000);
        open(&mut p, 3, &[t(0, 1), t(1, 2), t(2, 3)], &[1, 2, 3]);
        p.on_result(3, 1, PX, ok("a"));
        p.on_result(3, 2, PX, ok("b"));
        let fx = p.on_result(3, 3, PX, Outcome::Denied);
        assert_eq!(drawn(&fx), vec![(0, None), (1, None)]);
        assert_eq!((fx.access, p.cache.used_bytes()), (Some(false), 0));
        let n = p.capturer.captures.len();
        let fx = up(&mut p, &[t(0, 1), t(1, 2), t(2, 3)]);
        assert_eq!(drawn(&fx), vec![(0, None), (1, None), (2, None)]);
        assert_eq!(p.capturer.captures.len(), n);
        let fx = p.on_result(3, 3, PX, Outcome::Denied);
        assert_eq!(fx.access, None, "只报一次");
    }

    #[test]
    fn content_denied_and_failed() {
        let (mut p, _) = previews(1000);
        p.begin(1, true);
        up(&mut p, &[t(0, 1)]);
        assert_eq!(p.on_content(1, names(&[1])).access, Some(true));
        p.end(1);
        let before = p.capturer.captures.len();
        p.begin(2, true);
        up(&mut p, &[t(0, 1)]);
        assert_eq!(p.on_content(2, Outcome::Denied).access, Some(false));
        up(&mut p, &[t(0, 1)]);
        p.end(2);
        p.begin(3, true);
        up(&mut p, &[t(0, 1)]);
        assert_eq!(p.on_content(3, Outcome::Failed).access, None);
        let fx = up(&mut p, &[t(0, 1)]);
        assert_eq!(drawn(&fx), vec![(0, None)]);
        assert_eq!(p.capturer.captures.len(), before, "撤权与普通失败都不截图");
    }

    #[test]
    fn redraw_does_not_duplicate_requests() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1), t(1, 2)], &[1, 2]);
        for _ in 0..3 {
            up(&mut p, &[t(0, 1), t(1, 2)]);
        }
        assert_eq!((asked(&p, 1), asked(&p, 2)), (1, 1));
    }

    #[test]
    fn evicted_item_recaptured_once() {
        let (mut p, _) = previews(20);
        let (a, b, c) = (img("A"), img("B"), img("C"));
        open(&mut p, 1, &[t(0, 1)], &[1, 2, 3]);
        p.on_result(1, 1, PX, Outcome::Ok((a.clone(), 10)));
        up(&mut p, &[t(1, 2)]);
        p.on_result(1, 2, PX, Outcome::Ok((b.clone(), 10)));
        up(&mut p, &[t(2, 3)]);
        p.on_result(1, 3, PX, Outcome::Ok((c.clone(), 10)));
        // 持有数 = 测试自己 1 + 缓存 + 可见图层。
        assert_eq!(
            (
                Rc::strong_count(&a),
                Rc::strong_count(&b),
                Rc::strong_count(&c)
            ),
            (1, 2, 3),
            "A 被淘汰且离屏，B 只在缓存，C 在缓存且可见"
        );
        up(&mut p, &[t(0, 1)]);
        assert_eq!(asked(&p, 1), 2, "A 已被淘汰，补截一次");
        let a2 = img("A2");
        p.on_result(1, 1, PX, Outcome::Ok((a2.clone(), 10)));
        up(&mut p, &[t(0, 1)]);
        assert_eq!(asked(&p, 1), 2, "静止重画不再请求");
        let fx = up(&mut p, &[t(2, 3)]);
        assert_eq!(
            drawn(&fx),
            vec![(2, Some("C".into()))],
            "C 仍在缓存，直接复用"
        );
        assert_eq!(asked(&p, 3), 1);
        // 返回值里的那份由测试持有，计数前释放。
        drop(fx);
        assert_eq!(
            (
                Rc::strong_count(&a2),
                Rc::strong_count(&b),
                Rc::strong_count(&c)
            ),
            (2, 1, 3),
            "写入 A2 时淘汰 B；离屏的 A2 只在缓存"
        );
    }

    #[test]
    fn batch_timeout_reports_once() {
        let (mut p, clock) = previews(1000);
        let t0 = clock.get();
        open(&mut p, 1, &[t(0, 1), t(1, 2), t(2, 3)], &[1, 2, 3]);
        p.on_result(1, 1, PX, ok("a"));
        clock.set(t0 + Duration::from_millis(999));
        p.poll(clock.get());
        assert!(p.take_reports().is_empty());
        clock.set(t0 + BATCH_DEADLINE);
        p.poll(clock.get());
        let reports = p.take_reports();
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert!(
            reports[0]
                .contains("batch=0 targets=3 ready=1 fallback=2 ready_ids=1 fallback_ids=2,3 "),
            "{reports:?}"
        );
        let fx = p.on_result(1, 2, PX, ok("b"));
        assert_eq!(
            drawn(&fx),
            vec![(1, Some("b".into()))],
            "截止后到达的结果仍可绘制"
        );
        assert!(p.take_reports().is_empty(), "不再报告第 0 批");
    }

    #[test]
    fn overlapping_batches_settle_separately() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1), t(1, 2)], &[1, 2, 3, 4]);
        p.on_result(1, 1, PX, ok("a"));
        let fx = up(&mut p, &[t(0, 1), t(1, 2), t(2, 3), t(3, 4)]);
        assert!(fx.batch, "新出现的 c、d 为第 1 批");
        p.on_result(1, 3, PX, ok("c"));
        p.on_result(1, 4, PX, ok("d"));
        let first = p.take_reports();
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(
            first[0].contains("batch=1 targets=2 ready=2 fallback=0"),
            "{first:?}"
        );
        p.on_result(1, 2, PX, ok("b"));
        let second = p.take_reports();
        assert_eq!(second.len(), 1, "{second:?}");
        assert!(
            second[0].contains("batch=0 targets=2 ready=2 fallback=0"),
            "{second:?}"
        );
    }

    #[test]
    fn capture_failure_counts_as_fallback() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 7)], &[7]);
        let fx = p.on_result(1, 7, PX, Outcome::Failed);
        assert_eq!(fx.access, None);
        let reports = p.take_reports();
        assert!(
            reports
                .iter()
                .any(|r| r.contains("targets=1 ready=0 fallback=1 ready_ids= fallback_ids=7 ")),
            "{reports:?}"
        );
    }

    #[test]
    fn minimized_in_flight_stays_icon() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1), t(1, 2)], &[1, 2]);
        // 窗口 1 已最小化：不再可截取，也不在可见目标里。
        p.update(&[t(0, 2)], &[(2, PX)].into_iter().collect());
        let fx = p.on_result(1, 1, PX, ok("w"));
        assert!(fx.draw.is_empty());
        assert_eq!(p.cache.used_bytes(), 0);
    }

    #[test]
    fn hide_then_reopen_drops_old() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1)], &[1]);
        p.end(1);
        p.begin(2, true);
        up(&mut p, &[t(0, 1)]);
        let fx = p.on_result(1, 1, PX, ok("old"));
        assert!(fx.draw.is_empty());
        let fx = p.on_result(1, 1, PX, Outcome::Denied);
        assert_eq!((fx.draw.len(), fx.access), (0, None));
        assert_eq!(p.on_content(1, Outcome::Denied).access, None);
        let fx = p.on_content(2, names(&[1]));
        assert_eq!(fx.access, Some(true), "会话 2 不受影响");
        assert_eq!(p.capturer.captures.last(), Some(&(2, 1, PX)));
    }

    #[test]
    fn cancel_before_content() {
        let (mut p, _) = previews(1000);
        p.begin(4, true);
        p.end(4);
        p.on_content(4, names(&[1]));
        assert_eq!(p.capturer.captures.len(), 0);
    }

    #[test]
    fn pixel_size_uses_target_scale() {
        assert_eq!(pixels(235.0, 147.0, 2.0), (470, 294));
        assert_eq!(pixels(235.0, 147.0, 1.0), (235, 147));
    }

    #[test]
    fn content_after_end_not_wanted() {
        let (mut p, _) = previews(1000);
        p.begin(1, true);
        p.end(1);
        p.begin(2, true);
        assert!(!p.wants_content(1), "已结束会话的名单不接受");
        assert!(p.wants_content(2));
        up(&mut p, &[t(0, 1)]);
        p.on_content(2, Outcome::Denied);
        assert!(!p.wants_content(2), "撤权后不再接受名单");
        p.end(2);
        assert!(!p.wants_content(2), "没有会话时不接受");
    }

    #[test]
    fn failed_target_keeps_icon_on_redraw() {
        let (mut p, _) = previews(1000);
        p.cache.put(
            1,
            Cached {
                image: img("old"),
                session: 1,
                px: PX,
            },
            10,
        );
        p.begin(2, true);
        up(&mut p, &[t(0, 1)]);
        let fx = p.on_content(2, names(&[1]));
        assert_eq!(drawn(&fx), vec![(0, Some("old".into()))], "旧图过渡");
        let fx = p.on_result(2, 1, PX, Outcome::Failed);
        assert_eq!(drawn(&fx), vec![(0, None)]);
        let fx = up(&mut p, &[t(0, 1)]);
        assert_eq!(drawn(&fx), vec![(0, None)], "普通重画不再挂回旧图");
        up(&mut p, &[]);
        let fx = up(&mut p, &[t(0, 1)]);
        assert_eq!(drawn(&fx), vec![(0, None)], "滚出再滚回仍为图标");
        assert_eq!(asked(&p, 1), 1);
    }

    #[test]
    fn offscreen_result_cached_and_reused() {
        let (mut p, _) = previews(1000);
        let all: HashMap<u32, Px> = [(1, PX), (2, PX)].into_iter().collect();
        p.begin(1, true);
        p.update(&[t(0, 1), t(1, 2)], &all);
        p.on_content(1, names(&[1, 2]));
        // 窗口 2 的截图在途时滚出可视区，仍在列表里、可截取。
        p.update(&[t(0, 1)], &all);
        let fx = p.on_result(1, 2, PX, ok("b"));
        assert!(fx.draw.is_empty(), "离屏不画");
        assert!(p.cache.used_bytes() > 0, "有效结果写入缓存");
        p.on_result(1, 1, PX, ok("a"));
        let reports = p.take_reports();
        assert!(
            reports
                .iter()
                .any(|r| r.contains("batch=0 targets=2 ready=2 fallback=0")),
            "离屏的有效回包计为就绪：{reports:?}"
        );
        let fx = p.update(&[t(0, 1), t(1, 2)], &all);
        assert_eq!(
            drawn(&fx),
            vec![(0, Some("a".into())), (1, Some("b".into()))]
        );
        assert_eq!(asked(&p, 2), 1, "滚回时复用，不重截");
    }

    #[test]
    fn stale_size_result_does_not_replace_cache() {
        const B: Px = (120, 60);
        let (mut p, _) = previews(1000);
        let at = |px| {
            [Target {
                index: 0,
                wid: 1,
                px,
            }]
        };
        let one: HashMap<u32, Px> = [(1, B)].into_iter().collect();
        open(&mut p, 1, &at(PX), &[1]);
        // 可见时预览尺寸变为 B（如 Q 提示出现），B 的截图先回、写缓存。
        up(&mut p, &at(B));
        p.on_result(1, 1, B, ok("b"));
        // 滚出可视区后，旧尺寸的回包才到。
        p.update(&[], &one);
        p.on_result(1, 1, PX, ok("a"));
        let fx = p.update(&at(B), &one);
        assert_eq!(
            drawn(&fx),
            vec![(0, Some("b".into()))],
            "滚回显示当前尺寸的图"
        );
        assert_eq!(asked(&p, 1), 2, "不因旧尺寸回包重截");
    }

    #[test]
    fn offscreen_resized_result_not_cached() {
        const B: Px = (120, 60);
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1)], &[1]);
        // 截图在途时滚出可视区，期间预览尺寸变为 B。
        p.update(&[], &[(1, B)].into_iter().collect());
        p.on_result(1, 1, PX, ok("a"));
        assert_eq!(p.cache.used_bytes(), 0, "旧尺寸不写缓存");
        let reports = p.take_reports();
        assert!(
            reports.iter().any(|r| r.contains("ready=0 fallback=1")),
            "旧尺寸计为回退：{reports:?}"
        );
    }

    #[test]
    fn late_result_after_deadline_not_counted() {
        let (mut p, clock) = previews(1000);
        let t0 = clock.get();
        open(&mut p, 1, &[t(0, 1)], &[1]);
        clock.set(t0 + BATCH_DEADLINE + Duration::from_millis(5));
        // 截止已过、收口定时器还没执行时结果到达。
        let fx = p.on_result(1, 1, PX, ok("a"));
        assert_eq!(
            drawn(&fx),
            vec![(0, Some("a".into()))],
            "晚到的结果仍可绘制"
        );
        let reports = p.take_reports();
        assert!(
            reports
                .iter()
                .any(|r| r.contains("batch=0 targets=1 ready=0 fallback=1")),
            "{reports:?}"
        );
    }

    #[test]
    fn end_settles_open_batches() {
        let (mut p, _) = previews(1000);
        open(&mut p, 1, &[t(0, 1), t(1, 2)], &[1, 2]);
        p.end(1);
        let reports = p.take_reports();
        assert!(
            reports
                .iter()
                .any(|r| r.contains("session=1 batch=0 targets=2 ready=0 fallback=2")),
            "首帧后立即关闭也收口：{reports:?}"
        );
    }
}
