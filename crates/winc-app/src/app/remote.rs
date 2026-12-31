//! 经 Connector 的双向流按需部署服务进程，打开远端工作区。连接和路径解析在后台执行。

pub(crate) mod mounts;
pub(crate) mod picker;
mod programs;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use winc_backend::Target;
use winc_backend::remote::{self, ConnectError, Connection, Deploy, Exec, Stage};
use winc_i18n::t;

use crate::app::NoticeKind;
use crate::app::lifecycle::notice::{NoticeAction, NoticeKey};
use crate::app::workspace::project::{
    ProjectFolders, opens_on_host, project_error, project_folders,
};
use crate::app::{App, UserEvent};
use crate::credentials::connector_token;

#[cfg(test)]
use programs::is_system;
use programs::programs;

/// 取得目录在远端的真实路径的脚本，参数是用户输入的目录或项目文件。
///
/// 相对路径和以 `~/` 开头的路径相对于主目录，空的输入表示主目录；`pwd -P` 给出不经过符号
/// 链接的路径。是文件时给出所在目录的真实路径加文件名，退出码为 [`FILE`]。不存在时依次给出
/// 主目录、该目录的绝对路径和仍然存在的最近一级上级目录（进不去时为主目录），各占一行，退出码
/// 为 [`MISSING`]。
const RESOLVE: &str = concat!(
    r#"p=$1; case $p in ""|"~") p=. ;; "~/"*) p=${p#"~/"} ;; esac; cd || exit 1; "#,
    r#"if [ -f "$p" ]; then cd -- "$(dirname -- "$p")" || exit 1; "#,
    r#"printf '%s/%s\n' "$(pwd -P)" "$(basename -- "$p")"; exit 4; fi; "#,
    r#"if [ -e "$p" ]; then cd -- "$p" && pwd -P; exit; fi; h=$(pwd -P); "#,
    r#"case $p in /*) w=$p ;; *) w=$h/$p ;; esac; printf '%s\n%s\n' "$h" "$w"; "#,
    r#"while [ ! -d "$p" ]; do p=$(dirname -- "$p"); done; "#,
    r#"cd -- "$p" 2>/dev/null || cd; pwd -P; exit 3"#,
);

/// [`RESOLVE`] 在目录不存在时的退出码。
const MISSING: i32 = 3;

/// [`RESOLVE`] 在给出的路径是文件时的退出码。
const FILE: i32 = 4;

/// 在远端找到的目录（虚拟路径）。
#[derive(Debug)]
enum Reached {
    /// 要打开的目录。
    Folder(PathBuf),
    /// 要打开的项目文件，已在后台读好。
    Project(ProjectFolders),
    /// 给出的路径是文件，但无法作为项目打开：`reason` 是提示的原因。
    Rejected { file: PathBuf, reason: String },
    /// 要打开的目录 `wanted` 已不存在：`home` 是主目录，`nearest` 是仍然存在的最近一级上级
    /// 目录。
    Missing {
        wanted: PathBuf,
        home: PathBuf,
        nearest: PathBuf,
    },
}

/// 连接成功之后做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum After {
    /// 打开取得的目录。
    Open,
    /// 以取得的目录为起点，在面板中浏览并选择要打开的目录。
    Browse,
    /// 连接中断后自动重新连接到已打开的目录：不向用户提问，失败时改为提示并提供按钮。
    Restore,
}

impl Reached {
    /// 返回找到的目录；要打开的目录已不存在时仍返回该目录，按打开的目录被删除处理；给出的文件
    /// 无法打开时返回其所在的目录。
    fn into_folder(self) -> PathBuf {
        match self {
            Reached::Folder(folder) | Reached::Missing { wanted: folder, .. } => folder,
            Reached::Project(project) => project.root,
            Reached::Rejected { file, .. } => file.parent().map_or(file.clone(), Path::to_path_buf),
        }
    }
}

/// 一次连接的结果：找到的目录，或失败的原因（已是界面语言的文字）。
type Outcome = Result<Reached, String>;

