//! 运行中应用与应用文件识别（设置界面添加例外应用用）：标识为小写 exe 文件名，名称为版本信息的 FileDescription。

use std::collections::HashSet;
use std::path::Path;

use super::snapshot;
use crate::AppEntry;

/// 本程序的常驻进程与设置进程，不列入。
const OWN: [&str; 2] = ["tabtile.exe", "tabtile-settings.exe"];

/// exe 完整路径对应的应用。
fn entry(path: &str) -> Option<AppEntry> {
    let file = path.rsplit('\\').next().filter(|f| !f.is_empty())?;
    Some(AppEntry {
        name: snapshot::app_name(path),
        id: file.to_lowercase(),
    })
}

/// 拥有可切换顶层窗口的进程（取自窗口快照），按名称排序、按标识去重。须在主线程调用。
pub fn running_apps() -> Vec<AppEntry> {
    let mut seen = HashSet::new();
    let mut out: Vec<AppEntry> = snapshot::snapshot()
        .windows
        .iter()
        .filter_map(|w| entry(&w.icon_path))
        .filter(|e| !OWN.contains(&e.id.as_str()) && seen.insert(e.id.clone()))
        .collect();
    out.sort_by_key(|e| e.name.to_lowercase());
    out
}

/// `.exe` 文件的标识与名称；不是存在的 exe 文件时为 `None`。
pub fn app_from_path(path: &Path) -> Option<AppEntry> {
    let is_exe = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !is_exe || !path.is_file() {
        return None;
    }
    entry(path.to_str()?)
}

/// 正在运行的同名 exe 的名称；没有运行时为 `None`（只凭 exe 名无法定位文件）。须在主线程调用。
pub fn app_name(id: &str) -> Option<String> {
    running_apps()
        .into_iter()
        .find(|a| a.id.eq_ignore_ascii_case(id))
        .map(|a| a.name)
}
