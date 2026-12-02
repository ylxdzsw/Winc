//! 远端主机的系统，由 Connector 报告。

use std::sync::PoisonError;

use crate::Target;

/// 远端主机的系统。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    /// Unix 主机（Linux、macOS 等）。
    Unix,
    /// Windows 主机；路径的写法见 [`host_path`](crate::host_path)。
    Windows,
}

impl Host {
    /// 是否为 Windows 主机。
    pub fn is_windows(self) -> bool {
        matches!(self, Self::Windows)
    }
}

/// 返回 `target` 上的系统；没有登记连接时返回 `None`。不等待网络，可以在界面线程
/// 上调用。
pub fn host(target: &Target) -> Option<Host> {
    let connections = super::CONNECTIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    (connections.as_ref())
        .and_then(|all| all.get(target))
        .map(|connection| connection.host)
}
