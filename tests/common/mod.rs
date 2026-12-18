//! A fake /proc tree and a fake herdr socket for driving the real binary.
#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};

pub fn page_kb() -> u64 {
    // SAFETY: sysconf only reads a system constant.
    (unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64 / 1024).max(1)
}

/// A fresh directory under the target dir, removed and recreated.
pub fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Clone)]
pub struct FakeProc {
    pub pid: i32,
    pub comm: String,
    pub ppid: i32,
    pub utime: u64,
    pub stime: u64,
    pub rss_kb: u64,
}

pub fn proc_(pid: i32, comm: &str, ppid: i32, ticks: u64, rss_kb: u64) -> FakeProc {
    FakeProc {
        pid,
        comm: comm.into(),
        ppid,
        utime: ticks,
        stime: 0,
        rss_kb,
    }
}

/// Writes `<root>/<pid>/stat` for each process, replacing whatever was there.
pub fn write_procs(root: &Path, procs: &[FakeProc]) {
    let _ = fs::remove_dir_all(root);
    fs::create_dir_all(root).unwrap();
    let pk = page_kb();
    for p in procs {
        assert_eq!(p.rss_kb % pk, 0, "rss must be whole pages");
        let dir = root.join(p.pid.to_string());
        fs::create_dir_all(&dir).unwrap();
        let line = format!(
            "{} ({}) S {} {} {} 0 -1 4194560 120 0 0 0 {} {} 0 0 20 0 1 0 4242 9000000 {} 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n",
            p.pid,
            p.comm,
            p.ppid,
            p.pid,
            p.pid,
            p.utime,
            p.stime,
            p.rss_kb / pk
        );
        fs::write(dir.join("stat"), line).unwrap();
    }
}

pub struct Pane {
    pub pane_id: &'static str,
    pub workspace_id: &'static str,
    /// None makes pane.process_info fail for this pane.
    pub shell_pid: Option<i32>,
}

type OnList = Box<dyn Fn(u32) + Send + Sync>;

pub struct FakeHerdr {
    pub sock: PathBuf,
    /// (pass number, params) for every workspace.report_metadata.
    pub reports: Arc<Mutex<Vec<(u32, Value)>>>,
    pub process_info_calls: Arc<Mutex<HashMap<String, u32>>>,
}

impl FakeHerdr {
    /// `on_list(n)` runs before the n-th pane.list is answered, so a test can change
    /// the process tree between passes.
    pub fn start(dir: &Path, panes: Vec<Pane>, on_list: OnList) -> Self {
        Self::start_rejecting(dir, panes, on_list, None)
    }

    /// Like `start`, but report_metadata for workspace `reject` gets an error reply.
    pub fn start_rejecting(
        dir: &Path,
        panes: Vec<Pane>,
        on_list: OnList,
        reject: Option<&'static str>,
    ) -> Self {
        let sock = dir.join("herdr.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(Mutex::new(HashMap::new()));
        let pass = Arc::new(AtomicU32::new(0));
        let (r, c) = (reports.clone(), calls.clone());
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let mut line = String::new();
                if BufReader::new(&conn).read_line(&mut line).is_err() {
                    continue;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let (id, params) = (req["id"].clone(), req["params"].clone());
                let reply = match req["method"].as_str().unwrap() {
                    "pane.list" => {
                        let n = pass.fetch_add(1, Ordering::SeqCst) + 1;
                        on_list(n);
                        let list: Vec<Value> = panes
                            .iter()
                            .map(|p| json!({"pane_id": p.pane_id, "workspace_id": p.workspace_id}))
                            .collect();
                        json!({"id": id, "result": {"type": "pane_list", "panes": list}})
                    }
                    "pane.process_info" => {
                        let pane = params["pane_id"].as_str().unwrap().to_owned();
                        *c.lock().unwrap().entry(pane.clone()).or_insert(0) += 1;
                        match panes
                            .iter()
                            .find(|p| p.pane_id == pane)
                            .and_then(|p| p.shell_pid)
                        {
                            Some(pid) => {
                                json!({"id": id, "result": {"process_info": {"pane_id": pane, "shell_pid": pid}}})
                            }
                            None => {
                                json!({"id": id, "error": {"code": "pane_not_found", "message": pane}})
                            }
                        }
                    }
                    "workspace.report_metadata" if params["workspace_id"].as_str() == reject => {
                        json!({"id": id, "error": {"code": "source_limit", "message": "too many sources"}})
                    }
                    "workspace.report_metadata" => {
                        r.lock()
                            .unwrap()
                            .push((pass.load(Ordering::SeqCst), params));
                        json!({"id": id, "result": {"type": "ok"}})
                    }
                    m => json!({"id": id, "error": {"code": "unknown_method", "message": m}}),
                };
                let _ = writeln!(conn, "{reply}");
            }
        });
        Self {
            sock,
            reports,
            process_info_calls: calls,
        }
    }

    /// tokens of each workspace's report in pass `n`.
    pub fn pass(&self, n: u32) -> HashMap<String, Value> {
        self.reports
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| *p == n)
            .map(|(_, v)| (v["workspace_id"].as_str().unwrap().to_owned(), v.clone()))
            .collect()
    }
}

pub fn binary() -> PathBuf {
    std::env::var_os("HERDR_RESMON_BIN")
        .map_or_else(|| env!("CARGO_BIN_EXE_herdr-resmon").into(), PathBuf::from)
}

pub fn command(dir: &Path, sock: &Path, proc_root: &Path, passes: u64, interval: f64) -> Command {
    let mut cmd = Command::new(binary());
    cmd.env("HERDR_SOCKET_PATH", sock)
        .env("HERDR_RESMON_PROC", proc_root)
        .env("HERDR_RESMON_PASSES", passes.to_string())
        .env("HERDR_RESMON_INTERVAL", interval.to_string())
        .env("XDG_RUNTIME_DIR", dir);
    cmd
}

pub fn run(dir: &Path, sock: &Path, proc_root: &Path, passes: u64, interval: f64) -> Output {
    command(dir, sock, proc_root, passes, interval)
        .output()
        .unwrap()
}
