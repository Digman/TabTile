//! `switcher-tabs <chrome|edge|safari>` 子命令：标签模式的端到端验收。临时配置只留一套 Alt+`（当前应用、显示浏览器标签页、
//! 图标样式，检验标签模式强制用列表），驱动真实常驻程序与真实浏览器。每个用例自己打开、核验并关闭测试窗口，用例之间
//! 不共享窗口；驱动用自己的会话号读标签核对页数、当前页与身份，与常驻程序日志只按窗口号和操作前序号关联，不跨进程
//! 比较标签身份。打开会话前核对前台与焦点是测试窗口，打开后先等到该会话进入标签模式或回退再发其他键；输出不含页面标题。

use std::time::{Duration, Instant};

use tabtile_core::config::Config;
use tabtile_core::switcher::{
    AppScope, OnRelease, PADDING, SECTION_GAP, SECTION_H, Style, TAB_ROW_GAP, TAB_ROW_H,
    TABS_HEAD_GAP, TABS_HEAD_H,
};
use tabtile_platform::{Browser, TabRead};

#[cfg(target_os = "macos")]
use crate::mac_switcher::{
    TabApp, activate_page, close_test_windows, dialog_open, known_windows, open_test_window,
    pause_process, read_tab_window as read_tabs, select_tab_now, tab_app,
};
#[cfg(windows)]
use crate::win_switcher::{
    TabBrowser as TabApp, activate_page, close_test_windows, dialog_open, known_windows,
    open_test_window, pause_process, read_tabs_of as read_tabs, select_tab_now, tab_app,
};

use crate::harness::{self, on_main};
use crate::switcher::{App, Host, K, Watcher, base_config, plat};
use crate::tab_smoke::{TAB_TOKEN, Tally, single_active, tab_list, tab_summary, write_tab_pages};
use crate::{Cases, out};

/// 单个动作（选中、焦点变化、浮层撤下）生效的等待上限。
const ACTION: Duration = Duration::from_secs(2);
/// 打开会话后等标签读取结果（`tabs mode` / `tabs fallback`）的上限。
const TABS_WAIT: Duration = Duration::from_secs(3);
/// 按 W 后等关闭结果的上限（平台关闭后回读最长 1 秒，再留余量）。
const CLOSE_WAIT: Duration = Duration::from_secs(4);
/// 第 1 个测试窗口的页（避开第一次离开会弹确认的 tt-tab-1 与不停改标题的 tt-tab-2）。
const T1_PAGES: [&str; 4] = ["tt-tab-3", "tt-tab-4", "tt-tab-5", "tt-tab-a11y"];
/// 第 2 个测试窗口的页。
const T2_PAGES: [&str; 2] = ["tt-tab-5", "tt-tab-6"];

/// 常驻程序的临时配置：只留一套 Alt+`（当前应用、图标样式），显示延迟 `delay` 毫秒，`keep_open` 时松开不切换，
/// `tabs` 为显示浏览器标签页。
fn tabs_config(delay: u32, keep_open: bool, tabs: bool) -> Config {
    let mut cfg = base_config();
    let mut set = cfg
        .switcher
        .sets
        .iter()
        .find(|s| s.apps == AppScope::Current)
        .cloned()
        .expect("默认配置含当前应用一套");
    set.shortcut = "alt+grave".parse().expect("合法的组合");
    set.style = Style::Icons;
    set.browser_tabs = tabs;
    set.on_release = if keep_open {
        OnRelease::KeepOpen
    } else {
        OnRelease::Switch
    };
    cfg.switcher.sets = vec![set];
    cfg.switcher.show_delay_ms = delay;
    cfg
}

/// 日志行的正文（去掉开头的时间与级别）。
fn body(line: &str) -> &str {
    line.splitn(3, ' ').nth(2).unwrap_or("")
}

/// 读数里的页数：标签列表为标签数，没有标签栏的窗口为 1，其余为 0。
fn pages_of(r: &TabRead) -> usize {
    match r {
        TabRead::Tabs(t) => t.len(),
        TabRead::Window(_) => 1,
        _ => 0,
    }
}

/// `tabs mode` 行的会话号与其余部分（`windows=… tabs=… selected=…`）。
fn mode_parts(line: &str) -> Option<(&str, &str)> {
    line.strip_prefix("switcher: tabs mode session=")?
        .split_once(' ')
}

/// 当前焦点窗口。
fn focused() -> Option<u64> {
    on_main(|_| {
        tabtile_platform::focused_window()
            .and_then(|w| tabtile_platform::window_info(&w).ok())
            .map(|i| i.key)
    })
}

/// 前台是 `h` 所属进程且焦点窗口是它。
fn front_ok(h: Host) -> bool {
    plat::front_pid() == Some(h.pid) && focused() == Some(h.key)
}

/// 窗口 `keys` 各自的（最小化、全屏、应用隐藏）状态；不在快照里的为 None。
fn states(keys: &[u64]) -> Vec<Option<(bool, bool, bool)>> {
    let s = on_main(|_| tabtile_platform::snapshot());
    keys.iter()
        .map(|k| {
            s.windows
                .iter()
                .find(|w| w.key == *k)
                .map(|w| (w.minimized, w.fullscreen, w.app_hidden))
        })
        .collect()
}

/// 标签列表只有一个窗口（没有段头）时第 `i` 行的中心：浮层外框 `f`（x, y, 宽, 高）、缩放 `s`。
fn row_center(f: (i32, i32, i32, i32), s: f64, i: usize) -> (i32, i32) {
    let y = PADDING
        + TABS_HEAD_H
        + TABS_HEAD_GAP
        + i as f64 * (TAB_ROW_H + TAB_ROW_GAP)
        + TAB_ROW_H / 2.0;
    (f.0 + f.2 / 2, f.1 + (y * s).round() as i32)
}

/// 两个高度之差是否为 `want` 点（按缩放 `s` 换算，允许 2 个单位的取整误差）。
fn shrank_by(before: i32, after: i32, want: f64, s: f64) -> bool {
    (f64::from(before - after) - want * s).abs() <= 2.0
}

