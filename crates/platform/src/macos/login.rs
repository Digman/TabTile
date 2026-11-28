//! 登录时启动：用 `SMAppService.mainApp` 登记或取消调用方所在的应用包。

use objc2_service_management::{SMAppService, SMAppServiceStatus};

use crate::{LoginItem, PlatformError};

/// 当前应用包的登录项状态。
pub fn login_item() -> Result<LoginItem, PlatformError> {
    // SAFETY: mainAppService 返回调用方所在应用包的服务对象，status 只读取系统登记。
    let status = unsafe { SMAppService::mainAppService().status() };
    match status {
        SMAppServiceStatus::Enabled => Ok(LoginItem::On),
        SMAppServiceStatus::RequiresApproval => Ok(LoginItem::NeedsApproval),
        SMAppServiceStatus::NotRegistered | SMAppServiceStatus::NotFound => Ok(LoginItem::Off),
        other => Err(PlatformError::LocalizedOs(
            tabtile_core::i18n::Localized::render(|lang| lang.unknown_login(other.0)),
        )),
    }
}

/// 登记（`enabled`）或取消当前应用包的登录项；状态已符合时不调用系统接口。
pub fn set_login_item(enabled: bool) -> Result<(), PlatformError> {
    let current = login_item()?;
    if enabled == (current != LoginItem::Off) {
        return Ok(());
    }
    // SAFETY: 同上；登记与取消只作用于本应用包。
    let service = unsafe { SMAppService::mainAppService() };
    let result = if enabled {
        unsafe { service.registerAndReturnError() }
    } else {
        unsafe { service.unregisterAndReturnError() }
    };
    result.map_err(|e| PlatformError::Os(e.localizedDescription().to_string()))
}
