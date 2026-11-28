//! 与常驻进程的连接：连上后先发 `Hello`，读线程把每条消息交给回调（由回调转回界面线程），连接断开时调用 `on_close`。

use std::sync::Mutex;

use tabtile_ipc::{ClientMsg, PROTOCOL, Role, ServerMsg};

use crate::model::Outbox;

/// 发往常驻进程的连接。
pub struct Conn(Mutex<tabtile_ipc::Sender>);

impl Outbox for Conn {
    fn send(&self, msg: &ClientMsg) {
        let _ = self.0.lock().unwrap_or_else(|e| e.into_inner()).send(msg);
    }
}

/// 连接 `endpoint` 并以设置窗口身份握手。
pub fn start(
    endpoint: &str,
    on_msg: impl Fn(ServerMsg) + Send + 'static,
    on_close: impl FnOnce() + Send + 'static,
) -> std::io::Result<Conn> {
    let (mut tx, mut rx) = tabtile_ipc::connect(endpoint)?;
    tx.send(&ClientMsg::Hello {
        protocol: PROTOCOL,
        role: Role::Settings,
    })?;
    std::thread::spawn(move || {
        while let Ok(Some(m)) = rx.recv::<ServerMsg>() {
            on_msg(m);
        }
        on_close();
    });
    Ok(Conn(Mutex::new(tx)))
}