/// 用例共用的上下文：被测浏览器、常驻程序实例、常驻程序当前的配置与本用例打开、尚未关闭的窗口。
struct Ctx {
    br: TabApp,
    app: App,
    /// 常驻程序当前的（显示延迟、松开不切换、显示标签页）；None 表示还没有按临时配置启动。
    cfg: Option<(u32, bool, bool)>,
    ours: Vec<u64>,
    /// 本次打开过测试窗口的浏览器进程号。
    pids: Vec<u32>,
}

impl Ctx {
    /// 常驻程序的进程号（没启动时为 0，浮层查询都会落空）。
    fn tt(&self) -> u32 {
        self.app.pid.unwrap_or(0)
    }

    /// 用驱动的会话号读窗口 `key` 的标签；读不到时在动作时限内重读（Windows 上窗口刚切到前台时偶有一次读不到，
    /// 用例里没有要求读不到的核对），仍读不到才返回 `Unreadable`。
    fn read(&self, key: u64) -> TabRead {
        let mut r = TabRead::Unreadable;
        harness::wait_until(ACTION, || {
            r = read_tabs(self.br, key).0;
            !matches!(r, TabRead::Unreadable)
        });
        r
    }

    /// 配置与当前不同时写临时配置并重启常驻程序（见 `tabs_config`）。
    fn ensure(&mut self, delay: u32, keep_open: bool, tabs: bool) -> Result<(), String> {
        if self.cfg == Some((delay, keep_open, tabs)) {
            return Ok(());
        }
        let mut scratch = Cases::new();
        let ok = self.app.start(
            &mut scratch,
            "switcher-tabs-start",
            &tabs_config(delay, keep_open, tabs),
            &[],
        );
        self.cfg = ok.then_some((delay, keep_open, tabs));
        ok.then_some(())
            .ok_or_else(|| "常驻程序没有就绪".to_owned())
    }

    /// 自第 `from` 行起正文恰为 `text` 的行数。
    fn exact(&self, from: usize, text: &str) -> usize {
        self.app
            .since(from, text)
            .iter()
            .filter(|l| body(l) == text)
            .count()
    }

    /// 自第 `from` 行起正文以 `prefix` 开头的行数。
    fn prefixed(&self, from: usize, prefix: &str) -> usize {
        self.app
            .since(from, prefix)
            .iter()
            .filter(|l| body(l).starts_with(prefix))
            .count()
    }

    /// 等自第 `from` 行起出现正文恰为 `text` 的行。
    fn wait_exact(&self, from: usize, text: &str, timeout: Duration) -> bool {
        harness::wait_until(timeout, || self.exact(from, text) > 0)
    }

    /// 等自第 `from` 行起出现正文以 `prefix` 开头的行，返回第一条的正文。
    fn wait_body(&self, from: usize, prefix: &str, timeout: Duration) -> Option<String> {
        let mut found = None;
        harness::wait_until(timeout, || {
            found = self
                .app
                .since(from, prefix)
                .iter()
                .map(|l| body(l))
                .find(|b| b.starts_with(prefix))
                .map(str::to_owned);
            found.is_some()
        });
        found
    }

    /// 等窗口 `w` 第 `i` 个标签的关闭结果，返回结果名（closed、changed、failed、blocked、unsure）。
    fn close_result(&self, from: usize, w: u64, i: usize) -> Option<String> {
        let prefix = format!("switcher: tab close result {w}:{i} ");
        self.wait_body(from, &prefix, CLOSE_WAIT)
            .map(|b| b[prefix.len()..].to_owned())
    }

    /// 自第 `from` 行起开过会话（标签读取请求或普通打开）且还没有 `switcher: end session`。
    fn session_on(&self, from: usize) -> bool {
        let started = self.prefixed(from, "switcher: tabs read request ") > 0
            || self.prefixed(from, "switcher: open ") > 0;
        started && self.exact(from, "switcher: end session") == 0
    }

    /// 等会话 `sid` 的首帧日志。
    fn shown(&self, from: usize, sid: &str) -> bool {
        let tag = format!(" session={sid} ");
        harness::wait_until(ACTION, || {
            self.app
                .since(from, "switcher: shown ")
                .iter()
                .any(|l| body(l).starts_with("switcher: shown ") && l.contains(&tag))
        })
    }

    /// 浮层外框与缩放（macOS 为点、缩放 1；Windows 为物理像素与该屏缩放）。
    fn frame(&self) -> Option<((i32, i32, i32, i32), f64)> {
        let f = plat::overlay_frame(self.tt())?;
        Some((f, plat::display_scale(f)))
    }

    /// 只截浮层面板：macOS 存 `/tmp/tt-diag/shots/<name>.png`，Windows 存 `\\Mac\xwlogs\shots-<name>.bmp`。
    fn shot(&self, name: &str) {
        let Some((x, y, w, h)) = plat::overlay_frame(self.tt()) else {
            return;
        };
        #[cfg(target_os = "macos")]
        {
            let dir = "/tmp/tt-diag/shots";
            let _ = std::fs::create_dir_all(dir);
            let r = format!("-R{},{},{},{}", x - 16, y - 16, w + 32, h + 32);
            let _ = std::process::Command::new("screencapture")
                .args(["-x", &r, &format!("{dir}/{name}.png")])
                .status();
        }
        #[cfg(windows)]
        {
            let r = tabtile_platform::Rect { x, y, w, h };
            let px = crate::win_switcher::capture(r);
            let _ = crate::win_switcher::save_bmp(
                &format!(r"\\Mac\xwlogs\shots-{name}.bmp"),
                w,
                h,
                &px,
            );
        }
    }

