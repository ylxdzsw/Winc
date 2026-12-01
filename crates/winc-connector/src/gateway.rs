use std::io;
use std::sync::{Arc, mpsc};

use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::http::{HeaderMap, HeaderValue, header, request::Builder, uri::Authority};
use hyper::{
    Request, Response, StatusCode, body::Incoming, client::conn::http1, upgrade::Upgraded,
};
use hyper_util::rt::TokioIo;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_rustls::{
    TlsConnector,
    rustls::{self, ClientConfig, RootCertStore, pki_types::ServerName},
};
use tokio_websockets::{ClientBuilder, Limits, Message, WebSocketStream};

use crate::{CHUNK, DEADLINE, GATEWAY, Machine, bounded, disconnected, protocol, result, worker};

const PROTOCOL: &str = "connector-process-v1";
pub(super) type Socket = WebSocketStream<TokioIo<Upgraded>>;

pub(super) struct Gateway {
    authority: Authority,
    tls: TlsConnector,
}

impl Gateway {
    pub(super) fn production() -> io::Result<Self> {
        Self::new(
            Authority::from_static(&GATEWAY["https://".len()..]),
            webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect(),
        )
    }

    pub(super) fn new(authority: Authority, roots: RootCertStore) -> io::Result<Self> {
        let tls =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|_| io::Error::other("Connector TLS setup failed"))?
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(Self {
            authority,
            tls: TlsConnector::from(Arc::new(tls)),
        })
    }

    // Exactly one TLS connection and one HTTP/1.1 request. No pool, proxy,
    // redirects, or replay. Library errors may contain peer-controlled text.
    async fn get(&self, req: Builder, auth: HeaderValue) -> io::Result<Response<Incoming>> {
        let host = self.authority.host();
        let req = req
            .header(header::HOST, self.authority.as_str())
            .header(header::AUTHORIZATION, auth)
            .body(Empty::<Bytes>::new())
            .map_err(|_| protocol())?;
        let tcp = TcpStream::connect((host, self.authority.port_u16().unwrap_or(443)))
            .await
            .map_err(|_| disconnected())?;
        tcp.set_nodelay(true)?;
        let tls = self
            .tls
            .connect(
                ServerName::try_from(host.to_owned()).map_err(|_| protocol())?,
                tcp,
            )
            .await
            .map_err(|_| io::Error::other("Connector TLS handshake failed"))?;
        let (mut client, conn) = http1::Builder::new()
            .max_buf_size(32 * 1024)
            .handshake(TokioIo::new(tls))
            .await
            .map_err(|_| disconnected())?;
        tokio::spawn(conn.with_upgrades());
        client.send_request(req).await.map_err(|_| disconnected())
    }

    pub(super) fn clients(self, token: &str) -> io::Result<Vec<Machine>> {
        let auth = bearer(token)?;
        let (tx, rx) = mpsc::channel();
        worker(async move {
            let _ = tx.send(bounded(DEADLINE, self.list(auth)).await.flatten());
        })?;
        result(rx)
    }

    async fn list(&self, auth: HeaderValue) -> io::Result<Vec<Machine>> {
        #[derive(Deserialize)]
        struct Row {
            name: String,
            system: String,
            #[serde(default)]
            capabilities: Vec<String>,
        }

        let res = self
            .get(
                Request::get("/v1/clients").header(header::ACCEPT, "application/json"),
                auth,
            )
            .await?;
        if res.status() != StatusCode::OK {
            return Err(status_error(res.status()));
        }
        let body = Limited::new(res.into_body(), 1024 * 1024)
            .collect()
            .await
            .map_err(|_| protocol())?
            .to_bytes();
        let rows: Vec<Row> = serde_json::from_slice(&body).map_err(|_| protocol())?;
        Ok(rows
            .into_iter()
            .map(|r| Machine {
                name: r.name,
                system: r.system,
                spawn: r.capabilities.iter().any(|c| c == "spawn-v1"),
            })
            .collect())
    }

    pub(super) async fn start(
        &self,
        auth: HeaderValue,
        name: String,
        start: String,
    ) -> io::Result<(Socket, String)> {
        // Hyper handles the bounded HTTP upgrade. In particular no WebSocket
        // handshake logger has access to a serialized Authorization header.
        let mut nonce = [0; 16];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| io::Error::other("Connector nonce generation failed"))?;
        let key = STANDARD.encode(nonce);
        let req = Request::get(format!("/v1/spawn?name={name}"))
            .header(header::UPGRADE, "websocket")
            .header(header::CONNECTION, "Upgrade")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, &key)
            .header(header::SEC_WEBSOCKET_PROTOCOL, PROTOCOL);
        let res = self.get(req, auth).await?;
        if res.status() != StatusCode::SWITCHING_PROTOCOLS {
            return Err(status_error(res.status()));
        }
        let digest = digest::digest(
            &digest::SHA1_FOR_LEGACY_USE_ONLY,
            format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
        );
        let headers = res.headers();
        if !single(
            headers,
            header::SEC_WEBSOCKET_ACCEPT,
            &STANDARD.encode(digest),
        ) || !single(headers, header::SEC_WEBSOCKET_PROTOCOL, PROTOCOL)
            || !has_token(headers, header::UPGRADE, "websocket")
            || !has_token(headers, header::CONNECTION, "upgrade")
            || headers.contains_key(header::SEC_WEBSOCKET_EXTENSIONS)
        {
            return Err(protocol());
        }
        let tls = hyper::upgrade::on(res).await.map_err(|_| disconnected())?;
        let mut ws = ClientBuilder::new()
            .limits(Limits::default().max_payload_len(Some(CHUNK)))
            .take_over(TokioIo::new(tls));
        ws.send(Message::text(start))
            .await
            .map_err(|_| disconnected())?;
        loop {
            let m = ws
                .next()
                .await
                .ok_or_else(disconnected)?
                .map_err(|_| disconnected())?;
            if m.is_ping() {
                ws.flush().await.map_err(|_| disconnected())?;
                continue;
            }
            if m.is_pong() {
                continue;
            }
            let v: Value =
                serde_json::from_str(m.as_text().ok_or_else(protocol)?).map_err(|_| protocol())?;
            let system = match v["type"].as_str() {
                Some("started") => v["system"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(protocol)?,
                Some("error") => {
                    return Err(diagnostic(
                        "Connector could not start process",
                        &v["message"],
                    ));
                }
                _ => return Err(protocol()),
            };
            return Ok((ws, system.to_owned()));
        }
    }
}

