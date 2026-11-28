//! 由快照和一套设置建出切换器列表：过滤、分组（正常组、末尾组）、排序、角标。

use std::cmp::Reverse;

use super::model::{Badge, Item, ItemId, Snapshot, WindowRecord};
use super::recency::Recency;
use super::{AppScope, DesktopScope, Order, Placement, ScreenScope, SwitcherSet, app_matches};

/// 打开切换器时冻结的上下文。
#[derive(Clone, Copy, Debug)]
pub struct ListContext<'a> {
    /// 打开时的前台应用。
    pub frontmost_app: Option<&'a str>,
    /// 浮层所在显示器的下标。
    pub switcher_display: Option<usize>,
    /// 设为隐藏的例外应用名。
    pub hidden_apps: &'a [String],
}

/// 按这套设置的应用、屏幕与桌面范围过滤，按最小化、隐藏、全屏的放置规则分到正常组或末尾组，再排序并标角标。
pub fn build_list(
    snap: &Snapshot,
    set: &SwitcherSet,
    ctx: &ListContext,
    recency: &Recency,
) -> Vec<Item> {
    let app_ok = |app: &str| {
        let in_scope = match (set.apps, ctx.frontmost_app) {
            (AppScope::All, _) | (AppScope::Others, None) => true,
            (AppScope::Current, front) => front == Some(app),
            (AppScope::Others, Some(front)) => front != app,
        };
        in_scope && !ctx.hidden_apps.iter().any(|h| app_matches(app, h))
    };
    let mut normal = Vec::new();
    let mut end = Vec::new();
    for w in &snap.windows {
        if !app_ok(&w.app)
            || (set.screens == ScreenScope::SwitcherScreen
                && (w.display.is_none() || w.display != ctx.switcher_display))
            || (set.desktops == DesktopScope::Current && w.on_current_desktop != Some(true))
        {
            continue;
        }
        let placement = [
            (w.minimized, set.minimized),
            (w.app_hidden, set.hidden),
            (w.fullscreen, set.fullscreen),
        ]
        .into_iter()
        .filter(|(hit, _)| *hit)
        .map(|(_, p)| p)
        .max_by_key(|p| match p {
            Placement::Show => 0,
            Placement::End => 1,
            Placement::Hide => 2,
        })
        .unwrap_or(Placement::Show);
        let item = Item {
            id: ItemId::Window(w.key),
            app: w.app.clone(),
            app_name: w.app_name.clone(),
            icon_path: w.icon_path.clone(),
            title: w.title.clone(),
            badge: badge_of(w),
            windowless: false,
            size: Some(w.size),
            capturable: !w.minimized && !w.app_hidden,
            other_desktop: w.on_current_desktop == Some(false),
        };
        match placement {
            Placement::Show => normal.push(item),
            Placement::End => end.push(item),
            Placement::Hide => {}
        }
    }
    sort_windows(&mut normal, set.order, recency);
    sort_windows(&mut end, set.order, recency);

    let mut windowless: Vec<Item> = snap
        .windowless_apps
        .iter()
        .filter(|a| set.windowless != Placement::Hide && app_ok(&a.app))
        .map(|a| Item {
            id: ItemId::App(a.pid),
            app: a.app.clone(),
            app_name: a.app_name.clone(),
            icon_path: a.icon_path.clone(),
            title: String::new(),
            badge: None,
            windowless: true,
            size: None,
            capturable: false,
            other_desktop: false,
        })
        .collect();
    windowless.sort_by_key(|i| Reverse(recency.app_used(&i.app)));

    let mut out = normal;
    if set.windowless == Placement::Show {
        out.append(&mut windowless);
        out.append(&mut end);
    } else {
        out.append(&mut end);
        out.append(&mut windowless);
    }
    out
}

/// 按排序方式稳定排序一组窗口项；没有记录的保持快照顺序排在后面。
fn sort_windows(items: &mut [Item], order: Order, recency: &Recency) {
    let key = |i: &Item| match i.id {
        ItemId::Window(k) => k,
        ItemId::App(_) => unreachable!("只排序窗口项"),
    };
    match order {
        Order::Recent => items.sort_by_key(|i| Reverse(recency.window_used(key(i)))),
        Order::Created => items.sort_by_key(|i| Reverse(recency.window_seen(key(i)))),
        Order::Name => {
            items.sort_by_cached_key(|i| (i.app_name.to_lowercase(), i.title.to_lowercase()))
        }
    }
}