    /// 打开由 `pages` 组成的测试窗口，等驱动读到 `pages.len()` 页（没有标签栏的窗口记为 1 页），记入本用例的窗口。
    fn open(&mut self, pages: &[&str]) -> Result<Host, String> {
        let (pid, key) = open_test_window(self.br, pages).ok_or("测试窗口没有出现")?;
        self.ours.push(key);
        if !self.pids.contains(&pid) {
            self.pids.push(pid);
        }
        let mut r = TabRead::Unreadable;
        if harness::wait_until(Duration::from_secs(8), || {
            r = self.read(key);
            pages_of(&r) == pages.len()
        }) {
            Ok(Host { pid, key })
        } else {
            Err(format!("页数不符 want={} {}", pages.len(), tab_summary(&r)))
        }
    }

    /// 把窗口 `key` 的第 `index` 页设为当前，等驱动读数里恰好它为当前。
    fn make_current(&self, key: u64, index: usize) -> bool {
        let Some(id) = tab_list(&self.read(key)).get(index).map(|t| t.id) else {
            return false;
        };
        select_tab_now(self.br, key, id);
        harness::wait_until(ACTION, || single_active(&self.read(key)) == Some(index))
    }

    /// 让窗口 `h` 成为焦点窗口并核实。
    fn raise(&self, h: Host) -> bool {
        plat::focus(h) && harness::wait_until(ACTION, || front_ok(h))
    }

    /// 打开 T1（`a` 页，第 `cur` 页为当前，从 0 起）与 T2（`b` 页），焦点回到 T1。
    fn two(&mut self, a: usize, cur: usize, b: usize) -> Result<(Host, Host), String> {
        let t1 = self.open(&T1_PAGES[..a])?;
        let t2 = self.open(&T2_PAGES[..b])?;
        if !self.make_current(t1.key, cur) {
            return Err(format!(
                "T1 第 {} 页没有成为当前 {}",
                cur + 1,
                tab_summary(&self.read(t1.key))
            ));
        }
        if !self.raise(t1) {
            return Err("焦点没有回到 T1".to_owned());
        }
        Ok((t1, t2))
    }

    /// 核对前台与焦点为 `front` 后按住修饰键按 `，等该会话的 `tabs mode` 或 `tabs fallback` 行并返回正文；
    /// 任一核对不过时松开修饰键、打印日志尾部并返回 None，不再发其他键。
    fn open_session(&self, front: Host, from: usize) -> Option<String> {
        if !front_ok(front) {
            out!(
                "diag: 打开前前台不是测试窗口 front_pid={:?} focused={:?}",
                plat::front_pid(),
                focused()
            );
            return None;
        }
        plat::hold(true);
        plat::tap(K::Grave);
        let mut line = None;
        harness::wait_until(TABS_WAIT, || {
            line = self
                .app
                .since(from, "switcher: tabs ")
                .iter()
                .map(|l| body(l))
                .find(|b| {
                    b.starts_with("switcher: tabs mode ")
                        || b.starts_with("switcher: tabs fallback ")
                })
                .map(str::to_owned);
            line.is_some()
        });
        if line.is_none() || plat::front_pid() != Some(front.pid) {
            self.cancel(from);
            out!("diag: 会话没有进入标签模式或回退 line={line:?}");
            self.app.tail();
            return None;
        }
        line
    }

    /// 打开会话并核对进入标签模式、其余部分恰为 `want`，再等该会话首帧画出；返回会话号与是否相符（没有进入标签模式
    /// 或首帧没画出时为 Err）。
    fn open_tabs(&self, front: Host, from: usize, want: &str) -> Result<(String, bool), String> {
        let line = self
            .open_session(front, from)
            .ok_or("会话没有进入标签模式")?;
        let Some((sid, rest)) = mode_parts(&line) else {
            self.cancel(from);
            return Err(format!("进入了回退而不是标签模式：{line}"));
        };
        if rest != want {
            out!("diag: tabs mode 实际 {rest}，预期 {want}");
        }
        // W 只认首帧之后按下的，读外框也要等浮层画出。
        if !self.shown(from, sid) {
            self.cancel(from);
            return Err("标签模式的首帧没有画出".to_owned());
        }
        Ok((sid.to_owned(), rest == want))
    }

    /// 结束会话：会话仍在时按 Esc，再松开修饰键（没开会话或会话已结束时不发 Esc，避免 Windows 上的 Alt+Esc）。
    fn cancel(&self, from: usize) {
        if self.session_on(from) {
            plat::tap(K::Escape);
        }
        plat::hold(false);
    }

    /// 按 ` 向后移动选中，直到日志记下选中窗口 `w` 的第 `i` 个（最多 8 次）。
    fn move_to(&self, w: u64, i: usize) -> bool {
        let want = format!("switcher: tab selected {w}:{i}");
        for _ in 0..8 {
            let mark = self.app.mark();
            plat::tap(K::Grave);
            if !harness::wait_until(ACTION, || {
                self.prefixed(mark, "switcher: tab selected ") > 0
            }) {
                return false;
            }
            if self.exact(mark, &want) > 0 {
                return true;
            }
        }
        false
    }
}

/// 用例的结果：通过与否和细节；准备失败为 Err（记为失败）。
type Outcome = Result<(bool, String), String>;

/// 跑一个用例并记结果，结束后松开修饰键并关闭本用例打开的窗口。浏览器还有窗口（上一例没关掉）时不跑，记为失败。
fn case(ctx: &mut Ctx, t: &mut Tally, name: &str, f: impl FnOnce(&mut Ctx) -> Outcome) {
    let left = known_windows(ctx.br).len();
    if left > 0 {
        t.check(
            name,
            false,
            format!("浏览器还有 {left} 个窗口（上一例没关掉），未跑"),
        );
        return;
    }
    let r = f(ctx);
    plat::hold(false);
    if !matches!(r, Ok((true, _))) {
        // 常驻程序的日志每次运行都会被覆盖，失败时把尾部留在驱动日志里。
        ctx.app.tail();
    }
    let ours = std::mem::take(&mut ctx.ours);
    close_test_windows(&ours);
    match r {
        Ok((pass, detail)) => t.check(name, pass, detail),
        Err(e) => t.check(name, false, format!("准备失败：{e}")),
    }
}

