#[cfg(target_os = "linux")]
mod deploy;

use std::io::{Read, Write};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{RootCertStore, ServerConfig, pki_types::PrivatePkcs8KeyDer},
    server::TlsStream,
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

use super::{CHUNK, Gateway};

const TOKEN: &str = "test-secret-not-for-diagnostics";
const NAME: &str = "box_2-X";
const PROTO: &str = "connector-process-v1";
fn command() -> Vec<String> {
    ["bootstrap tool", "", "space and \"quotes\"", "C:\\path"]
        .map(str::to_owned)
        .into()
}
const WAIT: Duration = Duration::from_secs(5);
type Tls = TlsStream<TcpStream>;
type Peer = WebSocketStream<Tls>;

// Only the private trust roots and destination change. The peer uses a
// different WebSocket implementation to check our actual, TLS-protected wire.
fn mock<F: Future<Output = ()> + Send>(
    serve: impl FnOnce(Tls) -> F + Send + 'static,
) -> (Gateway, thread::JoinHandle<()>) {
    mock_with_timeout(WAIT, serve)
}

fn mock_with_timeout<F: Future<Output = ()> + Send>(
    timeout: Duration,
    serve: impl FnOnce(Tls) -> F + Send + 'static,
) -> (Gateway, thread::JoinHandle<()>) {
    let key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(key.cert.der().clone()).unwrap();
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![key.cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
        )
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let gateway = Gateway::new(
        listener.local_addr().unwrap().to_string().parse().unwrap(),
        roots,
    )
    .unwrap();
    let join = thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(timeout, async {
                    let listener = TcpListener::from_std(listener).unwrap();
                    let (tcp, _) = listener.accept().await.unwrap();
                    let tls = TlsAcceptor::from(Arc::new(config))
                        .accept(tcp)
                        .await
                        .unwrap();
                    tokio::select! {
                        _ = serve(tls) => (),
                        _ = listener.accept() => panic!("a request was retried"),
                    }
                })
                .await
                .unwrap();
            });
    });
    (gateway, join)
}

#[expect(
    clippy::result_large_err,
    reason = "tungstenite fixes the callback's rejection type"
)]
async fn upgrade(tls: Tls, selected: Option<&'static str>) -> Peer {
    accept_hdr_async(tls, |req: &Request, mut res: Response| {
        assert_eq!(req.method(), "GET");
        assert_eq!(req.uri().to_string(), format!("/v1/spawn?name={NAME}"));
        assert_eq!(req.headers()["authorization"], format!("Bearer {TOKEN}"));
        assert_eq!(req.headers()["sec-websocket-protocol"], PROTO);
        if let Some(selected) = selected {
            res.headers_mut()
                .insert("sec-websocket-protocol", selected.parse().unwrap());
        }
        Ok(res)
    })
    .await
    .unwrap()
}

async fn control(peer: &mut Peer) -> Value {
    let Message::Text(s) = peer.next().await.unwrap().unwrap() else {
        panic!("expected text")
    };
    serde_json::from_str(s.as_str()).unwrap()
}

async fn start(tls: Tls) -> Peer {
    let mut peer = upgrade(tls, Some(PROTO)).await;
    assert_eq!(
        control(&mut peer).await,
        json!({"type":"start", "program":"bootstrap tool", "args":["", "space and \"quotes\"", "C:\\path"]})
    );
    peer
}

