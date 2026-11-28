//! 应用标识与发布信息。

/// macOS 应用包标识，也是平台层过滤自身所用的标识。
pub const APP_ID: &str = "io.github.jason213.tabtile";

/// 开源仓库地址。
pub const REPO_URL: &str = "https://github.com/Jason213/TabTile";

/// 返回设置页交给系统浏览器的最新发布页地址。
pub fn releases_url() -> String {
    format!("{REPO_URL}/releases/latest")
}

#[cfg(test)]
mod tests {
    use super::releases_url;

    /// 检查更新须打开仓库的最新发布页。
    #[test]
    fn releases_url_is_repo_latest() {
        assert_eq!(
            releases_url(),
            "https://github.com/Jason213/TabTile/releases/latest"
        );
    }
}