/// tabs-list：T1 四页第 2 页为当前、T2 两页；打开即进入标签模式、选中 T1 第 3 页并出首帧；松开后 T1 当前为第 3 页。
fn tabs_list(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let (t1, _) = ctx.two(4, 1, 2)?;
    let from = ctx.app.mark();
    let watch = Watcher::start(ctx.tt());
    let opened = ctx.open_tabs(t1, from, &format!("windows=2 tabs=6 selected={}:2", t1.key));
    let shown = opened.is_ok();
    if shown {
        ctx.shot(&format!("e2e-tabs-list-{:?}", ctx.br.browser).to_lowercase());
    }
    plat::hold(false);
    let seen = watch.finish();
    let (_, mode) = opened?;
    let switched = harness::wait_until(ACTION, || {
        single_active(&ctx.read(t1.key)) == Some(2) && focused() == Some(t1.key)
    });
    Ok((
        mode && shown && seen && switched,
        format!(
            "mode={mode} shown={shown} seen={seen} switched={switched} {}",
            tab_summary(&ctx.read(t1.key))
        ),
    ))
}

/// tabs-quick-press：显示延迟 200 毫秒，按下即松开（从按下 ` 到松开修饰键的间隔写日志）；不出首帧，T1 当前切到初选的第 3 页。
fn quick_press(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(200, false, true)?;
    let (t1, _) = ctx.two(4, 1, 2)?;
    if !front_ok(t1) {
        return Err("前台不是测试窗口".to_owned());
    }
    let from = ctx.app.mark();
    let watch = Watcher::start(ctx.tt());
    plat::hold(true);
    let start = Instant::now();
    plat::tap_release(K::Grave);
    let gap = start.elapsed().as_millis();
    out!("switcher-tabs: quick-press release_ms={gap}");
    let switched = harness::wait_until(Duration::from_secs(3), || {
        single_active(&ctx.read(t1.key)) == Some(2)
    });
    std::thread::sleep(Duration::from_millis(400));
    let seen = watch.finish();
    let shown = ctx.prefixed(from, "switcher: shown ");
    let front = focused() == Some(t1.key);
    Ok((
        gap < 200 && !seen && shown == 0 && switched && front,
        format!(
            "release_ms={gap} seen={seen} shown_lines={shown} switched={switched} front_t1={front} {}",
            tab_summary(&ctx.read(t1.key))
        ),
    ))
}

/// tabs-switch-other-window：T2 当前为第 2 页；移到 T2 第 1 页后松开，焦点到 T2、T2 当前为第 1 页。
fn switch_other_window(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let (t1, t2) = ctx.two(4, 1, 2)?;
    if !ctx.make_current(t2.key, 1) || !ctx.raise(t1) {
        return Err("T2 第 2 页没有成为当前或焦点没有回到 T1".to_owned());
    }
    let from = ctx.app.mark();
    let (_, mode) = ctx.open_tabs(t1, from, &format!("windows=2 tabs=6 selected={}:2", t1.key))?;
    let moved = ctx.move_to(t2.key, 0);
    plat::hold(false);
    let switched = harness::wait_until(ACTION, || {
        focused() == Some(t2.key) && single_active(&ctx.read(t2.key)) == Some(0)
    });
    Ok((
        mode && moved && switched,
        format!(
            "mode={mode} moved={moved} switched={switched} t2 {}",
            tab_summary(&ctx.read(t2.key))
        ),
    ))
}

/// tabs-close-background：选中的后台页（T1 第 3 页）按 W 直接关闭，该窗少 1 页、该身份不在。
fn close_background(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let (t1, _) = ctx.two(4, 1, 2)?;
    let target = tab_list(&ctx.read(t1.key)).get(2).map(|x| x.id);
    let from = ctx.app.mark();
    let (_, mode) = ctx.open_tabs(t1, from, &format!("windows=2 tabs=6 selected={}:2", t1.key))?;
    let m = ctx.app.mark();
    plat::tap(K::W);
    let requested = ctx.wait_exact(m, &format!("switcher: tab close {}:2", t1.key), ACTION);
    let result = ctx.close_result(m, t1.key, 2);
    let after = ctx.read(t1.key);
    let gone = target.is_some_and(|id| tab_list(&after).iter().all(|x| x.id != id));
    ctx.cancel(from);
    Ok((
        mode && requested && result.as_deref() == Some("closed") && pages_of(&after) == 3 && gone,
        format!(
            "mode={mode} requested={requested} result={result:?} gone={gone} {}",
            tab_summary(&after)
        ),
    ))
}

/// tabs-close-active-confirm：选当前页（T1 第 2 页）按 W 只进入确认、不关；再按 W 才关闭。
fn close_active_confirm(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let (t1, _) = ctx.two(4, 1, 2)?;
    let target = tab_list(&ctx.read(t1.key)).get(1).map(|x| x.id);
    let from = ctx.app.mark();
    let (_, mode) = ctx.open_tabs(t1, from, &format!("windows=2 tabs=6 selected={}:2", t1.key))?;
    let m = ctx.app.mark();
    plat::tap(K::Left);
    let selected = ctx.wait_exact(m, &format!("switcher: tab selected {}:1", t1.key), ACTION);
    let m = ctx.app.mark();
    plat::tap(K::W);
    let confirm = ctx.wait_exact(
        m,
        &format!("switcher: tab confirm {}:1 kind=active", t1.key),
        ACTION,
    );
    std::thread::sleep(Duration::from_millis(300));
    let request = format!("switcher: tab close {}:1", t1.key);
    let kept = pages_of(&ctx.read(t1.key)) == 4 && ctx.exact(m, &request) == 0;
    let m = ctx.app.mark();
    plat::tap(K::W);
    let requested = ctx.wait_exact(m, &request, ACTION);
    let result = ctx.close_result(m, t1.key, 1);
    let after = ctx.read(t1.key);
    let gone = target.is_some_and(|id| tab_list(&after).iter().all(|x| x.id != id));
    ctx.cancel(from);
    Ok((
        mode && selected
            && confirm
            && kept
            && requested
            && result.as_deref() == Some("closed")
            && gone,
        format!(
            "mode={mode} selected={selected} confirm={confirm} kept={kept} requested={requested} result={result:?} gone={gone} {}",
            tab_summary(&after)
        ),
    ))
}

