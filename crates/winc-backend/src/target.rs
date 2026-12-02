//! Connector 中的计算机目标。

#[cfg(test)]
mod tests;

const CONNECTOR: &str = "connector+";

/// Connector 计算机的持久化标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target(String);

impl Target {
    /// 创建固定 Connector 网关中的计算机目标，名称区分大小写。
    pub fn connector(name: &str) -> Option<Self> {
        ((1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
        .then(|| Self(format!("{CONNECTOR}{name}")))
    }

    /// Connector 中区分大小写的计算机名。
    pub fn connector_name(&self) -> &str {
        &self.0[CONNECTOR.len()..]
    }

    /// 还原由 [`Self::as_str`] 保存的标识。不接受旧版 SSH 主机名。
    pub fn from_id(id: &str) -> Option<Self> {
        Self::connector(id.strip_prefix(CONNECTOR)?)
    }

    /// 返回持久化标识 `connector+名称`。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
