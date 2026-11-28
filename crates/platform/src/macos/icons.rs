//! macOS 图标：在辅助进程 `tabtile-iconhelper` 里取图标，常驻进程只解析它输出的位图：取过图标的进程每个应用会多占约 0.7~2.1MB 且不回落，放在用完即退出的辅助进程里，常驻内存不受影响。

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{event_loop, mainq};
use crate::{AppId, Bitmap, Event, IconBatch};

/// 图标边长（像素）。
const ICON_SIZE: u32 = 256;
/// 辅助进程的运行上限：超过时结束并回收它。
const HELPER_TIMEOUT: Duration = Duration::from_secs(5);
/// 辅助进程的文件名（与调用方可执行文件同目录）。
const HELPER_NAME: &str = "tabtile-iconhelper";

/// 解析辅助进程的输出：返回完整收到的位图（序号与位图）；`NONE` 记录与末尾截断的记录不返回。
pub fn parse_icon_stream(bytes: &[u8]) -> Vec<(usize, Bitmap)> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while let Some(nl) = rest.iter().position(|b| *b == b'\n') {
        let Ok(header) = std::str::from_utf8(&rest[..nl]) else {
            break;
        };
        rest = &rest[nl + 1..];
        let fields: Vec<&str> = header.split(' ').collect();
        match fields.as_slice() {
            ["NONE", i] if i.parse::<usize>().is_ok() => {}
            ["ICON", i, w, h] => {
                let (Ok(i), Ok(w), Ok(h)) =
                    (i.parse::<usize>(), w.parse::<u32>(), h.parse::<u32>())
                else {
                    break;
                };
                let len = w as usize * h as usize * 4;
                if rest.len() < len {
                    break;
                }
                out.push((
                    i,
                    Bitmap {
                        width: w,
                        height: h,
                        rgba: rest[..len].to_vec(),
                    },
                ));
                rest = &rest[len..];
            }
            _ => break,
        }
    }
    out
}

/// 请求一批应用的图标（应用标识与图标路径）。每次请求恰好回一次 `Event::IconsReady`：`requested` 为本次请求的全部应用，
/// `icons` 只含取到的位图；辅助进程启动失败、输出截断或超时时只含已完整收到的部分。必须在主线程调用。
pub fn request_icons(apps: Vec<(AppId, String)>) {
    std::thread::spawn(move || {
        let requested: Vec<AppId> = apps.iter().map(|(a, _)| a.clone()).collect();
        let icons = run_helper(&apps)
            .into_iter()
            .filter_map(|(i, bm)| apps.get(i).map(|(a, _)| (a.clone(), Arc::new(bm))))
            .collect();
        mainq::run(move || event_loop::dispatch(Event::IconsReady(IconBatch { requested, icons })));
    });
}

/// 按路径读一组图标（阻塞）：返回与 `paths` 等长、顺序一致的结果，读不到的位置为 None。供设置程序在后台线程调用，
/// 不要在界面线程调用。经图标辅助进程读取，启动失败、输出截断或超时时只有已完整收到的位置为 Some。
pub fn load_icons(paths: &[String]) -> Vec<Option<Bitmap>> {
    let apps: Vec<(AppId, String)> = paths.iter().map(|p| (AppId::new(), p.clone())).collect();
    let mut out: Vec<Option<Bitmap>> = paths.iter().map(|_| None).collect();
    for (i, bm) in run_helper(&apps) {
        if let Some(slot) = out.get_mut(i) {
            *slot = Some(bm);
        }
    }
    out
}

/// 运行辅助进程并读完它的输出；超过上限时结束它。总会回收子进程。
fn run_helper(apps: &[(AppId, String)]) -> Vec<(usize, Bitmap)> {
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let spawned = Command::new(exe.with_file_name(HELPER_NAME))
        .arg("--size")
        .arg(ICON_SIZE.to_string())
        .args(apps.iter().map(|(_, p)| p))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            log::warn!("启动图标辅助进程失败：{e}");
            return Vec::new();
        }
    };
    let mut stdout = child.stdout.take().expect("已设为管道");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + HELPER_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                log::warn!("图标辅助进程超时，已结束");
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    // 子进程退出后管道关闭，读取线程随之结束。
    parse_icon_stream(&reader.join().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_icon_records() {
        let mut bytes = b"ICON 0 2 1\n".to_vec();
        bytes.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        bytes.extend_from_slice(b"NONE 1\n");
        bytes.extend_from_slice(b"ICON 2 1 1\n");
        bytes.extend_from_slice(&[9, 9, 9, 9]);
        // 末尾截断：声明 2×2 却只有 3 字节。
        bytes.extend_from_slice(b"ICON 3 2 2\n");
        bytes.extend_from_slice(&[0, 0, 0]);
        let got = parse_icon_stream(&bytes);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].0, got[0].1.width, got[0].1.height), (0, 2, 1));
        assert_eq!(got[0].1.rgba, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!((got[1].0, got[1].1.rgba.len()), (2, 4));
        // 头部损坏时停止解析，已解析的保留。
        let mut bad = b"ICON 0 1 1\n".to_vec();
        bad.extend_from_slice(&[1, 1, 1, 1]);
        bad.extend_from_slice(b"garbage\n");
        assert_eq!(parse_icon_stream(&bad).len(), 1);
    }
}