/// tabs-close-window-last（Chrome、Edge）：T1 三页、T2 一页，选 T2 唯一一页按 W 两次（确认类型为 window）。
/// 窗口随之关闭时 T2 段消失（面板矮两个段头、一个段间距与一行）；浏览器留下新页时该段仍在、身份为新值、计数 1、
/// 选中不动。两种情况会话都继续捕获按键。
fn close_window_last(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let (t1, t2) = ctx.two(3, 0, 1)?;
    let old = tab_list(&ctx.read(t2.key)).first().map(|x| x.id);
    let from = ctx.app.mark();
    let (_, mode) = ctx.open_tabs(t1, from, &format!("windows=2 tabs=4 selected={}:1", t1.key))?;
    let moved = ctx.move_to(t2.key, 0);
    let before = ctx.frame();
    let m = ctx.app.mark();
    plat::tap(K::W);
    let confirm = ctx.wait_exact(
        m,
        &format!("switcher: tab confirm {}:0 kind=window", t2.key),
        ACTION,
    );
    let m = ctx.app.mark();
    plat::tap(K::W);
    let requested = ctx.wait_exact(m, &format!("switcher: tab close {}:0", t2.key), ACTION);
    let result = ctx.close_result(m, t2.key, 0);
    let new_page =
        |r: &TabRead| matches!(r, TabRead::Tabs(t) if t.len() == 1 && Some(t[0].id) != old);
    harness::wait_until(ACTION, || {
        !plat::window_exists(t2) || new_page(&ctx.read(t2.key))
    });
    std::thread::sleep(Duration::from_millis(400));
    let after = ctx.read(t2.key);
    let gone = !plat::window_exists(t2);
    let on = ctx.session_on(from) && plat::overlay_visible(ctx.tt());
    let shape = match (before, ctx.frame()) {
        (Some((b, s)), Some((a, _))) if gone => {
            shrank_by(b.3, a.3, 2.0 * SECTION_H + SECTION_GAP + TAB_ROW_H, s)
        }
        (Some((b, _)), Some((a, _))) => {
            new_page(&after) && a.3 == b.3 && ctx.prefixed(m, "switcher: tab selected ") == 0
        }
        _ => false,
    };
    ctx.cancel(from);
    Ok((
        mode && moved && confirm && requested && result.is_some() && on && shape,
        format!(
            "mode={mode} moved={moved} confirm={confirm} requested={requested} result={result:?} branch={} on={on} shape={shape}",
            if gone { "window-gone" } else { "new-page" }
        ),
    ))
}

/// tabs-close-final（Chrome、Edge）：只有一个窗口一页，按 W 两次（确认类型为 final）。列表清空时浮层撤下、会话结束；
/// 浏览器留下新页时列表显示新页并继续捕获。
fn close_final(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let t1 = ctx.open(&["tt-tab-5"])?;
    if !ctx.raise(t1) {
        return Err("焦点不在测试窗口".to_owned());
    }
    let old = tab_list(&ctx.read(t1.key)).first().map(|x| x.id);
    let from = ctx.app.mark();
    let (_, mode) = ctx.open_tabs(t1, from, &format!("windows=1 tabs=1 selected={}:0", t1.key))?;
    let m = ctx.app.mark();
    plat::tap(K::W);
    let confirm = ctx.wait_exact(
        m,
        &format!("switcher: tab confirm {}:0 kind=final", t1.key),
        ACTION,
    );
    let m = ctx.app.mark();
    plat::tap(K::W);
    let requested = ctx.wait_exact(m, &format!("switcher: tab close {}:0", t1.key), ACTION);
    let result = ctx.close_result(m, t1.key, 0);
    let new_page =
        |r: &TabRead| matches!(r, TabRead::Tabs(t) if t.len() == 1 && Some(t[0].id) != old);
    harness::wait_until(ACTION, || {
        !plat::window_exists(t1) || new_page(&ctx.read(t1.key))
    });
    let gone = !plat::window_exists(t1);
    let ended = harness::wait_until(ACTION, || !ctx.session_on(m));
    let visible = plat::overlay_visible(ctx.tt());
    let shape = if gone {
        ended && !visible
    } else {
        !ended && visible && new_page(&ctx.read(t1.key))
    };
    ctx.cancel(from);
    Ok((
        mode && confirm && requested && result.is_some() && shape,
        format!(
            "mode={mode} confirm={confirm} requested={requested} result={result:?} branch={} ended={ended} visible={visible}",
            if gone { "window-gone" } else { "new-page" }
        ),
    ))
}

/// tabs-entry（Safari）：T2 只有一页（没有标签栏）显示为窗口项；选中它按 W 只记拒绝、不发关闭请求；再按 Enter 焦点到 T2。
fn entry(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let (t1, t2) = ctx.two(4, 1, 1)?;
    if !matches!(ctx.read(t2.key), TabRead::Window(_)) {
        return Err(format!("T2 不是窗口项 {}", tab_summary(&ctx.read(t2.key))));
    }
    let from = ctx.app.mark();
    let (_, mode) = ctx.open_tabs(t1, from, &format!("windows=2 tabs=5 selected={}:2", t1.key))?;
    let moved = ctx.move_to(t2.key, 0);
    let m = ctx.app.mark();
    plat::tap(K::W);
    let refused = ctx.wait_exact(
        m,
        &format!("switcher: tab close refused {}:0", t2.key),
        ACTION,
    );
    std::thread::sleep(Duration::from_millis(400));
    let requests = ctx.exact(m, &format!("switcher: tab close {}:0", t2.key));
    let on = ctx.session_on(from);
    if on {
        plat::tap(K::Enter);
    }
    let front = harness::wait_until(ACTION, || focused() == Some(t2.key));
    plat::hold(false);
    Ok((
        mode && moved && refused && requests == 0 && on && front,
        format!(
            "mode={mode} moved={moved} refused={refused} requests={requests} on={on} front_t2={front}"
        ),
    ))
}

