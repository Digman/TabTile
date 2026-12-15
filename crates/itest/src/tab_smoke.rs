//! 两平台 `tabs-smoke` 共用的测试页、结果计数与读数辅助（与平台无关）。

use tabtile_platform::{TabClose, TabInfo, TabRead, TabTarget};

use crate::Cases;

/// tabs-smoke 驱动自己的会话号。
pub(crate) const TAB_TOKEN: u64 = 9_000_001;

/// tabs-smoke 的测试页目录：macOS 为 `/tmp/tt-tab-smoke`，Windows 为临时目录下的 `tt-tab-smoke`。
pub(crate) fn pages_dir() -> std::path::PathBuf {
    #[cfg(target_os = "macos")]
    let dir = std::path::PathBuf::from("/tmp/tt-tab-smoke");
    #[cfg(windows)]
    let dir = std::env::temp_dir().join("tt-tab-smoke");
    dir
}

/// 垂直标签栏用例的独立用户目录 `profile`（在测试页目录下）：还没有偏好文件时写入打开垂直标签栏的设置（Chrome 为
/// `vertical_tabs.enabled`，Edge 为 `edge.vertical_tabs.opened`）；已有时不动，浏览器会保留这项设置。
pub(crate) fn seed_vertical(
    profile: &str,
    browser: tabtile_platform::Browser,
) -> std::io::Result<()> {
    let pref = pages_dir()
        .join(profile)
        .join("Default")
        .join("Preferences");
    if pref.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(pages_dir().join(profile).join("Default"))?;
    let body = match browser {
        tabtile_platform::Browser::Edge => {
            r#"{"edge":{"vertical_tabs":{"opened":true,"collapsed":false}}}"#
        }
        _ => r#"{"vertical_tabs":{"enabled":true,"collapsed_state":false}}"#,
    };
    std::fs::write(pref, body)
}

/// tabs-smoke 的结果行计数：每行既打印 `case:` 行，也计入通过数或失败数。
pub(crate) struct Tally {
    cases: Cases,
    pub(crate) ok: u32,
    pub(crate) fail: u32,
}

impl Tally {
    pub(crate) fn new() -> Tally {
        Tally {
            cases: Cases::new(),
            ok: 0,
            fail: 0,
        }
    }

    pub(crate) fn check(&mut self, name: &str, pass: bool, detail: impl std::fmt::Display) {
        self.cases.check(name, pass, detail);
        if pass {
            self.ok += 1;
        } else {
            self.fail += 1;
        }
    }
}

/// 写出测试页：第 1 页第一次离开时弹离开确认（之后不再弹，收尾关窗不受拦），第 2 页每 0.3 秒改标题。
pub(crate) fn write_tab_pages() -> std::io::Result<()> {
    std::fs::create_dir_all(pages_dir())?;
    let pages = [
        (
            "tt-tab-1",
            r#"<h1 style="font-size:80px">tt-tab-1</h1><script>let asked=false;addEventListener("beforeunload",e=>{if(asked)return;asked=true;e.preventDefault();e.returnValue=""})</script>"#,
        ),
        (
            "tt-tab-2",
            r#"<h1>tt-tab-2</h1><script>let n=0;setInterval(()=>{document.title="tt-tab-2 "+(++n)},300)</script>"#,
        ),
        ("tt-tab-3", "<h1>tt-tab-3</h1>"),
        ("tt-tab-4", "<h1>tt-tab-4</h1>"),
        ("tt-tab-5", "<h1>tt-tab-5</h1>"),
        ("tt-tab-6", "<h1>tt-tab-6</h1>"),
        ("tt-tab-a11y", "<h1>tt-tab-a11y</h1>"),
    ];
    for (name, body) in pages {
        std::fs::write(
            pages_dir().join(format!("{name}.html")),
            format!("<!doctype html><title>{name}</title>{body}"),
        )?;
    }
    Ok(())
}

/// 测试页 `name` 的文件路径。
pub(crate) fn tab_page(name: &str) -> String {
    pages_dir()
        .join(format!("{name}.html"))
        .display()
        .to_string()
}

/// 测试页 `name` 的 `file:` 地址。
pub(crate) fn tab_url(name: &str) -> String {
    let path = tab_page(name).replace('\\', "/");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

/// close-many 的判定：关闭后台标签 `target` 的结果 `r` 与关闭前后的读数 `before`、`left`。`closable`（选中后
/// 会露出关闭控件）时要求已关闭、只少了目标、其余身份与顺序不变；否则要求没关掉、身份与顺序都不变。两种情况都要求
/// 原来的当前页仍是当前。
pub(crate) fn many_closed(
    closable: bool,
    before: &TabRead,
    target: tabtile_platform::TabId,
    r: &TabClose,
    left: &TabRead,
) -> bool {
    let ids = |read: &TabRead| tab_list(read).iter().map(|t| t.id).collect::<Vec<_>>();
    let active = |read: &TabRead| single_active(read).map(|i| tab_list(read)[i].id);
    let mut want = ids(before);
    if closable {
        want.retain(|&id| id != target);
    }
    let result = if closable {
        matches!(r, TabClose::Closed(_))
    } else {
        matches!(r, TabClose::Failed)
    };
    result && ids(left) == want && active(before).is_some() && active(left) == active(before)
}

/// 读数里的标签；不是标签列表时为空。
pub(crate) fn tab_list(r: &TabRead) -> &[TabInfo] {
    match r {
        TabRead::Tabs(tabs) => tabs,
        _ => &[],
    }
}

/// 读数第 `index` 个标签作为关闭目标（按读数填标签数与是否当前）。
pub(crate) fn tab_target(window: u64, r: &TabRead, index: usize) -> Option<TabTarget> {
    let tabs = tab_list(r);
    tabs.get(index).map(|t| TabTarget {
        window,
        id: t.id,
        index,
        count: tabs.len(),
        active: t.active == Some(true),
    })
}

/// 当前为真的标签下标（恰好一个时）。
pub(crate) fn single_active(r: &TabRead) -> Option<usize> {
    let tabs = tab_list(r);
    let actives: Vec<usize> = (0..tabs.len())
        .filter(|&i| tabs[i].active == Some(true))
        .collect();
    (actives.len() == 1 && tabs.iter().all(|t| t.active.is_some())).then(|| actives[0])
}

/// 读数的结果摘要（不含标题）。
pub(crate) fn tab_summary(r: &TabRead) -> String {
    match r {
        TabRead::Tabs(t) => format!("tabs={} active={:?}", t.len(), single_active(r)),
        TabRead::Window(t) => format!("window id={}", t.id.0),
        TabRead::Gone => "gone".to_owned(),
        TabRead::Unreadable => "unreadable".to_owned(),
    }
}

/// 关闭结果的名字（不含标题）。
pub(crate) fn close_name(r: &TabClose) -> String {
    match r {
        TabClose::Closed(read) => format!("closed({})", tab_summary(read)),
        TabClose::Changed(read) => format!("changed({})", tab_summary(read)),
        TabClose::Failed => "failed".to_owned(),
        TabClose::Blocked => "blocked".to_owned(),
        TabClose::Unsure => "unsure".to_owned(),
    }
}