pub(super) fn start_message(command: &[String]) -> io::Result<String> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid Connector command");
    let (program, args) = command.split_first().ok_or_else(invalid)?;
    if program.is_empty() || command.iter().any(|s| s.contains('\0')) {
        return Err(invalid());
    }
    let start = json!({"type":"start", "program":program, "args":args}).to_string();
    if start.len() > CHUNK {
        return Err(invalid());
    }
    Ok(start)
}

// Even stderr from an otherwise successful launch can contain arbitrary secrets
// or terminal escapes. Report recognized causes, never copy peer text into an error.
pub(super) fn diagnostic(context: &str, detail: &Value) -> io::Error {
    let detail = detail.as_str().unwrap_or_default().to_ascii_lowercase();
    for reason in [
        "no such file or directory",
        "the system cannot find the file specified",
        "permission denied",
        "access is denied",
        "exec format error",
        "not found",
        "no space left on device",
        "read-only file system",
        "invalid config",
        "process setup timed out",
        "registration disconnected",
        "controller token revoked",
        "process connection lost; outcome unknown",
        "process cancelled",
    ] {
        if detail.contains(reason) {
            return io::Error::other(format!("{context}: {reason}"));
        }
    }
    io::Error::other(context.to_owned())
}

fn single(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .map(|v| v.as_bytes())
        .eq([expected.as_bytes()])
}

fn has_token(headers: &HeaderMap, name: header::HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.trim().eq_ignore_ascii_case(token))
}

fn status_error(status: StatusCode) -> io::Error {
    let kind = if matches!(status.as_u16(), 401 | 403) {
        io::ErrorKind::PermissionDenied
    } else {
        io::ErrorKind::Other
    };
    io::Error::new(kind, format!("Connector returned HTTP {}", status.as_u16()))
}

pub(super) fn bearer(token: &str) -> io::Result<HeaderValue> {
    if token.is_empty() || token.len() > 8192 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Connector credential",
        ));
    }
    let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| protocol())?;
    auth.set_sensitive(true);
    Ok(auth)
}
