//! macOS 窗口信息缓存与后台扫描。
//!
//! 快照只用一次 CGWindowList，标题、最小化、全屏、桌面归属取自本缓存；缓存由后台线程扫描 AX 刷新，结果交回主线程合并。
//! 超时只对设置它的元素生效（`AXUIElement.h`），所以每个元素在第一次读取前都设超时，取值为 min(0.1 秒, 本轮剩余预算)。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// 单个元素的消息超时上限。
pub(crate) const ELEMENT_TIMEOUT: Duration = Duration::from_millis(100);
/// 远程令牌编号上限（实测扫完 0x7fff 个约 446ms）。
const REMOTE_TOKEN_LIMIT: u32 = 0x7fff;

/// 读取一个 AX 元素得到的窗口属性。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct WinAttrs {
    /// AXRole 是否为 AXWindow。
    pub is_window: bool,
    pub wid: Option<u32>,
    pub subrole: Option<String>,
    pub title: String,
    pub minimized: bool,
    pub fullscreen: bool,
}

/// AX 读取失败（含超时）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AxError;

/// 扫描到的一个窗口：`remote` 表示只经远程令牌找到（不在公开 `AXWindows` 里，即在其他桌面）。
#[derive(Clone, Debug)]
pub(crate) struct Found<E> {
    pub wid: u32,
    pub attrs: WinAttrs,
    pub elem: E,
    pub remote: bool,
}

/// 一个进程的扫描结果。`attempted` 为本轮预算内开始了扫描；`app_ok` 为应用元素可读；`complete` 为没有因预算用完而中途停止。
#[derive(Clone, Debug)]
pub(crate) struct PidScan<E> {
    pub pid: i32,
    pub attempted: bool,
    pub app_ok: bool,
    pub complete: bool,
    /// 扫描开始时 CGWindowList 中该进程的窗口号。
    pub cg_ids: Vec<u32>,
    pub found: Vec<Found<E>>,
    /// 缓存里有元素、这次读取失败的窗口：视为已关闭（应用可能保留着已移出屏幕的窗口对象）。
    pub dead: Vec<u32>,
    /// 在当前桌面（某块屏幕正显示的桌面）却不在公开 AXWindows 里的窗口：不是可切换的窗口。
    pub absent: Vec<u32>,
}

/// 缓存中的一个窗口。
#[derive(Clone, Debug)]
pub(crate) struct WinInfo<E> {
    pub pid: i32,
    pub attrs: WinAttrs,
    /// 是否在当前桌面；None 表示未知（Space 变化后、或该进程未扫描成功）。
    pub on_current_desktop: Option<bool>,
    pub elem: E,
}

/// 一个进程最近一次成功扫描的记录。
#[derive(Clone, Debug, Default, PartialEq)]
struct ScanRecord {
    cg_ids: HashSet<u32>,
    complete: bool,
    dead: HashSet<u32>,
    absent: HashSet<u32>,
}

/// 某进程在缓存中的可见状态（见 `WinInfoCache::state_of`）。
type PidState = (
    Vec<(u32, WinAttrs, Option<bool>)>,
    Option<ScanRecord>,
    Vec<u32>,
);

/// 窗口信息缓存，只在主线程使用。`epoch` 在每次 Space 变化时加一，旧 epoch 的扫描结果到达时整批丢弃。
#[derive(Debug)]
pub(crate) struct WinInfoCache<E> {
    epoch: u64,
    entries: HashMap<u32, WinInfo<E>>,
    scans: HashMap<i32, ScanRecord>,
    /// 每个进程在途的后台扫描：(任务号, 发出时的 epoch)。任务号唯一，作废后再发出的新扫描不会被旧结果顶替。
    inflight: HashMap<i32, (u64, u64)>,
    next_job: u64,
    /// 本程序确认关掉的窗口（按进程）。与扫描记录分开保存：查询失败时扫描记录作废，关闭证据仍在。
    closed: HashMap<i32, HashSet<u32>>,
}

impl<E> Default for WinInfoCache<E> {
    fn default() -> Self {
        WinInfoCache {
            epoch: 0,
            entries: HashMap::new(),
            scans: HashMap::new(),
            inflight: HashMap::new(),
            next_job: 0,
            closed: HashMap::new(),
        }
    }
}

impl<E> WinInfoCache<E> {
    /// 为 `pid` 发起后台刷新：返回本次任务号；同一 pid 在当前 epoch 已有在途任务时返回 None（旧 epoch 的不算）。
    pub fn begin_refresh(&mut self, pid: i32) -> Option<u64> {
        if self
            .inflight
            .get(&pid)
            .is_some_and(|(_, epoch)| *epoch == self.epoch)
        {
            return None;
        }
        let job = self.next_job;
        self.next_job += 1;
        self.inflight.insert(pid, (job, self.epoch));
        Some(job)
    }

