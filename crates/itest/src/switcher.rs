//! `switcher` 子命令：启动常驻程序，用真实的按键驱动切换器，从常驻程序的日志与窗口状态核对端到端行为，
//! 并记录资源占用。所有等待都有上限：就绪 5 秒，动作 1 秒。平台差异在本文件的 `plat` 子模块（宿主、按键、前台、浮层、资源）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tabtile_core::config::{Config, save_atomic};
use tabtile_core::switcher::{Exception, NoIntercept, OnRelease};

use crate::harness;
use crate::{Cases, out};

/// 用英文配置和可控窗口数据走生产浮层建模与原生绘制路径，给宿主留出截取单窗、多窗画面的时间。
pub(crate) fn english_overlay_cases(c: &mut Cases) {
    use tabtile_core::config::Language;
    use tabtile_core::i18n::resolve;
    use tabtile_core::switcher::{Badge, Item, ItemId, Session, columns, overlay_model};

    let Some(display) = harness::on_main(|_| tabtile_platform::displays())
        .into_iter()
        .next()
    else {
        c.check("english-overlay-display", false, "没有显示器");
        return;
    };
    let cfg = Config {
        language: Language::En,
        ..Config::default()
    };
    let lang = resolve(cfg.language, &[]);
    let set = &cfg.switcher.sets[0];
    for (name, count) in [("english-overlay-one", 1), ("english-overlay-many", 3)] {
        let items = [
            ("Notes", "Meeting Notes"),
            ("Browser", "Favorites"),
            ("Files", "Downloads"),
        ]
        .into_iter()
        .take(count)
        .enumerate()
        .map(|(index, (app, title))| Item {
            id: ItemId::Window(1 + index as u64),
            app: app.into(),
            app_name: app.into(),
            icon_path: String::new(),
            title: title.into(),
            badge: (index == 1).then_some(Badge::Minimized),
            windowless: false,
            size: Some((800, 600)),
            capturable: false,
            other_desktop: false,
            windows: 1,
            by_app: false,
            raise_also: Vec::new(),
        })
        .collect();
        let session =
            Session::open(items, false, false, columns(&display, count)).expect("至少一项");
        let model = overlay_model(
            &session,
            set.show_hints,
            cfg!(windows),
            &display,
            set.style,
            lang,
        );
        let shown =
            harness::on_main(move |ctl| ctl.show_overlay(&model, &vec![None; count]).is_some());
        c.check(name, shown, format!("language=en windows={count}"));
        if shown {
            out!("overlay: capture-{name}");
            std::thread::sleep(Duration::from_secs(4));
        }
        harness::on_main(|ctl| ctl.hide_overlay());
    }
}

/// 合并项的窗口数（英文与中文界面各一轮，中文用例名加 `-zh`）：走生产浮层建模，三种样式各显示几秒，给宿主留出截图时间。
/// 覆盖一位与两位窗口数、单窗口项不画数字、窗口数与 Minimized / Other Desktop 角标并排、
/// 超长应用名（缩略图选中卡先省略应用名）与最窄的缩略图卡片；预览一律退回图标。
pub(crate) fn grouped_overlay_cases(c: &mut Cases) {
    use tabtile_core::i18n::Lang;
    use tabtile_core::switcher::{
        Badge, Item, ItemId, Session, Style, columns, overlay_model, style_layout,
    };

    let Some(display) = harness::on_main(|_| tabtile_platform::displays())
        .into_iter()
        .next()
    else {
        c.check("grouped-overlay-display", false, "没有显示器");
        return;
    };
    let items: Vec<Item> = [
        ("Files", 1, None, (800, 600)),
        ("Notes", 2, None, (800, 600)),
        ("Terminal", 12, Some(Badge::Minimized), (300, 900)),
        (
            "A Very Long Application Name",
            2,
            Some(Badge::OtherDesktop),
            (800, 600),
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (app, windows, badge, size))| Item {
        id: ItemId::Window(1 + index as u64),
        app: app.into(),
        app_name: app.into(),
        icon_path: String::new(),
        title: format!("{app} window"),
        badge,
        windowless: false,
        size: Some(size),
        capturable: false,
        other_desktop: badge == Some(Badge::OtherDesktop),
        windows,
        by_app: true,
        raise_also: Vec::new(),
    })
    .collect();
    let n = items.len();
    let session = Session::open(items, false, false, columns(&display, n)).expect("至少一项");
    for (lang, suffix) in [(Lang::En, ""), (Lang::Zh, "-zh")] {
        for (style, selected) in [
            (Style::Icons, 2),
            (Style::Thumbnails, 2),
            (Style::Thumbnails, 3),
            (Style::List, 3),
        ] {
            let mut model = overlay_model(&session, true, cfg!(windows), &display, style, lang);
            model.selected = selected;
            model.layout = style_layout(&model, 0, Some(selected));
            let name = format!("grouped-{style:?}-{selected}{suffix}").to_lowercase();
            let shown =
                harness::on_main(move |ctl| ctl.show_overlay(&model, &vec![None; n]).is_some());
            c.check(&name, shown, format!("language={lang:?}"));
            if shown {
                out!("overlay: capture-{name}");
                std::thread::sleep(Duration::from_secs(4));
            }
            harness::on_main(|ctl| ctl.hide_overlay());
        }
    }
}

/// 角标底板落点（中英文各一）：`icon-status-inside-cell` 图标样式的状态距格子右、下各 18、左边界不越过格子左 18，
/// 窗口数距右、上各 18；`thumb-narrow-name` 最窄缩略图卡片（外框 184、内宽 160，缩放 1.25）名称剩余宽度不足 28 时
/// 名称连同间距一起收起，否则名称占满剩余宽度，窗口数完整（状态取 Full Screen：英文剩余宽度落在 0 到 28 之间，
/// 中文“全屏”剩余宽度大于 28）。坐标在平台坐标（macOS 为点，Windows 为物理像素）里
/// 相对格子比较，期望值按缩放换算，允许 1 像素加取整误差（Windows 格子原点截断取整，合计 1.5）。
pub(crate) fn badge_layout_cases(c: &mut Cases) {
    use tabtile_core::i18n::Lang;
    use tabtile_core::switcher::{
        Badge, CARD_HEAD, CARD_MIN_INNER_W, CARD_PAD, Item, ItemId, Session, Style, TILE, columns,
        overlay_model, style_layout,
    };
    const TOL: f64 = 1.5;
    let Some(display) = harness::on_main(|_| tabtile_platform::displays())
        .into_iter()
        .next()
    else {
        c.check("badge-layout-display", false, "没有显示器");
        return;
    };
    let item = |app: &str, windows: usize, badge: Badge, size: (i32, i32)| Item {
        id: ItemId::Window(1),
        app: app.into(),
        app_name: app.into(),
        icon_path: String::new(),
        title: format!("{app} window"),
        badge: Some(badge),
        windowless: false,
        size: Some(size),
        capturable: false,
        other_desktop: badge == Badge::OtherDesktop,
        windows,
        by_app: true,
        raise_also: Vec::new(),
    };
    // 显示模型，取第 0 项的格子与角标（平台坐标），随后隐藏。
    let frames = |model: tabtile_core::switcher::OverlayModel| {
        harness::on_main(move |ctl| {
            let shown = ctl.show_overlay(&model, &[None]).is_some();
            let got = (
                tabtile_platform::overlay_tile_frame(0),
                tabtile_platform::overlay_badge_frames(0),
            );
            ctl.hide_overlay();
            shown.then_some(got)
        })
    };
    let near = |got: f64, want: f64| (got - want).abs() <= TOL;
    for (lang, tag) in [(Lang::Zh, "zh"), (Lang::En, "en")] {
        let name = format!("icon-status-inside-cell-{tag}");
        let session = Session::open(
            vec![item("Files", 3, Badge::OtherDesktop, (800, 600))],
            false,
            false,
            columns(&display, 1),
        )
        .expect("至少一项");
        let model = overlay_model(&session, true, cfg!(windows), &display, Style::Icons, lang);
        let k = if cfg!(windows) { model.scale } else { 1.0 };
        match frames(model) {
            Some((Some(t), b)) if b.len() == 2 => {
                let (tx, ty) = (f64::from(t.x), f64::from(t.y));
                let edge = |v: i32, w: i32| f64::from(v + w);
                let (s, n) = (&b[0], &b[1]);
                let pass = near(tx + TILE * k - edge(s.x, s.w), 18.0 * k)
                    && near(ty + TILE * k - edge(s.y, s.h), 18.0 * k)
                    && f64::from(s.x) >= tx + 18.0 * k - TOL
                    && near(tx + TILE * k - edge(n.x, n.w), 18.0 * k)
                    && near(f64::from(n.y) - ty, 18.0 * k);
                c.check(
                    &name,
                    pass,
                    format!("tile={t:?} status={s:?} count={n:?} k={k}"),
                );
            }
            other => c.check(&name, false, format!("没有画出格子与两个角标 {other:?}")),
        }
        let name = format!("thumb-narrow-name-{tag}");
        let session = Session::open(
            vec![item(
                "A Very Long Application Name",
                12,
                Badge::Fullscreen,
                (300, 900),
            )],
            false,
            false,
            columns(&display, 1),
        )
        .expect("至少一项");
        let mut model = overlay_model(
            &session,
            true,
            cfg!(windows),
            &display,
            Style::Thumbnails,
            lang,
        );
        model.scale = 1.25;
        model.layout = style_layout(&model, 0, Some(0));
        let card_w = model
            .layout
            .as_ref()
            .and_then(|l| l.items.first().cloned().flatten())
            .map(|b| b.frame.w);
        if card_w != Some(CARD_MIN_INNER_W + 2.0 * CARD_PAD) {
            c.check(&name, false, format!("卡片外框宽 {card_w:?}，不是最窄"));
            continue;
        }
        let k = if cfg!(windows) { model.scale } else { 1.0 };
        match frames(model) {
            Some((Some(t), b)) if b.len() == 2 => {
                // 换算到卡片局部逻辑坐标：整组在卡片内居中，状态右缘即组右缘。
                let local = |v: i32, o: i32| f64::from(v - o) / k;
                let (s, n) = (&b[0], &b[1]);
                let status_right = local(s.x + s.w, t.x);
                let (bw, cw) = (f64::from(s.w) / k, f64::from(n.w) / k);
                let gx = (CARD_MIN_INNER_W + 2.0 * CARD_PAD) - status_right;
                let name_part = local(n.x, t.x) - 6.0 - gx - CARD_HEAD;
                let room = CARD_MIN_INNER_W - CARD_HEAD - (6.0 + cw) - (6.0 + bw) - 8.0;
                let want = if room < 28.0 { 0.0 } else { 8.0 + room };
                let tol = TOL / k;
                let pass = (name_part - want).abs() <= 2.0 * tol && cw >= 22.0 - tol;
                c.check(
                    &name,
                    pass,
                    format!(
                        "name_part={name_part:.1} want={want:.1} room={room:.1} count_w={cw:.1} status_w={bw:.1}"
                    ),
                );
            }
            other => c.check(&name, false, format!("没有画出卡片与两个角标 {other:?}")),
        }
    }
}

