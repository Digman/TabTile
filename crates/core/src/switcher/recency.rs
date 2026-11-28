//! 最近使用记录：窗口与应用各自的最近使用先后和窗口首次出现的先后，供“最近使用”“创建时间”排序。

use std::collections::HashMap;

use super::model::{AppId, Snapshot};
use crate::repeat::WindowKey;

/// 窗口记录条数上限，超出时淘汰最久未用的。
pub const MAX_WINDOWS: usize = 512;
/// 应用记录条数上限，超出时淘汰最久未用的。
pub const MAX_APPS: usize = 256;

#[derive(Clone, Copy, Debug)]
struct WindowEntry {
    used: Option<u64>,
    seen: u64,
}

/// 最近使用记录。所有序号来自同一个递增计数器，数值越大越新。
#[derive(Debug, Default)]
pub struct Recency {
    clock: u64,
    windows: HashMap<WindowKey, WindowEntry>,
    apps: HashMap<AppId, u64>,
}

impl Recency {
    /// 新建空记录。
    pub fn new() -> Self {
        Self::default()
    }

    /// 窗口成为焦点：记为最近使用；第一次见到时同时记首见序号。
    pub fn touch_window(&mut self, key: WindowKey) {
        let now = self.tick();
        let e = self.windows.entry(key).or_insert(WindowEntry {
            used: None,
            seen: now,
        });
        e.used = Some(now);
        if self.windows.len() > MAX_WINDOWS {
            let oldest = self
                .windows
                .iter()
                .min_by_key(|(_, e)| e.used.unwrap_or(e.seen))
                .map(|(k, _)| *k);
            if let Some(k) = oldest {
                self.windows.remove(&k);
            }
        }
    }

    /// 应用成为前台：记为最近使用。
    pub fn touch_app(&mut self, app: &str) {
        let now = self.tick();
        self.apps.insert(app.to_owned(), now);
        if self.apps.len() > MAX_APPS {
            let oldest = self
                .apps
                .iter()
                .min_by_key(|(_, t)| **t)
                .map(|(a, _)| a.clone());
            if let Some(a) = oldest {
                self.apps.remove(&a);
            }
        }
    }

    /// 用一次快照同步：给新出现的窗口记首见序号（越靠前的越新），删除快照里已没有的窗口与应用。
    pub fn observe(&mut self, snap: &Snapshot) {
        for w in snap.windows.iter().rev() {
            if !self.windows.contains_key(&w.key) {
                let now = self.tick();
                self.windows.insert(
                    w.key,
                    WindowEntry {
                        used: None,
                        seen: now,
                    },
                );
            }
        }
        self.windows
            .retain(|k, _| snap.windows.iter().any(|w| w.key == *k));
        self.apps.retain(|a, _| {
            snap.windows.iter().any(|w| w.app == *a)
                || snap.windowless_apps.iter().any(|w| w.app == *a)
        });
    }

    /// 删除一个窗口的记录。
    pub fn forget_window(&mut self, key: WindowKey) {
        self.windows.remove(&key);
    }

    /// 删除一个应用的应用级记录（不影响它的窗口）。
    pub fn forget_app(&mut self, app: &str) {
        self.apps.remove(app);
    }

    /// 窗口最近一次使用的序号；从未使用过为 None。
    pub fn window_used(&self, key: WindowKey) -> Option<u64> {
        self.windows.get(&key).and_then(|e| e.used)
    }

    /// 窗口首次出现的序号；没有记录为 None。
    pub fn window_seen(&self, key: WindowKey) -> Option<u64> {
        self.windows.get(&key).map(|e| e.seen)
    }

    /// 应用最近一次成为前台的序号；没有记录为 None。
    pub fn app_used(&self, app: &str) -> Option<u64> {
        self.apps.get(app).copied()
    }

    /// 窗口与应用记录的总条数。
    pub fn len(&self) -> usize {
        self.windows.len() + self.apps.len()
    }

    /// 下一个序号。
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// 是否没有任何记录。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::switcher::model::{AppRecord, WindowRecord};

    fn win(key: WindowKey, app: &str) -> WindowRecord {
        WindowRecord {
            key,
            pid: 1,
            app: app.into(),
            app_name: app.into(),
            icon_path: String::new(),
            title: String::new(),
            minimized: false,
            fullscreen: false,
            app_hidden: false,
            on_current_desktop: Some(true),
            display: Some(0),
            size: (0, 0),
        }
    }

    #[test]
    fn recency_cap_and_forget() {
        let mut r = Recency::new();
        r.touch_window(1);
        r.touch_window(2);
        r.touch_app("a");
        assert!(r.window_used(2) > r.window_used(1));
        assert_eq!(r.len(), 3);

        // observe：新窗口 3 记首见，快照外的窗口 1 与应用 a 被删除。
        let snap = Snapshot {
            windows: vec![win(3, "b"), win(2, "b")],
            windowless_apps: vec![AppRecord {
                pid: 9,
                app: "c".into(),
                app_name: "C".into(),
                icon_path: String::new(),
            }],
            ..Default::default()
        };
        r.observe(&snap);
        assert_eq!(r.window_used(1), None);
        assert_eq!(r.app_used("a"), None);
        assert!(r.window_seen(3).is_some());
        assert_eq!(r.window_used(3), None);
        assert!(r.window_used(2).is_some());

        // forget_window 只删该窗口；forget_app 只删应用级记录。
        r.touch_app("b");
        r.forget_window(3);
        assert_eq!(r.window_seen(3), None);
        assert!(r.window_seen(2).is_some());
        r.forget_app("b");
        assert_eq!(r.app_used("b"), None);
        assert!(r.window_used(2).is_some());

        // 上限：第 513 个窗口挤掉最久未用的。
        let mut r = Recency::new();
        for k in 0..(MAX_WINDOWS as u64 + 1) {
            r.touch_window(k);
        }
        assert_eq!(r.len(), MAX_WINDOWS);
        assert_eq!(r.window_used(0), None);
        assert!(r.window_used(MAX_WINDOWS as u64).is_some());
        let mut r = Recency::new();
        for k in 0..(MAX_APPS + 1) {
            r.touch_app(&k.to_string());
        }
        assert_eq!(r.len(), MAX_APPS);
        assert_eq!(r.app_used("0"), None);
    }

    #[test]
    fn observe_marks_front_windows_newer() {
        let mut r = Recency::new();
        r.observe(&Snapshot {
            windows: vec![win(1, "a"), win(2, "a")],
            ..Default::default()
        });
        assert!(r.window_seen(1) > r.window_seen(2));
        // 之后出现的窗口比之前的都新。
        r.observe(&Snapshot {
            windows: vec![win(1, "a"), win(2, "a"), win(3, "a")],
            ..Default::default()
        });
        assert!(r.window_seen(3) > r.window_seen(1));
    }
}
