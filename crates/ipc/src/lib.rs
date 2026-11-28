//! 设置进程与常驻进程之间的消息定义与本地连接。

pub mod msg;
pub mod transport;

pub use msg::*;
pub use transport::*;