async fn started(tls: Tls) -> Peer {
    let mut peer = start(tls).await;
    peer.send(Message::text(r#"{"type":"started","system":"windows"}"#))
        .await
        .unwrap();
    peer
}

async fn list_request(tls: Tls) -> Tls {
    let mut reader = BufReader::new(tls);
    let mut lines = (&mut reader).lines();
    assert_eq!(
        lines.next_line().await.unwrap().unwrap(),
        "GET /v1/clients HTTP/1.1"
    );
    let mut auth = false;
    while let Some(line) = lines.next_line().await.unwrap() {
        if line.is_empty() {
            break;
        }
        let (k, v) = line.split_once(':').unwrap();
        if k.eq_ignore_ascii_case("authorization") {
            assert_eq!(v.trim(), format!("Bearer {TOKEN}"));
            auth = true;
        }
    }
    assert!(auth);
    reader.into_inner()
}

#[test]
fn discovery_capabilities_and_no_credential_redirect() {
    let (gateway, server) = mock(async |tls| {
        let body = r#"[{"name":"older","system":"macos"},{"name":"new","system":"linux","capabilities":["other","spawn-v1"]}]"#;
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
    let list = gateway.clients(TOKEN).unwrap();
    assert_eq!(list.len(), 2);
    assert!(!list[0].spawn);
    assert_eq!(
        (&*list[1].name, &*list[1].system, list[1].spawn),
        ("new", "linux", true)
    );
    server.join().unwrap();

    let (gateway, server) = mock(async |tls| {
        list_request(tls)
            .await
            .write_all(
                b"HTTP/1.1 307 Redirect\r\nLocation: /must-not-follow\r\nContent-Length: 0\r\n\r\n",
            )
            .await
            .unwrap();
    });
    assert_eq!(
        gateway.clients(TOKEN).unwrap_err().to_string(),
        "Connector returned HTTP 307"
    );
    server.join().unwrap();
}

async fn binary(peer: &mut Peer) -> Vec<u8> {
    let Message::Binary(b) = peer.next().await.unwrap().unwrap() else {
        panic!("expected binary stdin")
    };
    b.to_vec()
}

async fn exit(peer: &mut Peer, code: i32, stderr: &str) {
    peer.send(Message::text(
        json!({"type":"exit", "code":code, "stderr_tail":stderr, "stderr_truncated":false})
            .to_string(),
    ))
    .await
    .unwrap();
}

#[test]
fn independent_windows_and_untagged_binary_stdio() {
    let (partial, partly_read) = tokio::sync::oneshot::channel();
    let (resume, next_sent) = mpsc::channel();
    let (gateway, server) = mock(async move |tls| {
        let mut peer = started(tls).await;
        assert_eq!(binary(&mut peer).await, vec![0xfe; CHUNK]);
        peer.send(Message::binary(Vec::new())).await.unwrap();
        peer.send(Message::binary(vec![2, 0xff, 0, 3]))
            .await
            .unwrap();
        partly_read.await.unwrap();
        // Neither another stdin frame nor an ack for partially read stdout.
        assert!(
            tokio::time::timeout(Duration::from_millis(80), peer.next())
                .await
                .is_err()
        );
        peer.send(Message::text(r#"{"type":"ack"}"#)).await.unwrap();
        assert_eq!(binary(&mut peer).await, vec![0xfe; 7]);
        resume.send(()).unwrap();
        // The writer is now flushing that second chunk. It cannot consume the
        // socket itself: the reader still needs to acknowledge two stdout frames.
        assert_eq!(control(&mut peer).await, json!({"type":"ack"}));
        peer.send(Message::binary(vec![1; CHUNK])).await.unwrap();
        assert_eq!(control(&mut peer).await, json!({"type":"ack"}));
        peer.send(Message::text(r#"{"type":"ack"}"#)).await.unwrap();
        assert_eq!(control(&mut peer).await, json!({"type":"stdin_eof"}));
        exit(&mut peer, 0, "stderr is not stdout").await;
    });
    let mut session = gateway.spawn(TOKEN, NAME, &command(), || false).unwrap();
    assert_eq!(session.system, "windows");
    let writer = thread::spawn(move || {
        session.output.write_all(&vec![0xfe; CHUNK + 7]).unwrap();
        session.output.flush().unwrap();
    });
    let mut prefix = [0; 2];
    session.input.read_exact(&mut prefix).unwrap();
    assert_eq!(prefix, [2, 0xff]);
    partial.send(()).unwrap();
    next_sent.recv_timeout(WAIT).unwrap();
    let mut rest = Vec::new();
    session.input.read_to_end(&mut rest).unwrap();
    assert_eq!(&rest[..2], &[0, 3]);
    assert_eq!(&rest[2..], vec![1; CHUNK]);
    writer.join().unwrap();
    server.join().unwrap();
}

#[test]
fn dropping_writer_half_closes_even_with_stdin_outstanding() {
    let (gateway, server) = mock(async |tls| {
        let mut peer = started(tls).await;
        assert_eq!(binary(&mut peer).await, [7]);
        assert_eq!(control(&mut peer).await, json!({"type":"stdin_eof"}));
        peer.send(Message::text(r#"{"type":"ack"}"#)).await.unwrap();
        peer.send(Message::binary(vec![0])).await.unwrap();
        assert_eq!(control(&mut peer).await, json!({"type":"ack"}));
        exit(&mut peer, 0, "").await;
    });
    let mut session = gateway.spawn(TOKEN, NAME, &command(), || false).unwrap();
    session.output.write_all(&[7]).unwrap();
    drop(session.output);
    let mut data = Vec::new();
    session.input.read_to_end(&mut data).unwrap();
    assert_eq!(data, [0]);
    server.join().unwrap();
}

#[test]
fn dropping_reader_cancels_and_wakes_writer() {
    let (gateway, server) = mock(async |tls| {
        let mut peer = started(tls).await;
        assert_eq!(control(&mut peer).await, json!({"type":"cancel"}));
        assert!(peer.next().await.unwrap().unwrap().is_close());
    });
    let mut session = gateway.spawn(TOKEN, NAME, &command(), || false).unwrap();
    drop(session.input);
    server.join().unwrap();
    assert!(session.output.write_all(&[0]).is_err());
}

#[test]
fn cancellation_wakes_writer_and_reader_with_stalled_peer() {
    let (release, stalled) = tokio::sync::oneshot::channel();
    let (gateway, server) = mock(async move |tls| {
        let _peer = started(tls).await;
        stalled.await.unwrap(); // Never consume stdin.
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let watch = cancel.clone();
    let mut session = gateway
        .spawn(TOKEN, NAME, &command(), move || {
            watch.load(Ordering::Acquire)
        })
        .unwrap();
    let (done, completion) = mpsc::channel();
    let reader = thread::spawn(move || {
        assert!(session.input.read(&mut [0]).is_err());
    });
    let writer = thread::spawn(move || {
        let data = vec![0; CHUNK];
        while session.output.write_all(&data).is_ok() {}
        done.send(()).unwrap();
    });
    thread::sleep(Duration::from_millis(100));
    cancel.store(true, Ordering::Release);
    completion.recv_timeout(Duration::from_secs(2)).unwrap();
    reader.join().unwrap();
    writer.join().unwrap();
    release.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn cancellation_while_awaiting_started_and_redacted_terminal_errors() {
    let cancel = Arc::new(AtomicBool::new(false));
    let set = cancel.clone();
    let (gateway, server) = mock(async move |tls| {
        let mut peer = start(tls).await;
        set.store(true, Ordering::Release);
        assert!(!matches!(peer.next().await, Some(Ok(Message::Text(_)))));
    });
    assert!(
        gateway
            .spawn(TOKEN, NAME, &command(), move || cancel
                .load(Ordering::Acquire))
            .is_err()
    );
    server.join().unwrap();

    let (gateway, server) = mock(async |tls| {
        let mut peer = started(tls).await;
        peer.send(Message::text(
            json!({"type":"error", "message":TOKEN}).to_string(),
        ))
        .await
        .unwrap();
    });
    let mut session = gateway.spawn(TOKEN, NAME, &command(), || false).unwrap();
    let err = session.input.read(&mut [0]).unwrap_err();
    assert!(!format!("{err}: {err:?}").contains(TOKEN));
    server.join().unwrap();
}

#[test]
fn never_start_without_selected_protocol() {
    let (gateway, server) = mock(async |tls| {
        let mut peer = upgrade(tls, None).await;
        assert!(!matches!(peer.next().await, Some(Ok(Message::Text(_)))));
    });
    assert!(gateway.spawn(TOKEN, NAME, &command(), || false).is_err());
    server.join().unwrap();
}

#[test]
fn lost_start_is_not_replayed() {
    let (done, completed) = tokio::sync::oneshot::channel();
    let (gateway, server) = mock(async move |tls| {
        drop(start(tls).await); // It might already have launched the child.
        completed.await.unwrap(); // Keep listening for a forbidden second connection.
    });
    assert!(gateway.spawn(TOKEN, NAME, &command(), || false).is_err());
    done.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn safe_causes_survive_failed_launch_and_unacknowledged_final_write() {
    let (gateway, server) = mock(async |tls| {
        let mut peer = start(tls).await;
        peer.send(Message::text(json!({"type":"error", "message":format!("could not launch program: {TOKEN}: No such file or directory (os error 2)")}).to_string())).await.unwrap();
    });
    let err = gateway
        .spawn(TOKEN, NAME, &command(), || false)
        .err()
        .unwrap();
    assert_eq!(
        err.to_string(),
        "Connector could not start process: no such file or directory"
    );
    server.join().unwrap();

    let (gateway, server) = mock(async |tls| {
        let mut peer = started(tls).await;
        assert_eq!(binary(&mut peer).await, [3]);
        exit(
            &mut peer,
            23,
            &format!("\u{1b}[31m{TOKEN}: permission denied\n"),
        )
        .await;
    });
    let mut session = gateway.spawn(TOKEN, NAME, &command(), || false).unwrap();
    session.output.write_all(&[3]).unwrap();
    for err in [
        session.output.flush().unwrap_err(),
        session.input.read(&mut [0]).unwrap_err(),
    ] {
        assert_eq!(
            err.to_string(),
            "remote process exited with code 23: permission denied"
        );
    }
    server.join().unwrap();
}

#[test]
fn invalid_start_messages_are_rejected_locally() {
    for args in [
        vec![],
        vec![String::new()],
        vec!["sh".into(), "a\0b".into()],
        vec!["\"".repeat(CHUNK / 2)],
    ] {
        assert_eq!(
            super::gateway::start_message(&args).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }
}