    /// 合并任务号为 `job` 的后台扫描结果：它必须仍是该进程当前在途的任务（被 `forget_pid`、`mark_closed` 作废后
    /// 不再算数，之后发出的新任务也不会被它顶替），且发出时的 epoch 未过期。返回缓存（窗口信息、桌面归属与排除状态）是否有变化。
    pub fn merge(&mut self, job: u64, scan: PidScan<E>) -> bool {
        match self.inflight.get(&scan.pid) {
            Some(&(j, epoch)) if j == job => {
                self.inflight.remove(&scan.pid);
                self.apply(epoch, scan)
            }
            _ => false,
        }
    }

    /// 合并主线程上阻塞扫描的结果（按当前 epoch，扫描期间不会有进程退出插入）。返回缓存是否有变化。
    /// 同时作废该进程在途的后台任务：它采集得更早，迟到时不能覆盖这次补扫。
    pub fn merge_blocking(&mut self, scan: PidScan<E>) -> bool {
        self.inflight.remove(&scan.pid);
        self.apply(self.epoch, scan)
    }

    /// 某进程在缓存中的可见状态：窗口属性与桌面归属（按窗口号排序）、决定排除的扫描记录与确认关闭的窗口。
    fn state_of(&self, pid: i32) -> PidState {
        let mut entries: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, e)| e.pid == pid)
            .map(|(k, e)| (*k, e.attrs.clone(), e.on_current_desktop))
            .collect();
        entries.sort_by_key(|(k, ..)| *k);
        let mut closed: Vec<u32> = self
            .closed
            .get(&pid)
            .map(|c| c.iter().copied().collect())
            .unwrap_or_default();
        closed.sort_unstable();
        (entries, self.scans.get(&pid).cloned(), closed)
    }

    /// 合并扫描结果；返回合并前后该进程的可见状态是否不同。
    fn apply(&mut self, epoch: u64, scan: PidScan<E>) -> bool {
        if epoch != self.epoch || !scan.attempted {
            return false;
        }
        let pid = scan.pid;
        let before = self.state_of(pid);
        if !scan.app_ok {
            // 应用元素读不到（例如无响应）：保留已知标题等信息，桌面归属改为未知，不再据旧扫描排除窗口。
            self.scans.remove(&pid);
            for e in self.entries.values_mut().filter(|e| e.pid == pid) {
                e.on_current_desktop = None;
            }
            return self.state_of(pid) != before;
        }
        let prev_dead: HashSet<u32> = self
            .scans
            .get(&pid)
            .map(|r| r.dead.clone())
            .unwrap_or_default();
        let closed = self.closed.entry(pid).or_default();
        // 确认关闭的窗口只在重新出现在当前桌面的 AXWindows 里时才算回来：经缓存元素或远程令牌读到的，
        // 可能是应用留着的已关闭窗口对象。
        closed.retain(|k| !scan.found.iter().any(|f| f.wid == *k && !f.remote));
        let fresh: HashMap<u32, WinInfo<E>> = scan
            .found
            .into_iter()
            .filter(|f| !closed.contains(&f.wid))
            .map(|f| {
                (
                    f.wid,
                    WinInfo {
                        pid,
                        attrs: f.attrs,
                        on_current_desktop: Some(!f.remote),
                        elem: f.elem,
                    },
                )
            })
            .collect();
        let mut old: HashMap<u32, WinInfo<E>> =
            self.entries.extract_if(|_, e| e.pid == pid).collect();
        if !scan.complete {
            // 预算用完时本轮没访问到的窗口不当作已消失：保留旧信息（明确读不到的 dead 照常移除）。
            old.retain(|k, _| {
                !fresh.contains_key(k) && !scan.dead.contains(k) && !scan.absent.contains(k)
            });
            self.entries.extend(old);
        }
        let mut dead: HashSet<u32> = scan.dead.into_iter().collect();
        // 读取失败记为 dead 的窗口：仍在 CG 列表里、这次又没找到时继续排除（本轮没扫完时也是），再读到就恢复。
        dead.extend(
            prev_dead
                .iter()
                .filter(|k| scan.cg_ids.contains(k) && !fresh.contains_key(k)),
        );
        self.entries.extend(fresh);
        self.scans.insert(
            pid,
            ScanRecord {
                cg_ids: scan.cg_ids.into_iter().collect(),
                complete: scan.complete,
                dead,
                absent: scan.absent.into_iter().collect(),
            },
        );
        self.state_of(pid) != before
    }

    /// Space 变化：epoch 加一，全部窗口的桌面归属置为未知。
    pub fn space_changed(&mut self) {
        self.epoch += 1;
        for e in self.entries.values_mut() {
            e.on_current_desktop = None;
        }
    }

    /// 本程序关掉了窗口 `wid`（按关闭按钮后它已不在应用的 AXWindows 里）：移除条目并记为已关闭，
    /// 直到它从 CGWindowList 消失、重新出现在当前桌面，或进程退出。
    pub fn mark_closed(&mut self, pid: i32, wid: u32) {
        self.entries.remove(&wid);
        self.closed.entry(pid).or_default().insert(wid);
        // 关闭之前发出的扫描可能还看到它在 AXWindows 里：作废这些在途结果。
        self.inflight.remove(&pid);
    }

    /// 应用退出：删除该进程的全部记录，并作废它的在途扫描。
    pub fn forget_pid(&mut self, pid: i32) {
        self.entries.retain(|_, e| e.pid != pid);
        self.scans.remove(&pid);
        self.closed.remove(&pid);
        // 作废在途扫描：退出前发出的扫描结果迟到时丢弃。
        self.inflight.remove(&pid);
    }

    /// 删除 CGWindowList 中已不存在的窗口。
    pub fn prune(&mut self, alive: &HashSet<u32>) {
        self.entries.retain(|k, _| alive.contains(k));
        for c in self.closed.values_mut() {
            c.retain(|k| alive.contains(k));
        }
    }

    /// 按窗口号取缓存。
    pub fn get(&self, wid: u32) -> Option<&WinInfo<E>> {
        self.entries.get(&wid)
    }

    /// 该进程已缓存的窗口元素（窗口号与元素），供下一次扫描直接读取。
    pub fn known_elements(&self, pid: i32) -> Vec<(u32, E)>
    where
        E: Clone,
    {
        self.entries
            .iter()
            .filter(|(_, e)| e.pid == pid)
            .map(|(k, e)| (*k, e.elem.clone()))
            .collect()
    }

    /// 窗口是否应排除：本程序确认关掉了它；或没有缓存条目，且该进程最近一次扫描读不到它（dead）、
    /// 它在当前桌面却不在 AXWindows 里（absent），或扫描完整、扫描时窗口已存在却没有对应的 AX 窗口（不是用户窗口）。
    pub fn excluded(&self, wid: u32, pid: i32) -> bool {
        self.closed.get(&pid).is_some_and(|c| c.contains(&wid))
            || (!self.entries.contains_key(&wid)
                && self.scans.get(&pid).is_some_and(|s| {
                    s.dead.contains(&wid)
                        || s.absent.contains(&wid)
                        || (s.complete && s.cg_ids.contains(&wid))
                }))
    }
}

