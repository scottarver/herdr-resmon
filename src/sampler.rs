//! One pass: list panes, read processes, attribute, report.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Instant;

use serde_json::json;

use crate::attribute::attribute;
use crate::herdr::{CallErr, Client, read_reply};
use crate::procfs::read_procs;
use crate::render::tokens;

const SOURCE: &str = "resmon";
const REPORT: &str = "workspace.report_metadata";
/// herdr orders `seq` per workspace, so reports to different workspaces can overlap.
const MAX_IN_FLIGHT: usize = 4;

pub struct Config {
    pub proc_root: PathBuf,
    pub ttl_ms: u64,
    pub mem_full_gb: f64,
    pub clk_tck: f64,
    pub page_kb: u64,
}

pub struct Sampler {
    client: Client,
    cfg: Config,
    seq: u64,
    shell_pid: HashMap<String, i32>,
    prev_ticks: HashMap<i32, u64>,
    prev_t: Option<Instant>,
}

impl Sampler {
    /// `seq_start` must exceed any seq an earlier run used, so herdr does not drop
    /// this run's reports as stale; the wall clock in ms does that.
    pub fn new(client: Client, cfg: Config, seq_start: u64) -> Self {
        Self {
            client,
            cfg,
            seq: seq_start,
            shell_pid: HashMap::new(),
            prev_ticks: HashMap::new(),
            prev_t: None,
        }
    }

    /// Returns (workspaces reported, workspaces seen).
    pub fn sample(&mut self) -> Result<(usize, usize), CallErr> {
        let panes = self.panes()?;
        let live: HashSet<&str> = panes.iter().map(|(p, _)| p.as_str()).collect();
        self.shell_pid.retain(|k, _| live.contains(k.as_str()));

        let mut spaces: Vec<&str> = Vec::new();
        let mut shells: HashMap<i32, usize> = HashMap::new();
        for (pane_id, wid) in &panes {
            let ws = match spaces.iter().position(|s| s == wid) {
                Some(i) => i,
                None => {
                    spaces.push(wid);
                    spaces.len() - 1
                }
            };
            if let Some(pid) = self.shell_for(pane_id) {
                shells.insert(pid, ws);
            }
        }

        let now = Instant::now();
        let procs = read_procs(&self.cfg.proc_root, self.cfg.page_kb);
        let dt = self.prev_t.map(|t| now.duration_since(t).as_secs_f64());
        let usage = attribute(&procs, &shells, &self.prev_ticks, spaces.len());
        self.prev_ticks = procs.iter().map(|(&pid, p)| (pid, p.ticks)).collect();
        self.prev_t = Some(now);

        let mut pushed = 0;
        let mut pending: VecDeque<(&str, Result<UnixStream, CallErr>)> =
            VecDeque::with_capacity(MAX_IN_FLIGHT);
        let mut finish = |(wid, sent): (&str, Result<UnixStream, CallErr>)| match sent
            .and_then(|stream| read_reply(stream, REPORT))
        {
            Ok(_) => pushed += 1,
            Err(e) => crate::log!("push {wid} failed: {e}"),
        };
        for (wid, u) in spaces.iter().zip(&usage) {
            let cpu = dt.map_or(0.0, |dt| u.ticks as f64 / self.cfg.clk_tck / dt * 100.0);
            let t = tokens(u.rss_kb, cpu, self.cfg.mem_full_gb);
            self.seq += 1;
            let params = json!({
                "workspace_id": wid,
                "source": SOURCE,
                "tokens": {"res": t.res, "mem": t.mem, "cpu": t.cpu},
                "seq": self.seq,
                "ttl_ms": self.cfg.ttl_ms,
            });
            pending.push_back((wid, self.client.send(REPORT, params)));
            if pending.len() == MAX_IN_FLIGHT {
                finish(pending.pop_front().unwrap());
            }
        }
        pending.into_iter().for_each(finish);
        Ok((pushed, spaces.len()))
    }

    fn panes(&self) -> Result<Vec<(String, String)>, CallErr> {
        let v = self.client.call("pane.list", json!({}))?;
        let panes = v["panes"]
            .as_array()
            .ok_or_else(|| CallErr::Other("pane.list: no panes".into()))?;
        Ok(panes
            .iter()
            .filter_map(|p| {
                Some((
                    p["pane_id"].as_str()?.to_owned(),
                    p["workspace_id"].as_str()?.to_owned(),
                ))
            })
            .collect())
    }

    /// The pane's shell pid, asked of herdr once and reused while that pid exists.
    /// If herdr cannot answer, the last known pid keeps the workspace on the sidebar.
    fn shell_for(&mut self, pane_id: &str) -> Option<i32> {
        let cached = self.shell_pid.get(pane_id).copied();
        if let Some(pid) = cached
            && self.cfg.proc_root.join(pid.to_string()).exists()
        {
            return Some(pid);
        }
        let pid = self
            .client
            .call("pane.process_info", json!({"pane_id": pane_id}))
            .ok()
            .and_then(|v| v["process_info"]["shell_pid"].as_i64())
            .and_then(|p| i32::try_from(p).ok());
        match pid {
            Some(p) => {
                self.shell_pid.insert(pane_id.to_owned(), p);
                Some(p)
            }
            None => cached,
        }
    }
}
