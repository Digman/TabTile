//! 由快照和一套设置建出切换器列表：过滤、分组（正常组、末尾组）、排序、角标。

use std::cmp::Reverse;

use super::model::{Badge, Item, ItemId, Snapshot, WindowRecord};
use super::recency::Recency;
use super::{AppScope, DesktopScope, Order, Placement, ScreenScope, SwitcherSet, app_matches};
use crate::repeat::WindowKey;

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

/// 按这套设置的应用、屏幕与桌面范围过滤，按最小化、隐藏、全屏的放置规则分到正常组或末尾组，再排序并标角标；
/// 开启合并且应用范围不是“当前应用”时，最后把同一应用的窗口合并为一项（见 `merge_apps`）。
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
            windows: 1,
            by_app: false,
            raise_also: Vec::new(),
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
            windows: 0,
            by_app: false,
            raise_also: Vec::new(),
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
    if set.group_by_app && set.apps != AppScope::Current {
        out = merge_apps(out, snap, recency);
    }
    out
}

/// 把同一应用（标识非空）的窗口项合并为一项，放在该应用第一个窗口项的位置；无窗口应用项与标识为空的窗口项原样保留。
/// 合并项取代表窗口的内容，代表窗口为最近用过的未最小化窗口（全部最小化时在全部窗口里取，没有记录或相同时取靠前的）；
/// `raise_also` 为其余未最小化、不确定在其他桌面的窗口，按快照顺序，代表窗口不确定在当前桌面时为空
/// （切换会去到代表窗口所在的桌面，原桌面的窗口不必提前）。
fn merge_apps(items: Vec<Item>, snap: &Snapshot, recency: &Recency) -> Vec<Item> {
    let key = |i: &Item| match i.id {
        ItemId::Window(k) => k,
        ItemId::App(_) => unreachable!("只合并窗口项"),
    };
    let record = |k: WindowKey| snap.windows.iter().find(|w| w.key == k);
    let minimized = |i: &Item| record(key(i)).is_some_and(|w| w.minimized);
    // 每组的第一个成员先占住位置，组收齐后再换成合并项。
    let mut out = Vec::new();
    let mut groups: Vec<(usize, Vec<Item>)> = Vec::new();
    for item in items {
        if item.windowless || item.app.is_empty() {
            out.push(item);
        } else if let Some((_, members)) = groups.iter_mut().find(|(_, m)| m[0].app == item.app) {
            members.push(item);
        } else {
            groups.push((out.len(), vec![item.clone()]));
            out.push(item);
        }
    }
    for (at, members) in groups {
        let all_minimized = members.iter().all(minimized);
        // max_by_key 取最后一个最大值，倒着找才是相同时取靠前的。
        let rep = members
            .iter()
            .filter(|i| all_minimized || !minimized(i))
            .rev()
            .max_by_key(|i| recency.window_used(key(i)))
            .map(key)
            .expect("组内至少一个窗口");
        let raise_also = if record(rep).is_some_and(|w| w.on_current_desktop == Some(true)) {
            snap.windows
                .iter()
                .filter(|w| {
                    w.key != rep
                        && !w.minimized
                        && w.on_current_desktop != Some(false)
                        && members.iter().any(|i| key(i) == w.key)
                })
                .map(|w| w.key)
                .collect()
        } else {
            Vec::new()
        };
        let windows = members.len();
        let mut item = members
            .into_iter()
            .find(|i| key(i) == rep)
            .expect("代表窗口在组内");
        item.windows = windows;
        item.by_app = true;
        item.raise_also = raise_also;
        out[at] = item;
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

    fn grouped() -> SwitcherSet {
        let mut s = set_with("cmd+tab");
        s.group_by_app = true;
        s
    }

    fn of_app<'a>(items: &'a [Item], app: &str) -> Vec<&'a Item> {
        items.iter().filter(|i| i.app == app).collect()
    }

    #[test]
    fn group_merges_windows_of_same_app() {
        let items = build_list(&snap(), &grouped(), &ctx(Some("a")), &Recency::default());
        let a = of_app(&items, "a");
        assert_eq!(a.len(), 1);
        assert_eq!(
            (a[0].id.clone(), a[0].windows, a[0].by_app),
            (ItemId::Window(A1), 2, true)
        );
        assert_eq!(a[0].raise_also, vec![A2]);
        assert!(
            items
                .iter()
                .filter(|i| i.app != "a" && !i.windowless)
                .all(|i| i.windows == 1 && i.by_app && i.raise_also.is_empty())
        );
        assert!(
            items
                .iter()
                .filter(|i| i.windowless)
                .all(|i| i.windows == 0 && !i.by_app)
        );
    }

    #[test]
    fn group_off_or_current_app_scope_keeps_every_window() {
        let plain = build_list(
            &snap(),
            &set_with("cmd+tab"),
            &ctx(Some("a")),
            &Recency::default(),
        );
        assert_eq!(of_app(&plain, "a").len(), 2);
        assert!(plain.iter().all(|i| !i.by_app && i.raise_also.is_empty()));
        let mut cur = grouped();
        cur.apps = AppScope::Current;
        let items = build_list(&snap(), &cur, &ctx(Some("a")), &Recency::default());
        assert_eq!(of_app(&items, "a").len(), 2);
    }

    #[test]
    fn group_others_scope_excludes_frontmost_and_merges_the_rest() {
        let mut s = snap();
        s.windows.push(win(40, "com.b", 11));
        let mut others = grouped();
        others.apps = AppScope::Others;
        let items = build_list(&s, &others, &ctx(Some("a")), &Recency::default());
        assert!(of_app(&items, "a").is_empty());
        let b = of_app(&items, "com.b");
        assert_eq!((b.len(), b[0].windows), (1, 2));
    }

    #[test]
    fn group_representative_is_most_recent_and_sits_at_first_member() {
        // 名称排序：A1 标题 "aa" 排在 A2 "zz" 前；最近用过的是 A2。
        let mut s = snap();
        s.windows[0].title = "aa".into();
        s.windows[1].title = "zz".into();
        let mut r = Recency::default();
        r.observe(&s);
        r.touch_window(A1);
        r.touch_window(A2);
        let mut by_name = grouped();
        by_name.order = Order::Name;
        let plain = {
            let mut p = by_name.clone();
            p.group_by_app = false;
            build_list(&s, &p, &ctx(Some("a")), &r)
        };
        let first_a = plain.iter().position(|i| i.app == "a").unwrap();
        let items = build_list(&s, &by_name, &ctx(Some("a")), &r);
        let at = items.iter().position(|i| i.app == "a").unwrap();
        assert_eq!(at, first_a);
        assert_eq!(
            (items[at].id.clone(), items[at].title.as_str()),
            (ItemId::Window(A2), "zz")
        );
        assert_eq!(items[at].raise_also, vec![A1]);
    }

    #[test]
    fn group_position_with_other_app_between_members() {
        // 创建顺序：A2 最新、B 次之、A1 最旧，列表为 A2、B、A1；最近用过的是 A1。合并项在 A2 的位置，由 A1 代表，B 紧随其后。
        // `touch_window` 第一次见到窗口时同时记首见序号（不用 `observe`：它会删掉快照里没有的窗口）。
        let s = snap();
        let mut r = Recency::default();
        for k in [A1, B, A2, A1] {
            r.touch_window(k);
        }
        let mut created = grouped();
        created.order = Order::Created;
        let items = build_list(&s, &created, &ctx(Some("a")), &r);
        assert_eq!(
            (items[0].id.clone(), items[0].windows),
            (ItemId::Window(A1), 2)
        );
        assert_eq!(items[1].id, ItemId::Window(B));
        assert_eq!(items[0].raise_also, vec![A2]);
    }

    #[test]
    fn group_raise_skips_minimized_and_other_desktop_in_snapshot_order() {
        // 应用 a（快照顺序）：A1 最小化、A2、30 在其他桌面、31、32、33 桌面归属未知；先用过 31、再用过 32。
        // 列表按最近使用为 32、31、其余；`raise_also` 必须按快照顺序，而不是列表顺序。
        let mut s = snap();
        s.windows[0].minimized = true;
        let mut a3 = win(30, "a", 10);
        a3.on_current_desktop = Some(false);
        let mut a6 = win(33, "a", 10);
        a6.on_current_desktop = None;
        s.windows
            .extend([a3, win(31, "a", 10), win(32, "a", 10), a6]);
        let mut r = Recency::default();
        r.observe(&s);
        r.touch_window(31);
        r.touch_window(32);
        let items = build_list(&s, &grouped(), &ctx(Some("a")), &r);
        let a = of_app(&items, "a");
        assert_eq!((a[0].id.clone(), a[0].windows), (ItemId::Window(32), 6));
        assert_eq!(a[0].raise_also, vec![A2, 31, 33]);
    }

    #[test]
    fn group_all_minimized_uses_most_recent_and_raises_none() {
        let mut s = snap();
        s.windows[0].minimized = true;
        s.windows[1].minimized = true;
        let mut r = Recency::default();
        r.observe(&s);
        r.touch_window(A2);
        let items = build_list(&s, &grouped(), &ctx(Some("a")), &r);
        let a = of_app(&items, "a");
        assert_eq!(
            (a[0].id.clone(), a[0].windows, a[0].raise_also.len()),
            (ItemId::Window(A2), 2, 0)
        );
    }

    #[test]
    fn group_ignores_hidden_and_merges_end_windows_at_first_position() {
        // 最小化“不显示”：A1 不计入。最小化“排在末尾”：A1 在末尾组，合并项留在 A2 的正常组位置，排在 B 之前。
        let mut s = snap();
        s.windows[0].minimized = true;
        let mut hide = grouped();
        hide.minimized = Placement::Hide;
        let items = build_list(&s, &hide, &ctx(Some("a")), &Recency::default());
        let a = of_app(&items, "a");
        assert_eq!((a[0].id.clone(), a[0].windows), (ItemId::Window(A2), 1));
        let mut end = grouped();
        end.minimized = Placement::End;
        let items = build_list(&s, &end, &ctx(Some("a")), &Recency::default());
        assert_eq!(of_app(&items, "a").len(), 1);
        let at = items.iter().position(|i| i.app == "a").unwrap();
        assert_eq!(
            (items[at].id.clone(), items[at].windows),
            (ItemId::Window(A2), 2)
        );
        assert!(
            at < items
                .iter()
                .position(|i| i.id == ItemId::Window(B))
                .unwrap()
        );
    }

    #[test]
    fn group_representative_off_current_desktop_raises_none() {
        // 最近用过的 A2 在其他桌面或归属未知：由它代表（切换会去它所在的桌面），不提前 A1。
        for desk in [Some(false), None] {
            let mut s = snap();
            s.windows[1].on_current_desktop = desk;
            let mut r = Recency::default();
            r.observe(&s);
            r.touch_window(A2);
            let items = build_list(&s, &grouped(), &ctx(Some("a")), &r);
            let a = of_app(&items, "a");
            assert_eq!((a[0].id.clone(), a[0].windows), (ItemId::Window(A2), 2));
            assert!(a[0].raise_also.is_empty(), "{desk:?}");
        }
    }

    #[test]
    fn group_never_merges_empty_app() {
        let mut s = snap();
        s.windows.extend([win(50, "", 20), win(51, "", 21)]);
        let items = build_list(&s, &grouped(), &ctx(Some("a")), &Recency::default());
        let empty = of_app(&items, "");
        assert_eq!(empty.len(), 2);
        assert!(
            empty
                .iter()
                .all(|i| i.windows == 1 && !i.by_app && i.raise_also.is_empty())
        );
    }
}
