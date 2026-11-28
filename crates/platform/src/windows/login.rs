//! 登录时启动：在 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 写或删值 `TabTile`。

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::core::{PCWSTR, w};

use crate::{LoginItem, PlatformError};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: PCWSTR = w!("TabTile");

/// 应写入的数据：带引号的当前可执行文件完整路径。
fn command() -> Result<String, PlatformError> {
    let exe = std::env::current_exe().map_err(|e| PlatformError::Os(e.to_string()))?;
    Ok(format!("\"{}\"", exe.display()))
}

/// 读出 `TabTile` 值；不存在为 `None`。
fn read_value() -> Result<Option<String>, PlatformError> {
    let mut len = 0u32;
    // SAFETY: 只查询长度，输出指针为本地变量。
    let first = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut len),
        )
    };
    if first == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    first.ok().map_err(|e| PlatformError::Os(e.to_string()))?;
    let mut buf = vec![0u16; (len as usize).div_ceil(2)];
    // SAFETY: 缓冲区字节数不小于上一步返回的长度。
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    }
    .ok()
    .map_err(|e| PlatformError::Os(e.to_string()))?;
    let text = String::from_utf16_lossy(&buf);
    Ok(Some(text.trim_end_matches('\0').to_owned()))
}

/// 登录项状态：值存在且等于当前可执行文件时为开。
pub fn login_item() -> Result<LoginItem, PlatformError> {
    let want = command()?;
    Ok(match read_value()? {
        Some(v) if v == want => LoginItem::On,
        _ => LoginItem::Off,
    })
}

/// 写入（`enabled`）或删除 `TabTile` 值。
pub fn set_login_item(enabled: bool) -> Result<(), PlatformError> {
    if enabled {
        let data: Vec<u16> = command()?.encode_utf16().chain(Some(0)).collect();
        // SAFETY: 数据为以 NUL 结尾的 UTF-16 字符串，长度按字节计。
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                VALUE,
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                (data.len() * 2) as u32,
            )
        }
        .ok()
        .map_err(|e| PlatformError::Os(e.to_string()))
    } else {
        // SAFETY: 删除一个可能不存在的值。
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE) };
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        r.ok().map_err(|e| PlatformError::Os(e.to_string()))
    }
}
