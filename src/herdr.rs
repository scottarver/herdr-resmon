//! Client for herdr's API socket: one JSON line per request, one per reply,
//! and the server closes the connection after replying.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum CallErr {
    /// Nothing is listening: herdr has exited or is restarting.
    Down(String),
    Other(String),
}

impl std::fmt::Display for CallErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallErr::Down(s) | CallErr::Other(s) => f.write_str(s),
        }
    }
}

/// `$HERDR_SOCKET_PATH`, which herdr sets for plugin commands, else the
/// socket of session `$HERDR_SESSION` (default `main`).
pub fn default_socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("HERDR_SOCKET_PATH") {
        return p.into();
    }
    let home = std::env::var_os("HOME").unwrap_or_else(|| "/".into());
    let session = std::env::var("HERDR_SESSION").unwrap_or_else(|_| "main".into());
    Path::new(&home)
        .join(".config/herdr/sessions")
        .join(session)
        .join("herdr.sock")
}

pub struct Client {
    sock: PathBuf,
}

impl Client {
    pub fn new(sock: PathBuf) -> Self {
        Self { sock }
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, CallErr> {
        read_reply(self.send(method, params)?, method)
    }

    /// Writes the request and returns the open connection, so several requests can
    /// be in flight before their replies are read.
    pub fn send(&self, method: &str, params: Value) -> Result<UnixStream, CallErr> {
        let mut stream = UnixStream::connect(&self.sock).map_err(|e| match e.kind() {
            ErrorKind::NotFound | ErrorKind::ConnectionRefused => {
                CallErr::Down(format!("{}: {e}", self.sock.display()))
            }
            _ => CallErr::Other(e.to_string()),
        })?;
        stream.set_read_timeout(Some(TIMEOUT)).ok();
        stream.set_write_timeout(Some(TIMEOUT)).ok();
        let id = format!("resmon:{method}");
        let mut line = serde_json::to_vec(&json!({"id": id, "method": method, "params": params}))
            .map_err(|e| CallErr::Other(e.to_string()))?;
        line.push(b'\n');
        stream
            .write_all(&line)
            .map_err(|e| CallErr::Other(format!("{method}: write: {e}")))?;
        Ok(stream)
    }
}

pub fn read_reply(stream: UnixStream, method: &str) -> Result<Value, CallErr> {
    let mut reply = Vec::with_capacity(16 * 1024);
    BufReader::new(stream)
        .read_until(b'\n', &mut reply)
        .map_err(|e| CallErr::Other(format!("{method}: read: {e}")))?;
    let mut v: Value = serde_json::from_slice(&reply)
        .map_err(|e| CallErr::Other(format!("{method}: bad reply: {e}")))?;
    if let Some(err) = v.get("error") {
        return Err(CallErr::Other(format!("{method}: {err}")));
    }
    Ok(v["result"].take())
}
