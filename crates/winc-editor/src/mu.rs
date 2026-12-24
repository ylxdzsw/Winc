//! 工作区的 Mu 命令行接口。探测、短命令和 JSONL 流都在后台线程运行。

use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use winc_backend::remote::{self, Exec};
use winc_config::Json;

use crate::shell::{self, Shell, process};
use crate::{remote_env, same_folder, wsl};

const TIMEOUT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(50);

/// 已在工作区所在主机的 `PATH` 中找到、支持 JSONL 的 Mu。
#[derive(Clone)]
pub struct Client {
    root: PathBuf,
    program: PathBuf,
    host: Host,
}

#[derive(Clone)]
enum Host {
    Local(Shell),
    Wsl(wsl::Location, Option<String>),
    Remote(Option<String>),
}

// 不把 shell 的环境（可能有密钥）写到日志里。
impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("root", &self.root)
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

/// 一次流式运行的取消句柄，可以先于进程启动取消。
#[derive(Default, Clone, Debug)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    /// 请求中断，不等待进程退出。
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// 本次运行是否已收到停止请求。
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn check(&self) -> Result<(), String> {
        if self.is_cancelled() {
            Err(process::RunError::Cancelled.to_string())
        } else {
            Ok(())
        }
    }
}

impl Client {
    /// 仅识别工作区自己已有的 `.mu` 目录，不把主目录的全局配置当作项目。
    /// 只运行 `mu --help` 探测协议，不调用会初始化项目的命令。
    pub fn detect(root: &Path, shell: &Shell) -> Option<Self> {
        let marker = winc_backend::join(root, ".mu");
        if !winc_backend::fs::is_dir(&marker) {
            return None;
        }
        let (program, host) = if let Some(at) = winc_backend::locate(root) {
            if remote::host(&at.target)?.is_windows() || at.path == b"/" {
                return None;
            }
            // HOME 是服务进程的，不是本机的；-ef 也能识别指向全局配置的符号链接。
            let check = Exec::new("/bin/sh")
                .arg("-c")
                .arg(r#"[ ! .mu -ef "${HOME:-/tmp}/.mu" ] && [ ! .mu -ef "$MU_CONFIG_DIR" ]"#);
            run_remote(root, check).ok()?;
            (
                remote_env::find_program(root, "mu")?,
                Host::Remote(remote_env::login_path(root)),
            )
        } else {
            if root.parent().is_none()
                || wsl::home_dir(root).is_some_and(|home| same_folder(&marker, &home.join(".mu")))
            {
                return None;
            }
            if let Some(place) = wsl::locate_here(root) {
                let path = wsl::login_path(&place.distro);
                let program = wsl::find_program(&place.distro, path.as_deref(), "mu")?;
                (program, Host::Wsl(place, path))
            } else {
                let program = shell.find("mu")?;
                for (key, value) in shell.command(&program).get_envs() {
                    if let Some(path) = value.map(Path::new)
                        && ((key == "HOME" && same_folder(&marker, &path.join(".mu")))
                            || (key == "MU_CONFIG_DIR" && same_folder(&marker, &root.join(path))))
                    {
                        return None;
                    }
                }
                (program, Host::Local(shell.clone()))
            }
        };
        let client = Self {
            root: root.to_owned(),
            program,
            host,
        };
        client
            .capture(&["--help"])
            .ok()?
            .contains("jsonl")
            .then_some(client)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = match &self.host {
            Host::Local(shell) => {
                let mut command = shell.command(&self.program);
                command.current_dir(&self.root);
                command
            }
            Host::Wsl(place, path) => {
                let mut command = Command::new("wsl.exe");
                wsl::enter_login(&mut command, &place.distro, &place.path, path.as_deref());
                command
                    .env("WSLENV", "NO_COLOR")
                    .env("NO_COLOR", "1")
                    .arg(&self.program);
                command
            }
            Host::Remote(_) => unreachable!(),
        };
        command
            .args(args)
            .env_remove("MU_PARENT_SESSION_ID")
            .env_remove("MU_SESSION_ID")
            .stderr(Stdio::piped());
        command
    }

    // 远端命令只带远端登录 shell 的 PATH，不经过本机的 Shell。
    fn remote(&self, args: &[&str]) -> Option<Exec> {
        let Host::Remote(path) = &self.host else {
            return None;
        };
        let mut exec = Exec::new(self.program.as_os_str().as_encoded_bytes()).env("NO_COLOR", "1");
        if let Some(path) = path {
            exec = exec.env("PATH", path);
        }
        Some(args.iter().fold(exec, Exec::arg))
    }

    /// 执行短命令（如 `sessions --json`），返回完整的标准输出。
    ///
    /// # Errors
    /// 无法运行、超时、输出过大或退出码非零时返回错误说明。
    pub fn capture(&self, args: &[&str]) -> Result<String, String> {
        if let Some(exec) = self.remote(args) {
            return run_remote(&self.root, exec);
        }
        let out = process::run(
            &mut self.command(args),
            Vec::new(),
            TIMEOUT,
            &shell::Cancel::default(),
        )
        .map_err(|e| e.to_string())?;
        captured(out.status.code(), out.stdout, &out.stderr)
    }

    /// 以 `input` 为标准输入，逐行交付 `-o jsonl` 的事件。返回 0（成功）或 3（等待批准）。
    ///
    /// # Errors
    /// 无法运行、被中断、事件格式错误或命令失败时返回错误说明；诊断来自标准错误。
    pub fn stream(
        &self,
        args: &[&str],
        input: &[u8],
        cancel: &Cancel,
        emit: impl FnMut(Json),
    ) -> Result<i32, String> {
        cancel.check()?;
        if let Some(exec) = self.remote(args) {
            let running =
                remote::spawn(&self.root, &exec.stdin(input)).map_err(|e| e.to_string())?;
            let stop = running.stopper();
            let running = events(running, cancel, emit).inspect_err(|_| stop.stop())?;
            return status(running.code().flatten(), running.stderr());
        }
        Self::stream_local(self.command(args), input, cancel, emit)
    }

    fn stream_local(
        mut command: Command,
        input: &[u8],
        cancel: &Cancel,
        emit: impl FnMut(Json),
    ) -> Result<i32, String> {
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        // 三路管道须同时处理，长提示和长输出都可能超过管道容量。
        if let Some(mut stdin) = child.stdin.take().filter(|_| !input.is_empty()) {
            let input = input.to_vec();
            thread::spawn(move || {
                let _ = stdin.write_all(&input);
            });
        }
        let stderr = child.stderr.take().unwrap();
        let (send, diagnostics) = mpsc::channel();
        thread::spawn(move || {
            let mut out = Vec::new();
            let _ = stderr
                .take(process::MAX_OUTPUT as u64)
                .read_to_end(&mut out);
            let _ = send.send(out);
        });
        let stdout = child.stdout.take().unwrap();
        // 关闭标准输出并不意味着进程已经退出，接下来仍要响应取消。
        let wait = |_| loop {
            cancel.check()?;
            if let Some(exit) = child.try_wait().map_err(|e| e.to_string())? {
                return Ok(exit.code());
            }
            thread::sleep(POLL);
        };
        let code = events(stdout, cancel, emit)
            .and_then(wait)
            .inspect_err(|_| {
                if matches!(child.try_wait(), Ok(None)) {
                    interrupt(&mut child);
                }
            })?;
        let stderr = diagnostics
            .recv_timeout(Duration::from_millis(250))
            .unwrap_or_default();
        status(code, &stderr)
    }
}

fn run_remote(root: &Path, exec: Exec) -> Result<String, String> {
    let deadline = Instant::now() + TIMEOUT;
    let out = remote::exec(root, &exec.limit(process::MAX_OUTPUT), &|| {
        Instant::now() >= deadline
    })
    .map_err(|e| e.to_string())?;
    captured(out.code, out.stdout, &out.stderr)
}

fn captured(code: Option<i32>, stdout: Vec<u8>, stderr: &[u8]) -> Result<String, String> {
    if code != Some(0) {
        return Err(failure(code, stderr));
    }
    String::from_utf8(stdout).map_err(|e| e.to_string())
}

fn status(code: Option<i32>, stderr: &[u8]) -> Result<i32, String> {
    match code {
        Some(code @ (0 | 3)) => Ok(code),
        _ => Err(failure(code, stderr)),
    }
}

fn failure(code: Option<i32>, stderr: &[u8]) -> String {
    let message = String::from_utf8_lossy(stderr);
    match code {
        _ if !message.trim().is_empty() => message.trim().to_owned(),
        Some(code) => format!("mu: exit {code}"),
        None => "mu: interrupted".into(),
    }
}

// 管道和远端连接都是阻塞读；即使 Mu 一直沉默或只写了半行，取消也不等下一行。
fn events<R: Read + Send + 'static>(
    mut stdout: R,
    cancel: &Cancel,
    mut emit: impl FnMut(Json),
) -> Result<R, String> {
    let (send, receive) = mpsc::sync_channel(16);
    let reader = thread::spawn(move || {
        for line in BufReader::new(&mut stdout).lines() {
            let line = line.map_err(|e| e.to_string())?;
            let Some(event @ Json::Object(_)) = Json::parse(&line) else {
                return Err("mu: invalid JSONL".to_owned());
            };
            if send.send(event).is_err() {
                break;
            }
        }
        Ok(stdout)
    });
    loop {
        cancel.check()?;
        match receive.recv_timeout(POLL) {
            Ok(event) => emit(event),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return reader.join().map_err(|_| "mu: reader failed")?;
            }
        }
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn interrupt(child: &mut Child) {
    let pid = child.id() as libc::pid_t;
    // SAFETY: 只传整数。当前线程独占尚未回收的子进程；让 Mu 先自行中断工具、写完日志。
    unsafe { libc::kill(pid, libc::SIGINT) };
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(POLL);
    }
    // SAFETY: 由 process_group(0) 建立，组号是尚未回收的子进程号。
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    let _ = child.wait();
}

#[cfg(not(unix))]
fn interrupt(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests;
