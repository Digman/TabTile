//! `timer-smoke` 子命令：验证会话定时器（`Control::after`、`cancel`）、`now_ms` 时钟与 `cursor_display`。
//!
//! Windows 上同时确认布局用的前台检查仍在工作（会话定时器与前台检查定时器共用主窗口）；
//! macOS 上确认 Carbon 事件时间与 `now_ms` 同一基准（`at_ms` 取 Carbon 事件时间的前提）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tabtile_platform::{Control, Event, Handler};

use crate::{Cases, out};

/// 全部用例是否通过。
static PASSED: AtomicBool = AtomicBool::new(false);

/// Windows 上用于确认前台检查的两个宿主窗口标题：A 在事件循环启动前打开；启动后再打开 B 并点击它，等待 B 的焦点事件。
#[cfg(windows)]
const HOST_A: &str = "tabtile-itest-timer-a";
#[cfg(windows)]
const HOST_B: &str = "tabtile-itest-timer-b";

/// 子命令的事件处理者。
struct TimerSmoke {
    started: Option<Instant>,
    fired: Vec<(u32, Duration)>,
    /// Windows：期望成为前台的宿主窗口标题；收到它的 `FocusChanged` 后置为 None。
    want_focus: Option<&'static str>,
    cases: Cases,
}

impl TimerSmoke {
    /// `key` 是否为期望成为前台的宿主窗口。
    fn is_wanted(&self, key: u64) -> bool {
        #[cfg(windows)]
        return self
            .want_focus
            .and_then(tabtile_platform::find_window)
            .is_some_and(|w| tabtile_platform::raw_handle(&w) as u64 == key);
        #[cfg(not(windows))]
        return {
            let _ = key;
            false
        };
    }

    /// 定时器与前台检查都有结果后汇总并退出。
    fn finish_if_done(&mut self, ctl: &mut Control) {
        if !self.fired.iter().any(|(t, _)| *t == 3) || self.want_focus.is_some() {
            return;
        }
        let tokens: Vec<u32> = self.fired.iter().map(|(t, _)| *t).collect();
        self.cases
            .check("timer-tokens", tokens == [1, 3], format!("{tokens:?}"));
        let first = self
            .fired
            .iter()
            .find(|(t, _)| *t == 1)
            .map(|(_, d)| d.as_millis());
        self.cases.check(
            "timer-1-delay",
            first.is_some_and(|ms| (90..=300).contains(&ms)),
            format!("{first:?}ms"),
        );
        PASSED.store(self.cases.passed(), Ordering::SeqCst);
        out!("timer: {}", if self.cases.passed() { "ok" } else { "fail" });
        ctl.quit();
    }
}

impl Handler for TimerSmoke {
    fn handle(&mut self, event: Event, ctl: &mut Control) {
        match event {
            Event::Started => {
                self.started = Some(Instant::now());
                ctl.after(100, 1);
                ctl.after(100, 2);
                ctl.cancel(2);
                ctl.after(300, 3);
                let displays = tabtile_platform::displays();
                let cursor = tabtile_platform::cursor_display(&displays);
                self.cases.check(
                    "cursor-display",
                    cursor.is_some(),
                    format!("{cursor:?}/{}", displays.len()),
                );
                #[cfg(target_os = "macos")]
                {
                    let carbon = crate::mac::carbon_event_time_ms();
                    let now = tabtile_platform::now_ms();
                    let delta = carbon.abs_diff(now);
                    self.cases.check(
                        "event-time-base",
                        delta < 5,
                        format!("carbon={carbon} now={now} Δ={delta}ms"),
                    );
                }
                #[cfg(windows)]
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    let opened = crate::win::open_host(HOST_B, &[]).is_some();
                    let ok = opened && crate::win::activate(HOST_B);
                    out!("diag: open host b {opened}, activate {ok}");
                });
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(5));
                    out!("timer: timeout");
                    #[cfg(windows)]
                    crate::win::close_hosts();
                    out!("exit: fail");
                    std::process::exit(1);
                });
            }
            Event::Timer(token) => {
                let at = self.started.map(|s| s.elapsed()).unwrap_or_default();
                self.fired.push((token, at));
                self.finish_if_done(ctl);
            }
            Event::FocusChanged(Some(key)) if self.is_wanted(key) => {
                self.cases
                    .check("foreground-check", true, format!("focus={key:#x}"));
                self.want_focus = None;
                self.finish_if_done(ctl);
            }
            _ => {}
        }
    }
}

/// `timer-smoke` 子命令入口。
pub fn timer_smoke() -> bool {
    tabtile_platform::init_process();
    #[cfg(windows)]
    let want_focus = {
        if crate::win::open_host(HOST_A, &[]).is_none() {
            out!("case: host 未出现 FAIL");
            return false;
        }
        Some(HOST_B)
    };
    #[cfg(not(windows))]
    let want_focus = None;
    tabtile_platform::run(Box::new(TimerSmoke {
        started: None,
        fired: Vec::new(),
        want_focus,
        cases: Cases::new(),
    }));
    #[cfg(windows)]
    crate::win::close_hosts();
    PASSED.load(Ordering::SeqCst)
}
