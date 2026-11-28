//! 编译设置界面并打包翻译：macOS 用 Slint 的 cupertino 风格，Windows 用 fluent 风格，与各自系统的控件观感一致。

/// 编译设置界面及 Windows exe 资源，所需产物编译失败时终止构建。
fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS");
    let style = if target_os.as_deref() == Ok("macos") {
        "cupertino"
    } else {
        "fluent"
    };
    let config = slint_build::CompilerConfiguration::new()
        .with_style(style.into())
        .with_bundled_translations("lang")
        // 单元测试按可访问名称查找界面元素（ElementHandle）需要调试信息；只在 debug 构建打开，发布构建不受影响。
        .with_debug_info(std::env::var("PROFILE").as_deref() == Ok("debug"));
    slint_build::compile_with_config("ui/app.slint", config).expect("编译 ui/app.slint");

    if target_os.as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=tabtile-settings.rc");
        println!("cargo:rerun-if-changed=../app/tabtile.rc");
        println!("cargo:rerun-if-changed=../../assets/icons/app.ico");
        let version = [
            concat!("TABTILE_VERSION=\"", env!("CARGO_PKG_VERSION"), "\""),
            concat!(
                "TABTILE_VERSION_NUMBERS=",
                env!("CARGO_PKG_VERSION_MAJOR"),
                ",",
                env!("CARGO_PKG_VERSION_MINOR"),
                ",",
                env!("CARGO_PKG_VERSION_PATCH"),
                ",0"
            ),
        ];
        let result =
            embed_resource::compile_for("tabtile-settings.rc", ["tabtile-settings"], version);
        if cfg!(windows) {
            result.manifest_required()
        } else {
            result.manifest_optional()
        }
        .expect("编译 tabtile-settings.exe 的 Windows 资源失败");
    }
}