/// 远程模块的状态。
pub(crate) struct RemoteState {
    /// 正在连接的主机；没有连接在进行时为 `None`。
    connecting: Option<Target>,
    /// 后台连接的结果，由 [`App::poll_remote`] 取走。
    outcome: Arc<Mutex<Option<Outcome>>>,
    /// 是否已提示过当前目录所在主机的连接中断：重新连接之前不重复提示。
    lost: bool,
    /// 中止正在进行的连接；没有连接在进行时为 `None`。
    abort: Option<remote::Abort>,
    /// 正在进行的连接在登录之后到达的阶段，由后台写入；还在连接网络或登录时为 `None`。
    stage: Arc<Mutex<Option<Stage>>>,
    /// 正在进行的连接成功之后做什么。
    after: After,
    /// 用户取消了自动的重新连接：此后不再自动重试，直到用户自己连接。
    paused: bool,
    /// 选择面板在后台读好的目录。
    pub(in crate::app) listed: picker::Listings,
    /// 正在进行的连接成功、打开目录之后要打开的文件，及参数中写的目录（见
    /// [`App::open_remote`]）；没有时为 `None`。
    files: Option<(PathBuf, Vec<crate::cli::Target>)>,
    /// 连接成功后要打开的项目文件，其第一个目录在远端（见 [`App::open_folder`]）。
    pub(in crate::app) project: Option<PathBuf>,
}

impl Default for RemoteState {
    fn default() -> Self {
        Self {
            connecting: None,
            outcome: Arc::default(),
            lost: false,
            abort: None,
            stage: Arc::default(),
            after: After::Open,
            paused: false,
            listed: picker::Listings::default(),
            files: None,
            project: None,
        }
    }
}

fn deployment_error(error: ConnectError) -> String {
    match error {
        ConnectError::Unsupported(system) => {
            t!("workspace-remote-unsupported-system", system = system)
        }
        other => other.to_string(),
    }
}

/// Discovery selects only the shell. The bootstrap on the target selects the binary,
/// checks the cache, and continues as the server on this same pair of streams.
fn connect(
    name: &str,
    known_system: Option<&str>,
    abort: &remote::Abort,
    report: &dyn Fn(Stage),
) -> Result<Connection, String> {
    let deploy = Deploy {
        dir: String::new(),
        programs: programs(),
    };
    if deploy.programs.is_empty() {
        return Err(t!("workspace-remote-no-server").to_owned());
    }
    let token = connector_token()?;
    let system = match known_system {
        Some(system) => system.to_owned(),
        None => {
            // CLI, recents and reconnect do not go through the machine picker.
            let machine = winc_connector::clients(&token)
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|machine| machine.name == name)
                .ok_or_else(|| t!("workspace-connector-offline", host = name))?;
            if !machine.spawn {
                return Err(t!("workspace-connector-update-agent").to_owned());
            }
            machine.system
        }
    };
    let host = match system.as_str() {
        "windows" => remote::Host::Windows,
        "linux" | "macos" => remote::Host::Unix,
        _ => return Err(deployment_error(ConnectError::Unsupported(system))),
    };
    let command = deploy.stream_command(host).map_err(|e| e.to_string())?;
    let cancel = abort.clone();
    let session = winc_connector::spawn(&token, name, &command, move || cancel.is_aborted())
        .map_err(|e| e.to_string())?;
    if session.system != system {
        return Err(t!("workspace-connector-host-changed", host = name));
    }
    Connection::deploy_over(session.input, session.output, &deploy, host, abort, report)
        .map_err(deployment_error)
}

/// 返回 `folder` 在 `target` 上的真实路径所对应的虚拟路径；不存在时给出最近一级上级目录，
/// 不是目录或无法进入时返回原因。
fn resolve(target: &Target, folder: &str, abort: &remote::Abort) -> std::io::Result<Outcome> {
    let home = winc_backend::virtual_path(target, b"/");
    // Windows 主机上没有 `sh`（或 `pwd` 给出的是 MSYS 的写法）：由服务进程按同样的约定取得。
    let exec = match remote::host(target).is_some_and(remote::Host::is_windows) {
        true => Exec::this_server().arg("resolve").arg(folder),
        false => Exec::new("sh")
            .arg("-c")
            .arg(RESOLVE)
            .arg("winc")
            .arg(folder),
    };
    let output = remote::exec(&home, &exec, &|| abort.is_aborted())?;
    let text = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    let path = |bytes| winc_backend::virtual_path(target, bytes);
    Ok(match output.code {
        Some(0) => Ok(Reached::Folder(path(text))),
        Some(FILE) => Ok(read_project(path(text))),
        Some(MISSING) => {
            let mut lines = text.splitn(3, |&b| b == b'\n');
            let mut next = || path(lines.next().unwrap_or_default());
            let (home, wanted, nearest) = (next(), next(), next());
            Ok(Reached::Missing {
                wanted,
                home,
                nearest,
            })
        }
        _ => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    })
}

