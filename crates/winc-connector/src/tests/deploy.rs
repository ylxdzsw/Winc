//! From the workspace root on Linux:
//! `cargo build -p winc-server && cargo test -p winc-connector packaged_server -- --ignored`
//! Set `WINC_CONNECTOR_TEST_SERVER` to use a matching packaged Linux binary instead.

use std::cell::RefCell;
use std::os::unix::{ffi::OsStrExt, process::ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use futures_util::stream::FuturesUnordered;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use winc_backend::remote::{self, Abort, Connection, Deploy, Host, Program, Stage};
use winc_backend::{Target, fs, virtual_path};

use super::*;

const LIMIT: usize = 65536; // connector-process-v1's wire limit, independent of client buffering.

fn discover() -> crate::Machine {
    let (gateway, peer) = mock(async |tls| {
        let body = json!([{"name":NAME,"system":"linux","capabilities":["spawn-v1"]}]).to_string();
        list_request(tls)
            .await
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    let machine = gateway.clients(TOKEN).unwrap().pop().unwrap();
    peer.join().unwrap();
    machine
}

// Run exactly the argv received over TLS, not the locally built server. The child has no
// inherited credentials or user configuration, and the fixture is not on its PATH.
async fn run_child(tls: Tls, home: &Path) {
    tls.get_ref().0.set_nodelay(true).unwrap();
    let mut peer = upgrade(tls, Some(PROTO)).await;
    let start = control(&mut peer).await;
    assert_eq!(start["type"], "start");
    assert_eq!(start["program"], "sh");
    let args: Vec<String> = serde_json::from_value(start["args"].clone()).unwrap();
    let errors = home.join("child.stderr");
    let mut child = Command::new(start["program"].as_str().unwrap())
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&errors).unwrap())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take().unwrap();
    peer.send(Message::text(r#"{"type":"started","system":"linux"}"#))
        .await
        .unwrap();

    // Independent one-frame windows: receive controls and stdout even during a blocked
    // write. No stdin credit until bytes reach the pipe; no more stdout until an ack.
    let mut writing = FuturesUnordered::new();
    let mut eof = false;
    let mut awaiting_ack = false;
    let mut buf = vec![0; LIMIT];
    loop {
        tokio::select! {
            biased;
            frame = peer.next() => match frame.transpose().unwrap() {
                Some(Message::Binary(data)) => {
                    assert!(!eof && data.len() <= LIMIT);
                    if !data.is_empty() {
                        let mut pipe = stdin.take().expect("second stdin frame before ack");
                        writing.push(async move { pipe.write_all(&data).await.unwrap(); pipe });
                    }
                }
                Some(Message::Text(text)) => match serde_json::from_str::<Value>(&text).unwrap()["type"].as_str() {
                    Some("ack") if awaiting_ack => awaiting_ack = false,
                    Some("stdin_eof") if !eof => { eof = true; stdin.take(); }
                    Some("cancel") => break,
                    _ => panic!("unexpected process control: {text}"),
                },
                Some(Message::Ping(_)) => peer.flush().await.unwrap(),
                Some(Message::Close(_)) | None => break,
                _ => panic!("unexpected process frame"),
            },
            Some(pipe) = writing.next(), if !writing.is_empty() => {
                stdin = (!eof).then_some(pipe);
                peer.send(Message::text(r#"{"type":"ack"}"#)).await.unwrap();
            }
            n = stdout.read(&mut buf), if !awaiting_ack => {
                let n = n.unwrap();
                if n == 0 {
                    let status = child.wait().await.unwrap();
                    let err = std::fs::read(&errors).unwrap();
                    let start = err.len().saturating_sub(8192);
                    let mut exit = json!({"type":"exit","code":status.code(),
                        "stderr_tail":String::from_utf8_lossy(&err[start..]),"stderr_truncated":start != 0});
                    if let Some(signal) = status.signal() { exit["signal"] = json!(signal); }
                    peer.send(Message::text(exit.to_string())).await.unwrap();
                    return;
                }
                peer.send(Message::binary(buf[..n].to_vec())).await.unwrap();
                awaiting_ack = true;
            }
        }
    }
    child.kill().await.unwrap();
}

#[test]
#[ignore = "requires a native winc-server; see the invocation at the top of deploy.rs"]
fn packaged_server_upload_and_cached_reconnect() {
    let binary = std::env::var_os("WINC_CONNECTOR_TEST_SERVER").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/winc-server"),
        PathBuf::from,
    );
    let content = std::fs::read(&binary).unwrap_or_else(|e| {
        panic!(
            "reading {}: {e}; build -p winc-server first",
            binary.display()
        )
    });
    let deploy = Deploy {
        dir: String::new(),
        programs: vec![
            Program {
                system: "Linux-other".into(),
                digest: "bad0".into(),
                content: vec![0xff],
            },
            Program {
                system: format!("Linux-{}", std::env::consts::ARCH),
                digest: "cafe".into(),
                content,
            },
        ],
    };
    let machine = discover();
    assert!(machine.spawn);
    let host = match machine.system.as_str() {
        "linux" => Host::Unix,
        system => panic!("unexpected discovered system: {system}"),
    };
    let command = deploy.stream_command(host).unwrap();
    let target = Target::connector(&machine.name).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let local = scratch.path().join("document.bin");
    let file = virtual_path(&target, local.as_os_str().as_bytes());
    let cached = scratch.path().join("cache/winc/server/cafe/winc-server");
    let saved = (0..2 * LIMIT + 7).map(|i| i as u8).collect::<Vec<_>>();
    std::fs::write(&local, b"original").unwrap();
    let mut pids = Vec::new();
    for miss in [true, false] {
        let home = scratch.path().to_owned();
        let (gateway, peer) = mock_with_timeout(Duration::from_secs(120), async move |tls| {
            run_child(tls, &home).await
        });
        let io = gateway
            .spawn(TOKEN, &machine.name, &command, || false)
            .unwrap();
        assert_eq!(io.system, machine.system);
        let stages = RefCell::new(Vec::new());
        let conn = Connection::deploy_over(
            io.input,
            io.output,
            &deploy,
            host,
            &Abort::default(),
            &|s| stages.borrow_mut().push(s),
        )
        .unwrap();
        assert_eq!(
            stages.into_inner(),
            if miss {
                &[Stage::Uploading, Stage::Starting][..]
            } else {
                &[Stage::Starting]
            }
        );
        remote::register(target.clone(), conn);
        let link = |path| fs::read_link(virtual_path(&target, path)).unwrap();
        pids.push(link(b"/proc/self"));
        assert_eq!(link(b"/proc/self/exe"), cached);
        let mut opened = fs::open(&file, 8).unwrap();
        let mut bytes = Vec::new();
        opened.reader().unwrap().read_to_end(&mut bytes).unwrap();
        if miss {
            assert_eq!(bytes, b"original");
            assert!(std::fs::read(&cached).unwrap() == deploy.programs[1].content);
            fs::save(&file, &Default::default(), |out| out.write_all(&saved)).unwrap();
            assert!(std::fs::read(&local).unwrap() == saved);
        } else {
            assert!(bytes == saved);
        }
        remote::disconnect(&target);
        peer.join().unwrap();
    }
    assert_ne!(pids[0], pids[1], "reconnection must execute a fresh server");
}
