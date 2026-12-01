//! Direct, authenticated Connector transport. Each operation makes exactly one
//! request; a failed spawn or write is never replayed.

mod gateway;
mod session;

use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::time::Duration;

use gateway::Gateway;

/// The only supported gateway origin.
pub const GATEWAY: &str = "https://connector.ylxdzsw.com";

/// An online Connector machine.
#[derive(Clone, Debug)]
pub struct Machine {
    /// Name used to select the machine.
    pub name: String,
    /// Operating system reported by the machine.
    pub system: String,
    /// Whether this machine advertises the `spawn-v1` capability.
    pub spawn: bool,
}

/// Binary stdio of one attached remote process.
pub struct Session {
    /// System reported in the `started` reply, not cached discovery metadata.
    pub system: String,
    /// Remote stdout only. A successful exit ends the stream; dropping it cancels the session.
    pub input: Box<dyn Read + Send>,
    /// Remote stdin. Flush waits for consumption; dropping this handle sends EOF.
    pub output: Box<dyn Write + Send>,
}

/// List online machines, including machines that do not support spawning.
///
/// # Errors
/// Returns an error on authentication, network, timeout, or protocol failure.
pub fn clients(token: &str) -> io::Result<Vec<Machine>> {
    Gateway::production()?.clients(token)
}

/// Start `command[0]` with the remaining elements as native arguments (no shell).
/// `cancelled` must return promptly and is observed
/// during both startup and streaming, including while either side is blocked.
///
/// # Errors
/// Returns an error for an invalid name, command or credential, failed handshake,
/// rejected start, timeout, or cancellation. A lost reply need not mean the
/// remote process was never started.
pub fn spawn(
    token: &str,
    name: &str,
    command: &[String],
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> io::Result<Session> {
    Gateway::production()?.spawn(token, name, command, cancelled)
}

const CHUNK: usize = 64 * 1024;
const DEADLINE: Duration = Duration::from_secs(30);

fn protocol() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Connector response")
}

fn disconnected() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "Connector session disconnected",
    )
}

async fn bounded<T>(duration: Duration, f: impl Future<Output = T>) -> io::Result<T> {
    tokio::time::timeout(duration, f)
        .await
        .map_err(|_| io::ErrorKind::TimedOut.into())
}

// One thread owns all network state for this operation. No executor or helper
// process is required from the synchronous caller.
fn worker(task: impl Future<Output = ()> + Send + 'static) -> io::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::Builder::new()
        .name("winc-connector".into())
        .spawn(move || {
            rt.block_on(task);
            // A cancelled OS name lookup must not keep this worker waiting.
            rt.shutdown_background();
        })?;
    Ok(())
}

fn result<T>(rx: mpsc::Receiver<io::Result<T>>) -> io::Result<T> {
    rx.recv().map_err(|_| disconnected())?
}

#[cfg(test)]
mod tests;