/// tabs-close-to-entry（Safari）：T1 四页在前、T2 两页；关掉 T2 的后台页后 T2 段变为窗口项（面板矮一行），
/// 选中留在该行（按 Enter 焦点到 T2）。
fn close_to_entry(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let (t1, t2) = ctx.two(4, 1, 2)?;
    let Some(bg) = tab_list(&ctx.read(t2.key))
        .iter()
        .position(|x| x.active == Some(false))
    else {
        return Err(format!("T2 没有后台页 {}", tab_summary(&ctx.read(t2.key))));
    };
    let from = ctx.app.mark();
    let (_, mode) = ctx.open_tabs(t1, from, &format!("windows=2 tabs=6 selected={}:2", t1.key))?;
    let moved = ctx.move_to(t2.key, bg);
    let before = ctx.frame();
    let m = ctx.app.mark();
    plat::tap(K::W);
    let requested = ctx.wait_exact(m, &format!("switcher: tab close {}:{bg}", t2.key), ACTION);
    let result = ctx.close_result(m, t2.key, bg);
    let entry = harness::wait_until(ACTION, || matches!(ctx.read(t2.key), TabRead::Window(_)));
    std::thread::sleep(Duration::from_millis(400));
    let shape = match (before, ctx.frame()) {
        (Some((b, s)), Some((a, _))) => shrank_by(b.3, a.3, TAB_ROW_H + TAB_ROW_GAP, s),
        _ => false,
    };
    let on = ctx.session_on(from);
    if on {
        plat::tap(K::Enter);
    }
    let front = harness::wait_until(ACTION, || focused() == Some(t2.key));
    plat::hold(false);
    Ok((
        mode && moved
            && requested
            && result.as_deref() == Some("closed")
            && entry
            && shape
            && on
            && front,
        format!(
            "mode={mode} moved={moved} requested={requested} result={result:?} entry={entry} shape={shape} on={on} front_t2={front}"
        ),
    ))
}

/// tabs-blocked-yields：松开不切换；T1 三页，第 2 页注册离开确认并先点一下取得激活，第 1 页为当前。打开后松开修饰键、
/// 浮层仍在，按 W 关第 2 页 → 结果 blocked、浮层撤下；驱动按 Esc 让浏览器关掉确认框，第 2 页仍在。
fn blocked_yields(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, true, true)?;
    let t1 = ctx.open(&["tt-tab-3", "tt-tab-1", "tt-tab-4"])?;
    if !ctx.raise(t1) || !ctx.make_current(t1.key, 1) || !front_ok(t1) {
        return Err("焦点不在测试窗口或第 2 页没有成为当前".to_owned());
    }
    if !activate_page(t1.key) {
        return Err("没有点到测试页（焦点不是测试窗口或点击点不在屏幕内）".to_owned());
    }
    std::thread::sleep(Duration::from_millis(400));
    if !ctx.make_current(t1.key, 0) || !ctx.raise(t1) {
        return Err("第 1 页没有成为当前".to_owned());
    }
    let target = tab_list(&ctx.read(t1.key)).get(1).map(|x| x.id);
    let from = ctx.app.mark();
    let (_, mode) = ctx.open_tabs(t1, from, &format!("windows=1 tabs=3 selected={}:1", t1.key))?;
    plat::hold(false);
    std::thread::sleep(Duration::from_millis(400));
    let kept_open = ctx.session_on(from) && plat::overlay_visible(ctx.tt());
    if !kept_open {
        return Ok((false, format!("mode={mode} 松开修饰键后浮层没有留下")));
    }
    let m = ctx.app.mark();
    plat::tap(K::W);
    let requested = ctx.wait_exact(m, &format!("switcher: tab close {}:1", t1.key), ACTION);
    let result = ctx.close_result(m, t1.key, 1);
    let withdrawn = harness::wait_until(ACTION, || !plat::overlay_visible(ctx.tt()));
    let dialog = dialog_open(ctx.br, t1.pid, t1.key);
    let front = plat::front_pid() == Some(t1.pid);
    if front {
        plat::tap(K::Escape);
    }
    let dismissed = harness::wait_until(ACTION, || !dialog_open(ctx.br, t1.pid, t1.key));
    let kept = target.is_some_and(|id| tab_list(&ctx.read(t1.key)).iter().any(|x| x.id == id));
    ctx.cancel(m);
    Ok((
        mode && requested
            && result.as_deref() == Some("blocked")
            && withdrawn
            && dialog
            && front
            && dismissed
            && kept,
        format!(
            "mode={mode} requested={requested} result={result:?} withdrawn={withdrawn} dialog={dialog} front={front} dismissed={dismissed} kept={kept}"
        ),
    ))
}

