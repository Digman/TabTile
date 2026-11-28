//! Windows 检查新版本：在后台线程用 WinHTTP 查询最新发布，结果回主线程派发；用默认浏览器打开发布页。

use std::ffi::c_void;

use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_DISABLE_COOKIES,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use super::event_loop;
use crate::Event;

/// 解析、连接、发送、接收各阶段的超时（毫秒）。
const TIMEOUT_MS: i32 = 30_000;
/// HTTPS 默认端口。
const HTTPS_PORT: u16 = 443;

/// 后台查询 `url`（GitHub 最新发布接口，必须是 https），带 `Accept: application/vnd.github+json` 与
/// `User-Agent: user_agent`，不收发 Cookie，超时 30 秒。每次调用恰好回一次 `Event::ReleaseFetched`（在主线程派发）。
pub fn fetch_release(url: &str, user_agent: &str) {
    let (url, user_agent) = (url.to_owned(), user_agent.to_owned());
    std::thread::spawn(move || {
        let result = get(&url, &user_agent);
        if !event_loop::post_job(move || event_loop::dispatch(Event::ReleaseFetched(result))) {
            log::warn!("update: 无法把检查结果交给主线程");
        }
    });
}

/// WinHTTP 句柄，离开作用域时关闭。
struct Handle(*mut c_void);

impl Handle {
    /// 包装 WinHTTP 返回的句柄；为空时返回带阶段名与系统错误的原因。
    fn new(raw: *mut c_void, step: &str) -> Result<Handle, String> {
        if raw.is_null() {
            return Err(format!(
                "{step} 失败：{}",
                windows::core::Error::from_thread()
            ));
        }
        Ok(Handle(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: 句柄由 WinHTTP 返回且只关闭一次。
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// 同步执行一次 GET：状态码 200 且响应为 UTF-8 时返回响应体，其余返回原因。
fn get(url: &str, user_agent: &str) -> Result<String, String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("只支持 https 网址：{url}"))?;
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, format!("/{path}")),
        None => (rest, "/".to_owned()),
    };
    let fail = |step: &'static str| move |e: windows::core::Error| format!("{step} 失败：{e}");
    // SAFETY: 句柄都由上一步成功返回，并由 Handle 在本函数结束时按创建的逆序关闭；缓冲区长度与传入的长度一致。
    unsafe {
        let session = Handle::new(
            WinHttpOpen(
                &HSTRING::from(user_agent),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ),
            "WinHttpOpen",
        )?;
        WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS)
            .map_err(fail("WinHttpSetTimeouts"))?;
        let connect = Handle::new(
            WinHttpConnect(session.0, &HSTRING::from(host), HTTPS_PORT, 0),
            "WinHttpConnect",
        )?;
        let request = Handle::new(
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                &HSTRING::from(path.as_str()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ),
            "WinHttpOpenRequest",
        )?;
        // 关掉会话内的自动 Cookie：服务器（或跳转）种下的 Cookie 不会在后续请求里回带。
        WinHttpSetOption(
            Some(request.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&WINHTTP_DISABLE_COOKIES.to_ne_bytes()),
        )
        .map_err(fail("WinHttpSetOption"))?;
        let accept: Vec<u16> = "Accept: application/vnd.github+json"
            .encode_utf16()
            .collect();
        WinHttpAddRequestHeaders(request.0, &accept, WINHTTP_ADDREQ_FLAG_ADD)
            .map_err(fail("WinHttpAddRequestHeaders"))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(fail("WinHttpSendRequest"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(fail("WinHttpReceiveResponse"))?;
        let mut status = 0u32;
        let mut len = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(fail("WinHttpQueryHeaders"))?;
        if status != 200 {
            return Err(format!("HTTP 状态码 {status}"));
        }
        let mut body = Vec::new();
        loop {
            let mut available = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut available)
                .map_err(fail("WinHttpQueryDataAvailable"))?;
            if available == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + available as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                body[start..].as_mut_ptr().cast(),
                available,
                &mut read,
            )
            .map_err(fail("WinHttpReadData"))?;
            body.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }
        String::from_utf8(body).map_err(|_| "响应不是 UTF-8".to_owned())
    }
}

/// 用默认浏览器打开 `url`。
pub fn open_url(url: &str) {
    // SAFETY: 打开网址，不需要窗口句柄。
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(url),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
}
