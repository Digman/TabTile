//! 每天检查一次新版本：到点向 GitHub 查询最新正式发布，记下结果，发现更新的版本时提醒一次。

use std::path::PathBuf;

use tabtile_core::i18n::Lang;
use tabtile_core::update::{
    FIRST_CHECK_MS, Record, TICK_MS, Version, api_url, due, parse_latest_tag, parse_record,
    parse_version, record_json, release_page,
};
use tabtile_ipc::{NewVersion, UpdateStatus};
use tabtile_platform::Notice;

use crate::state::MenuHost;
use crate::switcher::SwitcherUi;

/// 检查新版本的定时器 token（切换器用 1、2）。
pub const TIMER_UPDATE: u32 = 3;

/// 检查器：持有记录文件（`update.json`）的内容、是否有请求在途，以及正在异步提交通知的标签。
pub struct Updater {
    path: PathBuf,
    current: Version,
    record: Record,
    in_flight: bool,
    notice_pending: Option<String>,
}

impl Updater {
    /// 读取记录文件 `path`（缺失或损坏按空记录）；`current` 为当前版本号，解析不了按 0.0.0 并记日志。
    pub fn load(path: PathBuf, current: &str) -> Updater {
        let record = std::fs::read_to_string(&path)
            .map(|text| parse_record(&text))
            .unwrap_or_default();
        let current = parse_version(current).unwrap_or_else(|| {
            log::warn!("update: 当前版本号无法解析 {current:?}，按 0.0.0 比较");
            Version(0, 0, 0)
        });
        Updater {
            path,
            current,
            record,
            in_flight: false,
            notice_pending: None,
        }
    }

    /// 启动完成：约一分钟后做第一次检查。
    pub fn on_started(&self, ui: &mut impl SwitcherUi) {
        ui.after(FIRST_CHECK_MS, TIMER_UPDATE);
    }

    /// 定时器到点：先排下一次（每小时），再在开启、没有请求在途且到期（见 `due`）时发起查询，并把请求时间写进记录，
    /// 失败后重启也按它限频。
    pub fn on_tick(&mut self, enabled: bool, now: u64, host: &mut (impl MenuHost + SwitcherUi)) {
        host.after(TICK_MS, TIMER_UPDATE);
        if enabled && !self.in_flight && due(now, &self.record) {
            self.in_flight = true;
            self.record.last_attempt = Some(now);
            self.save();
            host.fetch_release(&api_url(), &format!("TabTile/{}", self.current));
        }
    }

    /// 查询结果到达（`now` 为 Unix 秒）：成功取到版本号时记下检查时间与最新版本并写文件，返回最新版本是否变化；
    /// 失败只记日志、不改检查时间，返回 false。
    pub fn on_fetched(&mut self, result: Result<String, String>, now: u64) -> bool {
        self.in_flight = false;
        let tag = match result.as_deref().map(parse_latest_tag) {
            Ok(Some(tag)) => tag,
            Ok(None) => {
                log::warn!("update: 响应里没有可用的 tag_name");
                return false;
            }
            Err(e) => {
                log::info!("update: 检查失败 {e}");
                return false;
            }
        };
        log::info!("update: 最新正式发布 {tag}");
        let changed = self.record.latest.as_deref() != Some(tag.as_str());
        self.record.last_check = Some(now);
        self.record.latest = Some(tag);
        self.save();
        changed
    }

    /// 自动检查开启且记下的最新版本比当前新时，返回（版本，原始 tag）。
    pub fn available(&self, enabled: bool) -> Option<(Version, String)> {
        if !enabled {
            return None;
        }
        let tag = self.record.latest.as_ref()?;
        let version = parse_version(tag)?;
        (version > self.current).then(|| (version, tag.clone()))
    }

    /// 有尚未提醒过的新版本（按版本号比较，不看标签写法）时发通知：系统接受了才记为已提醒；没发出去下次再试；
    /// 异步提交期间不重复发，结果由 `on_notice_done` 收尾。
    pub fn notify_if_new(&mut self, enabled: bool, lang: Lang, host: &mut impl MenuHost) {
        let Some((version, tag)) = self.available(enabled) else {
            return;
        };
        let notified = self.record.notified.as_deref().and_then(parse_version);
        if self.notice_pending.is_some() || notified == Some(version) {
            return;
        }
        match host.notify_update(
            &lang.update_notice(&version.to_string()),
            &release_page(&tag),
        ) {
            Notice::Shown => self.mark_notified(tag),
            Notice::Pending => self.notice_pending = Some(tag),
            Notice::Failed => {}
        }
    }

    /// 异步提交通知的结果：`settled`（系统已接受或用户拒绝了权限）时记为已提醒；出错不记，下次再试。
    pub fn on_notice_done(&mut self, settled: bool) {
        if let Some(tag) = self.notice_pending.take()
            && settled
        {
            self.mark_notified(tag);
        }
    }