/// tabs-hover-after-close：T1 四页第 3 页为当前。鼠标悬停改选第 2 页（同一行内移动只记一次选中）→ 按 W 一次即关 →
/// 鼠标不动：选中留在补位的那一页，没有新的悬停选中；再移到第 1 页 → 选中第 1 页。
fn hover_after_close(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let t1 = ctx.open(&T1_PAGES)?;
    if !ctx.make_current(t1.key, 2) || !ctx.raise(t1) {
        return Err("第 3 页没有成为当前或焦点不在测试窗口".to_owned());
    }
    // 先把鼠标停在测试窗口所在屏幕可用区域的左上角（面板在该屏居中，不会盖到这里；测试窗口本身可能小而居中），
    // 浮层出现后的第一次移动才算悬停。
    let park = on_main(|_| {
        let f = tabtile_platform::focused_window()
            .and_then(|w| tabtile_platform::window_info(&w).ok())?
            .frame;
        let ds = tabtile_platform::displays();
        tabtile_core::geometry::display_for(&f, &ds).map(|i| (ds[i].work.x + 12, ds[i].work.y + 12))
    })
    .ok_or("读不到测试窗口所在屏幕")?;
    plat::move_to(park.0, park.1);
    std::thread::sleep(Duration::from_millis(200));
    let from = ctx.app.mark();
    let (_, mode) = ctx.open_tabs(t1, from, &format!("windows=1 tabs=4 selected={}:3", t1.key))?;
    let Some((f, s)) = ctx.frame() else {
        ctx.cancel(from);
        return Ok((false, format!("mode={mode} 读不到浮层外框")));
    };
    let outside = !((f.0..f.0 + f.2).contains(&park.0) && (f.1..f.1 + f.3).contains(&park.1));
    let read = ctx.read(t1.key);
    let ids: Vec<_> = tab_list(&read).iter().map(|x| x.id).collect();
    let row1 = row_center(f, s, 1);
    let m = ctx.app.mark();
    plat::move_to(row1.0, row1.1);
    let hovered = ctx.wait_exact(m, &format!("switcher: tab selected {}:1", t1.key), ACTION);
    plat::move_to(row1.0 + 3, row1.1 + 2);
    std::thread::sleep(Duration::from_millis(300));
    let once = ctx.prefixed(m, "switcher: tab selected ") == 1;
    let m = ctx.app.mark();
    plat::tap(K::W);
    let requested = ctx.wait_exact(m, &format!("switcher: tab close {}:1", t1.key), ACTION);
    let result = ctx.close_result(m, t1.key, 1);
    std::thread::sleep(Duration::from_millis(500));
    let still = ctx.prefixed(m, "switcher: tab selected ") == 0;
    let after = ctx.read(t1.key);
    let left: Vec<_> = tab_list(&after).iter().map(|x| x.id).collect();
    let filled =
        ids.len() == 4 && left.len() == 3 && left.get(1) == ids.get(2) && !left.contains(&ids[1]);
    let row0 = ctx.frame().map(|(f, s)| row_center(f, s, 0));
    let m = ctx.app.mark();
    if let Some((x, y)) = row0 {
        plat::move_to(x, y);
    }
    let first = ctx.wait_exact(m, &format!("switcher: tab selected {}:0", t1.key), ACTION);
    ctx.cancel(from);
    Ok((
        mode && outside
            && hovered
            && once
            && requested
            && result.as_deref() == Some("closed")
            && still
            && filled
            && first,
        format!(
            "mode={mode} outside={outside} hovered={hovered} once={once} requested={requested} result={result:?} still={still} filled={filled} first={first}"
        ),
    ))
}

/// tabs-fallback：T1、T2 各两页，浏览器进程里只有这两个窗口。暂停浏览器后打开会话，等到回退（timeout 或 empty）
/// 且回退列表每窗一行，先恢复浏览器，再依次按 W/M/F/Q/H：没有动作执行、窗口状态与焦点不变、该会话没有迟到的
/// 标签模式；松开后焦点切到回退列表的初选窗口。
fn fallback(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let (t1, t2) = ctx.two(2, 0, 2)?;
    let mut mine: Vec<u64> = on_main(|_| tabtile_platform::snapshot())
        .windows
        .iter()
        .filter(|w| w.pid == t1.pid)
        .map(|w| w.key)
        .collect();
    mine.sort_unstable();
    let mut want = vec![t1.key, t2.key];
    want.sort_unstable();
    if mine != want {
        return Err(format!("浏览器进程里有测试以外的窗口 count={}", mine.len()));
    }
    let before = states(&[t1.key, t2.key]);
    if !front_ok(t1) {
        return Err("前台不是测试窗口".to_owned());
    }
    let from = ctx.app.mark();
    let paused = pause_process(t1.pid).ok_or("暂停测试浏览器失败")?;
    plat::hold(true);
    plat::tap(K::Grave);
    let fb = ctx.wait_body(from, "switcher: tabs fallback ", TABS_WAIT);
    let items = ctx.wait_body(from, "switcher: items ids=", ACTION);
    drop(paused);
    let (Some(fb), Some(items)) = (fb, items) else {
        plat::hold(false);
        ctx.app.tail();
        return Ok((false, "没有等到回退或回退列表".to_owned()));
    };
    let reason_ok = fb.contains(" reason=timeout ") || fb.contains(" reason=empty ");
    let (a, b) = (format!("Window({})", t1.key), format!("Window({})", t2.key));
    let list: Vec<String> = items
        .split_once("ids=[")
        .and_then(|(_, r)| r.split_once(']'))
        .map(|(l, _)| l.split(", ").map(str::to_owned).collect())
        .unwrap_or_default();
    // 每个测试窗口恰好一行、全是窗口行。Chrome、Edge 是测试实例，不许多出别的行；Safari 是用户自己的进程，暂停期间
    // 重取的快照核实不了窗口，实测会临时带进它保留的其他窗口对象，这类多出的行只记录。
    let once = |k: &str| list.iter().filter(|x| *x == k).count() == 1;
    let extra = list.iter().filter(|x| **x != a && **x != b).count();
    let rows_ok = once(&a)
        && once(&b)
        && list.iter().all(|x| x.starts_with("Window("))
        && (extra == 0 || ctx.br.browser == Browser::Safari);
    let initial = items
        .rsplit_once("selected=Window(")
        .and_then(|(_, r)| r.strip_suffix(')'))
        .and_then(|k| k.parse::<u64>().ok());
    std::thread::sleep(Duration::from_millis(300));
    if plat::front_pid() != Some(t1.pid)
        || !ctx.session_on(from)
        || !plat::overlay_visible(ctx.tt())
    {
        plat::hold(false);
        return Ok((
            false,
            format!("恢复后会话不在或前台不是测试浏览器，未发操作键 {fb}"),
        ));
    }
    for k in [K::W, K::M, K::F, K::Q, K::H] {
        plat::tap(k);
        std::thread::sleep(Duration::from_millis(150));
    }
    std::thread::sleep(Duration::from_millis(500));
    let performed = ctx.prefixed(from, "switcher: perform ");
    let sid = fb
        .strip_prefix("switcher: tabs fallback session=")
        .and_then(|r| r.split_whitespace().next())
        .unwrap_or("");
    let late = ctx.prefixed(from, &format!("switcher: tabs mode session={sid} "));
    let same_states = states(&[t1.key, t2.key]) == before;
    let same_focus = focused() == Some(t1.key);
    plat::hold(false);
    let switched = initial.is_some_and(|k| harness::wait_until(ACTION, || focused() == Some(k)));
    Ok((
        reason_ok
            && rows_ok
            && performed == 0
            && late == 0
            && same_states
            && same_focus
            && switched,
        format!(
            "{fb} rows_ok={rows_ok} extra={extra} performed={performed} late={late} same_states={same_states} same_focus={same_focus} switched={switched}"
        ),
    ))
}

