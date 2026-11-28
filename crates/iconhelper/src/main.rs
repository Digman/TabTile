//! TabTile 的图标辅助进程（仅 macOS 使用）：为常驻进程取应用图标，取完即退出。
//!
//! 常驻进程不调用任何取图标的 API：系统为取图标留下的共享内存映射随本进程退出一起回收。
//! 用法：`tabtile-iconhelper --size <边长像素> <路径>...`。对每个路径按顺序向标准输出写一条记录：
//! 取到时为 `ICON <序号> <宽> <高>\n` 加 宽×高×4 字节的 RGBA8 预乘像素（按行从上到下），取不到时为 `NONE <序号>\n`。
//!
//! 本进程最多运行 `SELF_DEADLINE`：调用方在 5 秒时会结束它，但调用方自己先退出时（例如设置窗口在读图标期间被关闭）
//! 没有人回收，卡在取图标调用里的进程会一直留着，所以到时限自行退出。

/// 本进程的运行上限，比调用方的 5 秒超时略长：调用方还在时由它先结束本进程，这里只管调用方已经不在的情形。
#[cfg(target_os = "macos")]
const SELF_DEADLINE: std::time::Duration = std::time::Duration::from_secs(6);

#[cfg(target_os = "macos")]
fn main() {
    use std::io::Write as _;

    std::thread::spawn(|| {
        std::thread::sleep(SELF_DEADLINE);
        std::process::exit(2);
    });

    let args: Vec<String> = std::env::args().skip(1).collect();
    let (size, paths) = match args.split_first() {
        Some((flag, rest)) if flag == "--size" => match rest.split_first() {
            Some((n, paths)) => (n.parse::<usize>().unwrap_or(144), paths),
            None => (144, &[][..]),
        },
        _ => (144, &args[..]),
    };
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for (i, path) in paths.iter().enumerate() {
        let record = match render(path, size) {
            Some(pixels) => {
                let _ = writeln!(out, "ICON {i} {size} {size}");
                out.write_all(&pixels)
            }
            None => writeln!(out, "NONE {i}"),
        };
        if record.is_err() {
            return;
        }
    }
    let _ = out.flush();
}

/// 把 `path` 的图标渲染为 `size`×`size` 的 RGBA8 预乘位图；路径不存在或渲染失败时返回 None。
#[cfg(target_os = "macos")]
fn render(path: &str, size: usize) -> Option<Vec<u8>> {
    use objc2_app_kit::NSWorkspace;
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

    // iconForFile 对不存在的路径也返回通用图标，先确认路径存在。
    std::fs::metadata(path).ok()?;
    let icon = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(path));
    let side = size as f64;
    let mut proposed = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(side, side));
    // SAFETY: proposed 指向有效的栈变量；不提供参考上下文与提示。
    let image = unsafe { icon.CGImageForProposedRect_context_hints(&mut proposed, None, None) }?;
    let space = CGColorSpace::new_device_rgb()?;
    let mut pixels = vec![0u8; size * size * 4];
    // SAFETY: pixels 有 size×size×4 字节并在上下文存续期间有效；参数组合为 8 位 RGBA 预乘、每行 size×4 字节。
    let context = unsafe {
        CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(),
            size,
            size,
            8,
            size * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    CGContext::draw_image(
        Some(&context),
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(side, side)),
        Some(&image),
    );
    drop(context);
    Some(pixels)
}

/// 其他平台不需要辅助进程。
#[cfg(not(target_os = "macos"))]
fn main() {}