/// 读取远端的项目文件 `file`（在后台线程上调用）。
fn read_project(file: PathBuf) -> Reached {
    let read = match opens_on_host(&file) {
        true => project_folders(&file).map_err(|error| project_error(&file, &error)),
        false => Err(t!(
            "workspace-remote-not-project",
            name = winc_editor::display_name(&file)
        )),
    };
    match read {
        Ok(project) => Reached::Project(project),
        Err(reason) => Reached::Rejected { file, reason },
    }
}

/// 把 `files` 中位于参数中写的目录 `wanted` 之下的路径换到远端取得的目录 `folder` 之下：
/// `folder` 是不经过符号链接的真实路径，可能与参数的写法不同。
fn rebase(files: &[crate::cli::Target], wanted: &Path, folder: &Path) -> Vec<crate::cli::Target> {
    let moved = |file: &crate::cli::Target| {
        let rest = file.path.strip_prefix(wanted).ok()?;
        Some(crate::cli::Target {
            path: folder.join(rest),
            ..file.clone()
        })
    };
    files
        .iter()
        .map(|f| moved(f).unwrap_or_else(|| f.clone()))
        .collect()
}

/// 各主机正在进行的连接：同一台主机同时只建立一条，见 [`turn`]。
static TURNS: Mutex<Vec<(Target, Arc<Mutex<()>>)>> = Mutex::new(Vec::new());

/// 等别的窗口到 `target` 的连接结束的间隔（毫秒）：期间检查用户是否取消了这一次。
const TURN_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// 返回到 `target` 的连接要先占用的锁：几个窗口同时连接同一台主机时逐个进行，后来的发现已有
/// 连接就沿用。否则后登记的连接会顶掉先登记的，先前窗口正在进行的请求全部失败。
fn turn(target: &Target) -> Arc<Mutex<()>> {
    let mut connecting = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, turn)) = connecting.iter().find(|(host, _)| host == target) {
        return Arc::clone(turn);
    }
    let turn = Arc::default();
    connecting.push((target.clone(), Arc::clone(&turn)));
    turn
}

/// 连接 `target`（已有连接时沿用）并取得 `folder` 的虚拟路径。
fn open(
    target: &Target,
    folder: &str,
    abort: &remote::Abort,
    connect: impl FnOnce() -> Result<(), String>,
) -> Outcome {
    let turn = turn(target);
    let _held = loop {
        match turn.try_lock() {
            Ok(held) => break held,
            Err(std::sync::TryLockError::Poisoned(held)) => break held.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) if abort.is_aborted() => {
                return Err(t!("workspace-remote-canceled").to_owned());
            }
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(TURN_POLL),
        }
    };
    if remote::is_connected(target) {
        match resolve(target, folder, abort) {
            Ok(outcome) => return outcome,
            Err(error) if abort.is_aborted() => return Err(error.to_string()),
            // 沿用的连接已经中断：重新连接一次。
            Err(_) => {}
        }
    }
    connect()?;
    resolve(target, folder, abort).map_err(|e| e.to_string())?
}

impl App {
    /// 远程模块是否启用。
    pub(crate) fn remote_enabled(&self) -> bool {
        self.config.remote_enabled.unwrap_or(false)
    }

    /// 最近列表中的目录 `folder` 在远端主机上时，在后台连接（已有连接时沿用）并打开，返回真；
    /// 本机的目录返回假，由调用方按通常的方式打开。
    ///
    /// 远端的目录是否存在要向远端查询，不能在界面线程上判断。
    pub(in crate::app) fn reopen_remote(&mut self, folder: &Path) -> bool {
        let Some(location) = winc_backend::locate(folder) else {
            return false;
        };
        if self.remote_enabled() {
            let path = String::from_utf8_lossy(&location.path).into_owned();
            self.remote_open(location.target, path, After::Open);
        } else {
            self.notify(NoticeKind::Warning, t!("workspace-remote-disabled"));
        }
        true
    }

    /// 是否为远端主机的窗口：开着远端主机上的目录，或没有目录、正在连接远端主机。
    pub(crate) fn is_remote_window(&self) -> bool {
        match self.editor.root() {
            Some(root) => winc_backend::is_remote(root),
            None => self.remote.connecting.is_some(),
        }
    }