/// tabs-switch-off：显示浏览器标签页改为关并重启常驻程序（重新加载配置）后，打开只出普通窗口列表，没有标签读取。
fn switch_off(ctx: &mut Ctx) -> Outcome {
    ctx.ensure(0, false, true)?;
    let (t1, t2) = ctx.two(2, 0, 2)?;
    ctx.ensure(0, false, false)?;
    if !ctx.raise(t1) {
        return Err("焦点没有回到 T1".to_owned());
    }
    let from = ctx.app.mark();
    plat::hold(true);
    plat::tap(K::Grave);
    let opened = ctx.wait_body(from, "switcher: open ", ACTION);
    let items = ctx.wait_body(from, "switcher: items ids=", ACTION);
    std::thread::sleep(Duration::from_millis(500));
    let reads = ctx.prefixed(from, "switcher: tabs read");
    let both = items.as_deref().is_some_and(|l| {
        l.contains(&format!("Window({})", t1.key)) && l.contains(&format!("Window({})", t2.key))
    });
    ctx.cancel(from);
    Ok((
        opened.is_some() && both && reads == 0,
        format!(
            "opened={} both={both} tabs_read_lines={reads}",
            opened.is_some()
        ),
    ))
}

/// 各用例；Chrome、Edge 与 Safari 各有两例不同。
fn cases(ctx: &mut Ctx, t: &mut Tally) {
    case(ctx, t, "tabs-list", tabs_list);
    case(ctx, t, "tabs-quick-press", quick_press);
    case(ctx, t, "tabs-switch-other-window", switch_other_window);
    case(ctx, t, "tabs-close-background", close_background);
    case(ctx, t, "tabs-close-active-confirm", close_active_confirm);
    if ctx.br.browser == Browser::Safari {
        case(ctx, t, "tabs-entry", entry);
        case(ctx, t, "tabs-close-to-entry", close_to_entry);
    } else {
        case(ctx, t, "tabs-close-window-last", close_window_last);
        case(ctx, t, "tabs-close-final", close_final);
    }
    case(ctx, t, "tabs-blocked-yields", blocked_yields);
    case(ctx, t, "tabs-hover-after-close", hover_after_close);
    case(ctx, t, "tabs-switch-off", switch_off);
    // 回退例暂停过浏览器，之后快照里可能留着核实不了的窗口对象，放在最后，不影响其他用例开头的残留窗口检查。
    case(ctx, t, "tabs-fallback", fallback);
    let tt_hits = std::fs::read_to_string(&ctx.app.log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("tt-tab"))
        .count();
    let driver_hits = crate::logged_since(0)
        .iter()
        .filter(|l| l.contains("tt-tab"))
        .count();
    t.check(
        "no-titles-in-log",
        tt_hits == 0 && driver_hits == 0,
        format!("tabtile={tt_hits} driver={driver_hits}"),
    );
}

/// 开测前的检查；不满足时返回原因。浏览器已有窗口时不动（“当前应用”按应用标识合并同一浏览器的全部实例，
/// 用户自己的窗口会混进列表）。
fn preflight(br: TabApp) -> Option<String> {
    if !on_main(|_| tabtile_platform::accessibility_trusted(true)) {
        return Some("未获得辅助功能权限".to_owned());
    }
    if let Err(e) = write_tab_pages() {
        return Some(format!("写测试页失败 {e}"));
    }
    let known = known_windows(br);
    if !known.is_empty() {
        return Some(format!(
            "浏览器已有 {} 个窗口（不是本测试打开的），未动；请先退出浏览器",
            known.len()
        ));
    }
    tabtile_platform::tabs_begin(TAB_TOKEN);
    None
}

/// `switcher-tabs <chrome|edge|safari>` 子命令：逐行输出 `case:` 结果，末行 `switcher-tabs: N ok, M fail`。
pub fn switcher_tabs(args: &[String]) -> bool {
    let Some(br) = tab_app(args.first().map(String::as_str)) else {
        out!("switcher-tabs: 未知浏览器 {:?}", args.first());
        return false;
    };
    harness::run(move || {
        let mut t = Tally::new();
        let dir = std::env::temp_dir().join("tabtile-itest-tabs");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut ctx = Ctx {
            br,
            app: App {
                config: dir.join("config.json"),
                log: dir.join("logs").join("tabtile.log"),
                pid: None,
            },
            cfg: None,
            ours: Vec::new(),
            pids: Vec::new(),
        };
        match preflight(br) {
            Some(e) => t.check("preflight", false, e),
            None => cases(&mut ctx, &mut t),
        }
        plat::stop_app();
        out!("switcher-tabs: browser pids={:?}", ctx.pids);
        // macOS 上 Chrome、Edge 关掉全部窗口后测试实例仍在运行；结束它，免得之后从程序坞打开的是测试用户目录。
        #[cfg(target_os = "macos")]
        if br.browser != Browser::Safari {
            for pid in &ctx.pids {
                let _ = std::process::Command::new("/bin/kill")
                    .arg(pid.to_string())
                    .status();
            }
        }
        out!("switcher-tabs: {} ok, {} fail", t.ok, t.fail);
        t.fail == 0 && t.ok == 12
    })
}
