//! TabTile 常驻程序：动作流水线、快捷键状态、菜单与日志。

pub mod bridge;
pub mod handler;
pub mod logging;
pub mod menu;
pub mod pipeline;
pub mod settings_ops;
pub mod state;
pub mod switcher;
pub mod update;

#[cfg(test)]
mod fakes;
