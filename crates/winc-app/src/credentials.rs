//! Git HTTP(S) credentials and the Connector token use separate OS credential store services.

#[cfg(all(target_os = "macos", not(test)))]
#[path = "credentials/macos.rs"]
mod imp;
#[cfg(all(windows, not(test)))]
#[path = "credentials/windows.rs"]
mod imp;
#[cfg(all(unix, not(target_os = "macos"), not(test)))]
#[path = "credentials/secret_service.rs"]
mod imp;
#[cfg(any(test, not(any(unix, windows))))]
mod imp {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, PoisonError};

    /// 各条目，键是（服务名，条目名）。
    static ENTRIES: Mutex<BTreeMap<(String, String), String>> = Mutex::new(BTreeMap::new());

    fn entries() -> std::sync::MutexGuard<'static, BTreeMap<(String, String), String>> {
        ENTRIES.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn key(service: &str, name: &str) -> (String, String) {
        (service.to_owned(), name.to_owned())
    }

    pub(super) fn available() -> bool {
        cfg!(test)
    }

    pub(super) fn get(service: &str, name: &str) -> Option<String> {
        entries().get(&key(service, name)).cloned()
    }

    pub(super) fn set(service: &str, name: &str, secret: &str) -> bool {
        entries().insert(key(service, name), secret.to_owned());
        true
    }

    pub(super) fn delete(service: &str, name: &str) -> bool {
        entries().remove(&key(service, name)).is_some()
    }

    pub(super) fn names(service: &str) -> Vec<String> {
        let entries = entries();
        let found = entries.keys().filter(|(owner, _)| owner == service);
        found.map(|(_, name)| name.clone()).collect()
    }
}

/// Git 的 HTTP(S) 凭据在系统凭据存储中所属的服务名，用户在系统的钥匙串工具中按此名称查找。
const GIT: &str = "Winc Git";
/// Controller tokens belong to the gateway, not to individual machines or SSH hosts.
const CONNECTOR: &str = "Winc Connector";

/// 从系统凭据存储读取固定网关的控制端令牌；可能等待用户解锁，应在后台线程调用。
pub(crate) fn connector_token() -> Result<String, String> {
    imp::get(CONNECTOR, winc_connector::GATEWAY)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| winc_i18n::t!("workspace-connector-token-needed").to_owned())
}

pub(crate) fn save_connector_token(token: &str) -> bool {
    available() && imp::set(CONNECTOR, winc_connector::GATEWAY, token)
}

pub(crate) fn forget_connector_token() -> bool {
    imp::delete(CONNECTOR, winc_connector::GATEWAY)
}

/// 一份已保存的凭据。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Credential {
    /// 用户名。
    pub username: String,
    /// 密码或访问令牌。
    pub password: String,
}

/// 是否有可用的系统凭据存储。
pub(crate) fn available() -> bool {
    imp::available()
}

/// 返回 `scheme://host` 的条目名；`username` 不为空时是该用户名专用的条目。
fn entry(origin: &str, username: Option<&str>) -> Option<String> {
    let (scheme, host) = origin.split_once("://")?;
    Some(match username {
        Some(user) => format!("{scheme}://{user}@{host}"),
        None => origin.to_owned(),
    })
}

/// 读取服务 `service` 的条目 `name`。
fn read(service: &str, name: &str) -> Option<Credential> {
    let secret = imp::get(service, name)?;
    let (username, password) = secret.split_once('\n')?;
    Some(Credential {
        username: username.to_owned(),
        password: password.to_owned(),
    })
}

/// 返回为 `origin`（`scheme://host`）保存的凭据；`username` 不为空时只返回该用户名的凭据。
pub(crate) fn find(origin: &str, username: Option<&str>) -> Option<Credential> {
    let found = read(GIT, &entry(origin, username)?)?;
    username
        .is_none_or(|user| user == found.username)
        .then_some(found)
}

/// 保存 `origin` 的凭据，返回是否成功。
///
/// 写入两个条目：该用户名专用的条目，以及地址不含用户名时使用的条目。
pub(crate) fn save(origin: &str, credential: &Credential) -> bool {
    // 用户名含换行符时无法按「用户名、换行符、密码」存取。
    if credential.username.contains('\n') {
        return false;
    }
    let (Some(own), Some(shared)) = (
        entry(origin, Some(&credential.username)),
        entry(origin, None),
    ) else {
        return false;
    };
    let secret = format!("{}\n{}", credential.username, credential.password);
    let own = imp::set(GIT, &own, &secret);
    imp::set(GIT, &shared, &secret) && own
}

/// 删除 `origin` 的凭据；`username` 不为空时只删除该用户名的凭据。
pub(crate) fn forget(origin: &str, username: Option<&str>) {
    let Some(shared) = entry(origin, None) else {
        return;
    };
    if let Some(user) = username {
        if let Some(name) = entry(origin, Some(user)) {
            imp::delete(GIT, &name);
        }
        if read(GIT, &shared).is_some_and(|found| found.username != user) {
            return;
        }
    }
    imp::delete(GIT, &shared);
}

/// 删除全部已保存的 Git 凭据，返回涉及的地址数（个）。
pub(crate) fn forget_all() -> usize {
    let names = imp::names(GIT);
    for name in &names {
        imp::delete(GIT, name);
    }
    hosts(&names)
}

/// 返回条目 `names` 涉及的地址数：同一地址的两个条目只计一次。
fn hosts(names: &[String]) -> usize {
    let mut hosts: Vec<&str> = names
        .iter()
        .map(|name| {
            name.rsplit_once('@')
                .map_or(name.as_str(), |(_, host)| host)
        })
        .map(|name| name.rsplit_once("://").map_or(name, |(_, host)| host))
        .collect();
    hosts.sort_unstable();
    hosts.dedup();
    hosts.len()
}

#[cfg(test)]
mod tests;
