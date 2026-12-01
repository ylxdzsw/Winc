use std::io::{self, Read, Write};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use bytes::{Buf, Bytes};
use flume::{Receiver, Sender};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::oneshot;
use tokio::time::{self, Instant};
use tokio_websockets::Message;

use crate::gateway::{Gateway, Socket, bearer, diagnostic, start_message};
use crate::{CHUNK, DEADLINE, Session, bounded, disconnected, protocol, result, worker};

const HEARTBEAT: Duration = Duration::from_secs(20);
const ACK: &str = r#"{"type":"ack"}"#;
const EOF: &str = r#"{"type":"stdin_eof"}"#;
type Status = Arc<OnceLock<io::Result<()>>>;

impl Gateway {
    pub(super) fn spawn(
        self,
        token: &str,
        name: &str,
        command: &[String],
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> io::Result<Session> {
        if !(1..=64).contains(&name.len())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Connector machine name",
            ));
        }
        let auth = bearer(token)?;
        let name = name.to_owned();
        let start = start_message(command)?;
        let (ready, rx) = mpsc::channel();
        worker(async move {
            let stop = async {
                while !cancelled() {
                    time::sleep(Duration::from_millis(50)).await;
                }
            };
            tokio::pin!(stop);
            let started = tokio::select! {
                biased;
                _ = &mut stop => Err(disconnected()),
                r = bounded(DEADLINE, self.start(auth, name, start)) => r.flatten(),
            };
            let (mut socket, system) = match started {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = ready.send(Err(e));
                    return;
                }
            };
            let (write, stdin) = flume::bounded(1);
            let (stdout, read) = flume::bounded(1);
            let (consumed, receipts) = flume::bounded(1);
            let (ack, flushed) = mpsc::sync_channel(1);
            let (disconnect, dropped) = oneshot::channel();
            let status = Status::default();
            let session = Session {
                system,
                input: Box::new(Input {
                    stdout: read,
                    chunk: Bytes::new(),
                    consumed,
                    _disconnect: disconnect,
                    status: status.clone(),
                }),
                output: Box::new(Output {
                    stdin: write,
                    flushed,
                    pending: false,
                    status: status.clone(),
                }),
            };
            if ready.send(Ok(session)).is_err() {
                return;
            }

            let outcome = tokio::select! {
                biased;
                _ = dropped => None,
                _ = stop => None,
                r = stream(&mut socket, &stdin, &ack, &stdout, &receipts) => Some(r),
            };
            let aborted = outcome.is_none() || stdout.is_disconnected();
            let _ = status.set(outcome.unwrap_or_else(|| Err(disconnected())));
            // Publish terminal status and release all blocking callers before network cleanup.
            drop(stdin);
            drop(ack);
            drop(stdout);
            let _ = time::timeout(Duration::from_millis(200), async {
                if aborted {
                    socket.send(Message::text(r#"{"type":"cancel"}"#)).await?;
                }
                socket.send(Message::close(None, "")).await
            })
            .await;
        })?;
        result(rx)
    }
}

