//! 运行中应用与应用文件识别（设置界面添加例外应用用）。

use std::collections::HashSet;
use std::path::Path;

use objc2_app_kit::{NSApplicationActivationPolicy, NSWorkspace};
use objc2_foundation::{NSBundle, NSFileManager, NSString};
use tabtile_core::app_info::APP_ID;

use crate::AppEntry;

/// 列出有 bundle id 的 Regular 应用，排除本程序，按名称排序并按标识去重。
pub fn running_apps() -> Vec<AppEntry> {
    let mut seen = HashSet::new();
    let mut out: Vec<AppEntry> = NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .filter_map(|a| {
            let id = a.bundleIdentifier()?.to_string();
            let name = a
                .localizedName()
                .map_or_else(|| id.clone(), |n| n.to_string());
            Some(AppEntry { name, id })
        })
        .filter(|e| e.id != APP_ID && seen.insert(e.id.clone()))
        .collect();
    out.sort_by_key(|e| e.name.to_lowercase());
    out
}

/// `.app` 包的标识与显示名；不是应用包或没有 bundle id 时为 `None`。
pub fn app_from_path(path: &Path) -> Option<AppEntry> {
    let bundle = NSBundle::bundleWithPath(&NSString::from_str(path.to_str()?))?;
    let id = bundle.bundleIdentifier()?.to_string();
    Some(AppEntry {
        name: display_name(path),
        id,
    })
}

/// 已安装应用的显示名；系统找不到该标识的应用时为 `None`。
pub fn app_name(id: &str) -> Option<String> {
    let url = NSWorkspace::sharedWorkspace()
        .URLForApplicationWithBundleIdentifier(&NSString::from_str(id))?;
    Some(display_name(Path::new(&url.path()?.to_string())))
}

/// 访达里显示的名称，去掉 `.app` 后缀。
fn display_name(path: &Path) -> String {
    let name = NSFileManager::defaultManager()
        .displayNameAtPath(&NSString::from_str(&path.to_string_lossy()))
        .to_string();
    name.strip_suffix(".app")
        .map_or(name.clone(), str::to_owned)
}