/// AX 读取的来源。真实实现调用 AX；单元测试用替身记录调用顺序并模拟停住的元素，以检验超时与预算规则。
pub(crate) trait AxSource {
    type Elem: Clone;
    /// 应用元素。
    fn app(&self, pid: i32) -> Self::Elem;
    /// 用远程令牌创建单个候选元素，不读取任何属性；返回 None 表示该令牌无元素。
    fn remote_element(&self, pid: i32, token: u32) -> Option<Self::Elem>;
    /// 设置该元素的消息超时（秒）。
    fn set_timeout(&self, e: &Self::Elem, secs: f32);
    /// 应用元素的公开 `AXWindows`。
    fn windows(&self, app: &Self::Elem) -> Result<Vec<Self::Elem>, AxError>;
    /// 读取窗口属性；每个属性读取前按到 `deadline` 的剩余时间重设该元素的超时，时间用完时返回错误。
    fn read(&self, e: &Self::Elem, deadline: Instant) -> Result<WinAttrs, AxError>;
}

/// 在进程 `pid` 的公开 `AXWindows` 里找窗口号在 `wids` 中的元素：只读一次公开列表，不做远程令牌扫描（其他桌面的
/// 窗口本来读不了标签）；不在列表里或过了 `deadline` 的不返回。
pub(crate) fn find_public<S: AxSource>(
    src: &S,
    pid: i32,
    wids: &[u32],
    deadline: Instant,
) -> Vec<(u32, S::Elem)> {
    let wanted: HashSet<u32> = wids.iter().copied().collect();
    scan_pid(src, pid, wids, &wanted, &[], deadline)
        .found
        .into_iter()
        .filter(|f| wanted.contains(&f.wid))
        .map(|f| (f.wid, f.elem))
        .collect()
}

