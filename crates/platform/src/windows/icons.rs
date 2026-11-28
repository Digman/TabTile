//! Windows 图标：在后台线程用 `IShellItemImageFactory` 取 256×256 图标，每批回一次 `IconsReady`。

use std::sync::Arc;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
};
use windows::core::HSTRING;

use super::event_loop;
use crate::{AppId, Bitmap, Event, IconBatch};

/// 图标边长（像素）。
const ICON_SIZE: i32 = 256;

/// 请求一批应用的图标（应用标识与 exe 路径）。每次请求恰好回一次 `Event::IconsReady`：`requested` 为本次请求的全部应用，
/// `icons` 只含取到的位图。可在主线程调用，取图标在后台线程进行。
pub fn request_icons(apps: Vec<(AppId, String)>) {
    std::thread::spawn(move || {
        // SAFETY: 本线程初始化 COM（多线程套间），结束前反初始化。
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let requested: Vec<AppId> = apps.iter().map(|(a, _)| a.clone()).collect();
        let icons: Vec<(AppId, Arc<Bitmap>)> = apps
            .iter()
            .filter_map(|(a, p)| icon_for(p).map(|bm| (a.clone(), Arc::new(bm))))
            .collect();
        if com {
            // SAFETY: 与上面成功的 CoInitializeEx 配对。
            unsafe { CoUninitialize() };
        }
        event_loop::post_job(move || {
            event_loop::dispatch(Event::IconsReady(IconBatch { requested, icons }))
        });
    });
}

/// 按路径读一组图标（阻塞）：返回与 `paths` 等长、顺序一致的结果，读不到的位置为 None。供设置程序在后台线程调用，
/// 不要在界面线程调用。本函数在调用线程内初始化 COM，初始化成功时在返回前结束它；调用线程已处在别的套间时
/// 初始化会返回失败，但仍可在原套间里取图标，此时不做反初始化。
pub fn load_icons(paths: &[String]) -> Vec<Option<Bitmap>> {
    // SAFETY: 本线程初始化 COM（多线程套间），结束前反初始化。
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let out = paths.iter().map(|p| icon_for(p)).collect();
    if com {
        // SAFETY: 与上面成功的 CoInitializeEx 配对。
        unsafe { CoUninitialize() };
    }
    out
}

/// 取一个文件的图标并转为 RGBA8 预乘位图；失败时为 None。
fn icon_for(path: &str) -> Option<Bitmap> {
    // SAFETY: COM 已在本线程初始化；位图句柄用完删除；GetDIBits 的缓冲区按位图尺寸分配。
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let hbm = factory
            .GetImage(
                SIZE {
                    cx: ICON_SIZE,
                    cy: ICON_SIZE,
                },
                SIIGBF_ICONONLY,
            )
            .ok()?;
        let mut info = BITMAP::default();
        let ok = GetObjectW(
            HGDIOBJ(hbm.0),
            size_of::<BITMAP>() as i32,
            Some((&raw mut info).cast()),
        ) != 0;
        let (w, h) = (info.bmWidth, info.bmHeight.abs());
        let mut bgra = vec![0u8; (w * h * 4).max(0) as usize];
        let mut header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = GetDC(None);
        let lines = if ok && w > 0 && h > 0 {
            GetDIBits(
                dc,
                hbm,
                0,
                h as u32,
                Some(bgra.as_mut_ptr().cast()),
                &mut header,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };
        ReleaseDC(None, dc);
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        // 取不到位图信息、尺寸为零或没读全各行都算失败：不能把空位图当作读到了图标（调用方据此决定是否试后备路径）。
        (ok && w > 0 && h > 0 && lines == h).then(|| Bitmap {
            width: w as u32,
            height: h as u32,
            rgba: to_premultiplied_rgba(bgra),
        })
    }
}

/// BGRA 转为预乘的 RGBA：有颜色分量大于 alpha 的像素说明是未预乘的数据，此时按 alpha 预乘；否则视为已预乘。
fn to_premultiplied_rgba(mut px: Vec<u8>) -> Vec<u8> {
    let straight = px
        .as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
        if straight {
            let a = u16::from(p[3]);
            for c in &mut p[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::to_premultiplied_rgba;

    #[test]
    fn converts_bgra_to_premultiplied_rgba() {
        // 未预乘：蓝 200、alpha 128 → 预乘后约 100，且通道顺序变为 RGBA。
        assert_eq!(
            to_premultiplied_rgba(vec![200, 0, 10, 128]),
            vec![5, 0, 100, 128]
        );
        // 已预乘（所有分量都不超过 alpha）：只交换通道。
        assert_eq!(
            to_premultiplied_rgba(vec![50, 60, 70, 128]),
            vec![70, 60, 50, 128]
        );
    }
}
