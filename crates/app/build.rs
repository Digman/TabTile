//! 把应用图标和 Cargo 版本号编进 tabtile.exe 的资源（见 `tabtile.rc`）。
//!
//! Windows 主机上（实际构建都在 Windows 虚拟机里进行）必须编译成功；在 macOS 上以 Windows 为目标做检查时
//! 没有资源编译器，允许跳过；目标不是 Windows 时什么也不做。

/// 编译常驻程序的 Windows 资源，Windows 主机上的资源编译失败会终止构建。
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=tabtile.rc");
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
    let result = embed_resource::compile_for("tabtile.rc", ["tabtile"], version);
    if cfg!(windows) {
        result.manifest_required()
    } else {
        result.manifest_optional()
    }
    .expect("编译 tabtile.exe 的 Windows 资源失败");
}