    /// 打开 `connector://` 参数指定的远端项目 `open` 并切到前台：本窗口开着该目录时直接打开其中的
    /// 文件；否则在后台连接（已有连接时沿用），打开目录之后再打开文件，带行号的跳到该位置。
    pub(crate) fn open_remote(&mut self, open: crate::cli::RemoteOpen) {
        self.raise();
        if self.editor.root() == Some(open.folder.as_path()) {
            self.open_files(&open.files);
            return;
        }
        if !self.remote_enabled() {
            self.notify(NoticeKind::Warning, t!("workspace-remote-disabled"));
            return;
        }
        let Some(at) = winc_backend::locate(&open.folder) else {
            return;
        };
        // 已有连接在进行时 `remote_open` 只提示，这次的文件不记下。
        if self.remote.connecting.is_none() {
            self.remote.files = Some((open.folder, open.files));
        }
        let path = String::from_utf8_lossy(&at.path).into_owned();
        self.remote_open(at.target, path, After::Open);
    }

    /// 启动时调用：上次退出时开着的目录在远端主机上时，重新连接并打开它，标签按那个目录的
    /// 现场恢复，返回是否开始了连接。连接在后台进行，窗口先显示开始页。
    pub(crate) fn restore_remote_folder(&mut self) -> bool {
        self.editor.root().is_none()
            && self.remote_enabled()
            && self
                .state
                .last
                .clone()
                .is_some_and(|folder| self.reopen_remote(&folder))
    }

    /// 在后台连接 `target`（已有连接时沿用）并取得其上目录 `folder` 的真实路径（空表示主目录），
    /// 完成后按 `after` 打开它或从它开始浏览；同时只进行一次连接。
    fn remote_open(&mut self, target: Target, folder: String, after: After) {
        self.remote_open_on(target, folder, after, None);
    }

    fn remote_open_on(
        &mut self,
        target: Target,
        folder: String,
        after: After,
        system: Option<String>,
    ) {
        // 等待网关和部署期间，提示留在右上角并带「取消」。
        if let Some(busy) = &self.remote.connecting {
            let message = t!("workspace-remote-connecting", host = busy.connector_name());
            self.pin_notice(NoticeKey::Connect, message, NoticeAction::CancelConnect);
            return;
        }
        let host = target.connector_name();
        let message = match after {
            After::Restore => t!("workspace-remote-reconnecting", host = host),
            After::Open | After::Browse => t!("workspace-remote-connecting", host = host),
        };
        self.pin_notice(NoticeKey::Connect, message, NoticeAction::CancelConnect);
        // 用户自己发起的连接解除「不再自动重试」。
        self.remote.paused &= after == After::Restore;
        let stage = Arc::clone(&self.remote.stage);
        *stage.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let abort = remote::Abort::default();
        self.remote.abort = Some(abort.clone());
        self.remote.connecting = Some(target.clone());
        self.remote.after = after;
        let slot = Arc::clone(&self.remote.outcome);
        let wake = self.link.proxy.clone();
        self.spawn_blocking_then(UserEvent::RemoteConnected, move || {
            let report = |reached| {
                *stage.lock().unwrap_or_else(PoisonError::into_inner) = Some(reached);
                if let Some(proxy) = &wake {
                    let _ = proxy.send_event(UserEvent::RemoteStage);
                }
            };
            let outcome = open(&target, &folder, &abort, || {
                let connection =
                    connect(target.connector_name(), system.as_deref(), &abort, &report)?;
                if let Some(proxy) = &wake {
                    let (closed, health) = (proxy.clone(), proxy.clone());
                    let host = target.clone();
                    connection.on_close(move || {
                        let _ = closed.send_event(UserEvent::RemoteClosed(host));
                    });
                    connection.on_stall(move || {
                        let _ = health.send_event(UserEvent::RemoteHealth);
                    });
                }
                remote::register(target.clone(), connection);
                Ok(())
            });
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        });
    }

    /// 正在进行的连接在登录之后到达的阶段；没有连接在进行、还在连接网络或登录时为 `None`。
    fn remote_stage(&self) -> Option<Stage> {
        let stage = *(self.remote.stage.lock()).unwrap_or_else(PoisonError::into_inner);
        stage.filter(|_| self.remote.connecting.is_some())
    }

