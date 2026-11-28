//! 在真实事件循环里跑顺序测试：主线程运行 `tabtile_platform::run`，测试逻辑在后台线程顺序执行，
//! 需要主线程的调用经 `on_main` 交给事件循环执行（每 20ms 用定时器取一次任务），平台事件记入日志供测试等待。

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tabtile_platform::{Control, Event, Handler};

/// 测试框架占用的定时器 token（会话定时器用 1、2，测试不要使用 0xFF）。
const POLL_TOKEN: u32 = 0xFF;
const POLL_MS: u32 = 20;

type Job = Box<dyn FnOnce(&mut Control) + Send>;

static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
/// 收到的平台事件（Debug 文本）与到达时刻。
static EVENTS: Mutex<Vec<(Instant, String)>> = Mutex::new(Vec::new());
static RESULT: AtomicBool = AtomicBool::new(false);

struct Runner {
    test: Option<Box<dyn FnOnce() -> bool + Send>>,
}

impl Handler for Runner {
    fn handle(&mut self, event: Event, ctl: &mut Control) {
        match event {
            Event::Started => {
                ctl.after(POLL_MS, POLL_TOKEN);
                let test = self.test.take().expect("只启动一次");
                std::thread::spawn(move || {
                    let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test))
                        .unwrap_or_else(|_| {
                            crate::out!("diag: 测试线程 panic");
                            false
                        });
                    RESULT.store(ok, Ordering::SeqCst);
                    on_main(|ctl| ctl.quit());
                });
            }
            Event::Timer(POLL_TOKEN) => {
                let jobs: Vec<Job> =
                    std::mem::take(&mut *JOBS.lock().unwrap_or_else(|e| e.into_inner()));
                for job in jobs {
                    job(ctl);
                }
                ctl.after(POLL_MS, POLL_TOKEN);
            }
            other => {
                let text = format!("{other:?}");
                EVENTS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((Instant::now(), text));
            }
        }
    }
}

/// 运行事件循环并在后台线程执行 `test`，返回它的结果。
pub fn run(test: impl FnOnce() -> bool + Send + 'static) -> bool {
    tabtile_platform::init_process();
    tabtile_platform::run(Box::new(Runner {
        test: Some(Box::new(test)),
    }));
    RESULT.load(Ordering::SeqCst)
}

/// 在主线程（事件循环内）执行 `f` 并取回结果；10 秒内没有执行视为测试框架故障，直接 panic。
pub fn on_main<R: Send + 'static>(f: impl FnOnce(&mut Control) -> R + Send + 'static) -> R {
    let (tx, rx) = mpsc::channel();
    JOBS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Box::new(move |ctl| {
            let _ = tx.send(f(ctl));
        }));
    rx.recv_timeout(Duration::from_secs(10))
        .expect("主线程 10 秒内没有执行任务")
}

/// 当前事件条数，作为之后 `wait_event` 的起点。
pub fn mark() -> usize {
    EVENTS.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// 自 `from` 起是否在 `timeout` 内出现包含 `pat` 的事件；返回从等待开始到事件到达的时间。
pub fn wait_event(from: usize, pat: &str, timeout: Duration) -> Option<Duration> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        let events = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
        let hit = events[from.min(events.len())..]
            .iter()
            .find(|(_, t)| t.contains(pat))
            .map(|(at, _)| at.saturating_duration_since(start));
        drop(events);
        if hit.is_some() {
            return hit;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

/// 自 `from` 起的全部事件文本。
pub fn events_since(from: usize) -> Vec<String> {
    let events = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    events[from.min(events.len())..]
        .iter()
        .map(|(_, t)| t.clone())
        .collect()
}

/// 自 `from` 起第一条包含 `pat` 的事件文本。
pub fn event_text(from: usize, pat: &str) -> Option<String> {
    let events = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    events[from.min(events.len())..]
        .iter()
        .find(|(_, t)| t.contains(pat))
        .map(|(_, t)| t.clone())
}

/// 轮询 `cond` 直到为 true 或超过 `timeout`。
pub fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    loop {
        if cond() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