/// 窗口的角标：全屏 > 最小化 > 已隐藏 > 其他桌面；桌面归属未知时不挂“其他桌面”。
pub fn badge_of(w: &WindowRecord) -> Option<Badge> {
    if w.fullscreen {
        Some(Badge::Fullscreen)
    } else if w.minimized {
        Some(Badge::Minimized)
    } else if w.app_hidden {
        Some(Badge::Hidden)
    } else if w.on_current_desktop == Some(false) {
        Some(Badge::OtherDesktop)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repeat::WindowKey;
    use crate::switcher::model::AppRecord;
    use crate::switcher::tests::set_with;

    const A1: WindowKey = 1;
    const A2: WindowKey = 2;
    const B: WindowKey = 3;
    const M: WindowKey = 4;
    const F: WindowKey = 5;
    const O: WindowKey = 6;
    const U: WindowKey = 7;
    const N: u32 = 20;

    fn win(key: WindowKey, app: &str, pid: u32) -> WindowRecord {
        WindowRecord {
            key,
            pid,
            app: app.into(),
            app_name: app.to_uppercase(),
            icon_path: String::new(),
            title: format!("w{key}"),
            minimized: false,
            fullscreen: false,
            app_hidden: false,
            on_current_desktop: Some(true),
            display: Some(0),
            size: (0, 0),
        }
    }

    /// 快照：A1、A2（应用 a，pid 10）、B、M（最小化）、F（全屏）、O（其他桌面）、U（桌面未知），无窗口应用 N。
    fn snap() -> Snapshot {
        let mut m = win(M, "m", 13);
        m.minimized = true;
        let mut f = win(F, "f", 14);
        f.fullscreen = true;
        let mut o = win(O, "o", 15);
        o.on_current_desktop = Some(false);
        let mut u = win(U, "u", 16);
        u.on_current_desktop = None;
        Snapshot {
            windows: vec![
                win(A1, "a", 10),
                win(A2, "a", 10),
                win(B, "com.b", 11),
                m,
                f,
                o,
                u,
            ],
            windowless_apps: vec![AppRecord {
                pid: N,
                app: "n".into(),
                app_name: "N".into(),
                icon_path: String::new(),
            }],
            frontmost_app: Some("a".into()),
            focused_window: Some(A1),
        }
    }

    fn ctx(frontmost: Option<&str>) -> ListContext<'_> {
        ListContext {
            frontmost_app: frontmost,
            switcher_display: Some(0),
            hidden_apps: &[],
        }
    }

    fn ids(items: &[Item]) -> Vec<ItemId> {
        items.iter().map(|i| i.id.clone()).collect()
    }

    fn w(keys: &[WindowKey]) -> Vec<ItemId> {
        keys.iter().map(|k| ItemId::Window(*k)).collect()
    }

    fn with_n(mut v: Vec<ItemId>) -> Vec<ItemId> {
        v.push(ItemId::App(N));
        v
    }

    #[test]
    fn default_set_lists_everything_recent_first() {
        let mut r = Recency::new();
        r.touch_window(B);
        r.touch_window(A2);
        let items = build_list(&snap(), &set_with("alt+tab"), &ctx(Some("a")), &r);
        assert_eq!(ids(&items), with_n(w(&[A2, B, A1, M, F, O, U])));
        assert!(items.last().unwrap().windowless);
        assert!(!items[0].windowless);
    }

    #[test]
    fn unknown_windows_follow_snapshot_order() {
        let items = build_list(
            &snap(),
            &set_with("alt+tab"),
            &ctx(Some("a")),
            &Recency::new(),
        );
        assert_eq!(ids(&items), with_n(w(&[A1, A2, B, M, F, O, U])));
    }

    #[test]
    fn apps_scope_uses_frozen_frontmost() {
        let r = Recency::new();
        let mut set = set_with("alt+tab");
        set.apps = AppScope::Current;
        assert_eq!(
            ids(&build_list(&snap(), &set, &ctx(Some("a")), &r)),
            w(&[A1, A2])
        );
        assert!(build_list(&snap(), &set, &ctx(None), &r).is_empty());
        set.apps = AppScope::Others;
        assert_eq!(
            ids(&build_list(&snap(), &set, &ctx(Some("a")), &r)),
            with_n(w(&[B, M, F, O, U]))
        );
        assert_eq!(
            ids(&build_list(&snap(), &set, &ctx(None), &r)),
            with_n(w(&[A1, A2, B, M, F, O, U]))
        );
    }

    #[test]
    fn switcher_screen_only() {
        let mut s = snap();
        s.windows[2].display = Some(1);
        s.windows[3].display = None;
        let mut set = set_with("alt+tab");
        set.screens = ScreenScope::SwitcherScreen;
        let items = build_list(&s, &set, &ctx(Some("a")), &Recency::new());
        assert_eq!(ids(&items), with_n(w(&[A1, A2, F, O, U])));
    }

    #[test]
    fn current_desktop_needs_confirmation() {
        let r = Recency::new();
        let mut set = set_with("alt+tab");
        set.desktops = DesktopScope::Current;
        let items = build_list(&snap(), &set, &ctx(Some("a")), &r);
        assert_eq!(ids(&items), with_n(w(&[A1, A2, B, M, F])));
        set.desktops = DesktopScope::All;
        let items = build_list(&snap(), &set, &ctx(Some("a")), &r);
        let u = items.iter().find(|i| i.id == ItemId::Window(U)).unwrap();
        assert_eq!(u.badge, None);
        // 冷缓存：全部未知时只列当前桌面的套为空（无窗口应用不受桌面过滤影响，设为不显示以单看窗口）。
        let mut cold = snap();
        for w in &mut cold.windows {
            w.on_current_desktop = None;
        }
        set.desktops = DesktopScope::Current;
        set.windowless = Placement::Hide;
        assert!(build_list(&cold, &set, &ctx(Some("a")), &r).is_empty());
    }

    #[test]
    fn placement_end_and_hide() {
        let r = Recency::new();
        let mut set = set_with("alt+tab");
        set.minimized = Placement::End;
        set.fullscreen = Placement::Hide;
        // 末尾组排在无窗口应用（End）之前。
        assert_eq!(
            ids(&build_list(&snap(), &set, &ctx(Some("a")), &r)),
            with_n(w(&[A1, A2, B, O, U, M]))
        );
        // 最小化且所属应用隐藏：hidden=Hide 比 minimized=End 更严，去掉。
        let mut s = snap();
        s.windows[3].app_hidden = true;
        set.hidden = Placement::Hide;
        assert_eq!(
            ids(&build_list(&s, &set, &ctx(Some("a")), &r)),
            with_n(w(&[A1, A2, B, O, U]))
        );
    }

    #[test]
    fn windowless_show_end_hide() {
        let mut set = set_with("alt+tab");
        set.minimized = Placement::End;
        let r = Recency::new();
        set.windowless = Placement::Show;
        let mut want = w(&[A1, A2, B, F, O, U]);
        want.push(ItemId::App(N));
        want.push(ItemId::Window(M));
        assert_eq!(ids(&build_list(&snap(), &set, &ctx(Some("a")), &r)), want);
        set.windowless = Placement::End;
        assert_eq!(
            ids(&build_list(&snap(), &set, &ctx(Some("a")), &r)),
            with_n(w(&[A1, A2, B, F, O, U, M]))
        );
        set.windowless = Placement::Hide;
        assert_eq!(
            ids(&build_list(&snap(), &set, &ctx(Some("a")), &r)),
            w(&[A1, A2, B, F, O, U, M])
        );
        // Show 时按应用最近使用排序。
        let mut s = snap();
        s.windowless_apps.push(AppRecord {
            pid: 21,
            app: "p".into(),
            app_name: "P".into(),
            icon_path: String::new(),
        });
        let mut r = Recency::new();
        r.touch_app("p");
        set.windowless = Placement::Show;
        set.minimized = Placement::Show;
        let items = build_list(&s, &set, &ctx(Some("a")), &r);
        let tail: Vec<_> = ids(&items).into_iter().rev().take(2).collect();
        assert_eq!(tail, vec![ItemId::App(N), ItemId::App(21)]);
    }

    #[test]
    fn order_created_and_name() {
        let mut r = Recency::new();
        let mut s = snap();
        s.windows.truncate(3);
        r.observe(&s);
        // 后出现的 D 最新。
        let mut d = win(8, "d", 17);
        d.title = "Alpha".into();
        s.windows.push(d);
        r.observe(&s);
        let mut set = set_with("alt+tab");
        set.order = Order::Created;
        set.windowless = Placement::Hide;
        assert_eq!(
            ids(&build_list(&s, &set, &ctx(Some("a")), &r)),
            w(&[8, A1, A2, B])
        );
        set.order = Order::Name;
        // 按应用名、标题不区分大小写：A(w1)、A(w2)、COM.B、D。
        assert_eq!(
            ids(&build_list(&s, &set, &ctx(Some("a")), &r)),
            w(&[A1, A2, B, 8])
        );
    }

    #[test]
    fn badge_priority_and_unknown_desktop() {
        let s = snap();
        let mut fm = s.windows[4].clone();
        fm.minimized = true;
        assert_eq!(badge_of(&fm), Some(Badge::Fullscreen));
        assert_eq!(badge_of(&s.windows[3]), Some(Badge::Minimized));
        let mut h = s.windows[0].clone();
        h.app_hidden = true;
        h.on_current_desktop = Some(false);
        assert_eq!(badge_of(&h), Some(Badge::Hidden));
        assert_eq!(badge_of(&s.windows[5]), Some(Badge::OtherDesktop));
        assert_eq!(badge_of(&s.windows[6]), None);
        assert_eq!(badge_of(&s.windows[0]), None);
    }

    #[test]
    fn hidden_apps_excluded() {
        let hidden = ["COM.B".to_string()];
        let c = ListContext {
            hidden_apps: &hidden,
            ..ctx(Some("a"))
        };
        let items = build_list(&snap(), &set_with("alt+tab"), &c, &Recency::new());
        assert!(!ids(&items).contains(&ItemId::Window(B)));
        assert_eq!(items.len(), 7);
    }
}