/// 标签列表浮层（两平台共用）：用 `TabSession` 驱动生产建模与排布（上沿与控制器一样按首帧逻辑单位居中、之后沿用），
/// 逐个用例显示后核对画出的部件（`overlay_parts`）、可见行与面板的位置（见 `tabs_frame_check`），并截下面板。
/// 用例：`tabs-two-windows`（提示带“←→ 切换窗口”一段）、`tabs-72`（3 窗 72 个，选中第 40 个）、`tabs-long`（长标题、同名、空标题）、
/// `tabs-single`（无段头）、`tabs-groups`（组名胶囊、竖线与缩进）、`tabs-unknown-active`（不画对勾）、`tabs-entry`
/// （窗口项无序号、无对勾，段头无计数）、`tabs-confirm`、`tabs-after-close`（关掉一行后上沿不变、高度减一行）、
/// `fallback`（回退的窗口列表：先回退提示，提示消退后为带箭头的按键提示）。标题都是通用文字。
pub(crate) fn tabs_overlay_cases(c: &mut Cases) {
    use tabtile_core::i18n::{self, Lang};
    use tabtile_core::switcher::{
        ActionKey, Browser, Input, Item, ItemId, NavKey, OverlayModel, Session, Style, TAB_ROW_GAP,
        TAB_ROW_H, TabClose, TabId, TabInfo, TabOutput, TabRead, TabSession, TabStrip, TabsChrome,
        checked, columns, overlay_model, style_layout, tabs_layout, tabs_overlay_model,
    };

    let Some(display) = harness::on_main(|_| tabtile_platform::displays())
        .into_iter()
        .next()
    else {
        c.check("tabs-overlay-display", false, "没有显示器");
        return;
    };
    let tab = |id: u64, title: &str, active: Option<bool>| TabInfo {
        id: TabId(id),
        title: title.into(),
        active,
    };
    // 窗口 `key` 的标签，标题依次取 `titles`，第 `active` 个为当前。
    let strip = |key: u64, titles: &[String], active: Option<usize>| TabStrip {
        window: key,
        tabs: titles
            .iter()
            .enumerate()
            .map(|(i, t)| tab(key * 1000 + i as u64, t, Some(active == Some(i))))
            .collect(),
        entry: false,
    };
    let named =
        |name: &str, n: usize| -> Vec<String> { (1..=n).map(|i| format!("{name} {i}")).collect() };
    // 会话的一帧：首帧上沿按逻辑单位居中，`top` 为 Some 时沿用。
    let frame = |t: &TabSession, lang: Lang, top: Option<f64>| {
        let chrome = TabsChrome {
            app: "browser",
            browser: Browser::Chrome,
            show_hints: true,
            busy: false,
            notice: None,
            top,
        };
        let mut m = tabs_overlay_model(t, &chrome, &display, lang);
        let l = tabs_layout(&m, 0, Some(t.selected()));
        let centered = ((f64::from(m.screen.h) / m.scale - l.height) / 2.0).floor();
        m.top = Some(top.unwrap_or(centered));
        m.layout = Some(l);
        m
    };
    // 部件核对：`must` 都画出、`never` 都没画（以 `:` 结尾的按前缀比）。
    let parts_ok = |parts: &[String], must: &[String], never: &[&str]| {
        let has = |p: &str| {
            if p.ends_with(':') {
                parts.iter().any(|x| x.starts_with(p))
            } else {
                parts.iter().any(|x| x == p)
            }
        };
        let missing: Vec<&String> = must.iter().filter(|p| !has(p)).collect();
        let extra: Vec<&&str> = never.iter().filter(|p| has(p)).collect();
        (
            missing.is_empty() && extra.is_empty(),
            format!("missing={missing:?} extra={extra:?}"),
        )
    };
    let all = |prefix: &str, range: std::ops::Range<usize>| -> Vec<String> {
        range.map(|i| format!("{prefix}:{i}")).collect()
    };
    let words = |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
    // 显示一帧、核对并截图后隐藏；返回 (通过, 部件)。
    let run = |c: &mut Cases, name: &str, m: &OverlayModel, must: Vec<String>, never: &[&str]| {
        let (parts, placed, detail) = tabs_frame_check(m);
        let (drawn, what) = parts_ok(&parts, &must, never);
        c.check(name, placed && drawn, format!("{what} {detail}"));
        tabs_shot(name, m);
        harness::on_main(|ctl| ctl.hide_overlay());
    };

    // tabs-two-windows：两个窗口各 4 个，第 1 段为当前窗口（第 2 个为当前），选中它的下一行。
    let w1 = named("Project plan", 4);
    let w2 = named("Reading list", 4);
    let t = TabSession::open(
        vec![strip(101, &w1, Some(1)), strip(102, &w2, Some(1))],
        Some(101),
        false,
        false,
    )
    .expect("至少一段");
    let m = frame(&t, Lang::Zh, None);
    let mut must = words(&[
        "heading",
        "position",
        "section:0",
        "section:5",
        "count:0",
        "count:5",
    ]);
    must.extend(all("tab", 0..8));
    must.extend(all("number", 0..8));
    must.extend(words(&[
        "check:1",
        "check:5",
        "hint",
        "arrows",
        "window-arrows",
        "window-hint",
    ]));
    let height = m.layout.as_ref().map_or(0.0, |l| l.height);
    run(
        c,
        "tabs-two-windows",
        &m,
        must,
        &[
            "check:0", "check:2", "check:3", "check:4", "check:6", "check:7", "thumb", "prompt",
        ],
    );
    if height != 516.0 {
        c.check(
            "tabs-two-windows-height",
            false,
            format!("面板高 {height}，应为 516"),
        );
    }

    // tabs-72：3 个窗口共 72 个，选中第 40 个（第 2 段第 12 个），列表滚动，段头吸附。
    let t = {
        let mut t = TabSession::open(
            vec![
                strip(201, &named("Switcher notes", 28), Some(3)),
                strip(202, &named("Layout shortcuts", 18), Some(3)),
                strip(203, &named("Weekly report", 26), Some(0)),
            ],
            None,
            false,
            false,
        )
        .expect("至少一段");
        for _ in 0..39 {
            t.input(Input::Key {
                key: NavKey::Down,
                repeat: false,
                now_ms: 0,
            });
        }
        t
    };
    let m = frame(&t, Lang::En, None);
    run(
        c,
        "tabs-72",
        &m,
        words(&[
            "heading",
            "position",
            "thumb",
            "tab:39",
            "section:29",
            "hint",
            "arrows",
        ]),
        &["tab:0", "prompt"],
    );

    // tabs-long：长标题（中间省略）、同名、空标题（显示为“标签页 n”）。
    let long = "多语言排版与不同显示比例下的列表视口行为走查记录，以及键盘导航与焦点管理的逐项核对结果和后续改进方向 · 定稿";
    let w1: Vec<String> = [long, "重复的标题", "重复的标题", ""]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let w2: Vec<String> = ["", long, "Short"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let t = TabSession::open(
        vec![strip(301, &w1, Some(0)), strip(302, &w2, Some(2))],
        Some(301),
        false,
        false,
    )
    .expect("至少一段");
    let m = frame(&t, Lang::Zh, None);
    let mut must = words(&["heading", "section:0", "section:5", "check:0", "check:6"]);
    must.extend(all("tab", 0..7));
    run(c, "tabs-long", &m, must, &["prompt"]);

    // tabs-single：只有一个窗口时没有段头，行从顶部条下开始。
    let t = TabSession::open(
        vec![strip(401, &named("Release checklist", 4), Some(1))],
        Some(401),
        false,
        false,
    )
    .expect("至少一段");
    let m = frame(&t, Lang::En, None);
    let mut must = words(&["heading", "position", "check:1", "hint", "arrows"]);
    must.extend(all("tab", 0..4));
    run(
        c,
        "tabs-single",
        &m,
        must,
        &[
            "section:",
            "count:",
            "thumb",
            "window-arrows",
            "window-hint",
        ],
    );

    // tabs-groups：标签组（标题末尾的组说明）：组名胶囊画在组内第一个标签之上（行 1 与行 5），组内标题缩进、不带组说明，
    // 每段组内标签左侧有一条竖线（按段内第一个标签命名：rail:1 连起标签 1、2，rail:4 为标签 4）。
    let titles: Vec<String> = [
        "Inbox",
        "Plan - Part of group Work",
        "Notes - Part of group Work",
        "Docs",
        "Draft - Part of unnamed group",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let t = TabSession::open(vec![strip(451, &titles, Some(0))], Some(451), false, false)
        .expect("至少一段");
    let m = frame(&t, Lang::En, None);
    let mut must = words(&[
        "heading", "group:1", "count:1", "group:5", "count:5", "rail:1", "rail:4", "check:0",
    ]);
    must.extend(all("tab", 0..5));
    run(
        c,
        "tabs-groups",
        &m,
        must,
        &["section:", "group:0", "rail:0", "rail:2", "rail:3", "thumb"],
    );
    if m.tiles.get(1).map(|t| t.title.as_str()) != Some("Plan") {
        c.check("tabs-groups-title", false, "组内标题应去掉组说明");
    }

    // tabs-unknown-active：一个窗口当前状态读不出，另一个有两个“当前”，都按未知处理、不画对勾。
    let unknown = |key: u64, actives: &[Option<bool>]| {
        let read = checked(
            actives
                .iter()
                .enumerate()
                .map(|(i, a)| tab(key * 1000 + i as u64, &format!("Draft {}", i + 1), *a))
                .collect(),
        );
        TabStrip::from_read(key, read).expect("有标签")
    };
    let t = TabSession::open(
        vec![
            unknown(501, &[Some(false), None, Some(false)]),
            unknown(502, &[Some(true), Some(true)]),
        ],
        None,
        false,
        false,
    )
    .expect("至少一段");
    let m = frame(&t, Lang::En, None);
    let mut must = words(&["heading", "section:0", "section:4"]);
    must.extend(all("tab", 0..5));
    run(c, "tabs-unknown-active", &m, must, &["check:"]);

    // tabs-entry：第 2 段是没有标签栏的窗口（窗口项）：无序号、无对勾，段头没有计数。
    let entry = TabStrip::from_read(602, TabRead::Window(tab(602_000, "Settings window", None)))
        .expect("窗口项");
    let t = TabSession::open(
        vec![strip(601, &named("Design review", 3), Some(0)), entry],
        None,
        false,
        false,
    )
    .expect("至少一段");
    let m = frame(&t, Lang::Zh, None);
    run(
        c,
        "tabs-entry",
        &m,
        words(&[
            "heading",
            "section:0",
            "section:4",
            "count:0",
            "tab:3",
            "number:2",
            "check:0",
        ]),
        &["count:4", "number:3", "check:3"],
    );

    // tabs-confirm：两个窗口时选中当前标签按 W，底部为确认提示（不画两组箭头与两段按键提示）。
    let mut t = TabSession::open(
        vec![
            strip(701, &named("Budget sheet", 3), Some(0)),
            strip(702, &named("Travel notes", 2), Some(1)),
        ],
        None,
        false,
        false,
    )
    .expect("至少一段");
    t.input(Input::Key {
        key: NavKey::Action(ActionKey::Close),
        repeat: false,
        now_ms: 1_000,
    });
    let m = frame(&t, Lang::Zh, None);
    let confirm_ok = m.prompt.as_deref() == Some(i18n::CONFIRM_ACTIVE_TAB.text(Lang::Zh));
    if !confirm_ok {
        c.check(
            "tabs-confirm",
            false,
            format!("底部不是确认提示 {:?}", m.prompt),
        );
    } else {
        run(
            c,
            "tabs-confirm",
            &m,
            words(&["heading", "prompt", "check:0"]),
            &["hint", "arrows", "window-arrows", "window-hint"],
        );
    }

    // tabs-after-close：关掉第 1 段的后台页，面板上沿不变、高度减一行。
    let w1 = named("Meeting notes", 4);
    let mut t = TabSession::open(
        vec![
            strip(801, &w1, Some(2)),
            strip(802, &named("Photo album", 3), Some(0)),
        ],
        None,
        false,
        false,
    )
    .expect("至少一段");
    let before = frame(&t, Lang::Zh, None);
    let (_, placed_before, detail_before) = tabs_frame_check(&before);
    let panel_before = tabs_panel_top(&before);
    harness::on_main(|ctl| ctl.hide_overlay());
    let target = t
        .input(Input::Key {
            key: NavKey::Action(ActionKey::Close),
            repeat: false,
            now_ms: 1_000,
        })
        .into_iter()
        .find_map(|o| match o {
            TabOutput::CloseTab(target) => Some(target),
            _ => None,
        });
    match target {
        Some(target) => {
            let rest = strip(801, &w1, Some(2)).tabs.split_off(1);
            t.closed(&target, TabClose::Closed(TabRead::Tabs(rest)));
            let after = frame(&t, Lang::Zh, before.top);
            let (h0, h1) = (
                before.layout.as_ref().map_or(0.0, |l| l.height),
                after.layout.as_ref().map_or(0.0, |l| l.height),
            );
            let (parts, placed, detail) = tabs_frame_check(&after);
            let panel_after = tabs_panel_top(&after);
            let (drawn, what) = parts_ok(
                &parts,
                &words(&["heading", "section:0", "tab:5"]),
                &["tab:6"],
            );
            let same_top =
                matches!((panel_before, panel_after), (Some(a), Some(b)) if (a - b).abs() <= 1.0);
            c.check(
                "tabs-after-close",
                placed_before
                    && placed
                    && drawn
                    && same_top
                    && h1 == h0 - (TAB_ROW_H + TAB_ROW_GAP),
                format!(
                    "height {h0}->{h1} top {panel_before:?}->{panel_after:?} {what} before[{detail_before}] after[{detail}]"
                ),
            );
            tabs_shot("tabs-after-close", &after);
            harness::on_main(|ctl| ctl.hide_overlay());
        }
        None => c.check("tabs-after-close", false, "后台页按 W 没有发出关闭"),
    }

    // fallback：读不到标签时回退的窗口列表，先显示回退提示，提示消退后为带上下箭头的按键提示。
    let items: Vec<Item> = ["Spreadsheet", "Notes"]
        .iter()
        .enumerate()
        .map(|(i, app)| Item {
            id: ItemId::Window(900 + i as u64),
            app: (*app).into(),
            app_name: (*app).into(),
            icon_path: String::new(),
            title: format!("{app} window"),
            badge: None,
            windowless: false,
            size: Some((800, 600)),
            capturable: false,
            other_desktop: false,
            windows: 1,
            by_app: false,
            raise_also: Vec::new(),
        })
        .collect();
    let session = Session::open(items, false, false, columns(&display, 2)).expect("至少一项");
    let mut m = overlay_model(
        &session,
        true,
        cfg!(windows),
        &display,
        Style::List,
        Lang::Zh,
    );
    m.hint = Some(i18n::FALLBACK_HINT.text(Lang::Zh));
    m.arrows = true;
    m.prompt = Some(i18n::TABS_UNAVAILABLE.text(Lang::Zh).to_owned());
    m.layout = style_layout(&m, 0, Some(m.selected));
    let (parts_a, placed_a, detail_a) = tabs_frame_check(&m);
    tabs_shot("fallback-notice", &m);
    harness::on_main(|ctl| ctl.hide_overlay());
    m.prompt = None;
    m.layout = style_layout(&m, 0, Some(m.selected));
    let (parts_b, placed_b, detail_b) = tabs_frame_check(&m);
    tabs_shot("fallback", &m);
    harness::on_main(|ctl| ctl.hide_overlay());
    let (a_ok, a_what) = parts_ok(
        &parts_a,
        &words(&["prompt"]),
        &["arrows", "hint", "heading", "tab:"],
    );
    let (b_ok, b_what) = parts_ok(
        &parts_b,
        &words(&["hint", "arrows"]),
        &["prompt", "heading"],
    );
    c.check(
        "fallback",
        placed_a && placed_b && a_ok && b_ok,
        format!("notice[{a_what} {detail_a}] settled[{b_what} {detail_b}]"),
    );
}

/// 显示 `m` 并核对，返回 (画出的部件, 位置通过, 说明)：面板左上角为 `screen.x + (screen.w − 宽) / 2`、
/// `screen.y + top`（没有 `top` 时垂直居中）、底边不超出屏幕；可见项相对面板左上角的位置与排布相差不超过 1 物理像素，
/// 不可见项没有位置。坐标为平台坐标（macOS 为点，面板原点按模型推算；Windows 为物理像素，取实测面板框，排布乘缩放）。
/// 浮层留着供截图，由调用方隐藏。
fn tabs_frame_check(m: &tabtile_core::switcher::OverlayModel) -> (Vec<String>, bool, String) {
    let n = m.tiles.len();
    let model = m.clone();
    let (shown, parts, tiles) = harness::on_main(move |ctl| {
        let shown = ctl.show_overlay(&model, &vec![None; n]).is_some();
        let tiles: Vec<Option<tabtile_platform::Rect>> =
            (0..n).map(tabtile_platform::overlay_tile_frame).collect();
        (shown, tabtile_platform::overlay_parts(), tiles)
    });
    let Some(l) = m.layout.as_ref() else {
        return (parts, false, "没有排布".into());
    };
    let Some((px, py)) = tabs_panel_origin(m) else {
        return (parts, false, "取不到面板位置".into());
    };
    let k = if cfg!(windows) { m.scale } else { 1.0 };
    let s = m.screen;
    let (sx, sy, sw, sh) = (
        f64::from(s.x),
        f64::from(s.y),
        f64::from(s.w),
        f64::from(s.h),
    );
    let want_x = sx + (sw - l.width * k) / 2.0;
    let want_y = match m.top {
        Some(top) => sy + top * k,
        None => sy + (sh - l.height * k) / 2.0,
    };
    let near = |a: f64, b: f64| (a - b).abs() <= 1.0;
    let placed = near(px, want_x) && near(py, want_y) && py + l.height * k <= sy + sh + 1.0;
    let bad: Vec<usize> = (0..n)
        .filter(|&i| match (&tiles[i], &l.items[i]) {
            (Some(g), Some(b)) => {
                let f = b.frame;
                !(near(f64::from(g.x) - px, f.x * k)
                    && near(f64::from(g.y) - py, f.y * k)
                    && near(f64::from(g.w), f.w * k)
                    && near(f64::from(g.h), f.h * k))
            }
            (None, None) => false,
            _ => true,
        })
        .collect();
    (
        parts,
        shown && placed && bad.is_empty(),
        format!("panel=({px:.0},{py:.0}) want=({want_x:.0},{want_y:.0}) bad_items={bad:?}"),
    )
}

/// 浮层面板左上角（平台坐标）：macOS 按模型推算（`mac_switcher::panel_origin`），Windows 取实测面板框。
fn tabs_panel_origin(m: &tabtile_core::switcher::OverlayModel) -> Option<(f64, f64)> {
    #[cfg(target_os = "macos")]
    {
        Some(crate::mac_switcher::panel_origin(m))
    }
    #[cfg(windows)]
    {
        let _ = m;
        harness::on_main(|_| tabtile_platform::overlay_frame())
            .map(|p| (f64::from(p.x), f64::from(p.y)))
    }
}

/// 浮层面板上沿（平台坐标），见 `tabs_panel_origin`。
fn tabs_panel_top(m: &tabtile_core::switcher::OverlayModel) -> Option<f64> {
    tabs_panel_origin(m).map(|(_, y)| y)
}

/// 截下当前浮层面板：macOS 存到 `/tmp/tt-diag/shots/<name>.png`（四周多留 16 点），Windows 存到日志目录的
/// `shots-<name>.bmp`，都只截面板这一块。截不到时不影响用例。
fn tabs_shot(name: &str, m: &tabtile_core::switcher::OverlayModel) {
    #[cfg(target_os = "macos")]
    {
        let (Some(l), Some((x, y))) = (m.layout.as_ref(), tabs_panel_origin(m)) else {
            return;
        };
        let dir = "/tmp/tt-diag/shots";
        let _ = std::fs::create_dir_all(dir);
        let r = format!(
            "-R{},{},{},{}",
            (x - 16.0).round(),
            (y - 16.0).round(),
            (l.width + 32.0).round(),
            (l.height + 32.0).round()
        );
        let _ = std::process::Command::new("screencapture")
            .args(["-x", &r, &format!("{dir}/{name}.png")])
            .status();
    }
    #[cfg(windows)]
    {
        let _ = m;
        if let Some(r) = harness::on_main(|_| tabtile_platform::overlay_frame()) {
            let px = crate::win_switcher::capture(r);
            let path = crate::shot_dir().join(format!("shots-{name}.bmp"));
            let _ = crate::win_switcher::save_bmp(&path.to_string_lossy(), r.w, r.h, &px);
        }
    }
}

/// 常驻程序就绪的等待上限。
const READY: Duration = Duration::from_secs(5);
/// 单个动作生效的等待上限。
const ACTION: Duration = Duration::from_secs(1);

/// 测试宿主：进程号与它的第一个窗口号（与切换器日志里的 `Window(…)` 一致）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Host {
    pub pid: u32,
    pub key: u64,
}

impl Host {
    /// 切换器日志里该窗口的标识。
    fn id(&self) -> String {
        format!("Window({})", self.key)
    }
}

/// 测试资源的清理函数（失败时返回原因，计入用例结果）。
type Cleanup = Box<dyn FnOnce() -> Result<(), String>>;

/// 用例里用到的键。
#[derive(Clone, Copy, Debug)]
pub(crate) enum K {
    Tab,
    W,
    Q,
    Escape,
    Left,
    /// ` 键（第二套默认组合 Alt+`）。
    Grave,
    M,
    Enter,
    F,
    H,
}

/// 受控配置的常驻程序实例：配置与日志路径、进程号。
pub(crate) struct App {
    pub(crate) config: PathBuf,
    pub(crate) log: PathBuf,
    pub(crate) pid: Option<u32>,
}

/// 受控配置：布局快捷键全为 null，默认两套切换器，例外表为空。
pub(crate) fn base_config() -> Config {
    let mut cfg = Config {
        language: tabtile_core::config::Language::ZhHans,
        ..Config::default()
    };
    for v in cfg.bindings.values_mut() {
        *v = None;
    }
    cfg.exceptions.clear();
    cfg
}

/// 日志文件的全部行（不存在时为空）。
fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|s| s.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

impl App {
    /// 当前日志行数，作为之后查找的起点。
    pub(crate) fn mark(&self) -> usize {
        lines(&self.log).len()
    }

    /// 自第 `from` 行起包含 `pat` 的行。
    pub(crate) fn since(&self, from: usize, pat: &str) -> Vec<String> {
        lines(&self.log)
            .into_iter()
            .skip(from)
            .filter(|l| l.contains(pat))
            .collect()
    }

    /// 等待自第 `from` 行起出现包含 `pat` 的行，返回该行。
    pub(crate) fn wait(&self, from: usize, pat: &str, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(l) = self.since(from, pat).into_iter().next() {
                return Some(l);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// 打印日志尾部，便于判断失败原因。
    pub(crate) fn tail(&self) {
        let all = lines(&self.log);
        for l in &all[all.len().saturating_sub(12)..] {
            out!("diag: log {l}");
        }
    }

    /// 写配置、（重新）启动常驻程序并等待就绪：切换器组合无冲突，且已授权（布局快捷键启用状态为 true）。
    pub(crate) fn start(
        &mut self,
        c: &mut Cases,
        name: &str,
        cfg: &Config,
        extra: &[&str],
    ) -> bool {
        plat::stop_app();
        if save_atomic(&self.config, cfg).is_err() {
            c.check(
                name,
                false,
                format!("写测试配置失败：{}", self.config.display()),
            );
            return false;
        }
        self.launch(c, name, extra)
    }

    /// 用原配置路径重启被测实例并等待就绪，不改写配置文件。
    pub(crate) fn restart(&mut self, c: &mut Cases, name: &str) -> bool {
        plat::stop_app();
        self.launch(c, name, &[])
    }

    /// 启动常驻程序并等待就绪（见 `start`）。
    fn launch(&mut self, c: &mut Cases, name: &str, extra: &[&str]) -> bool {
        let from = self.mark();
        self.pid = plat::start_app(&self.config, extra);
        let ready = self.wait(from, "switcher: triggers=", READY);
        let trusted = !self.since(from, "hotkeys: active=true").is_empty();
        let ok = self.pid.is_some()
            && ready.as_deref().is_some_and(|l| l.contains("conflicts=0"))
            && trusted;
        if !ok {
            c.check(
                name,
                false,
                format!(
                    "pid={:?} ready={ready:?} trusted={trusted}（未授权时 hotkeys: active=false）",
                    self.pid
                ),
            );
            self.tail();
        }
        // 前台事件需要先到达常驻程序（最近使用记录从它开始）。
        std::thread::sleep(Duration::from_millis(300));
        ok
    }
}

/// 应用图标样式第 `i` 格的中心（屏幕坐标）：面板外框 `frame`（x, y, 宽, 高，Windows 为物理像素）、缩放 `scale`、共 `n` 项。
/// 按平台浮层的排布：每行个数取 core 的 `columns`，格子整体在面板内水平居中，从内边距处开始。
fn tile_center(frame: (i32, i32, i32, i32), scale: f64, n: usize, i: usize) -> (i32, i32) {
    use tabtile_core::switcher::{GAP, PADDING, TILE, columns};
    let (x, y, w, _) = frame;
    let display = tabtile_core::geometry::Display {
        id: 0,
        frame: tabtile_core::geometry::Rect {
            x: 0,
            y: 0,
            w: plat::screen_width_at(x + w / 2),
            h: 0,
        },
        work: tabtile_core::geometry::Rect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        },
        scale,
    };
    let cols = columns(&display, n);
    let tiles_w = (cols as f64 * TILE + (cols as f64 - 1.0) * GAP) * scale;
    let x0 = f64::from(x) + ((f64::from(w) - tiles_w) / 2.0).floor();
    let (row, col) = (i / cols, i % cols);
    (
        (x0 + (col as f64 * (TILE + GAP) + TILE / 2.0) * scale) as i32,
        (f64::from(y) + (PADDING + row as f64 * (TILE + GAP) + TILE / 2.0) * scale) as i32,
    )
}

/// 从包含 `selected` 的日志行取出选中项标识（`selected Window(1)` 或 `selected=Window(1)`）。
fn selected_of(line: &str) -> Option<String> {
    let rest = line
        .split_once("selected=")
        .or_else(|| line.split_once("selected "))?
        .1;
    Some(rest.split_whitespace().next()?.to_owned())
}

/// 自第 `from` 行起、当前会话最后一次记录的选中项；其后会话已结束时为 None。
fn current_selected(app: &App, from: usize) -> Option<String> {
    lines(&app.log)
        .into_iter()
        .skip(from)
        .rev()
        .take_while(|l| !l.contains("switcher: end session"))
        .filter(|l| {
            l.contains("switcher: selected ")
                || l.contains("switcher: open ")
                || l.contains("switcher: items ")
        })
        .find_map(|l| selected_of(&l))
}

/// 自第 `from` 行起最后一次记录的列表（`switcher: items ids=[…]`）。
fn last_items(app: &App, from: usize) -> Option<Vec<String>> {
    let line = app.since(from, "switcher: items ids=").pop()?;
    let list = line.split_once("ids=[")?.1.split_once(']')?.0;
    Some(
        list.split(", ")
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
            .collect(),
    )
}

/// 选中确认：按 Tab 直到日志里的选中项是 `target`（最多 20 次）。
fn select(app: &App, from: usize, target: &Host) -> bool {
    for _ in 0..20 {
        if current_selected(app, from).as_deref() == Some(target.id().as_str()) {
            return true;
        }
        let mark = app.mark();
        plat::tap(K::Tab);
        app.wait(mark, "switcher: selected ", ACTION);
    }
    current_selected(app, from).as_deref() == Some(target.id().as_str())
}

/// 常驻程序启动后新开的应用也要记为最近使用：新开测试宿主（macOS 用 `open -n` 启动时它自己成为前台），再切到 `other`，
/// 打开切换器时新宿主应排第二（上一个窗口）。macOS 上新应用刚激活时辅助功能接口可能还没就绪，注册焦点通知会失败
/// （实测 -25204），没有补救时它的窗口一直没有使用记录，排到所有用过的窗口之后。Windows 新进程不一定能自己拿到前台，
/// 等不到时显式切一次。
fn new_app_recorded(c: &mut Cases, app: &App, other: Host) {
    let Some(n) = plat::launch("tabtile-sw-N", &[]) else {
        c.check("new_app_recorded", false, "等不到新开的测试宿主");
        return;
    };
    let self_front = wait_front(n.pid, ACTION);
    let front = self_front || plat::make_front(n);
    std::thread::sleep(Duration::from_millis(500));
    let moved = plat::make_front(other);
    std::thread::sleep(Duration::from_millis(300));
    let items = open_session(app).and_then(|from| last_items(app, from));
    cancel_session();
    let second = items.as_ref().and_then(|ids| ids.get(1).cloned());
    c.check(
        "new_app_recorded",
        front && moved && second.as_deref() == Some(n.id().as_str()),
        format!(
            "self_front={self_front} front={front} moved={moved} new={} items={items:?}",
            n.id()
        ),
    );
    plat::kill(n.pid);
}

/// 按住修饰键、按一下 Tab 打开会话（不松开修饰键），返回打开前的日志起点；等不到 `switcher: open` 时为 None。
fn open_session(app: &App) -> Option<usize> {
    let from = app.mark();
    plat::hold(true);
    plat::tap(K::Tab);
    app.wait(from, "switcher: open ", ACTION).map(|_| from)
}

/// 关闭会话：Esc 后松开修饰键。
fn cancel_session() {
    plat::tap(K::Escape);
    plat::hold(false);
}

/// 等待前台进程变为 `pid`。
fn wait_front(pid: u32, timeout: Duration) -> bool {
    harness::wait_until(timeout, || plat::front_pid() == Some(pid))
}

/// `switcher: shown shown_ms=… prep_ms=… draw_ms=…` 的三个值。
fn shown_values(line: &str) -> Option<(u64, u64, u64)> {
    let v = |k: &str| {
        line.split_once(k)?
            .1
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    Some((v("shown_ms=")?, v("prep_ms=")?, v("draw_ms=")?))
}

/// 每 5ms 检查一次常驻程序的浮层是否可见，直到 `stop`；返回是否出现过可见。
pub(crate) struct Watcher {
    seen: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

impl Watcher {
    pub(crate) fn start(pid: u32) -> Self {
        let (seen, stop) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let (s, t) = (seen.clone(), stop.clone());
        let handle = std::thread::spawn(move || {
            while !t.load(Ordering::SeqCst) {
                if plat::overlay_visible(pid) {
                    s.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Watcher { seen, stop, handle }
    }

    pub(crate) fn finish(self) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.handle.join();
        self.seen.load(Ordering::SeqCst)
    }
}

/// `switcher` 子命令。
pub fn switcher() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        let dir = std::env::temp_dir().join("tabtile-itest-switcher");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut app = App {
            config: dir.join("config.json"),
            log: dir.join("logs").join("tabtile.log"),
            pid: None,
        };
        run_cases(&mut c, &mut app, &dir);
        plat::stop_app();
        plat::kill_all();
        out!("switcher: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// `switcher-group [--hide-app <应用标识>]...` 子命令：“同一应用的窗口合并为一项”的端到端用例，驱动真实常驻程序（临时配置）。
/// 每个 `--hide-app` 在临时配置里加一条隐藏的例外：测试机上开着的个人应用不进列表，截图里不出现它们的窗口内容，
/// 也不会被误发按键。
pub fn switcher_group(args: &[String]) -> bool {
    let hidden: Vec<String> = args
        .windows(2)
        .filter(|p| p[0] == "--hide-app")
        .map(|p| p[1].clone())
        .collect();
    harness::run(move || {
        let mut c = Cases::new();
        let dir = std::env::temp_dir().join("tabtile-itest-group");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut app = App {
            config: dir.join("config.json"),
            log: dir.join("logs").join("tabtile.log"),
            pid: None,
        };
        group_cases(&mut c, &mut app, &hidden);
        plat::stop_app();
        plat::kill_all();
        out!("switcher-group: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// 快照里标题为 `title` 的窗口号。
fn key_by_title(title: &str) -> Option<u64> {
    harness::on_main(|_| tabtile_platform::snapshot())
        .windows
        .iter()
        .find(|w| w.title == title)
        .map(|w| w.key)
}

/// `keys` 在当前快照里的前后顺序（从前到后，只含仍存在的窗口）。
fn z_order(keys: &[u64]) -> Vec<u64> {
    harness::on_main(|_| tabtile_platform::snapshot())
        .windows
        .iter()
        .map(|w| w.key)
        .filter(|k| keys.contains(k))
        .collect()
}

/// 窗口 `key` 在当前快照里是否最小化。
fn minimized(key: u64) -> bool {
    harness::on_main(|_| tabtile_platform::snapshot())
        .windows
        .iter()
        .any(|w| w.key == key && w.minimized)
}

/// 合并项用例：同一应用的 G（G1、G2、G3 同一进程）与 H1（另一进程），另一应用的 X。
/// 第一套 Alt+Tab 合并、第二套 Alt+` 不合并，其余相同（全部应用、按最近使用）。`hidden` 为要隐藏的应用（见 `switcher_group`）。
fn group_cases(c: &mut Cases, app: &mut App, hidden: &[String]) {
    let mut cfg = base_config();
    let mut grouped = driven(&mut cfg).clone();
    grouped.group_by_app = true;
    let mut plain = grouped.clone();
    plain.shortcut = "alt+grave".parse().expect("合法的组合");
    plain.group_by_app = false;
    cfg.switcher.sets = vec![grouped, plain];
    cfg.exceptions = hidden
        .iter()
        .map(|a| Exception {
            app: a.clone(),
            hide: true,
            no_intercept: NoIntercept::Never,
        })
        .collect();
    let titles = ["tabtile-gr-G1", "tabtile-gr-G2", "tabtile-gr-G3"];
    let Some(g) = plat::launch(titles[0], &["--title", titles[1], "--title", titles[2]]) else {
        c.check("group-setup", false, "宿主 G 没有启动");
        return;
    };
    let Some(h1) = plat::launch("tabtile-gr-H1", &[]) else {
        c.check("group-setup", false, "宿主 H 没有启动");
        return;
    };
    let keys: Vec<Option<u64>> = titles.iter().map(|t| key_by_title(t)).collect();
    let [Some(k1), Some(k2), Some(k3)] = keys[..] else {
        c.check("group-setup", false, format!("取不到 G 的窗口号 {keys:?}"));
        return;
    };
    let Some((x, close_x)) = plat::launch_other() else {
        c.check("group-setup", false, "另一应用的窗口没有出现");
        return;
    };
    let host = |key| Host { pid: g.pid, key };
    let (g1, g2, g3) = (host(k1), host(k2), host(k3));
    if !app.start(c, "group-ready", &cfg, &[]) {
        let _ = close_x();
        return;
    }
    // 最近使用：X > G1 > G2 > G3 > H1（常驻程序只记录它启动之后的焦点变化）。
    let focused = [h1, g3, g2, g1, x].into_iter().all(|h| {
        let ok = plat::focus(h);
        std::thread::sleep(Duration::from_millis(300));
        ok
    });
    let members = [g1.id(), g2.id(), g3.id(), h1.id()];

    // 1. 列表：G、H 合为一项、由最近用过的 G1 代表，X 在它前面；第二项默认选中（合并项）。
    let Some(from) = open_session(app) else {
        plat::hold(false);
        c.check("group-merge", false, "等不到 switcher: open");
        let _ = close_x();
        return;
    };
    let items = last_items(app, from).unwrap_or_default();
    let listed = items.iter().filter(|id| members.contains(id)).count();
    c.check(
        "group-merge",
        focused && items.first() == Some(&x.id()) && items.get(1) == Some(&g1.id()) && listed == 1,
        format!(
            "focused={focused} items={items:?} x={} g1={}",
            x.id(),
            g1.id()
        ),
    );
    // 截图核对窗口数（应为 4）：浮层保持显示几秒。
    out!("overlay: capture-group-count");
    std::thread::sleep(Duration::from_secs(4));

    // 2. 松开切到合并项：G1 成为焦点窗口，同组窗口都排到 X 之前并保持原先的前后顺序。macOS 按进程成组带出，
    // 应为 G1 > G2 > G3 > H1 > X；Windows 不同进程的窗口之间不保证先后（规格第 4 条），只要求 G1 > G2 > G3 > X
    // 且 G1 > H1 > X。
    let mark = app.mark();
    plat::hold(false);
    let switched = app
        .wait(mark, &format!("switcher: switch to {}", g1.id()), ACTION)
        .is_some();
    std::thread::sleep(Duration::from_millis(800));
    let order = z_order(&[k1, k2, k3, h1.key, x.key]);
    let at = |k: u64| order.iter().position(|&o| o == k);
    let ordered = if cfg!(target_os = "macos") {
        order == [k1, k2, k3, h1.key, x.key]
    } else {
        order.len() == 5
            && at(k1) < at(k2)
            && at(k2) < at(k3)
            && at(k3) < at(x.key)
            && at(k1) < at(h1.key)
            && at(h1.key) < at(x.key)
    };
    let focused_key = || {
        harness::on_main(|_| {
            tabtile_platform::focused_window()
                .and_then(|w| tabtile_platform::window_info(&w).ok())
                .map(|i| i.key)
        })
    };
    let front = focused_key();
    c.check(
        "group-switch",
        switched && ordered && front == Some(k1),
        format!(
            "switched={switched} order={order:?} g1..3,h1,x={:?} focused={front:?}",
            [k1, k2, k3, h1.key, x.key]
        ),
    );

    // 3. 不合并的一套按最近使用：前两项为 G1、X（排列其他窗口时激活过的 H 不应因此排到前面）。
    let from = app.mark();
    plat::hold(true);
    plat::tap(K::Grave);
    let opened = app.wait(from, "switcher: open set=1", ACTION).is_some();
    let items = last_items(app, from).unwrap_or_default();
    cancel_session();
    c.check(
        "group-recent-plain",
        opened && items.get(..2) == Some(&[g1.id(), x.id()][..]),
        format!("opened={opened} items={items:?}"),
    );
    std::thread::sleep(Duration::from_millis(300));

    // 4. 在合并项上按 W：只关代表窗口 G1，合并项留在原位、改由下一个最近用过的 G2 代表并保持选中。
    let Some(from) = open_session(app) else {
        plat::hold(false);
        c.check("group-close", false, "等不到 switcher: open");
        let _ = close_x();
        return;
    };
    let before = last_items(app, from).unwrap_or_default();
    let pos = before.iter().position(|id| *id == g1.id());
    if pos.is_none() || !select(app, from, &g1) {
        cancel_session();
        c.check(
            "group-close",
            false,
            format!("没选中合并项，未发送 W：{before:?}"),
        );
        let _ = close_x();
        return;
    }
    let mark = app.mark();
    plat::tap(K::W);
    let gone = harness::wait_until(ACTION, || !plat::window_exists(g1));
    let rest = [g2.id(), g3.id(), h1.id()];
    let at_pos = |items: &[String]| pos.and_then(|p| items.get(p)).cloned();
    let refreshed = harness::wait_until(ACTION, || {
        last_items(app, mark)
            .and_then(|items| at_pos(&items))
            .is_some_and(|id| rest.contains(&id))
    });
    let after = last_items(app, mark).unwrap_or_default();
    let rep = at_pos(&after);
    let sel = current_selected(app, mark);
    let others_alive = [g2, g3, h1].into_iter().all(plat::window_exists);
    let closed = gone && refreshed && others_alive && rep == Some(g2.id()) && sel == rep;
    c.check(
        "group-close",
        closed,
        format!("gone={gone} refreshed={refreshed} others_alive={others_alive} before={before:?} after={after:?} sel={sel:?}"),
    );
    // 关闭或选中不对时，M 会落到别的项上，不再继续。
    if !closed {
        cancel_session();
        c.check("group-minimize", false, "W 用例未通过，未发送 M");
        let _ = close_x();
        return;
    }

    // 5. 再按 M：只最小化代表 G2（最小化窗口仍显示，窗口数不变），G3、H1 不受影响。最小化后系统把焦点交给
    // 另一个窗口：macOS 为同进程的 G3；Windows 为 Z 序里的下一个窗口，G3 与 H1 谁在前不定（规格第 4 条）。
    // 接过焦点的成员随之成为最近用过的，刷新后由它代表；焦点不在 G3、H1 上时按原先的最近使用由 G3 代表。
    let none_minimized = [g2, g3, h1].into_iter().all(|h| !minimized(h.key));
    let mark = app.mark();
    plat::tap(K::M);
    let mini = harness::wait_until(Duration::from_secs(2), || minimized(g2.key));
    std::thread::sleep(Duration::from_millis(300));
    let focus = focused_key();
    let want = [g3, h1]
        .into_iter()
        .find(|h| Some(h.key) == focus)
        .unwrap_or(g3)
        .id();
    let changed = harness::wait_until(Duration::from_secs(2), || {
        last_items(app, mark).and_then(|items| at_pos(&items)) == Some(want.clone())
    });
    let after = last_items(app, mark).unwrap_or_default();
    let rep = at_pos(&after);
    let sel = current_selected(app, mark);
    let untouched = [g3, h1]
        .into_iter()
        .all(|h| plat::window_exists(h) && !minimized(h.key));
    c.check(
        "group-minimize",
        none_minimized && mini && changed && untouched && rep == Some(want.clone()) && sel == rep,
        format!(
            "none_minimized={none_minimized} minimized={mini} focused={focus:?} want={want} changed={changed} untouched={untouched} after={after:?} sel={sel:?}"
        ),
    );
    // 截图核对窗口数（应为 3）。
    out!("overlay: capture-group-after-m");
    std::thread::sleep(Duration::from_secs(4));
    cancel_session();
    if let Err(e) = close_x() {
        c.check("group-cleanup", false, e);
    }
}

/// `thumbs-auth` 子命令（仅 macOS，需要用户参与）：常驻程序在屏幕录制授权前、同一进程授权后、重启后
/// 各打开一次缩略图样式的会话，记录真实的截图结果。开始时撤销常驻程序的授权（`tccutil reset`）；
/// 第一次打开后等待放行文件 `/tmp/tabtile-auth-go`（用户在系统设置里授权后由测试方创建），最多 30 分钟。
#[cfg(target_os = "macos")]
pub fn thumbs_auth() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        let dir = std::env::temp_dir().join("tabtile-itest-auth");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut app = App {
            config: dir.join("config.json"),
            log: dir.join("logs").join("tabtile.log"),
            pid: None,
        };
        let go = Path::new("/tmp/tabtile-auth-go");
        let _ = std::fs::remove_file(go);
        let reset = std::process::Command::new("/usr/bin/tccutil")
            .args(["reset", "ScreenCapture", tabtile_core::app_info::APP_ID])
            .status()
            .is_ok_and(|s| s.success());
        if plat::launch("tabtile-au-A", &[]).is_none()
            || plat::launch("tabtile-au-B", &[]).is_none()
        {
            c.check("hosts", false, "等不到测试宿主");
            return false;
        }
        let mut cfg = base_config();
        driven(&mut cfg).style = tabtile_core::switcher::Style::Thumbnails;
        // 打开一次会话，返回（本会话写了权限日志、首批 previews 报告行）。
        let probe = |c: &mut Cases, app: &App, name: &str| -> Option<(bool, Option<String>)> {
            let Some(from) = open_session(app) else {
                c.check(name, false, "会话没有打开");
                return None;
            };
            let previews = app.wait(from, "switcher: previews ", Duration::from_secs(3));
            let denied = !app.since(from, "缩略图需要屏幕录制权限").is_empty();
            cancel_session();
            std::thread::sleep(Duration::from_millis(500));
            out!("auth: {name} denied_log={denied} previews={previews:?}");
            Some((denied, previews))
        };
        let ready = |p: &Option<String>| {
            p.as_deref()
                .and_then(|l| l.split_whitespace().find_map(|f| f.strip_prefix("ready=")))
                .and_then(|v| v.parse::<u64>().ok())
        };
        if app.start(&mut c, "auth-start", &cfg, &[]) {
            if let Some((denied, previews)) = probe(&mut c, &app, "auth-before") {
                c.check(
                    "auth-before",
                    reset && denied && previews.is_none(),
                    format!("reset={reset} denied_log={denied} previews={previews:?}"),
                );
            }
            out!(
                "auth: 请在虚拟机的 系统设置 › 隐私与安全性 › 屏幕录制 中允许 TabTile；若提示“退出并重新打开”，请选“稍后”"
            );
            if harness::wait_until(Duration::from_secs(1800), || go.exists()) {
                // 同一进程授权后：只记录实际结果，是否需要重启由人工判断。
                if let Some((denied, previews)) = probe(&mut c, &app, "auth-same-process") {
                    c.check(
                        "auth-same-process",
                        true,
                        format!(
                            "denied_log={denied} ready={:?} {previews:?}",
                            ready(&previews)
                        ),
                    );
                }
                if app.start(&mut c, "auth-restart", &cfg, &[])
                    && let Some((denied, previews)) = probe(&mut c, &app, "auth-restarted")
                {
                    c.check(
                        "auth-restarted",
                        !denied && ready(&previews).is_some_and(|r| r >= 1),
                        format!(
                            "denied_log={denied} ready={:?} {previews:?}",
                            ready(&previews)
                        ),
                    );
                }
            } else {
                c.check("auth-wait", false, "30 分钟内没有放行");
            }
        }
        plat::stop_app();
        plat::kill_all();
        out!("thumbs-auth: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}

/// `metrics-config <路径>` 子命令：写出测量内存与 CPU 用的配置。第一套 Alt+Tab 为应用图标样式；
/// 第二套 Alt+` 复制第一套的全部筛选，只把样式改为缩略图，避免把候选数量差异混进两种样式的比较。
pub fn metrics_config(args: &[String]) -> bool {
    let Some(path) = args.first() else {
        out!("metrics-config: 缺少路径");
        return false;
    };
    let mut cfg = Config {
        language: tabtile_core::config::Language::ZhHans,
        ..Config::default()
    };
    // 驱动按住 Alt 再按 Tab：第一套显式设为 Alt+Tab，不随默认配置的第一套变化（默认第一套已改为 ⌘Tab）。
    let mut first = cfg.switcher.sets[0].clone();
    first.shortcut = "alt+tab".parse().expect("合法的组合");
    let mut second = first.clone();
    second.shortcut = "alt+grave".parse().expect("合法的组合");
    second.style = tabtile_core::switcher::Style::Thumbnails;
    cfg.switcher.sets = vec![first, second];
    match save_atomic(Path::new(path), &cfg) {
        Ok(()) => {
            out!("metrics-config: 已写入 {path}");
            true
        }
        Err(e) => {
            out!("metrics-config: 写入 {path} 失败：{e}");
            false
        }
    }
}

/// 文件的 SHA-256（小写十六进制）；macOS 用 `shasum`，Windows 用 `certutil`。
fn sha256(path: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    let out = std::process::Command::new("/usr/bin/shasum")
        .args(["-a", "256", path])
        .output()
        .ok()?;
    #[cfg(windows)]
    let out = std::process::Command::new("certutil")
        .args(["-hashfile", path, "SHA256"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // 输出里有中文提示行（certutil），按字符边界取前 64 字节，不能直接按字节切片。
    text.lines()
        .map(|l| l.replace(' ', "").to_lowercase())
        .find_map(|l| {
            l.get(..64)
                .filter(|h| h.chars().all(|c| c.is_ascii_hexdigit()))
                .map(str::to_owned)
        })
}

/// 运行中的被测实例：进程启动时刻（Unix 秒）与可执行文件的实际路径；进程不存在时为 None。
fn instance(pid: u32) -> Option<(u64, String)> {
    #[cfg(target_os = "macos")]
    {
        let pid = pid as i32;
        // SAFETY: proc_bsdinfo 为纯数据结构，全零合法。
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: 缓冲区与长度来自同一个结构体。
        let n = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: 缓冲区长度按参数传入。
        let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        // 启动时刻取内核记录的固定值（不由“现在 − 已运行时长”推算，避免跨整秒时差 1 秒）。
        (n == size && len > 0).then(|| {
            (
                info.pbi_start_tvsec,
                String::from_utf8_lossy(&buf[..len as usize]).into_owned(),
            )
        })
    }
    #[cfg(windows)]
    {
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "$p = Get-Process -Id {pid}; [DateTimeOffset]::new($p.StartTime).ToUnixTimeSeconds().ToString() + '|' + $p.Path"
                ),
            ])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let (start, path) = text.split_once('|')?;
        Some((start.parse().ok()?, path.to_owned()))
    }
}

/// 可执行文件的修改时刻（Unix 秒）。
fn mtime(path: &str) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// `metrics-drive <icons|thumbnails> <期望SHA256>` 子命令：读被测常驻进程（默认配置目录）日志里最后一行 `app: start`，
/// 核对进程存活、实际路径与日志一致、可执行文件在进程启动后没有被替换且 SHA-256 与参数一致（否则报 invalid），
/// 然后用测量专用配置的组合（应用图标用 Alt+Tab，
/// 缩略图用第二套 Alt+`）驱动 20 次成功会话：成功 = 读到该会话的首帧日志且样式正确，缩略图样式还要读到第 0 批 previews
/// 记录且 `ready ≥ 1`、记录里的 PID 为被测进程。最多尝试 40 次；结束时复核仍是同一实例且驱动期间没有重启，输出成功会话数与 PID。
pub fn metrics_drive(args: &[String]) -> bool {
    let style = args.first().cloned().unwrap_or_default();
    let want_sha = args.get(1).map(|s| s.to_lowercase()).unwrap_or_default();
    harness::run(move || {
        let dir = tabtile_platform::config_dir();
        let log = dir.join("logs").join("tabtile.log");
        let start = lines(&log)
            .into_iter()
            .rev()
            .find(|l| l.contains("app: start "));
        let parsed = start.as_deref().and_then(|l| {
            let pid = field(l, "pid=")?.parse::<u32>().ok()?;
            let exe = l
                .split_once(" exe=")?
                .1
                .rsplit_once(" version=")?
                .0
                .to_owned();
            Some((pid, exe))
        });
        let Some((pid, exe)) = parsed else {
            out!("metrics-drive: invalid 读不到启动日志 {}", log.display());
            return false;
        };
        let sha = sha256(&exe);
        // 被测进程存活：两平台的 plat::alive 都只认测试宿主，这里用通用判断。
        #[cfg(target_os = "macos")]
        // SAFETY: 信号 0 只检查进程是否存在，不发送信号。
        let alive = unsafe { libc::kill(pid as i32, 0) } == 0;
        #[cfg(windows)]
        // SAFETY: 以只读查询权限打开进程，读退出码后关闭句柄；退出码 259（STILL_ACTIVE）表示仍在运行。
        let alive = unsafe {
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            };
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).is_ok_and(|h| {
                let mut code = 0u32;
                let running = GetExitCodeProcess(h, &mut code).is_ok() && code == 259;
                let _ = CloseHandle(h);
                running
            })
        };
        let inst = instance(pid);
        let same_path = inst.as_ref().is_some_and(|(_, p)| {
            if cfg!(windows) {
                p.eq_ignore_ascii_case(&exe)
            } else {
                *p == exe
            }
        });
        // 可执行文件的修改时刻晚于进程启动，说明进程运行的不是现在这个文件（留 2 秒的时钟粒度）。
        let unchanged =
            matches!((&inst, mtime(&exe)), (Some((start, _)), Some(m)) if m <= start + 2);
        if !alive || !same_path || !unchanged || sha.as_deref() != Some(want_sha.as_str()) {
            out!(
                "metrics-drive: invalid pid={pid} alive={alive} instance={inst:?} exe={exe} mtime={:?} sha={sha:?} want={want_sha}",
                mtime(&exe)
            );
            return false;
        }
        if style != "icons" && style != "thumbnails" {
            out!("metrics-drive: invalid 未知样式 {style}");
            return false;
        }
        let app = App {
            config: dir.join("config.json"),
            log,
            pid: Some(pid),
        };
        // 有几个可截取的测试窗口，保证每次会话都有可切换、可截取的项。
        let hosts: Vec<Host> = ["tabtile-mt-1", "tabtile-mt-2", "tabtile-mt-3"]
            .iter()
            .filter_map(|t| plat::launch(t, &[]))
            .collect();
        std::thread::sleep(Duration::from_millis(800));
        let key = if style == "icons" { K::Tab } else { K::Grave };
        let begin = app.mark();
        let mut ok = 0;
        for _ in 0..40 {
            if ok == 20 {
                break;
            }
            let from = app.mark();
            plat::hold(true);
            plat::tap(key);
            let shown = app.wait(from, "switcher: shown ", ACTION);
            let mut success =
                shown.as_deref().and_then(|l| field(l, "style=")) == Some(style.as_str());
            if success && style == "thumbnails" {
                let session = shown
                    .as_deref()
                    .and_then(|l| field(l, "session="))
                    .unwrap_or("?");
                let record = app.wait(
                    from,
                    &format!(" session={session} batch=0 "),
                    Duration::from_secs(3),
                );
                success = record.as_deref().is_some_and(|l| {
                    field(l, "pid=").and_then(|v| v.parse::<u32>().ok()) == Some(pid)
                        && field(l, "ready=")
                            .and_then(|v| v.parse::<u32>().ok())
                            .is_some_and(|r| r >= 1)
                });
            }
            plat::hold(false);
            std::thread::sleep(Duration::from_millis(400));
            ok += usize::from(success);
        }
        for h in hosts {
            plat::kill(h.pid);
        }
        // 驱动期间常驻程序重启过、或结束时已不是同一实例，本轮作废。
        let restarted = !app.since(begin, "app: start ").is_empty();
        let same = instance(pid).map(|(start, _)| start) == inst.as_ref().map(|(start, _)| *start);
        if restarted || !same {
            out!(
                "metrics-drive: invalid 驱动期间被测实例变化 restarted={restarted} same_instance={same}"
            );
            return false;
        }
        out!(
            "metrics-drive: style={style} sessions={ok}/20 pid={pid} started={:?} exe={exe} sha={want_sha}",
            inst.as_ref().map(|(start, _)| *start)
        );
        ok == 20
    })
}

/// 依次执行各用例。
fn run_cases(c: &mut Cases, app: &mut App, dir: &Path) {
    let (Some(a), Some(b)) = (
        plat::launch("tabtile-sw-A", &[]),
        plat::launch("tabtile-sw-B", &[]),
    ) else {
        c.check("hosts", false, "等不到测试宿主");
        return;
    };
    let base = base_config();

    // 3. 常驻程序刚启动后的第一次打开；1. 快速按一下（延迟 0）。
    if app.start(c, "ready", &base, &[]) {
        for (name, from_host, to_host) in [("cold_first_open", a, b), ("quick_tap", b, a)] {
            plat::make_front(to_host);
            plat::make_front(from_host);
            std::thread::sleep(Duration::from_millis(300));
            let from = app.mark();
            plat::hold(true);
            plat::tap(K::Tab);
            plat::hold(false);
            let switched = wait_front(to_host.pid, ACTION);
            let shown = app
                .wait(from, "switcher: shown ", ACTION)
                .and_then(|l| shown_values(&l));
            out!("diag: {name} shown/prep/draw={shown:?}");
            c.check(
                name,
                switched && shown.is_some_and(|(s, _, _)| s <= 100),
                format!("switched={switched} shown_prep_draw={shown:?}"),
            );
        }
        new_app_recorded(c, app, a);
    }

    // 2. 有显示延迟时快速按一下不显示浮层；正对照：按住超过延迟时显示。
    let mut delayed = base_config();
    delayed.switcher.show_delay_ms = 300;
    if app.start(c, "ready_delay", &delayed, &[]) {
        let pid = app.pid.unwrap_or_default();
        // 每个用例自己建立前置条件：先 `prev` 后 `cur` 到前台，期望切回 `prev`。失败时记下实际前台与常驻程序日志。
        let ready = |prev: Host, cur: Host| {
            let ok = plat::make_front(prev) && plat::make_front(cur);
            std::thread::sleep(Duration::from_millis(300));
            ok
        };
        let report = |c: &mut Cases, app: &App, name: &str, ok: bool, detail: String| {
            if !ok {
                out!("diag: {name} front_pid={:?}", plat::front_pid());
                app.tail();
            }
            c.check(name, ok, detail);
        };
        let pre = ready(a, b);
        let from = app.mark();
        let w = Watcher::start(pid);
        plat::hold(true);
        plat::tap(K::Tab);
        plat::hold(false);
        let switched = wait_front(a.pid, ACTION);
        std::thread::sleep(Duration::from_millis(400));
        let seen = w.finish();
        let logged = !app.since(from, "switcher: shown ").is_empty();
        report(
            c,
            app,
            "quick_tap_with_delay",
            pre && switched && !seen && !logged,
            format!("ready={pre} switched={switched} overlay_seen={seen} shown_logged={logged}"),
        );
        let pre = ready(b, a);
        let from = app.mark();
        let w = Watcher::start(pid);
        plat::hold(true);
        plat::tap(K::Tab);
        std::thread::sleep(Duration::from_millis(500));
        plat::hold(false);
        let switched = wait_front(b.pid, ACTION);
        let seen = w.finish();
        let logged = !app.since(from, "switcher: shown ").is_empty();
        report(
            c,
            app,
            "hold_past_delay_shows",
            pre && switched && seen && logged,
            format!("ready={pre} switched={switched} overlay_seen={seen} shown_logged={logged}"),
        );
    }

    // 4. 有停住的宿主时打开。
    if app.start(c, "ready_hung", &base, &[]) {
        let hung = plat::launch("tabtile-sw-H", &[plat::HANG]);
        std::thread::sleep(Duration::from_millis(800));
        plat::make_front(a);
        let opened = open_session(app);
        let shown = opened
            .and_then(|from| app.wait(from, "switcher: shown ", ACTION))
            .and_then(|l| shown_values(&l));
        cancel_session();
        c.check(
            "hung_app_does_not_delay",
            hung.is_some() && shown.is_some_and(|(s, _, _)| s <= 100),
            format!("hung={hung:?} shown_prep_draw={shown:?}"),
        );
        if let Some(h) = hung {
            plat::kill(h.pid);
        }
    }

    // 5. 移到 C 后松开。
    let Some(cc) = plat::launch("tabtile-sw-C", &[]) else {
        c.check("host-C", false, "");
        return;
    };
    plat::make_front(a);
    std::thread::sleep(Duration::from_millis(300));
    let target_case = |c: &mut Cases, app: &App, name: &str, target: Host| {
        let Some(from) = open_session(app) else {
            plat::hold(false);
            c.check(name, false, "等不到 switcher: open");
            return;
        };
        let found = select(app, from, &target);
        plat::hold(false);
        let switched = wait_front(target.pid, Duration::from_secs(2));
        c.check(
            name,
            found && switched,
            format!("selected={found} switched={switched}"),
        );
        if !(found && switched) {
            app.tail();
        }
    };
    target_case(c, app, "tab_to_target", cc);

    // 5b. 按住修饰键时用鼠标点图标：切到点中的窗口，浮层随之消失。
    //     点的不是初始选中项，这样点击没命中时松开会切到别处，用例不会误判。
    plat::make_front(a);
    std::thread::sleep(Duration::from_millis(300));
    match open_session(app) {
        None => {
            plat::hold(false);
            c.check("click_switches", false, "等不到 switcher: open");
        }
        Some(from) => {
            let ids = last_items(app, from).unwrap_or_default();
            let selected = current_selected(app, from);
            let target = [b, cc]
                .into_iter()
                .find(|h| Some(h.id()) != selected && ids.contains(&h.id()));
            let pid = app.pid.unwrap_or_default();
            let mut frame = None;
            harness::wait_until(ACTION, || {
                frame = plat::overlay_frame(pid);
                frame.is_some()
            });
            match (target, frame) {
                (Some(t), Some(f)) => {
                    let i = ids.iter().position(|id| *id == t.id()).expect("已核对");
                    let (x, y) = tile_center(f, plat::display_scale(f), ids.len(), i);
                    plat::click_at(x, y);
                    let switched = wait_front(t.pid, Duration::from_secs(2));
                    let gone = harness::wait_until(ACTION, || !plat::overlay_visible(pid));
                    plat::hold(false);
                    c.check(
                        "click_switches",
                        switched && gone,
                        format!("target={} index={i} at=({x},{y}) switched={switched} overlay_gone={gone}", t.id()),
                    );
                    if !(switched && gone) {
                        app.tail();
                    }
                }
                (t, f) => {
                    cancel_session();
                    c.check(
                        "click_switches",
                        false,
                        format!("target={:?} frame={f:?}", t.map(|h| h.id())),
                    );
                }
            }
        }
    }

    // 6. 最小化的宿主、其他桌面上的宿主（macOS 为原生全屏宿主，Windows 为另一个虚拟桌面）。
    match plat::launch("tabtile-sw-M", &[plat::MINIMIZED]) {
        Some(m) => {
            std::thread::sleep(Duration::from_millis(800));
            target_case(c, app, "minimized", m);
        }
        None => c.check("minimized", false, "宿主没有启动"),
    }
    plat::make_front(a);
    match plat::other_desktop_host(a) {
        Some((d, cleanup)) => {
            target_case(c, app, "other_desktop", d);
            if let Err(e) = cleanup() {
                c.check("other_desktop_cleanup", false, e);
            }
        }
        None => c.check("other_desktop", false, "建不出其他桌面上的宿主"),
    }

    // 7. 选中 C 按 W：C 消失，浮层仍在，选中原下一项，松开后切到它。
    plat::make_front(a);
    std::thread::sleep(Duration::from_millis(300));
    w_closes(c, app, "w_closes_and_keeps_open", cc);

    // 8. 会话中选中 E，外部结束 D（非选中），选中仍为 E。
    match (
        plat::launch("tabtile-sw-D", &[]),
        plat::launch("tabtile-sw-E", &[]),
    ) {
        (Some(d), Some(e)) => {
            plat::make_front(a);
            std::thread::sleep(Duration::from_millis(300));
            if let Some(from) = open_session(app) {
                let found = select(app, from, &e);
                let mark = app.mark();
                plat::kill(d.pid);
                let refreshed = harness::wait_until(Duration::from_secs(2), || {
                    last_items(app, mark).is_some_and(|ids| !ids.contains(&d.id()))
                });
                let sel = current_selected(app, mark);
                cancel_session();
                c.check(
                    "external_close_keeps_selection",
                    found && refreshed && sel.as_deref() == Some(e.id().as_str()),
                    format!(
                        "selected={found} refreshed={refreshed} sel={sel:?} want={}",
                        e.id()
                    ),
                );
            } else {
                plat::hold(false);
                c.check(
                    "external_close_keeps_selection",
                    false,
                    "等不到 switcher: open",
                );
            }
            plat::kill(e.pid);
        }
        _ => c.check("external_close_keeps_selection", false, "宿主没有启动"),
    }

    // 9. 保持打开：会话中宿主新开窗口，新窗口追加在末尾，选中不变。
    let mut keep = base_config();
    driven(&mut keep).on_release = OnRelease::KeepOpen;
    if app.start(c, "ready_keep_open", &keep, &[]) {
        match plat::launch("tabtile-sw-N", plat::NEW_WINDOW_ARGS) {
            Some(n) => {
                plat::make_front(a);
                std::thread::sleep(Duration::from_millis(300));
                let from = open_session(app);
                plat::hold(false);
                let before = from.and_then(|f| last_items(app, f)).unwrap_or_default();
                let sel_before = from.and_then(|f| current_selected(app, f));
                let mark = app.mark();
                plat::new_window(n);
                let grew = harness::wait_until(Duration::from_secs(2), || {
                    last_items(app, mark).is_some_and(|ids| ids.len() == before.len() + 1)
                });
                let after = last_items(app, mark).unwrap_or_default();
                let appended = after.last().is_some_and(|id| !before.contains(id))
                    && after[..after.len().saturating_sub(1)] == before[..];
                let sel_after = current_selected(app, mark);
                plat::tap(K::Escape);
                c.check(
                    "new_window_appended",
                    grew && appended && sel_after == sel_before && sel_before.is_some(),
                    format!("before={before:?} after={after:?} sel {sel_before:?}→{sel_after:?}"),
                );
            }
            None => c.check("new_window_appended", false, "宿主没有启动"),
        }

        // 10. Q 需要在时限内对同一项连按两次。
        match (
            plat::launch("tabtile-sw-P1", &[]),
            plat::launch("tabtile-sw-P2", &[]),
        ) {
            (Some(p1), Some(p2)) => {
                plat::make_front(a);
                std::thread::sleep(Duration::from_millis(300));
                // 每次按 Q 之前都核验选中的仍是 P1；不是时取消会话，不再发 Q，避免退出别的应用。
                let steps = || -> Result<(bool, bool, bool, bool), String> {
                    let f = open_session(app).ok_or("等不到 switcher: open")?;
                    plat::hold(false);
                    if !select(app, f, &p1) {
                        return Err("没选中 P1".into());
                    }
                    let guard = |step: &str| {
                        std::thread::sleep(Duration::from_millis(200));
                        let sel = current_selected(app, f);
                        if sel.as_deref() == Some(p1.id().as_str()) {
                            Ok(())
                        } else {
                            Err(format!("{step}之前选中的是 {sel:?}，不是 P1"))
                        }
                    };
                    guard("单按 Q")?;
                    plat::tap(K::Q);
                    std::thread::sleep(Duration::from_secs(2));
                    let single = plat::alive(p1.pid);
                    guard("提示过期前的第一次 Q")?;
                    plat::tap(K::Q);
                    std::thread::sleep(Duration::from_millis(1600));
                    guard("提示过期后的 Q")?;
                    plat::tap(K::Q);
                    std::thread::sleep(Duration::from_millis(500));
                    let late = plat::alive(p1.pid);
                    std::thread::sleep(Duration::from_millis(1600));
                    guard("换项之前的 Q")?;
                    plat::tap(K::Q);
                    plat::tap(K::Tab);
                    plat::tap(K::Left);
                    guard("换回之后的 Q")?;
                    plat::tap(K::Q);
                    std::thread::sleep(Duration::from_millis(500));
                    let moved = plat::alive(p1.pid);
                    std::thread::sleep(Duration::from_millis(1600));
                    guard("连按两次 Q")?;
                    plat::tap(K::Q);
                    guard("第二次 Q")?;
                    plat::tap(K::Q);
                    let quit = harness::wait_until(Duration::from_secs(2), || !plat::alive(p1.pid));
                    Ok((single, late, moved, quit))
                };
                let result = steps();
                plat::hold(false);
                plat::tap(K::Escape);
                let other = plat::alive(p2.pid);
                match result {
                    Ok((single, late, moved, quit)) => c.check(
                        "q_needs_double_press",
                        single && late && moved && quit && other,
                        format!(
                            "single={single} late={late} moved={moved} quit={quit} p2_alive={other}"
                        ),
                    ),
                    Err(e) => c.check("q_needs_double_press", false, e),
                }
                plat::kill(p2.pid);
            }
            _ => c.check("q_needs_double_press", false, "宿主没有启动"),
        }
    }

    // 11. 例外应用：全屏时把组合交还给它，进出全屏即时生效；Windows 另测 frontmost。
    exception_cases(c, app, dir);

    // 12. 键盘钩子失效与重装（仅 Windows，debug 构建）。
    #[cfg(windows)]
    hook_reinstalled(c, app, dir, a);

    // 13. 资源：空闲 60 秒，再打开关闭 20 次，只记录。
    if app.start(c, "ready_resources", &base, &[]) {
        let pid = app.pid.unwrap_or_default();
        plat::make_front(a);
        let idle0 = plat::usage(pid);
        std::thread::sleep(Duration::from_secs(60));
        let idle1 = plat::usage(pid);
        for _ in 0..20 {
            if open_session(app).is_some() {
                cancel_session();
            } else {
                plat::hold(false);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(500));
        let used = plat::usage(pid);
        out!(
            "resources: idle60s cpu_ms {}→{} mem_kb {}→{}；20 次开关后 cpu_ms {} mem_kb {}（{}）",
            idle0.0,
            idle1.0,
            idle0.1 / 1024,
            idle1.1 / 1024,
            used.0,
            used.1 / 1024,
            plat::MEM_LABEL
        );
        #[cfg(windows)]
        out!("resources: {}", plat::memory_cross_check(pid));
    }

    // 14–18. 标题列表与缩略图样式。
    style_cases(c, app);
}

/// 日志行里 `key` 之后到空白为止的值。
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_whitespace().find_map(|f| f.strip_prefix(key))
}

/// 首帧日志里可见项的下标范围（`visible=a..b`，含两端）。
fn visible_of(line: &str) -> Option<(usize, usize)> {
    let (a, b) = field(line, "visible=")?.split_once("..")?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// previews 记录里 `key` 的窗口号列表。
fn ids_of(line: &str, key: &str) -> Vec<String> {
    field(line, key).map_or_else(Vec::new, |v| {
        v.split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

/// 列表项标识里的窗口号（`Window(123)` → `123`）；无窗口应用为 None。
fn key_of(id: &str) -> Option<&str> {
    id.strip_prefix("Window(")?.strip_suffix(')')
}

/// 用例按住 Alt（macOS 为 Option）再按 Tab 打开的那一套：按快捷键查找，不依赖默认配置里各套的顺序
/// （默认第一套已改为 ⌘Tab，Alt+Tab 是第二套；改第一套的样式或松开行为不会作用到被打开的会话）。
fn driven(cfg: &mut Config) -> &mut tabtile_core::switcher::SwitcherSet {
    let alt_tab: tabtile_core::shortcut::Shortcut = "alt+tab".parse().expect("合法的组合");
    cfg.switcher
        .sets
        .iter_mut()
        .find(|s| s.shortcut == alt_tab)
        .expect("基础配置含 Alt+Tab 一套")
}

/// 被打开的那一套为 `style` 的受控配置；`keep_open` 时松开不切换。
fn styled(style: tabtile_core::switcher::Style, keep_open: bool) -> Config {
    let mut cfg = base_config();
    let set = driven(&mut cfg);
    set.style = style;
    if keep_open {
        set.on_release = OnRelease::KeepOpen;
    }
    cfg
}

/// 三种样式的端到端用例（第 14–18 项）：标题列表的切换与滚轮翻页后点击，缩略图的首批就绪、W 关闭与追加窗口。
fn style_cases(c: &mut Cases, app: &mut App) {
    use tabtile_core::switcher::Style;
    plat::kill_all();
    std::thread::sleep(Duration::from_millis(800));

    // 14. style_list：Tab 到目标后松开即切换；首帧样式为 list、shown_ms ≤ 100。
    let (Some(l1), Some(l2)) = (
        plat::launch("tabtile-st-L1", &[]),
        plat::launch("tabtile-st-L2", &[]),
    ) else {
        c.check("style_list", false, "宿主没有启动");
        return;
    };
    if app.start(c, "ready_list", &styled(Style::List, false), &[]) {
        plat::make_front(l1);
        std::thread::sleep(Duration::from_millis(300));
        match open_session(app) {
            None => {
                plat::hold(false);
                c.check("style_list", false, "等不到 switcher: open");
            }
            Some(from) => {
                let shown = app.wait(from, "switcher: shown ", ACTION);
                let found = select(app, from, &l2);
                plat::hold(false);
                let switched = wait_front(l2.pid, Duration::from_secs(2));
                let ms = shown.as_deref().and_then(shown_values).map(|v| v.0);
                let style = shown.as_deref().and_then(|l| field(l, "style="));
                c.check(
                    "style_list",
                    style == Some("list") && ms.is_some_and(|m| m <= 100) && found && switched,
                    format!("style={style:?} shown_ms={ms:?} selected={found} switched={switched}"),
                );
            }
        }
        // 15. list_scroll_then_click：宿主数多于可见行，滚轮翻一屏后点击新可见的最后一行，切到该行。
        list_scroll_then_click(c, app);
    }

    // 16. style_thumbnails：3 个普通宿主与 1 个最小化宿主；按住期间等第 0 批 previews 记录再松开。
    plat::kill_all();
    std::thread::sleep(Duration::from_millis(800));
    let hosts: Vec<Host> = ["tabtile-th-1", "tabtile-th-2", "tabtile-th-3"]
        .iter()
        .filter_map(|t| plat::launch(t, &[]))
        .collect();
    let minimized = plat::launch("tabtile-th-M", &[plat::MINIMIZED]);
    let (Some(tm), [t1, _, t3]) = (minimized, hosts.as_slice()) else {
        c.check("style_thumbnails", false, "宿主没有启动");
        return;
    };
    let (t1, t3) = (*t1, *t3);
    std::thread::sleep(Duration::from_millis(1000));
    if app.start(
        c,
        "ready_thumbnails",
        &styled(Style::Thumbnails, false),
        &[],
    ) {
        plat::make_front(t1);
        std::thread::sleep(Duration::from_millis(300));
        match open_session(app) {
            None => {
                plat::hold(false);
                c.check("style_thumbnails", false, "等不到 switcher: open");
            }
            Some(from) => thumbnails_first_batch(c, app, from, &hosts, tm),
        }
        // 17. thumbnails_w_closes：缩略图样式下选中宿主 3 按 W，该项移除，松开切到下一项。
        plat::make_front(t1);
        std::thread::sleep(Duration::from_millis(300));
        w_closes(c, app, "thumbnails_w_closes", t3);
    }

    // 18. thumbnails_window_appended：保持打开，会话中宿主新开窗口，后续批次里它就绪，已有宿主不重复出现。
    if app.start(
        c,
        "ready_thumbnails_keep",
        &styled(Style::Thumbnails, true),
        &[],
    ) {
        match plat::launch("tabtile-th-N", plat::NEW_WINDOW_ARGS) {
            Some(n) => thumbnails_window_appended(c, app, t1, n),
            None => c.check("thumbnails_window_appended", false, "宿主没有启动"),
        }
    }
    plat::kill_all();
}

/// 第 15 项：列表样式，同一宿主开 24 个窗口（多于可见行）。光标停在面板上沿内边距处，滚轮向下滚可见行数那么多行，
/// 读到 `viewport` 的首行增加后，点击新视口的最后一行，切到该行对应的窗口。
fn list_scroll_then_click(c: &mut Cases, app: &App) {
    use tabtile_core::switcher::{PADDING, ROW_GAP, ROW_H};
    let titles: Vec<String> = (0..24).map(|i| format!("tabtile-ls-{i}")).collect();
    let extra: Vec<&str> = titles[1..]
        .iter()
        .flat_map(|t| ["--title", t.as_str()])
        .collect();
    let Some(h) = plat::launch(&titles[0], &extra) else {
        c.check("list_scroll_then_click", false, "宿主没有启动");
        return;
    };
    std::thread::sleep(Duration::from_millis(1500));
    plat::make_front(h);
    std::thread::sleep(Duration::from_millis(300));
    let Some(from) = open_session(app) else {
        plat::hold(false);
        c.check("list_scroll_then_click", false, "等不到 switcher: open");
        return;
    };
    let shown = app.wait(from, "switcher: shown ", ACTION);
    let items = last_items(app, from).unwrap_or_default();
    let range = shown.as_deref().and_then(visible_of);
    let pid = app.pid.unwrap_or_default();
    let mut frame = None;
    harness::wait_until(ACTION, || {
        frame = plat::overlay_frame(pid);
        frame.is_some()
    });
    let (Some((first, last)), Some(f)) = (range, frame) else {
        cancel_session();
        c.check(
            "list_scroll_then_click",
            false,
            format!("shown={shown:?} frame={frame:?}"),
        );
        return;
    };
    let rows = last - first + 1;
    if items.len() <= rows {
        cancel_session();
        c.check(
            "list_scroll_then_click",
            true,
            format!(
                "夹具条件不成立（未判定）：items={} visible_rows={rows}",
                items.len()
            ),
        );
        return;
    }
    let scale = plat::display_scale(f);
    plat::move_to(f.0 + f.2 / 2, f.1 + (10.0 * scale) as i32);
    std::thread::sleep(Duration::from_millis(300));
    let mark = app.mark();
    plat::wheel(rows as i32);
    let viewport = harness::wait_until(Duration::from_secs(2), || {
        app.since(mark, "switcher: viewport ")
            .last()
            .and_then(|l| field(l, "first_row=")?.parse::<usize>().ok())
            .is_some_and(|r| r > first)
    });
    let new_first = app
        .since(mark, "switcher: viewport ")
        .last()
        .and_then(|l| field(l, "first_row=")?.parse::<usize>().ok())
        .unwrap_or(first);
    // 点新视口里属于该宿主的最后一行（列表里还有别的应用与无窗口应用，它们的前台判定不可控）。
    let last_visible = (new_first + rows - 1).min(items.len() - 1);
    let Some(row) = (new_first..=last_visible)
        .rev()
        .find(|r| plat::pid_of(&items[*r]) == Some(h.pid))
    else {
        cancel_session();
        c.check(
            "list_scroll_then_click",
            true,
            format!(
                "夹具条件不成立（未判定）：新视口 {new_first}..={last_visible} 里没有宿主的窗口"
            ),
        );
        return;
    };
    let target = items[row].clone();
    let y = f.1
        + ((PADDING + (row - new_first) as f64 * (ROW_H + ROW_GAP) + ROW_H / 2.0) * scale) as i32;
    let click = app.mark();
    plat::click_at(f.0 + f.2 / 2, y);
    let switched = app
        .wait(
            click,
            &format!("switcher: switch to {target}"),
            Duration::from_secs(2),
        )
        .is_some();
    plat::hold(false);
    let front = wait_front(h.pid, Duration::from_secs(2));
    c.check(
        "list_scroll_then_click",
        viewport && switched && front,
        format!(
            "items={} visible_rows={rows} first_row {first}→{new_first} clicked_row={row} target={target} switched={switched} front={front}",
            items.len()
        ),
    );
}

/// 第 16 项的判定：首帧样式与可视区夹具、`shown_ms ≤ 100`，第 0 批 previews 记录里 3 个普通宿主就绪、
/// 最小化宿主不是目标、回退里没有测试宿主、`targets = ready + fallback`；读到记录后松开，切到选中项。
fn thumbnails_first_batch(c: &mut Cases, app: &App, from: usize, hosts: &[Host], tm: Host) {
    let shown = app.wait(from, "switcher: shown ", ACTION);
    let items = last_items(app, from).unwrap_or_default();
    let range = shown.as_deref().and_then(visible_of);
    let in_view = |h: &Host| {
        let i = items.iter().position(|id| *id == h.id());
        matches!((i, range), (Some(i), Some((a, b))) if i >= a && i <= b)
    };
    if !hosts.iter().all(in_view) {
        cancel_session();
        c.check(
            "style_thumbnails",
            true,
            format!("夹具条件不成立（未判定）：items={items:?} visible={range:?}"),
        );
        return;
    }
    let session = shown
        .as_deref()
        .and_then(|l| field(l, "session="))
        .unwrap_or("?");
    let record = app.wait(
        from,
        &format!(" session={session} batch=0 "),
        Duration::from_secs(3),
    );
    let sel = current_selected(app, from);
    plat::hold(false);
    let switched = sel
        .as_deref()
        .and_then(plat::pid_of)
        .is_some_and(|p| wait_front(p, Duration::from_secs(2)));
    let ms = shown.as_deref().and_then(shown_values).map(|v| v.0);
    let style = shown.as_deref().and_then(|l| field(l, "style="));
    let Some(r) = record else {
        c.check(
            "style_thumbnails",
            false,
            format!("等不到第 0 批 previews 记录（样式可能没生效） style={style:?}"),
        );
        app.tail();
        return;
    };
    let (ready, fallback) = (ids_of(&r, "ready_ids="), ids_of(&r, "fallback_ids="));
    let num = |k: &str| field(&r, k).and_then(|v| v.parse::<usize>().ok());
    let key = |h: &Host| h.key.to_string();
    let all_ready = hosts.iter().all(|h| ready.contains(&key(h)));
    let minimized_absent = !ready.contains(&key(&tm)) && !fallback.contains(&key(&tm));
    let no_test_fallback = hosts
        .iter()
        .chain([&tm])
        .all(|h| !fallback.contains(&key(h)));
    let sums = num("targets=") == Some(num("ready=").unwrap_or(0) + num("fallback=").unwrap_or(0));
    c.check(
        "style_thumbnails",
        style == Some("thumbnails")
            && ms.is_some_and(|m| m <= 100)
            && all_ready
            && minimized_absent
            && no_test_fallback
            && sums
            && switched,
        format!(
            "style={style:?} shown_ms={ms:?} all_ready={all_ready} minimized_absent={minimized_absent} no_test_fallback={no_test_fallback} sums={sums} switched={switched} record={r}"
        ),
    );
}

/// 第 18 项：保持打开的缩略图会话中，宿主 `n` 新开窗口；新窗口进入可视区后，后续批次的 previews 记录里它就绪，
/// 打开时已有的项不在后续批次里重复出现。
fn thumbnails_window_appended(c: &mut Cases, app: &App, front: Host, n: Host) {
    plat::make_front(front);
    std::thread::sleep(Duration::from_millis(300));
    let Some(from) = open_session(app) else {
        plat::hold(false);
        c.check("thumbnails_window_appended", false, "等不到 switcher: open");
        return;
    };
    plat::hold(false);
    let shown = app.wait(from, "switcher: shown ", ACTION);
    let session = shown
        .as_deref()
        .and_then(|l| field(l, "session="))
        .unwrap_or("?")
        .to_owned();
    let first = app.wait(
        from,
        &format!(" session={session} batch=0 "),
        Duration::from_secs(3),
    );
    let before = last_items(app, from).unwrap_or_default();
    let mark = app.mark();
    plat::new_window(n);
    let grew = harness::wait_until(Duration::from_secs(2), || {
        last_items(app, mark).is_some_and(|ids| ids.len() == before.len() + 1)
    });
    let after = last_items(app, mark).unwrap_or_default();
    let added = after
        .iter()
        .find(|id| !before.contains(id))
        .and_then(|id| key_of(id))
        .map(str::to_owned);
    let later = |app: &App| -> Vec<String> {
        app.since(mark, "switcher: previews ")
            .into_iter()
            .filter(|l| {
                l.contains(&format!(" session={session} "))
                    && field(l, "batch=").is_some_and(|b| b != "0")
            })
            .collect()
    };
    let ready = harness::wait_until(Duration::from_secs(3), || {
        added.as_ref().is_some_and(|k| {
            later(app)
                .iter()
                .any(|l| ids_of(l, "ready_ids=").contains(k))
        })
    });
    let old: Vec<&str> = before.iter().filter_map(|id| key_of(id)).collect();
    let lines = later(app);
    let repeated: Vec<&str> = old
        .iter()
        .copied()
        .filter(|k| {
            lines.iter().any(|l| {
                ids_of(l, "ready_ids=").iter().any(|x| x == k)
                    || ids_of(l, "fallback_ids=").iter().any(|x| x == k)
            })
        })
        .collect();
    plat::tap(K::Escape);
    c.check(
        "thumbnails_window_appended",
        first.is_some() && grew && ready && repeated.is_empty(),
        format!(
            "batch0={} grew={grew} added={added:?} ready={ready} repeated={repeated:?} later={lines:?}",
            first.is_some()
        ),
    );
}

/// W 关闭用例：打开会话并选中 `target` 后按 W，目标窗口消失、浮层仍在、选中原下一项，
/// 松开后切到它。调用方先把起始窗口置于前台。
fn w_closes(c: &mut Cases, app: &App, name: &str, target: Host) {
    match open_session(app) {
        None => {
            plat::hold(false);
            c.check(name, false, "等不到 switcher: open");
        }
        // 没选中目标时不发 W，避免关掉别的窗口。
        Some(from) if !select(app, from, &target) => {
            cancel_session();
            c.check(name, false, "没选中目标，未发送 W");
        }
        Some(from) => {
            let before = last_items(app, from).unwrap_or_default();
            let next = before
                .iter()
                .position(|id| *id == target.id())
                .and_then(|i| before.get(i + 1).or(before.get(i.wrapping_sub(1))))
                .cloned();
            let mark = app.mark();
            plat::tap(K::W);
            let gone = harness::wait_until(ACTION, || !plat::window_exists(target));
            // 关闭后的第一次刷新可能还列着目标（窗口信息在后台更新），等到不含它的列表。
            let refreshed = harness::wait_until(ACTION, || {
                app.since(mark, "switcher: items ")
                    .iter()
                    .any(|l| !l.contains(&target.id()))
            });
            let sel = current_selected(app, mark);
            let visible = plat::overlay_visible(app.pid.unwrap_or_default());
            plat::hold(false);
            let next_pid = plat::pid_of(next.as_deref().unwrap_or_default());
            let switched = next_pid.is_some_and(|p| wait_front(p, Duration::from_secs(2)));
            c.check(
                name,
                gone && refreshed && visible && sel == next && switched,
                format!(
                    "gone={gone} refreshed={refreshed} visible={visible} sel={sel:?} want={next:?} switched={switched}"
                ),
            );
        }
    }
}

/// 例外应用用例（第 11 项）。
fn exception_cases(c: &mut Cases, app: &mut App, dir: &Path) {
    let keys_log = dir.join("keys.log");
    let keys_arg = keys_log.to_string_lossy().into_owned();
    let Some(x) = plat::launch("tabtile-sw-X", &["--log-keys", &keys_arg, plat::TOGGLE]) else {
        c.check("exception_fullscreen_toggle", false, "宿主没有启动");
        return;
    };
    let mut cfg = base_config();
    cfg.exceptions = vec![Exception {
        app: plat::HOST_APP.into(),
        hide: false,
        no_intercept: NoIntercept::Fullscreen,
    }];
    plat::exception_trigger_config(&mut cfg);
    if !app.start(c, "ready_exception", &cfg, &[]) {
        plat::kill(x.pid);
        return;
    }
    let probe = |app: &App| {
        plat::make_front(x);
        std::thread::sleep(Duration::from_millis(300));
        let (from, n) = (app.mark(), lines(&keys_log).len());
        // 触发组合按下并松开：被拦截时会话随松开按住键切换后结束，无需再关闭。
        plat::exception_trigger();
        std::thread::sleep(Duration::from_millis(500));
        let opened = !app.since(from, "switcher: open ").is_empty();
        (opened, plat::trigger_reached(&keys_log, n))
    };
    let windowed = probe(app);
    plat::make_front(x);
    plat::toggle_fullscreen();
    std::thread::sleep(plat::FULLSCREEN_SETTLE);
    let full = probe(app);
    plat::make_front(x);
    plat::toggle_fullscreen();
    std::thread::sleep(plat::FULLSCREEN_SETTLE);
    let restored = probe(app);
    c.check(
        "exception_fullscreen_toggle",
        windowed == (true, false) && full == (false, true) && restored == (true, false),
        format!(
            "(opened, reached) windowed={windowed:?} fullscreen={full:?} restored={restored:?}"
        ),
    );
    #[cfg(windows)]
    {
        // frontmost：Alt+Tab 交还系统，系统任务切换生效，前台换到另一个宿主。
        cfg.exceptions[0].no_intercept = NoIntercept::Frontmost;
        if app.start(c, "ready_frontmost", &cfg, &[]) {
            // 先确认从 X 出发：X 没到前台时，前台本来就是别的宿主也会满足最后的判据。
            let at_x = plat::make_front(x)
                && harness::wait_until(ACTION, || plat::front_pid() == Some(x.pid));
            std::thread::sleep(Duration::from_millis(300));
            let from = app.mark();
            plat::hold(true);
            plat::tap(K::Tab);
            plat::hold(false);
            // 前台须从 X 换成另一个进程的窗口；前台暂时为空不算切换成功。系统 Alt+Tab 切到“最近用过的上一个窗口”，
            // 它可能是资源管理器等非本测试的进程（ARM64 上出现过的失败均为此）。
            let moved =
                harness::wait_until(ACTION, || plat::front_pid().is_some_and(|p| p != x.pid));
            let opened = !app.since(from, "switcher: open ").is_empty();
            if !(at_x && moved && !opened) {
                // 区分仍在 X、切到了非测试进程、读不到前台。
                out!(
                    "diag: exception_frontmost x={} front_pid={:?}",
                    x.pid,
                    plat::front_pid()
                );
                app.tail();
            }
            c.check(
                "exception_frontmost_system_switch",
                at_x && moved && !opened,
                format!(
                    "from_x={at_x} front_moved={moved} opened={opened} front_pid={:?}",
                    plat::front_pid()
                ),
            );
        }
    }
    plat::kill(x.pid);
}

/// 键盘钩子失效与重装（第 12 项，仅 Windows debug 构建）。
#[cfg(windows)]
fn hook_reinstalled(c: &mut Cases, app: &mut App, dir: &Path, a: Host) {
    if !cfg!(debug_assertions) {
        out!("diag: 非 debug 构建，跳过 hook_reinstalled");
        return;
    }
    let keys_log = dir.join("keys-hook.log");
    let keys_arg = keys_log.to_string_lossy().into_owned();
    let Some(k) = plat::launch("tabtile-sw-K", &["--log-keys", &keys_arg]) else {
        c.check("hook_reinstalled", false, "宿主没有启动");
        return;
    };
    if !app.start(
        c,
        "ready_hook",
        &base_config(),
        &["--test-drop-hook-after", "0x09:up:1"],
    ) {
        plat::kill(k.pid);
        return;
    }
    plat::make_front(k);
    std::thread::sleep(Duration::from_millis(300));
    let from = app.mark();
    plat::hold(true);
    plat::tap(K::Tab);
    let opened = app.wait(from, "switcher: open ", ACTION).is_some();
    let dropped = app
        .wait(from, "hook: dropped for test vk=9 down=false", ACTION)
        .is_some();
    plat::tap(K::Tab);
    let failed = app.wait(from, "键盘钩子失效", ACTION);
    let pid = app.pid.unwrap_or_default();
    let hidden = harness::wait_until(ACTION, || !plat::overlay_visible(pid));
    plat::hold(false);
    std::thread::sleep(Duration::from_millis(500));
    plat::make_front(k);
    let n = lines(&keys_log).len();
    plat::tap(K::W);
    let reached = harness::wait_until(ACTION, || plat::host_got_w(&keys_log, n));
    let from2 = app.mark();
    plat::make_front(a);
    plat::hold(true);
    plat::tap(K::Tab);
    let reopened = app.wait(from2, "switcher: open ", ACTION).is_some();
    plat::tap(K::Escape);
    plat::hold(false);
    c.check(
        "hook_reinstalled",
        opened && dropped && failed.as_deref().is_some_and(|l| l.contains("reinstall=ok")) && hidden && reached && reopened,
        format!(
            "opened={opened} dropped={dropped} failed={failed:?} hidden={hidden} w_reached={reached} reopened={reopened}"
        ),
    );
    plat::kill(k.pid);
}

#[cfg(windows)]
pub(crate) mod plat {
    //! Windows：宿主为本程序的 `host` 子命令，按键用 `SendInput`，浮层为常驻程序的 `TabTileOverlay` 窗口。

    use std::path::Path;
    use std::process::Child;
    use std::sync::Mutex;
    use std::time::Duration;

    use tabtile_core::config::Config;
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, WPARAM};
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
        PostMessageW,
    };
    use windows::core::BOOL;

    use super::{Host, K};
    use crate::win::WM_HOST_NEW_WINDOW;
    use crate::win_switcher;

    pub const HOST_APP: &str = "tabtile-itest.exe";
    pub const MINIMIZED: &str = "--minimized";
    pub const HANG: &str = "--hang";
    pub const TOGGLE: &str = "--toggle-on-f11";
    pub const NEW_WINDOW_ARGS: &[&str] = &[];
    pub const FULLSCREEN_SETTLE: Duration = Duration::from_millis(600);
    pub const MEM_LABEL: &str = "Windows Private Working Set";

    const VK_ALT: u16 = 0x12;
    const VK_CTRL: u16 = 0x11;
    const VK_F11: u16 = 0x7A;
    const VK_F12: u16 = 0x7B;

    /// 本测试启动的常驻程序。
    static APP: Mutex<Option<Child>> = Mutex::new(None);

    /// 启动与本程序同目录的 tabtile.exe，返回进程号。
    pub fn start_app(config: &Path, extra: &[&str]) -> Option<u32> {
        let exe = std::env::current_exe().ok()?.with_file_name("tabtile.exe");
        let child = std::process::Command::new(exe)
            .arg("--config")
            .arg(config)
            .args(extra)
            .spawn()
            .ok()?;
        let pid = child.id();
        *APP.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
        Some(pid)
    }

    /// 结束本测试启动的常驻程序。
    pub fn stop_app() {
        if let Some(mut child) = APP.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn launch(title: &str, extra: &[&str]) -> Option<Host> {
        win_switcher::launch(title, extra).map(|(hwnd, pid)| Host {
            pid,
            key: hwnd.0 as usize as u64,
        })
    }

    pub fn kill(pid: u32) {
        win_switcher::kill(pid);
    }

    pub fn kill_all() {
        win_switcher::kill_all();
    }

    pub fn alive(pid: u32) -> bool {
        win_switcher::alive(pid)
    }

    /// 宿主的窗口是否仍存在。
    pub fn window_exists(h: Host) -> bool {
        // SAFETY: 只读查询句柄是否有效。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(HWND(h.key as usize as *mut _)))
        }
        .as_bool()
    }

    /// 前台窗口所属进程号。
    pub fn front_pid() -> Option<u32> {
        let mut pid = 0u32;
        // SAFETY: 只读查询前台窗口与其进程号。
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
        (pid != 0).then_some(pid)
    }

    pub fn make_front(h: Host) -> bool {
        win_switcher::front(HWND(h.key as usize as *mut _))
    }

    /// 让这个窗口成为前台（Windows 的前台本来就是窗口级）。
    pub fn focus(h: Host) -> bool {
        make_front(h)
    }

    /// 另一个应用的窗口：字符映射表（系统自带、单窗口、不含用户内容），返回它的窗口与结束它的清理函数。
    pub fn launch_other() -> Option<(Host, super::Cleanup)> {
        let mut child = std::process::Command::new(r"C:\Windows\System32\charmap.exe")
            .spawn()
            .ok()?;
        let pid = child.id();
        let mut key = None;
        crate::harness::wait_until(Duration::from_secs(5), || {
            key = crate::harness::on_main(|_| tabtile_platform::snapshot())
                .windows
                .iter()
                .find(|w| w.pid == pid)
                .map(|w| w.key);
            key.is_some()
        });
        let Some(key) = key else {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        };
        let cleanup: super::Cleanup = Box::new(move || {
            child.kill().map_err(|e| e.to_string())?;
            let _ = child.wait();
            Ok(())
        });
        Some((Host { pid, key }, cleanup))
    }

    /// 由切换器日志里的 `Window(句柄)` 找到它所属的进程号。
    pub fn pid_of(id: &str) -> Option<u32> {
        let key: usize = id
            .strip_prefix("Window(")?
            .strip_suffix(')')?
            .parse()
            .ok()?;
        let mut pid = 0u32;
        // SAFETY: 只读查询窗口所属进程号。
        unsafe { GetWindowThreadProcessId(HWND(key as *mut _), Some(&mut pid)) };
        (pid != 0).then_some(pid)
    }

    pub fn hold(down: bool) {
        win_switcher::keys(&[(VK_ALT, down)]);
    }

    /// 键 `k` 的虚拟键码。
    fn vk(k: K) -> u16 {
        match k {
            K::Tab => 0x09,
            K::W => 0x57,
            K::Q => 0x51,
            K::Escape => 0x1B,
            K::Left => 0x25,
            K::Grave => 0xC0,
            K::M => 0x4D,
            K::Enter => 0x0D,
            K::F => 0x46,
            K::H => 0x48,
        }
    }

    pub fn tap(k: K) {
        win_switcher::keys(&[(vk(k), true), (vk(k), false)]);
        std::thread::sleep(Duration::from_millis(40));
    }

    /// 按下即松开：按一下 `k` 后立即松开修饰键，三个事件之间不等待。
    pub fn tap_release(k: K) {
        win_switcher::keys(&[(vk(k), true), (vk(k), false), (VK_ALT, false)]);
    }

    /// 常驻程序 `pid` 的 `TabTileOverlay` 窗口是否可见。
    pub fn overlay_visible(pid: u32) -> bool {
        struct Search {
            pid: u32,
            visible: bool,
        }
        unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: lparam 指向 overlay_visible 栈上的 Search，回调期间有效。
            let s = unsafe { &mut *(lparam.0 as *mut Search) };
            let mut owner = 0u32;
            let mut class = [0u16; 64];
            // SAFETY: 只读查询窗口的进程号、类名与可见性。
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut owner));
                let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
                if owner == s.pid
                    && String::from_utf16_lossy(&class[..n]) == "TabTileOverlay"
                    && IsWindowVisible(hwnd).as_bool()
                {
                    s.visible = true;
                }
            }
            BOOL(1)
        }
        let mut s = Search {
            pid,
            visible: false,
        };
        // SAFETY: 回调只在 EnumWindows 返回前被调用。
        let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut s as isize)) };
        s.visible
    }

    /// 常驻程序浮层窗口的外框（x, y, 宽, 高，物理像素）；不可见时为 None。
    pub fn overlay_frame(pid: u32) -> Option<(i32, i32, i32, i32)> {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowRect};
        let mut after = None;
        loop {
            // SAFETY: 只读枚举指定类名的顶层窗口。
            let hwnd =
                unsafe { FindWindowExW(None, after, windows::core::w!("TabTileOverlay"), None) }
                    .ok()?;
            let mut owner = 0u32;
            // SAFETY: 只读查询窗口所属进程与可见性。
            let mine = unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut owner));
                owner == pid && IsWindowVisible(hwnd).as_bool()
            };
            if mine {
                let mut r = RECT::default();
                // SAFETY: 输出参数为有效的 RECT。
                unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
                return Some((r.left, r.top, r.right - r.left, r.bottom - r.top));
            }
            after = Some(hwnd);
        }
    }

    /// 浮层所在显示器的缩放系数（DPI ÷ 96）。
    pub fn display_scale(f: (i32, i32, i32, i32)) -> f64 {
        let cx = f.0 + f.2 / 2;
        tabtile_platform::displays()
            .into_iter()
            .find(|d| cx >= d.frame.x && cx < d.frame.x + d.frame.w)
            .map_or(1.0, |d| d.scale)
    }

    /// 横坐标 `x` 所在显示器的宽度（物理像素）。
    pub fn screen_width_at(x: i32) -> i32 {
        tabtile_platform::displays()
            .into_iter()
            .find(|d| x >= d.frame.x && x < d.frame.x + d.frame.w)
            .map_or(0, |d| d.frame.w)
    }

    /// 在 (x, y)（物理像素）处单击左键。
    pub fn click_at(x: i32, y: i32) {
        win_switcher::click_at(x, y);
    }

    pub fn new_window(h: Host) {
        // SAFETY: 向测试宿主窗口投递自定义消息。
        let _ = unsafe {
            PostMessageW(
                Some(HWND(h.key as usize as *mut _)),
                WM_HOST_NEW_WINDOW,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }

    /// 其他虚拟桌面上的宿主与清理函数。
    pub fn other_desktop_host(anchor: Host) -> Option<(Host, super::Cleanup)> {
        let d =
            win_switcher::vdesk_create(HWND(anchor.key as usize as *mut _), "tabtile-sw-V", &[])
                .inspect_err(|e| crate::out!("diag: {e}"))
                .ok()?;
        let host = Host {
            pid: d.anchor_pid,
            key: d.anchor.0 as usize as u64,
        };
        Some((host, Box::new(move || win_switcher::vdesk_close(d))))
    }

    /// 例外用例的测试组合：第一套改为 Ctrl+F12（放行后的 Alt+Tab 会被系统任务切换处理，宿主收不到）。
    pub fn exception_trigger_config(cfg: &mut Config) {
        cfg.switcher.sets[0].shortcut = "ctrl+f12".parse().expect("合法");
    }

    pub fn exception_trigger() {
        win_switcher::keys(&[
            (VK_CTRL, true),
            (VK_F12, true),
            (VK_F12, false),
            (VK_CTRL, false),
        ]);
    }

    /// 自第 `from` 行起宿主是否收到测试组合的 F12。
    pub fn trigger_reached(keys_log: &Path, from: usize) -> bool {
        win_switcher::host_got(keys_log, from, VK_F12)
    }

    pub fn toggle_fullscreen() {
        win_switcher::keys(&[(VK_F11, true), (VK_F11, false)]);
    }

    /// 宿主是否收到 W（输入法接管时为 VK_PROCESSKEY）。
    pub fn host_got_w(keys_log: &Path, from: usize) -> bool {
        win_switcher::host_got(keys_log, from, 0x57) || win_switcher::host_got(keys_log, from, 0xE5)
    }

    /// 把光标移到 (x, y)（物理像素）。
    pub fn move_to(x: i32, y: i32) {
        win_switcher::cursor_to(x, y);
    }

    /// 在光标处滚动 `lines` 行（正数显示更靠后的内容，即朝用户转动）。
    pub fn wheel(lines: i32) {
        for _ in 0..lines.unsigned_abs() {
            win_switcher::wheel(if lines > 0 { -120 } else { 120 });
        }
    }

    /// 进程的 Private Working Set（字节），取 `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize`；
    /// 系统不支持（低于 22H2 加 2023-09 累积更新）或读数为 0 时为 None。
    pub fn private_ws_ex2(pid: u32) -> Option<u64> {
        use windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS_EX2;
        // SAFETY: 以只读查询权限打开进程，读取内存计数后关闭句柄。
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut pmc = PROCESS_MEMORY_COUNTERS_EX2 {
                cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
                ..Default::default()
            };
            let ok = GetProcessMemoryInfo(
                h,
                (&raw mut pmc).cast::<PROCESS_MEMORY_COUNTERS>(),
                size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            )
            .is_ok();
            let _ = CloseHandle(h);
            (ok && pmc.PrivateWorkingSetSize > 0).then_some(pmc.PrivateWorkingSetSize as u64)
        }
    }

    /// 进程的 Private Working Set（字节），按同一 PID 读 CIM `Win32_PerfFormattedData_PerfProc_Process.WorkingSetPrivate`；
    /// 查询失败或为 0 时为 None。
    pub fn private_ws_cim(pid: u32) -> Option<u64> {
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "(Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter 'IDProcess={pid}').WorkingSetPrivate"
                ),
            ])
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|v| *v > 0)
    }

    /// 资源记录用的内存读数与方式：默认 EX2，不可用时改用 CIM；`TABTILE_FORCE_CIM=1` 时直接用 CIM。读不到为 (0, "失败")。
    fn private_ws(pid: u32) -> (u64, &'static str) {
        if std::env::var("TABTILE_FORCE_CIM").as_deref() != Ok("1")
            && let Some(v) = private_ws_ex2(pid)
        {
            return (v, "EX2");
        }
        private_ws_cim(pid).map_or((0, "失败"), |v| (v, "CIM"))
    }

    /// 同一 PID 上 EX2 与 CIM 两种读法的交叉核对（相差 20% 以内为一致），连同系统版本写成一行记录。
    pub fn memory_cross_check(pid: u32) -> String {
        let (ex2, cim) = (private_ws_ex2(pid), private_ws_cim(pid));
        let agree = match (ex2, cim) {
            (Some(a), Some(b)) => Some((a as f64 - b as f64).abs() <= 0.2 * b as f64),
            _ => None,
        };
        let ver = std::process::Command::new("cmd")
            .args(["/c", "ver"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default();
        format!("memory pid={pid} EX2={ex2:?} CIM={cim:?} within20%={agree:?} os={ver}")
    }

    /// (CPU 时间毫秒, Private Working Set 字节)。
    pub fn usage(pid: u32) -> (u64, u64) {
        let ms = |t: FILETIME| {
            ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) / 10_000
        };
        // SAFETY: 以只读查询权限打开进程，读取时间与内存计数后关闭句柄。
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return (0, 0);
            };
            let (mut c, mut e, mut k, mut u) = Default::default();
            let _ = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
            let _ = CloseHandle(h);
            let (mem, how) = private_ws(pid);
            crate::out!("diag: 内存读法 {how}");
            (ms(k) + ms(u), mem)
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod plat {
    //! macOS：宿主为测试宿主应用的独立实例，按键用 HID 层 `CGEventPost`，浮层为常驻程序层级 101 的屏上窗口。

    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;
    use tabtile_core::app_info::APP_ID;
    use tabtile_core::config::Config;

    use super::{Host, K};
    use crate::harness::{self, on_main};
    use crate::mac_switcher;

    pub const HOST_APP: &str = crate::mac::HOST_APP_ID;
    pub const MINIMIZED: &str = "--miniaturize";
    pub const HANG: &str = "--hang";
    pub const TOGGLE: &str = "--toggle-on-f";
    pub const NEW_WINDOW_ARGS: &[&str] = &["--signals"];
    pub const FULLSCREEN_SETTLE: Duration = Duration::from_millis(2500);
    pub const MEM_LABEL: &str = "macOS phys_footprint";

    const OPT: (u16, u64) = (0x3A, 0x0008_0000);

    /// 当前按住的修饰键位。
    static FLAGS: AtomicU64 = AtomicU64::new(0);

    /// 本测试启动的常驻程序进程号。
    static STARTED: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

    /// 包标识为 `bundle` 的正在运行的进程（在主线程查询）。
    fn app_pids(bundle: &'static str) -> Vec<i32> {
        on_main(move |_| {
            NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
                bundle,
            ))
            .iter()
            .map(|a| a.processIdentifier())
            .collect()
        })
    }

    /// 后台启动常驻程序（`open -g -n` 不抢前台），返回新实例的进程号（3 秒内出现唯一一个新实例时）。
    /// `mac::start_app` 要求在主线程运转运行循环，本测试在后台线程，所以另行实现。
    pub fn start_app(config: &Path, _extra: &[&str]) -> Option<u32> {
        let before = app_pids(APP_ID);
        let app = crate::mac::host_app().with_file_name("TabTile.app");
        let ok = std::process::Command::new("/usr/bin/open")
            .args(["-g", "-n"])
            .arg(app)
            .arg("--args")
            .arg("--config")
            .arg(config)
            // ⌘Tab 恢复记录放到测试目录，不动本机常驻实例的记录。
            .arg("--cmdtab-record-dir")
            .arg(config.with_file_name("state"))
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            crate::out!("diag: 启动 TabTile.app 失败");
            return None;
        }
        let mut new = Vec::new();
        harness::wait_until(Duration::from_secs(3), || {
            new = app_pids(APP_ID)
                .into_iter()
                .filter(|p| !before.contains(p))
                .collect();
            !new.is_empty()
        });
        match new.as_slice() {
            [pid] => {
                STARTED.lock().unwrap_or_else(|e| e.into_inner()).push(*pid);
                Some(*pid as u32)
            }
            other => {
                crate::out!("diag: 新的 TabTile 实例 {other:?}，不登记为测试实例");
                None
            }
        }
    }

    /// 结束本测试启动的常驻程序：先正常退出，3 秒内未结束则强制结束。
    pub fn stop_app() {
        let pids: Vec<i32> = STARTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        if pids.is_empty() {
            return;
        }
        let each = move |force: bool| {
            let pids = pids.clone();
            on_main(move |_| {
                let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(
                    &NSString::from_str(APP_ID),
                );
                let ours: Vec<_> = apps
                    .iter()
                    .filter(|a| pids.contains(&a.processIdentifier()))
                    .collect();
                for a in &ours {
                    if force {
                        a.forceTerminate();
                    } else {
                        a.terminate();
                    }
                }
                ours.len()
            })
        };
        each(false);
        if !harness::wait_until(Duration::from_secs(3), || each(false) == 0) {
            each(true);
        }
    }

    /// 启动宿主并取它的第一个窗口号（CGWindowID，与切换器日志一致）。
    pub fn launch(title: &str, extra: &[&str]) -> Option<Host> {
        let mut args = vec!["--title", title];
        args.extend_from_slice(extra);
        let pid = mac_switcher::launch(&args)?;
        let mut key = None;
        harness::wait_until(Duration::from_secs(5), || {
            key = on_main(move |_| tabtile_platform::snapshot())
                .windows
                .iter()
                .find(|w| w.pid == pid as u32)
                .map(|w| w.key);
            key.is_some()
        });
        key.map(|key| Host {
            pid: pid as u32,
            key,
        })
    }

    pub fn kill(pid: u32) {
        mac_switcher::signal(pid as i32, "KILL");
        harness::wait_until(Duration::from_secs(2), || !alive(pid));
    }

    pub fn kill_all() {
        on_main(|_| crate::mac::quit_hosts());
    }

    pub fn alive(pid: u32) -> bool {
        mac_switcher::host_pids().contains(&(pid as i32))
    }

    /// 宿主的窗口是否仍存在（macOS 关闭最后一个窗口后应用进程仍在）。
    pub fn window_exists(h: Host) -> bool {
        on_main(move |_| {
            tabtile_platform::snapshot()
                .windows
                .iter()
                .any(|w| w.key == h.key)
        })
    }

    pub fn front_pid() -> Option<u32> {
        on_main(|_| {
            objc2_app_kit::NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .map(|a| a.processIdentifier() as u32)
        })
    }

    pub fn make_front(h: Host) -> bool {
        mac_switcher::activate(h.pid as i32);
        harness::wait_until(Duration::from_secs(2), || front_pid() == Some(h.pid))
    }

    /// 让这个窗口成为焦点窗口（窗口级激活，与切换器切换相同；进程级激活只带出该进程上次的焦点窗口）。
    pub fn focus(h: Host) -> bool {
        let item = tabtile_core::switcher::ItemId::Window(h.key);
        on_main(move |_| tabtile_platform::activate(&item)).is_ok()
            && harness::wait_until(Duration::from_secs(2), || front_pid() == Some(h.pid))
    }

    /// 另一个应用的窗口：新开一个计算器实例（系统自带、单窗口、不含用户内容），返回它的窗口与结束它的清理函数。
    /// 只认启动后新出现的唯一计算器进程，测试前已经开着的计算器不受影响。
    pub fn launch_other() -> Option<(Host, super::Cleanup)> {
        const CALCULATOR: &str = "com.apple.calculator";
        let before = app_pids(CALCULATOR);
        let opened = std::process::Command::new("/usr/bin/open")
            .args(["-n", "-a", "Calculator"])
            .status()
            .is_ok_and(|s| s.success());
        if !opened {
            crate::out!("diag: 启动计算器失败");
            return None;
        }
        let mut new = Vec::new();
        harness::wait_until(Duration::from_secs(5), || {
            new = app_pids(CALCULATOR)
                .into_iter()
                .filter(|p| !before.contains(p))
                .collect();
            !new.is_empty()
        });
        let [pid] = new[..] else {
            crate::out!("diag: 新的计算器进程 {new:?}，不作为测试窗口");
            return None;
        };
        let mut key = None;
        harness::wait_until(Duration::from_secs(5), || {
            key = on_main(|_| tabtile_platform::snapshot())
                .windows
                .iter()
                .find(|w| w.pid == pid as u32)
                .map(|w| w.key);
            key.is_some()
        });
        let Some(key) = key else {
            mac_switcher::signal(pid, "KILL");
            return None;
        };
        let cleanup: super::Cleanup = Box::new(move || {
            mac_switcher::signal(pid, "KILL");
            Ok(())
        });
        Some((
            Host {
                pid: pid as u32,
                key,
            },
            cleanup,
        ))
    }

    /// 由切换器日志里的 `Window(号)` 找到它所属的进程号。
    pub fn pid_of(id: &str) -> Option<u32> {
        let key: u64 = id
            .strip_prefix("Window(")?
            .strip_suffix(')')?
            .parse()
            .ok()?;
        on_main(move |_| {
            tabtile_platform::snapshot()
                .windows
                .iter()
                .find(|w| w.key == key)
                .map(|w| w.pid)
        })
    }

    pub fn hold(down: bool) {
        let flags = if down { OPT.1 } else { 0 };
        FLAGS.store(flags, Ordering::SeqCst);
        mac_switcher::key(OPT.0, down, flags, false);
    }

    /// 键 `k` 的虚拟键码。
    fn code(k: K) -> u16 {
        match k {
            K::Tab => 0x30,
            K::W => 0x0D,
            K::Q => 0x0C,
            K::Escape => 0x35,
            K::Left => 0x7B,
            K::Grave => 0x32,
            K::M => 0x2E,
            K::Enter => 0x24,
            K::F => 0x03,
            K::H => 0x04,
        }
    }

    pub fn tap(k: K) {
        let flags = FLAGS.load(Ordering::SeqCst);
        mac_switcher::key(code(k), true, flags, false);
        mac_switcher::key(code(k), false, flags, false);
    }

    /// 按下即松开：按一下 `k` 后立即松开修饰键，三个事件之间不等待。
    pub fn tap_release(k: K) {
        let flags = FLAGS.load(Ordering::SeqCst);
        mac_switcher::key(code(k), true, flags, false);
        mac_switcher::key(code(k), false, flags, false);
        hold(false);
    }

    /// 常驻程序 `pid` 是否有层级 101（NSPopUpMenuWindowLevel）的屏上窗口。
    pub fn overlay_visible(pid: u32) -> bool {
        use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CFType};
        use objc2_core_graphics::{
            CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowLayer, kCGWindowOwnerPID,
        };
        let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0)
        else {
            return false;
        };
        // SAFETY: 数组元素都是 CFDictionary<CFString, CFType>；键为 CoreGraphics 常量。
        let (list, k_pid, k_layer) = unsafe {
            let list: &CFArray<CFDictionary<CFString, CFType>> = list.cast_unchecked();
            (list, kCGWindowOwnerPID, kCGWindowLayer)
        };
        list.iter().any(|info| {
            let n = |k: &CFString| {
                info.get(k)
                    .and_then(|v| v.downcast::<CFNumber>().ok())
                    .and_then(|n| n.as_i64())
            };
            n(k_pid) == Some(i64::from(pid)) && n(k_layer) == Some(101)
        })
    }

    /// 常驻程序浮层窗口的外框（x, y, 宽, 高，全局点，左上原点）；不在屏上时为 None。
    pub fn overlay_frame(pid: u32) -> Option<(i32, i32, i32, i32)> {
        use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CFType, CGRect};
        use objc2_core_graphics::{
            CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
            kCGWindowBounds, kCGWindowLayer, kCGWindowOwnerPID,
        };
        let list = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0)?;
        // SAFETY: 数组元素都是 CFDictionary<CFString, CFType>；键为 CoreGraphics 常量。
        let (list, k_pid, k_layer, k_bounds) = unsafe {
            let list: &CFArray<CFDictionary<CFString, CFType>> = list.cast_unchecked();
            (list, kCGWindowOwnerPID, kCGWindowLayer, kCGWindowBounds)
        };
        list.iter().find_map(|info| {
            let n = |k: &CFString| {
                info.get(k)
                    .and_then(|v| v.downcast::<CFNumber>().ok())
                    .and_then(|n| n.as_i64())
            };
            if n(k_pid) != Some(i64::from(pid)) || n(k_layer) != Some(101) {
                return None;
            }
            let dict = info.get(k_bounds)?.downcast::<CFDictionary>().ok()?;
            let mut r = CGRect::default();
            // SAFETY: bounds 字典由系统生成，r 为有效的输出结构。
            unsafe { CGRectMakeWithDictionaryRepresentation(Some(&dict), &mut r) }.then(|| {
                (
                    r.origin.x.round() as i32,
                    r.origin.y.round() as i32,
                    r.size.width.round() as i32,
                    r.size.height.round() as i32,
                )
            })
        })
    }

    /// macOS 的显示器坐标与浮层排布都以点为单位。
    pub fn display_scale(_f: (i32, i32, i32, i32)) -> f64 {
        1.0
    }

    /// 横坐标 `x` 所在显示器的宽度（点）。
    pub fn screen_width_at(x: i32) -> i32 {
        on_main(move |_| {
            tabtile_platform::displays()
                .into_iter()
                .find(|d| x >= d.frame.x && x < d.frame.x + d.frame.w)
                .map_or(0, |d| d.frame.w)
        })
    }

    /// 把光标移到 (x, y)（全局点）后单击左键。
    pub fn click_at(x: i32, y: i32) {
        mac_switcher::mouse_at(x, y, true);
    }

    /// 把光标移到 (x, y)（全局点）。
    pub fn move_to(x: i32, y: i32) {
        mac_switcher::mouse_at(x, y, false);
    }

    /// 在光标处滚动 `lines` 行（正数显示更靠后的内容）。
    pub fn wheel(lines: i32) {
        for _ in 0..lines.unsigned_abs() {
            mac_switcher::wheel(if lines > 0 { -1 } else { 1 });
        }
    }

    pub fn new_window(h: Host) {
        mac_switcher::signal(h.pid as i32, "USR1");
    }

    /// 原生全屏的宿主（在它自己的 Space 上）与清理函数。
    pub fn other_desktop_host(_anchor: Host) -> Option<(Host, super::Cleanup)> {
        let h = launch("tabtile-sw-F", &["--fullscreen"])?;
        std::thread::sleep(Duration::from_millis(2500));
        Some((
            h,
            Box::new(move || {
                kill(h.pid);
                if alive(h.pid) {
                    Err("全屏宿主没有退出".into())
                } else {
                    Ok(())
                }
            }),
        ))
    }

    /// macOS 用默认的 ⌥Tab（系统不保留它，放行后到达宿主）。
    pub fn exception_trigger_config(_cfg: &mut Config) {}

    pub fn exception_trigger() {
        hold(true);
        tap(K::Tab);
        hold(false);
    }

    pub fn trigger_reached(keys_log: &Path, from: usize) -> bool {
        mac_switcher::host_keys(&keys_log.to_string_lossy())
            .get(from..)
            .unwrap_or_default()
            .iter()
            .any(|l| l.contains("keycode=48 "))
    }

    pub fn toggle_fullscreen() {
        let flags = FLAGS.load(Ordering::SeqCst);
        mac_switcher::key(0x03, true, flags, false);
        mac_switcher::key(0x03, false, flags, false);
    }

    /// `mach_timebase_info` 的输出：mach 时间单位换算为纳秒的比例。
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }

    /// (CPU 时间毫秒, phys_footprint 字节)；`ri_user_time` 等以 mach 时间单位计，按 timebase 换算。
    pub fn usage(pid: u32) -> (u64, u64) {
        // SAFETY: info 为对应 flavor 的结构体；timebase 为有效输出参数。
        unsafe {
            let mut info: libc::rusage_info_v2 = std::mem::zeroed();
            if libc::proc_pid_rusage(pid as i32, libc::RUSAGE_INFO_V2, (&raw mut info).cast()) != 0
            {
                return (0, 0);
            }
            let mut tb = Timebase { numer: 1, denom: 1 };
            mach_timebase_info(&mut tb);
            let ns = (info.ri_user_time + info.ri_system_time) * u64::from(tb.numer)
                / u64::from(tb.denom.max(1));
            (ns / 1_000_000, info.ri_phys_footprint)
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    /// 同一进程的启动时刻多次读取（跨过几个整秒）必须一致，路径为本进程的可执行文件。
    #[test]
    fn instance_start_is_stable() {
        let pid = std::process::id();
        let (first, path) = super::instance(pid).expect("本进程");
        for _ in 0..60 {
            std::thread::sleep(std::time::Duration::from_millis(37));
            assert_eq!(super::instance(pid).map(|i| i.0), Some(first));
        }
        assert_eq!(
            std::path::Path::new(&path),
            std::env::current_exe().expect("本进程路径")
        );
    }
}

#[cfg(test)]
mod metrics_tests {
    use super::*;

    /// 测量驱动按住 Alt 再按 Tab 打开第一套：测量配置的第一套必须是 Alt+Tab，
    /// 不能沿用默认配置的第一套（默认第一套为 ⌘Tab）。
    #[test]
    fn metrics_config_matches_driver_keys() {
        let path = std::env::temp_dir().join(format!(
            "tabtile-metrics-config-{}.json",
            std::process::id()
        ));
        assert!(metrics_config(&[path.display().to_string()]));
        let cfg = tabtile_core::config::load(&path).config;
        let _ = std::fs::remove_file(&path);
        let sets = &cfg.switcher.sets;
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[0].shortcut, "alt+tab".parse().expect("合法的组合"));
        assert_eq!(sets[0].style, tabtile_core::switcher::Style::Icons);
        assert_eq!(sets[1].shortcut, "alt+grave".parse().expect("合法的组合"));
        assert_eq!(sets[1].style, tabtile_core::switcher::Style::Thumbnails);
        assert_eq!(sets[0].apps, sets[1].apps);
        assert_eq!(sets[0].screens, sets[1].screens);
    }
}