    /// 连接到达了新的阶段：更新右上角的提示。
    pub(in crate::app) fn remote_stage_changed(&mut self) {
        let (Some(stage), Some(target)) = (self.remote_stage(), &self.remote.connecting) else {
            return;
        };
        if self.notices.shows(NoticeKey::Connect) {
            let host = target.connector_name();
            let message = match stage {
                Stage::Uploading => t!("workspace-remote-installing", host = host),
                Stage::Starting => t!("workspace-remote-starting", host = host),
            };
            self.pin_notice(NoticeKey::Connect, message, NoticeAction::CancelConnect);
        }
        self.request_redraw();
    }

    /// 处理后台连接的结果：成功时打开目录，失败时说明原因；用户取消时只提示已取消。
    pub(in crate::app) fn poll_remote(&mut self) {
        let outcome = self
            .remote
            .outcome
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let (Some(outcome), Some(target)) = (outcome, self.remote.connecting.take()) else {
            return;
        };
        let files = self.remote.files.take();
        // 取消与完成同时发生时以取消为准：不打开用户已经放弃的目录。
        self.dismiss_notice(NoticeKey::Connect);
        if self
            .remote
            .abort
            .take()
            .is_some_and(|abort| abort.is_aborted())
        {
            self.remote.paused = self.remote.after == After::Restore;
            self.flash(t!("workspace-remote-canceled"));
            return;
        }
        match outcome {
            // 连接已建立，保留；只提示文件无法打开的原因。
            Ok(Reached::Rejected { reason, .. }) => self.notify(NoticeKind::Error, reason),
            Ok(Reached::Missing {
                wanted,
                home,
                nearest,
            }) if self.remote_enabled() && self.remote.after == After::Open => {
                // 与本机最近列表中找不到的目录相同：移出最近列表；连接保留，从最近一级上级目录
                // 开始选择别的目录。
                self.remote.lost = false;
                if self.state.recent.contains(&wanted) {
                    self.forget_missing_recent(&wanted);
                } else {
                    let path = winc_editor::display_path(&wanted, None);
                    self.notify(
                        NoticeKind::Error,
                        t!("workspace-folder-missing", path = path),
                    );
                }
                let native = |path: &Path| winc_backend::native_lossy(path).into_owned();
                self.browse_remote_folder(target, native(&home), native(&nearest));
            }
            Ok(reached) if self.remote_enabled() && self.remote.after == After::Browse => {
                let folder = reached.into_folder();
                let home = winc_backend::native_lossy(&folder).into_owned();
                self.open_remote_browser(target, home);
            }
            Ok(Reached::Project(project)) if self.remote_enabled() => {
                self.remote.lost = false;
                let file = project.file.clone();
                *self.link.shared.remote_project.borrow_mut() = Some(project);
                self.open_folder(&file);
                if let Some((_, files)) = files {
                    self.open_files(&files);
                }
            }
            Ok(reached) if self.remote_enabled() => {
                let folder = reached.into_folder();
                let restoring = self.remote.after == After::Restore || self.remote.lost;
                self.remote.lost = false;
                if self.editor.root() == Some(folder.as_path()) {
                    // 重新连接到已打开的目录：按窗口重新获得焦点处理，重读文件树和文档。
                    if restoring {
                        self.remote_restored(&folder);
                    }
                    self.detect_mu();
                    self.check_disk();
                } else if self.remote.after == After::Restore {
                    // 自动重连期间已切换工作区，不重开旧目录。
                    return;
                } else {
                    self.open_folder(&folder);
                }
                if let Some((wanted, files)) = files {
                    self.open_files(&rebase(&files, &wanted, &folder));
                }
            }
            // 连接期间模块被关闭：关闭时这条连接尚未登记，在这里断开。
            Ok(_) => remote::disconnect(&target),
            // 自动重新连接没有成功：说明连接已断开，留一个按钮；每次中断只提示一次，之后窗口
            // 重新获得焦点时仍会再试。
            Err(_) if self.remote.after == After::Restore => {
                let root = self.editor.root().map(Path::to_path_buf);
                if let Some(root) = root.filter(|_| !self.remote.lost) {
                    self.remote.lost = true;
                    self.notify_with(
                        NoticeKind::Error,
                        t!("workspace-remote-lost", host = target.connector_name()),
                        NoticeAction::Reconnect(root),
                    );
                }
            }
            Err(error) => {
                // 重新连接失败后仍是断开的状态：下次获得焦点时再次提示。
                self.remote.lost = false;
                self.notify(
                    NoticeKind::Error,
                    t!(
                        "workspace-remote-failed",
                        host = target.connector_name(),
                        error = error
                    ),
                );
            }
        }
    }