/// 扫描一个进程：先读公开 `AXWindows`。`cg_ids` 中没找到的窗口里，属于 `local_ids`（在某块屏幕正显示的桌面上）的
/// 记为 absent，不再查找；其余的先直接读缓存里已有的元素（`known`），仍没找到的再逐个令牌扫描远程元素。
/// 不在公开 `AXWindows` 里找到的窗口记为在其他桌面。
///
/// 每次读取前对该元素设超时 min(0.1 秒, 到 `deadline` 的剩余时间)；过了 `deadline` 不再创建或读取新元素。
pub(crate) fn scan_pid<S: AxSource>(
    src: &S,
    pid: i32,
    cg_ids: &[u32],
    local_ids: &HashSet<u32>,
    known: &[(u32, S::Elem)],
    deadline: Instant,
) -> PidScan<S::Elem> {
    let mut scan = PidScan {
        pid,
        attempted: false,
        app_ok: false,
        complete: false,
        cg_ids: cg_ids.to_vec(),
        found: Vec::new(),
        dead: Vec::new(),
        absent: Vec::new(),
    };
    let budget = || {
        let left = deadline.saturating_duration_since(Instant::now());
        (left >= Duration::from_millis(1)).then(|| left.min(ELEMENT_TIMEOUT).as_secs_f32())
    };
    let Some(t) = budget() else { return scan };
    scan.attempted = true;
    let app = src.app(pid);
    src.set_timeout(&app, t);
    let Ok(windows) = src.windows(&app) else {
        return scan;
    };
    scan.app_ok = true;
    for w in windows {
        let Some(t) = budget() else { return scan };
        src.set_timeout(&w, t);
        if let Ok(attrs) = src.read(&w, deadline)
            && attrs.is_window
            && let Some(wid) = attrs.wid
        {
            scan.found.push(Found {
                wid,
                attrs,
                elem: w,
                remote: false,
            });
        }
    }
    let mut missing: HashSet<u32> = cg_ids
        .iter()
        .copied()
        .filter(|id| !scan.found.iter().any(|f| f.wid == *id))
        .collect();
    // 在当前桌面却不在公开 AXWindows 里的不是可切换的窗口：应用留着的已关闭窗口对象、隐藏的弹出窗口等。
    // 实测：最小化的窗口、隐藏的应用的窗口、激活的标签页都在 AXWindows 里；它们的元素或远程令牌仍可读，
    // 不能再当作“其他桌面的窗口”去找。
    scan.absent = missing
        .iter()
        .copied()
        .filter(|id| local_ids.contains(id))
        .collect();
    scan.absent.sort_unstable();
    missing.retain(|id| !local_ids.contains(id));
    for (wid, e) in known {
        if !missing.contains(wid) {
            continue;
        }
        let Some(t) = budget() else { return scan };
        src.set_timeout(e, t);
        missing.remove(wid);
        match src.read(e, deadline) {
            Ok(attrs) if attrs.is_window && attrs.wid == Some(*wid) => scan.found.push(Found {
                wid: *wid,
                attrs,
                elem: e.clone(),
                remote: true,
            }),
            _ => scan.dead.push(*wid),
        }
    }
    for token in 0..REMOTE_TOKEN_LIMIT {
        if missing.is_empty() {
            break;
        }
        let Some(t) = budget() else { return scan };
        let Some(e) = src.remote_element(pid, token) else {
            continue;
        };
        src.set_timeout(&e, t);
        if let Ok(attrs) = src.read(&e, deadline)
            && attrs.is_window
            && let Some(wid) = attrs.wid
            && missing.remove(&wid)
        {
            scan.found.push(Found {
                wid,
                attrs,
                elem: e,
                remote: true,
            });
        }
    }
    scan.complete = true;
    scan
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// 替身元素：0 为应用元素，1..=99 为公开窗口，100 起为远程令牌元素（编号 = 100 + 令牌）。
    type Elem = u32;

    #[derive(Default)]
    struct Fake {
        /// 公开 AXWindows 中的元素及其窗口号。
        public: Vec<(Elem, u32)>,
        /// 远程令牌 → 窗口号。
        remote: HashMap<u32, u32>,
        /// 读取时停住的元素：会耗尽为它设置的超时。
        stuck: Vec<Elem>,
        app_fails: bool,
        /// 调用记录：("timeout", 元素, 秒) / ("read", 元素, 0) / ("remote", 令牌, 0)。
        log: RefCell<Vec<(&'static str, Elem, f32)>>,
        timeouts: RefCell<HashMap<Elem, f32>>,
    }

    impl Fake {
        fn wait_if_stuck(&self, e: &Elem) -> bool {
            if self.stuck.contains(e) {
                let secs = self.timeouts.borrow().get(e).copied().unwrap_or(6.0);
                std::thread::sleep(Duration::from_secs_f32(secs));
                return true;
            }
            false
        }
    }

    impl AxSource for Fake {
        type Elem = Elem;
        fn app(&self, _pid: i32) -> Elem {
            0
        }
        fn remote_element(&self, _pid: i32, token: u32) -> Option<Elem> {
            self.log.borrow_mut().push(("remote", token, 0.0));
            self.remote.contains_key(&token).then_some(100 + token)
        }
        fn set_timeout(&self, e: &Elem, secs: f32) {
            self.log.borrow_mut().push(("timeout", *e, secs));
            self.timeouts.borrow_mut().insert(*e, secs);
        }
        fn windows(&self, app: &Elem) -> Result<Vec<Elem>, AxError> {
            self.log.borrow_mut().push(("read", *app, 0.0));
            if self.app_fails || self.wait_if_stuck(app) {
                return Err(AxError);
            }
            Ok(self.public.iter().map(|(e, _)| *e).collect())
        }
        fn read(&self, e: &Elem, _deadline: Instant) -> Result<WinAttrs, AxError> {
            self.log.borrow_mut().push(("read", *e, 0.0));
            if self.wait_if_stuck(e) {
                return Err(AxError);
            }
            let wid = self
                .public
                .iter()
                .find(|(x, _)| x == e)
                .map(|(_, w)| *w)
                .or_else(|| {
                    e.checked_sub(100)
                        .and_then(|t| self.remote.get(&t).copied())
                })
                .ok_or(AxError)?;
            Ok(WinAttrs {
                is_window: true,
                wid: Some(wid),
                title: format!("w{wid}"),
                ..Default::default()
            })
        }
    }

    /// 检查每次读取之前都对同一元素设过超时，且超时不超过 0.1 秒。
    fn assert_timeout_before_reads(fake: &Fake) {
        let log = fake.log.borrow();
        for (i, (kind, e, _)) in log.iter().enumerate() {
            if *kind != "read" {
                continue;
            }
            let set = log[..i]
                .iter()
                .rev()
                .find(|(k, x, _)| *k == "timeout" && x == e);
            assert!(
                set.is_some_and(|(_, _, s)| *s > 0.0 && *s <= 0.1 + f32::EPSILON),
                "读取 {e} 之前没有设超时：{log:?}"
            );
        }
    }

    #[test]
    fn find_public_only_searches_public_windows() {
        let fake = Fake {
            public: vec![(1, 11), (2, 12)],
            remote: HashMap::from([(5, 13)]),
            ..Default::default()
        };
        let deadline = Instant::now() + Duration::from_secs(1);
        // 13 只能经远程令牌找到，不在公开列表里；一次调用只读一次应用的公开窗口列表。
        assert_eq!(
            find_public(&fake, 7, &[11, 12, 13], deadline),
            vec![(11, 1), (12, 2)]
        );
        assert_eq!(
            fake.log
                .borrow()
                .iter()
                .filter(|(k, e, _)| *k == "read" && *e == 0)
                .count(),
            1
        );
        assert!(
            fake.log.borrow().iter().all(|(k, _, _)| *k != "remote"),
            "不应做远程令牌扫描：{:?}",
            fake.log.borrow()
        );
        assert_timeout_before_reads(&fake);
    }

    #[test]
    fn scan_sets_timeout_before_every_read() {
        let fake = Fake {
            public: vec![(1, 11), (2, 12)],
            remote: HashMap::from([(5, 13)]),
            ..Default::default()
        };
        let scan = scan_pid(
            &fake,
            7,
            &[11, 12, 13],
            &HashSet::new(),
            &[],
            Instant::now() + Duration::from_millis(300),
        );
        assert!(scan.app_ok && scan.complete);
        let mut got: Vec<(u32, bool)> = scan.found.iter().map(|f| (f.wid, f.remote)).collect();
        got.sort();
        assert_eq!(got, vec![(11, false), (12, false), (13, true)]);
        assert_timeout_before_reads(&fake);
        // 找全之后不再扫描后面的令牌。
        assert!(
            !fake
                .log
                .borrow()
                .iter()
                .any(|(k, t, _)| *k == "remote" && *t > 5)
        );
        // 窗口都在公开列表里时不扫描远程令牌。
        let fake = Fake {
            public: vec![(1, 11)],
            ..Default::default()
        };
        scan_pid(
            &fake,
            7,
            &[11],
            &HashSet::new(),
            &[],
            Instant::now() + Duration::from_millis(300),
        );
        assert!(!fake.log.borrow().iter().any(|(k, _, _)| *k == "remote"));
    }

    /// 停住的元素只耗尽自己的 0.1 秒超时，预算还有剩余时继续读后面的元素。
    /// 预算留足 1 秒：替身用真实 sleep 模拟停住，CI 虚拟机上 sleep 可能多睡几十毫秒，余量太小时第 3 个元素会因预算用完被跳过。
    /// 超时按剩余预算收紧由 `first_remote_candidate_stuck_stops_scan` 覆盖（各元素共用同一预算计算）。
    #[test]
    fn stuck_element_does_not_block_later_ones() {
        let fake = Fake {
            public: vec![(1, 11), (2, 12), (3, 13)],
            stuck: vec![2],
            ..Default::default()
        };
        let deadline = Instant::now() + Duration::from_secs(1);
        let scan = scan_pid(&fake, 7, &[11, 12, 13, 99], &HashSet::new(), &[], deadline);
        // 元素 2 没有拖到整体截止时间（未设超时的替身会停 6 秒）。
        assert!(Instant::now() < deadline);
        assert_eq!(
            scan.found.iter().map(|f| f.wid).collect::<Vec<_>>(),
            vec![11, 13]
        );
        assert_timeout_before_reads(&fake);
    }

    #[test]
    fn first_remote_candidate_stuck_stops_scan() {
        let fake = Fake {
            public: vec![(1, 11)],
            remote: HashMap::from([(0, 12), (1, 13)]),
            stuck: vec![100],
            ..Default::default()
        };
        let deadline = Instant::now() + Duration::from_millis(80);
        let scan = scan_pid(&fake, 7, &[11, 12, 13], &HashSet::new(), &[], deadline);
        // 没有停到替身默认的 6 秒；余量留足，容忍 CI 虚拟机上 sleep 多睡的时间。
        assert!(Instant::now() < deadline + Duration::from_secs(1));
        assert!(!scan.complete);
        assert_timeout_before_reads(&fake);
        let log = fake.log.borrow();
        let stuck_timeout = log
            .iter()
            .find(|(k, e, _)| *k == "timeout" && *e == 100)
            .map(|(_, _, s)| *s);
        assert!(
            stuck_timeout.is_some_and(|s| s <= 0.08 + f32::EPSILON),
            "{stuck_timeout:?}"
        );
        // 停住之后预算已用完，不再取后续令牌。
        assert!(
            !log.iter().any(|(k, t, _)| *k == "remote" && *t >= 1),
            "{log:?}"
        );
    }

    #[test]
    fn known_element_used_before_remote_scan() {
        // 窗口 12 已不在公开列表（换了桌面），缓存里有它的元素 10099：直接读该元素，不扫描远程令牌。
        let fake = Fake {
            public: vec![(1, 11)],
            remote: HashMap::from([(9999, 12)]),
            ..Default::default()
        };
        let scan = scan_pid(
            &fake,
            7,
            &[11, 12],
            &HashSet::new(),
            &[(12, 100 + 9999)],
            Instant::now() + Duration::from_millis(300),
        );
        let got: Vec<(u32, bool)> = scan.found.iter().map(|f| (f.wid, f.remote)).collect();
        assert_eq!(got, vec![(11, false), (12, true)]);
        assert!(!fake.log.borrow().iter().any(|(k, _, _)| *k == "remote"));
        assert_timeout_before_reads(&fake);
    }

    #[test]
    fn known_element_unreadable_is_dead_and_excluded() {
        // 窗口 12 已关闭：公开列表没有它，缓存元素也读不到 → 记为已关闭、不扫描远程令牌，快照排除它。
        let fake = Fake {
            public: vec![(1, 11)],
            ..Default::default()
        };
        let scan = scan_pid(
            &fake,
            7,
            &[11, 12],
            &HashSet::new(),
            &[(12, 4242)],
            Instant::now() + Duration::from_millis(300),
        );
        assert_eq!(scan.dead, vec![12]);
        assert!(!fake.log.borrow().iter().any(|(k, _, _)| *k == "remote"));
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan);
        assert!(c.excluded(12, 7));
        assert!(!c.excluded(11, 7));
    }

    #[test]
    fn app_timeout_skips_pid() {
        let fake = Fake {
            public: vec![(1, 11)],
            app_fails: true,
            ..Default::default()
        };
        let scan = scan_pid(
            &fake,
            7,
            &[11],
            &HashSet::new(),
            &[],
            Instant::now() + Duration::from_millis(300),
        );
        assert!(!scan.app_ok && scan.found.is_empty());
        assert!(
            !fake
                .log
                .borrow()
                .iter()
                .any(|(k, e, _)| *k == "read" && *e != 0)
        );
    }

    fn scan(pid: i32, found: &[(u32, bool)], cg: &[u32]) -> PidScan<u32> {
        PidScan {
            pid,
            attempted: true,
            app_ok: true,
            complete: true,
            cg_ids: cg.to_vec(),
            found: found
                .iter()
                .map(|(wid, remote)| Found {
                    wid: *wid,
                    attrs: WinAttrs {
                        is_window: true,
                        wid: Some(*wid),
                        ..Default::default()
                    },
                    elem: *wid,
                    remote: *remote,
                })
                .collect(),
            dead: Vec::new(),
            absent: Vec::new(),
        }
    }

    #[test]
    fn stale_refresh_discarded_after_space_change() {
        let mut c = WinInfoCache::<u32>::default();
        let e0 = c.begin_refresh(7).unwrap();
        assert_eq!(c.begin_refresh(7), None);
        c.space_changed();
        let e1 = c.begin_refresh(7).expect("旧 epoch 的在途任务不阻挡新请求");
        assert!(!c.merge(e0, scan(7, &[(11, false)], &[11])));
        assert!(c.get(11).is_none());
        assert!(c.merge(e1, scan(7, &[(11, false), (12, true)], &[11, 12])));
        assert_eq!(c.get(11).unwrap().on_current_desktop, Some(true));
        assert_eq!(c.get(12).unwrap().on_current_desktop, Some(false));
        // Space 再次变化：归属全部变为未知。
        c.space_changed();
        assert_eq!(c.get(11).unwrap().on_current_desktop, None);
        // 同一结果再合并一次没有变化。
        let e2 = c.begin_refresh(7).unwrap();
        assert!(c.merge(e2, scan(7, &[(11, false), (12, true)], &[11, 12])));
        let e3 = c.begin_refresh(7).unwrap();
        assert!(!c.merge(e3, scan(7, &[(11, false), (12, true)], &[11, 12])));
    }

    #[test]
    fn excluded_only_after_complete_scan() {
        let mut c = WinInfoCache::<u32>::default();
        // 扫描完整：窗口 13 在扫描时就存在却没找到 AX 元素 → 排除；之后新出现的 14 不排除。
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(11, false)], &[11, 13]));
        assert!(c.excluded(13, 7));
        assert!(!c.excluded(14, 7));
        assert!(!c.excluded(11, 7));
        // 应用读不到：不再排除，归属改为未知。
        let e = c.begin_refresh(7).unwrap();
        let mut failed = scan(7, &[], &[11, 13]);
        failed.app_ok = false;
        c.merge(e, failed);
        assert!(!c.excluded(13, 7));
        assert_eq!(c.get(11).unwrap().on_current_desktop, None);
        c.forget_pid(7);
        assert!(c.get(11).is_none());
    }

    #[test]
    fn partial_scan_keeps_unvisited_entries() {
        // 预算用完、扫描不完整时，本轮没访问到的窗口保留旧信息，不当作已消失。
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(11, false), (12, true)], &[11, 12]));
        let e = c.begin_refresh(7).unwrap();
        let mut partial = scan(7, &[(11, false)], &[11, 12]);
        partial.complete = false;
        c.merge(e, partial);
        assert_eq!(c.get(12).unwrap().on_current_desktop, Some(false));
        // 扫描完整时，没找到的窗口照常移除。
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(11, false)], &[11]));
        assert!(c.get(12).is_none());
    }

    #[test]
    fn forget_pid_discards_late_scan() {
        // 扫描进行中进程退出：迟到的结果不再写回缓存，也不留下排除记录（进程号复用时会误排除新进程的窗口）。
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(42).unwrap();
        c.forget_pid(42);
        assert!(!c.merge(e, scan(42, &[(3, false)], &[3, 4])));
        assert!(c.get(3).is_none());
        assert!(!c.excluded(4, 42));
    }

    #[test]
    fn changed_reflects_merged_state() {
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(11, false), (12, true)], &[11, 12]));
        let partial = || {
            let mut p = scan(7, &[(11, false)], &[11, 12]);
            p.complete = false;
            p
        };
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, partial());
        let e = c.begin_refresh(7).unwrap();
        assert!(!c.merge(e, partial()), "同样的部分结果再合并一次没有变化");
        // 只有排除状态改变（13 由候选变为已排除）也算变化。
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(11, false), (12, true)], &[11, 12]));
        let e = c.begin_refresh(7).unwrap();
        assert!(c.merge(e, scan(7, &[(11, false), (12, true)], &[11, 12, 13])));
    }

    #[test]
    fn incomplete_scan_keeps_confirmed_dead() {
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, false)], &[1, 2]));
        // 窗口 2 被关闭：已缓存的元素读取失败，记为 dead。CGWindowList 仍列着它。
        let e = c.begin_refresh(7).unwrap();
        let mut s = scan(7, &[(1, false)], &[1, 2]);
        s.dead = vec![2];
        c.merge(e, s);
        assert!(c.excluded(2, 7));
        // 下一轮预算用完：没有 2 的元素可读，也没有新证据，不能让它重新出现。
        let e = c.begin_refresh(7).unwrap();
        let mut s = scan(7, &[(1, false)], &[1, 2]);
        s.complete = false;
        c.merge(e, s);
        assert!(c.excluded(2, 7), "已确认关闭的窗口在不完整扫描后重新出现");
        // 正对照：重新找到有效的 2 时不再排除。
        let e = c.begin_refresh(7).unwrap();
        let mut s = scan(7, &[(1, false), (2, false)], &[1, 2]);
        s.complete = false;
        c.merge(e, s);
        assert!(!c.excluded(2, 7));
    }

    #[test]
    fn closed_window_not_revived_by_stale_element() {
        // W 关掉窗口 2 后记为已关闭；应用留着关闭的窗口对象时，缓存元素或远程令牌仍可能读到它，不能因此重新列出。
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, false)], &[1, 2]));
        c.mark_closed(7, 2);
        assert!(c.get(2).is_none());
        assert!(c.excluded(2, 7));
        // 关闭前发出、关闭后才回来的扫描：经缓存元素读到 2（不在 AXWindows 里，remote=true）。
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, true)], &[1, 2]));
        assert!(c.excluded(2, 7), "已关闭的窗口经旧元素重新出现");
        // 完整扫描同样如此。
        let e = c.begin_refresh(7).unwrap();
        let mut s = scan(7, &[(1, false), (2, true)], &[1, 2]);
        s.complete = true;
        c.merge(e, s);
        assert!(c.excluded(2, 7));
        // 正对照：它重新出现在当前桌面的 AXWindows 里（remote=false）时恢复。
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, false)], &[1, 2]));
        assert!(!c.excluded(2, 7));
    }

    #[test]
    fn read_failure_revived_by_later_remote_read() {
        // 其他桌面上一直存活的窗口：某一轮读取失败记为 dead，之后再读到有效的远程元素就恢复。
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, true)], &[1, 2]));
        let e = c.begin_refresh(7).unwrap();
        let mut s = scan(7, &[(1, false)], &[1, 2]);
        s.dead = vec![2];
        c.merge(e, s);
        assert!(c.excluded(2, 7));
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, true)], &[1, 2]));
        assert!(!c.excluded(2, 7), "暂时读不到的窗口没能恢复");
    }

    #[test]
    fn closed_survives_late_scan_and_app_failure() {
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, false)], &[1, 2]));
        // 关闭前发出的扫描（当时 2 还在 AXWindows 里），在确认关闭之后才回来：不能撤销关闭。
        let early = c.begin_refresh(7).unwrap();
        c.mark_closed(7, 2);
        c.merge(early, scan(7, &[(1, false), (2, false)], &[1, 2]));
        assert!(c.excluded(2, 7), "关闭前的扫描撤销了关闭");
        // 应用查询失败：桌面归属变为未知，但关闭证据保留。
        let e = c.begin_refresh(7).unwrap();
        let mut s = scan(7, &[], &[1, 2]);
        s.app_ok = false;
        c.merge(e, s);
        assert!(c.excluded(2, 7), "查询失败丢掉了关闭证据");
        // 正对照：关闭之后发出的扫描在当前桌面的 AXWindows 里又看到它（应用重新显示了这个窗口）。
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, false)], &[1, 2]));
        assert!(!c.excluded(2, 7));
    }

    #[test]
    fn late_scan_not_accepted_after_new_scan_started() {
        // 关闭前发出的扫描还没回来，关闭后又为同一进程发出了新扫描（例如关闭后立即取快照）：
        // 旧结果迟到时不能顶替新扫描被接受。
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, false)], &[1, 2]));
        let early = c.begin_refresh(7).unwrap();
        c.mark_closed(7, 2);
        let fresh = c.begin_refresh(7).unwrap();
        c.merge(early, scan(7, &[(1, false), (2, false)], &[1, 2]));
        assert!(c.excluded(2, 7), "关闭前的扫描顶替新扫描撤销了关闭");
        // 新扫描照常合并：它独有的窗口 3 写入缓存。
        assert!(c.merge(fresh, scan(7, &[(1, false), (3, false)], &[1, 2, 3])));
        assert!(c.get(3).is_some());
        assert!(c.excluded(2, 7));
    }

    #[test]
    fn blocking_scan_not_overwritten_by_older_background() {
        // 后台扫描先发出（只认出 1），主线程随后阻塞补扫读到 1、2；后台结果迟到时不能删掉 2。
        let mut c = WinInfoCache::<u32>::default();
        let early = c.begin_refresh(7).unwrap();
        c.merge_blocking(scan(7, &[(1, false), (2, false)], &[1, 2]));
        assert!(c.get(2).is_some());
        assert!(!c.merge(early, scan(7, &[(1, false)], &[1, 2])));
        assert!(c.get(2).is_some() && !c.excluded(2, 7));
        // 补扫之后新发出的后台任务照常合并。
        let next = c.begin_refresh(7).unwrap();
        assert!(c.merge(
            next,
            scan(7, &[(1, false), (2, false), (3, false)], &[1, 2, 3])
        ));
        assert!(c.get(3).is_some());
    }

    #[test]
    fn current_space_window_missing_from_ax_is_absent() {
        // 13 在当前桌面却不在公开 AXWindows 里（应用留着已关闭的窗口对象、隐藏的弹出窗口等）：记为 absent，
        // 不读它的缓存元素、不为它扫描远程令牌；14 在其他桌面，照常经远程令牌找到。
        let fake = Fake {
            public: vec![(1, 11)],
            remote: HashMap::from([(0, 13), (1, 14)]),
            ..Default::default()
        };
        let scan = scan_pid(
            &fake,
            7,
            &[11, 13, 14],
            &HashSet::from([11, 13]),
            &[(13, 500)],
            Instant::now() + Duration::from_millis(300),
        );
        assert_eq!(scan.absent, vec![13]);
        let mut got: Vec<(u32, bool)> = scan.found.iter().map(|f| (f.wid, f.remote)).collect();
        got.sort();
        assert_eq!(got, vec![(11, false), (14, true)]);
        assert!(scan.complete);
        assert!(
            !fake
                .log
                .borrow()
                .iter()
                .any(|(k, e, _)| *k == "read" && *e == 500),
            "当前桌面缺席的窗口不该读缓存元素：{:?}",
            fake.log.borrow()
        );
    }

    #[test]
    fn absent_windows_excluded_and_entries_dropped() {
        let mut c = WinInfoCache::<u32>::default();
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, false)], &[1, 2]));
        // 2 关闭后应用留着窗口对象：下一轮它在当前桌面却不在 AXWindows 里（本轮其他桌面没扫完）。
        let e = c.begin_refresh(7).unwrap();
        let mut s = scan(7, &[(1, false)], &[1, 2]);
        s.complete = false;
        s.absent = vec![2];
        assert!(c.merge(e, s));
        assert!(c.get(2).is_none());
        assert!(c.excluded(2, 7));
        // 它重新出现在 AXWindows 里时恢复。
        let e = c.begin_refresh(7).unwrap();
        c.merge(e, scan(7, &[(1, false), (2, false)], &[1, 2]));
        assert!(!c.excluded(2, 7));
    }
}