// Only the socket owner advances the two wire windows. Never wait here for a
// synchronous reader/writer: it could itself be waiting for the opposite pipe.
async fn stream(
    socket: &mut Socket,
    stdin: &Receiver<Vec<u8>>,
    ack: &mpsc::SyncSender<()>,
    stdout: &Sender<Bytes>,
    receipts: &Receiver<()>,
) -> io::Result<()> {
    let mut ping = time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    ping.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut live_until = Instant::now() + HEARTBEAT * 3;
    let mut stdin_deadline = None;
    let mut stdout_pending = false;
    // Once stdin closes, allow the child to drain and exit, but don't leave a
    // disconnected caller's reader waiting forever on a peer that only pongs.
    let mut eof_deadline = None;
    loop {
        let deadline = [Some(live_until), stdin_deadline, eof_deadline]
            .into_iter()
            .flatten()
            .min()
            .unwrap();
        let send = tokio::select! {
            _ = time::sleep_until(deadline) => return Err(io::ErrorKind::TimedOut.into()),
            _ = ping.tick() => Message::ping(&b""[..]),
            receipt = receipts.recv_async() => {
                receipt.map_err(|_| disconnected())?;
                stdout_pending = false;
                if eof_deadline.is_some() { eof_deadline = Some(Instant::now() + DEADLINE); }
                Message::text(ACK)
            },
            data = stdin.recv_async(), if eof_deadline.is_none() => match data {
                Ok(data) => {
                    debug_assert!(stdin_deadline.is_none());
                    stdin_deadline = Some(Instant::now() + DEADLINE);
                    Message::binary(data)
                }
                Err(_) => {
                    eof_deadline = Some(Instant::now() + DEADLINE);
                    Message::text(EOF)
                }
            },
            msg = socket.next() => {
                let msg = msg.ok_or_else(disconnected)?.map_err(|_| disconnected())?;
                live_until = Instant::now() + HEARTBEAT * 3;
                if msg.is_binary() {
                    let data = Bytes::from(msg.into_payload());
                    if data.is_empty() { continue; }
                    if stdout_pending { return Err(protocol()); }
                    stdout.try_send(data).map_err(|_| disconnected())?;
                    stdout_pending = true;
                } else if let Some(text) = msg.as_text() {
                    let v: Value = serde_json::from_str(text).map_err(|_| protocol())?;
                    match v["type"].as_str() {
                        Some("ack") if stdin_deadline.take().is_some() => { let _ = ack.try_send(()); }
                        Some("exit") => return exit(&v),
                        Some("error") => return Err(diagnostic("Connector process error", &v["message"])),
                        _ => return Err(protocol()),
                    }
                } else if msg.is_ping() {
                    // The WebSocket decoder enqueued the pong.
                    bounded(DEADLINE, socket.flush()).await?.map_err(|_| disconnected())?;
                } else if !msg.is_pong() { return Err(disconnected()); }
                continue;
            }
        };
        bounded(DEADLINE, socket.send(send))
            .await?
            .map_err(|_| disconnected())?;
    }
}

fn exit(v: &Value) -> io::Result<()> {
    if !v["stderr_tail"].is_string() || !v["stderr_truncated"].is_boolean() {
        return Err(protocol());
    }
    let context = match v.get("code") {
        Some(code) if code.as_i64() == Some(0) => return Ok(()),
        Some(code) if code.is_i64() => format!("remote process exited with code {code}"),
        Some(Value::Null) => match v["signal"].as_u64() {
            Some(signal) => format!("remote process terminated by signal {signal}"),
            None => "remote process terminated without an exit code".to_owned(),
        },
        _ => return Err(protocol()),
    };
    Err(diagnostic(&context, &v["stderr_tail"]))
}

// io::Error isn't Clone. Only ever duplicate our already-sanitized terminal error.
fn failure(status: &Status) -> io::Error {
    match status.get() {
        Some(Err(e)) => io::Error::new(e.kind(), e.to_string()),
        _ => io::ErrorKind::BrokenPipe.into(),
    }
}

struct Input {
    stdout: Receiver<Bytes>,
    chunk: Bytes,
    consumed: Sender<()>,
    _disconnect: oneshot::Sender<()>,
    status: Status,
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.chunk.is_empty() {
            match self.stdout.recv() {
                Ok(data) => self.chunk = data,
                Err(_) if matches!(self.status.get(), Some(Ok(()))) => return Ok(0),
                Err(_) => return Err(failure(&self.status)),
            }
        }
        let n = buf.len().min(self.chunk.len());
        self.chunk.copy_to_slice(&mut buf[..n]);
        if self.chunk.is_empty() {
            let _ = self.consumed.try_send(());
        }
        Ok(n)
    }
}

struct Output {
    stdin: Sender<Vec<u8>>,
    flushed: mpsc::Receiver<()>,
    pending: bool,
    status: Status,
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(CHUNK);
        if n != 0 {
            self.flush()?;
            self.stdin
                .send(buf[..n].to_vec())
                .map_err(|_| failure(&self.status))?;
            self.pending = true;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.pending {
            self.flushed.recv().map_err(|_| failure(&self.status))?;
            self.pending = false;
        } else if self.stdin.is_disconnected() {
            return Err(failure(&self.status));
        }
        Ok(())
    }
}