    /// 把标签 `tag` 记为已提醒并写文件。
    fn mark_notified(&mut self, tag: String) {
        self.record.notified = Some(tag);
        self.save();
    }

    /// 给设置窗口的状态：新版本不看开关，由设置窗口按 `update_check` 决定是否显示。
    pub fn status(&self) -> UpdateStatus {
        UpdateStatus {
            last_check: self.record.last_check,
            available: self.available(true).map(|(v, tag)| NewVersion {
                version: v.to_string(),
                page: release_page(&tag),
            }),
        }
    }

    /// 写记录文件（必要时先建目录）；失败只记日志，内存里的状态照常使用。
    fn save(&self) {
        let result = self
            .path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&self.path, record_json(&self.record)));
        if let Err(e) = result {
            log::warn!("update: 写入 {} 失败 {e}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tabtile_core::i18n::Lang;
    use tabtile_core::update::{INTERVAL_SECS, TICK_MS, Version, api_url};

    use tabtile_platform::Notice;

    use super::*;
    use crate::fakes::FakeHost;

    /// 测试 `name` 的记录文件路径（不创建目录）。
    fn record_path(name: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("tabtile-update-{}-{name}", std::process::id()))
            .join("update.json")
    }

    /// 在干净的临时目录里加载检查器，当前版本为 `current`。
    fn rig(name: &str, current: &str) -> (Updater, FakeHost) {
        let path = record_path(name);
        let dir = path.parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        (Updater::load(path, current), FakeHost::default())
    }

    #[test]
    fn first_tick_fetches_once_and_rearms() {
        let (mut u, mut host) = rig("tick", "1.0.0");
        u.on_tick(true, 1_000, &mut host);
        u.on_tick(true, 1_001, &mut host); // 在途，不重复请求
        assert_eq!(host.fetches, vec![api_url()]);
        let rearm = format!("after({TICK_MS},{TIMER_UPDATE})");
        assert_eq!(host.ui_calls.iter().filter(|c| **c == rearm).count(), 2);
    }

    #[test]
    fn success_records_and_waits_a_day() {
        let (mut u, mut host) = rig("day", "1.0.0");
        u.on_tick(true, 1_000, &mut host);
        assert!(u.on_fetched(Ok(r#"{"tag_name":"v1.1.0"}"#.into()), 1_000));
        u.on_tick(true, 1_000 + INTERVAL_SECS - 1, &mut host);
        assert_eq!(host.fetches.len(), 1);
        u.on_tick(true, 1_000 + INTERVAL_SECS, &mut host);
        assert_eq!(host.fetches.len(), 2);
        let reloaded = Updater::load(record_path("day"), "1.0.0");
        assert_eq!(
            reloaded.available(true).map(|(v, _)| v),
            Some(Version(1, 1, 0))
        );
    }

    #[test]
    fn fetch_error_clears_in_flight_and_retries_next_tick() {
        let (mut u, mut host) = rig("err", "1.0.0");
        u.on_tick(true, 1_000, &mut host);
        assert!(!u.on_fetched(Err("404".into()), 1_000));
        u.on_tick(true, 1_000 + 3_600, &mut host);
        assert_eq!(host.fetches.len(), 2);
        assert_eq!(u.status().last_check, None);
    }

    /// 查询失败后马上重启：新进程一分钟后的首次判断不再请求，满一小时才再试（失败重试跨重启限频）。
    #[test]
    fn failed_fetch_then_restart_waits_an_hour() {
        let (mut u, mut host) = rig("retry", "1.0.0");
        u.on_tick(true, 1_000, &mut host);
        u.on_fetched(Err("HTTP 404".into()), 1_001);
        let mut u = Updater::load(record_path("retry"), "1.0.0");
        u.on_tick(true, 1_061, &mut host);
        assert_eq!(host.fetches.len(), 1, "重启后一小时内不再请求");
        u.on_tick(true, 1_000 + 3_600, &mut host);
        assert_eq!(host.fetches.len(), 2);
    }

    #[test]
    fn disabled_never_fetches() {
        let (mut u, mut host) = rig("off", "1.0.0");
        u.on_tick(false, 1_000, &mut host);
        assert!(host.fetches.is_empty());
    }

    #[test]
    fn notifies_once_per_version_and_only_when_newer() {
        let (mut u, mut host) = rig("notify", "1.0.0");
        u.on_tick(true, 1, &mut host);
        u.on_fetched(Ok(r#"{"tag_name":"v1.1.0"}"#.into()), 1);
        u.notify_if_new(true, Lang::Zh, &mut host);
        u.notify_if_new(true, Lang::Zh, &mut host);
        assert_eq!(
            host.update_notices,
            vec![(
                "发现新版本 1.1.0，点击前往下载。".to_owned(),
                "https://github.com/Jason213/TabTile/releases/tag/v1.1.0".to_owned()
            )]
        );
        let (mut same, mut h2) = rig("same", "1.1.0");
        same.on_tick(true, 1, &mut h2);
        same.on_fetched(Ok(r#"{"tag_name":"v1.1.0"}"#.into()), 1);
        assert_eq!(same.available(true), None);
    }

    /// 发布者把标签从 `v1.2.0` 改写成 `1.2.0`：版本号相同，不再提醒第二次。
    #[test]
    fn notified_version_ignores_v_prefix() {
        let (mut u, mut host) = rig("prefix", "1.0.0");
        u.on_tick(true, 1, &mut host);
        u.on_fetched(Ok(r#"{"tag_name":"v1.2.0"}"#.into()), 1);
        u.notify_if_new(true, Lang::Zh, &mut host);
        u.on_tick(true, 1 + INTERVAL_SECS, &mut host);
        u.on_fetched(Ok(r#"{"tag_name":"1.2.0"}"#.into()), 1 + INTERVAL_SECS);
        u.notify_if_new(true, Lang::Zh, &mut host);
        assert_eq!(host.update_notices.len(), 1);
    }

    #[test]
    fn hidden_tray_defers_notice_until_shown() {
        let (mut u, mut host) = rig("hidden", "1.0.0");
        u.on_tick(true, 1, &mut host);
        u.on_fetched(Ok(r#"{"tag_name":"v1.1.0"}"#.into()), 1);
        host.update_notice_reply = Some(Notice::Failed);
        u.notify_if_new(true, Lang::Zh, &mut host);
        host.update_notice_reply = None;
        u.notify_if_new(true, Lang::Zh, &mut host);
        assert_eq!(
            host.update_notices.len(),
            2,
            "第一次未显示，不记已通知，图标恢复后再弹"
        );
        u.notify_if_new(true, Lang::Zh, &mut host);
        assert_eq!(host.update_notices.len(), 2);
    }

    /// macOS 异步提交：系统接受之前不记为已提醒，期间不重复申请；接受后才记下，之后不再弹。
    #[test]
    fn pending_notice_recorded_only_after_system_accepts() {
        let (mut u, mut host) = rig("pending", "1.0.0");
        u.on_tick(true, 1, &mut host);
        u.on_fetched(Ok(r#"{"tag_name":"v1.1.0"}"#.into()), 1);
        host.update_notice_reply = Some(Notice::Pending);
        u.notify_if_new(true, Lang::Zh, &mut host);
        u.notify_if_new(true, Lang::Zh, &mut host);
        assert_eq!(host.update_notices.len(), 1, "在途时不重复申请");
        let saved = || std::fs::read_to_string(record_path("pending")).unwrap();
        assert!(!saved().contains("notified"), "系统接受前不记为已提醒");
        u.on_notice_done(true);
        assert!(saved().contains(r#""notified":"v1.1.0""#));
        u.notify_if_new(true, Lang::Zh, &mut host);
        assert_eq!(host.update_notices.len(), 1);
    }

    /// 异步提交出错时不记为已提醒，下次再试；在途时退出，重启后也会重新提醒。
    #[test]
    fn failed_or_interrupted_notice_is_retried() {
        let (mut u, mut host) = rig("notice-retry", "1.0.0");
        u.on_tick(true, 1, &mut host);
        u.on_fetched(Ok(r#"{"tag_name":"v1.1.0"}"#.into()), 1);
        host.update_notice_reply = Some(Notice::Pending);
        u.notify_if_new(true, Lang::Zh, &mut host);
        u.on_notice_done(false);
        u.notify_if_new(true, Lang::Zh, &mut host);
        assert_eq!(host.update_notices.len(), 2, "出错后再试");
        let mut restarted = Updater::load(record_path("notice-retry"), "1.0.0");
        restarted.notify_if_new(true, Lang::Zh, &mut host);
        assert_eq!(host.update_notices.len(), 3, "在途时退出，重启后重新提醒");
    }

    #[test]
    fn result_after_disabling_records_without_prompt() {
        let (mut u, mut host) = rig("late", "1.0.0");
        u.on_tick(true, 1, &mut host);
        u.on_fetched(Ok(r#"{"tag_name":"v1.1.0"}"#.into()), 1);
        u.notify_if_new(false, Lang::Zh, &mut host);
        assert!(host.update_notices.is_empty());
        assert_eq!(u.available(false), None);
        assert_eq!(u.status().last_check, Some(1));
    }

    #[test]
    fn unwritable_record_still_notifies_once() {
        // 父目录位置是一个普通文件，建目录与写文件都会失败。
        let blocker = record_path("unwritable");
        let dir = blocker.parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(&blocker, "").unwrap();
        let mut u = Updater::load(blocker.join("update.json"), "1.0.0");
        let mut host = FakeHost::default();
        u.on_tick(true, 1, &mut host);
        assert!(u.on_fetched(Ok(r#"{"tag_name":"v1.1.0"}"#.into()), 1));
        u.notify_if_new(true, Lang::Zh, &mut host);
        u.notify_if_new(true, Lang::Zh, &mut host);
        assert_eq!(host.update_notices.len(), 1);
    }
}