    /// 到 `target` 的连接意外中断：打开的目录在该主机上时自动重新连接一次（不向用户提问）；
    /// 不成功时提示，并提供重新连接的按钮。
    ///
    /// 没有定时的重试：连接中断时、之后窗口每次重新获得焦点时各试一次（见
    /// [`App::check_remote`]），电脑从睡眠中醒来、网络恢复后回到窗口即可接上。
    pub(in crate::app) fn remote_closed(&mut self, target: &Target) {
        if self.remote.connecting.is_some() || self.remote.paused || !self.remote_enabled() {
            return;
        }
        let Some(location) = self
            .editor
            .root()
            .and_then(winc_backend::locate)
            .filter(|at| at.target == *target)
        else {
            return;
        };
        let path = String::from_utf8_lossy(&location.path).into_owned();
        self.remote_open(location.target, path, After::Restore);
    }

    /// 窗口重新获得焦点时调用：打开的目录所在主机的连接已不可用时重新连接（见
    /// [`App::remote_closed`]）。连接是进程内各窗口共用的，中断的通知只送到发起连接的窗口。
    pub(in crate::app) fn check_remote(&mut self) {
        let target = (self.editor.root())
            .and_then(winc_backend::locate)
            .map(|location| location.target);
        if let Some(target) = target.filter(|target| !remote::is_connected(target)) {
            self.remote_closed(&target);
        }
    }

    /// 记为正在连接 `devbox`，返回这次连接的中止入口；不建立实际连接。用到它的测试只在 Unix 上
    /// 编译。
    #[cfg(all(test, unix))]
    pub(in crate::app) fn begin_connection_for_test(&mut self) -> remote::Abort {
        let abort = remote::Abort::default();
        self.remote.abort = Some(abort.clone());
        self.remote.connecting = Target::connector("devbox");
        abort
    }

    /// 取消正在进行的连接（提示上的「取消」）：中止后台连接；服务
    /// 进程已经启动、正在取得目录的路径时同样有效。
    pub(in crate::app) fn cancel_remote(&mut self) {
        if let Some(abort) = &self.remote.abort {
            abort.abort();
        }
    }

    /// 命令「断开远端连接」：关闭打开的远端目录，并断开到该主机的连接。
    ///
    /// 连接是进程内各窗口共用的：其他窗口打开着同一主机上的目录时，它们会提示连接已断开。
    pub(in crate::app) fn remote_disconnect(&mut self) {
        let target = (self.editor.root())
            .and_then(winc_backend::locate)
            .map(|location| location.target);
        let Some(target) = target else {
            return;
        };
        // 已提示过：关闭目录的过程中不再弹出连接中断的提示。
        self.remote.lost = true;
        self.close_folder();
        remote::disconnect(&target);
    }

    /// 关闭远程模块时调用：断开全部连接。
    pub(in crate::app) fn stop_remote(&mut self) {
        remote::disconnect_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同一台主机的连接共用一把锁，逐个进行；不同主机互不相干。
    #[test]
    fn connections_to_one_host_take_turns() {
        let (here, there) = (
            Target::connector("turn-a").unwrap(),
            Target::connector("turn-b").unwrap(),
        );
        let (first, second) = (turn(&here), turn(&here));
        assert!(Arc::ptr_eq(&first, &second));
        let held = first.lock().unwrap();
        assert!(second.try_lock().is_err());
        assert!(turn(&there).try_lock().is_ok());
        drop(held);
        assert!(second.try_lock().is_ok());
    }

    #[test]
    fn only_files_named_after_a_system_are_server_programs() {
        for name in ["Linux-x86_64", "Linux-aarch64", "Darwin-arm64"] {
            assert!(is_system(name), "{name}");
        }
        // 构建目录中带哈希后缀的文件、调试信息和其他附属文件。
        for name in [
            "",
            "0a1b2c3d4e5f6071",
            "Linux-x86_64.d",
            "Linux-",
            "-x86_64",
            "a-b-c",
        ] {
            assert!(!is_system(name), "{name}");
        }
    }
}
