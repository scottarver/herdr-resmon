//! Runs the real binary against a fake process tree and a fake herdr socket.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;

const GIB: u64 = 1024 * 1024;
const MIB: u64 = 1024;

fn token<'a>(r: &'a serde_json::Value, name: &str) -> &'a str {
    r["tokens"][name].as_str().unwrap()
}

fn cpu(r: &serde_json::Value) -> f64 {
    token(r, "cpu").trim_end_matches('%').parse().unwrap()
}

/// Three passes over a tree that changes between them.
///
/// w1: shell 100 with a child, a grandchild whose name holds spaces and parens,
///     and a process that reuses a pid (its tick counter goes backwards).
/// w2: two panes, so two shells, summed into one workspace.
/// w3: an idle shell. w4: herdr cannot say which shell is its pane's.
/// Processes outside any pane's tree (the multiplexer itself, init, a daemon) count nowhere.
#[test]
fn reports_every_workspace_with_the_right_totals() {
    let dir = scratch("e2e-totals");
    let root = dir.join("proc");
    let base = vec![
        proc_(1, "init", 0, 0, 64 * MIB),
        proc_(60, "herdr server", 1, 900, 256 * MIB),
        proc_(100, "zsh", 60, 0, 64 * MIB),
        proc_(101, "node", 100, 0, GIB),
        proc_(102, "cargo (build) x)", 101, 0, 384 * MIB),
        proc_(103, "rust-analyzer", 100, 500, 64 * MIB),
        proc_(200, "zsh", 60, 0, 128 * MIB),
        proc_(300, "bash", 60, 0, 64 * MIB),
        proc_(301, "python3", 300, 0, 320 * MIB),
        proc_(400, "fish", 60, 0, 4 * MIB),
        proc_(500, "sshd", 1, 0, 976 * MIB),
    ];
    write_procs(&root, &base);
    // A process that exited between readdir and open: its directory has no stat.
    std::fs::create_dir_all(root.join("999")).unwrap();
    let (root2, base2) = (root.clone(), base.clone());
    let on_list = move |n: u32| {
        let mut ps = base2.clone();
        if n >= 2 {
            ps.iter_mut().find(|p| p.pid == 101).unwrap().utime = 20;
            ps.iter_mut().find(|p| p.pid == 102).unwrap().stime = 10;
            ps.iter_mut().find(|p| p.pid == 103).unwrap().utime = 5;
            ps.iter_mut().find(|p| p.pid == 301).unwrap().utime = 10;
            ps.iter_mut().find(|p| p.pid == 500).unwrap().utime = 50;
            ps.iter_mut().find(|p| p.pid == 60).unwrap().utime = 2000;
        }
        if n >= 3 {
            ps.retain(|p| p.pid != 102);
            ps.push(proc_(104, "new", 100, 7000, 896 * MIB));
        }
        if n >= 2 {
            write_procs(&root2, &ps);
            std::fs::create_dir_all(root2.join("999")).unwrap();
        }
    };
    let herdr = FakeHerdr::start(
        &dir,
        vec![
            Pane {
                pane_id: "w1:p1",
                workspace_id: "w1",
                shell_pid: Some(100),
            },
            Pane {
                pane_id: "w2:p1",
                workspace_id: "w2",
                shell_pid: Some(200),
            },
            Pane {
                pane_id: "w2:p2",
                workspace_id: "w2",
                shell_pid: Some(300),
            },
            Pane {
                pane_id: "w3:p1",
                workspace_id: "w3",
                shell_pid: Some(400),
            },
            Pane {
                pane_id: "w4:p1",
                workspace_id: "w4",
                shell_pid: None,
            },
        ],
        Box::new(on_list),
    );
    let out = run(&dir, &herdr.sock, &root, 3, 0.2);
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    assert!(log.contains("heartbeat: 4/4 spaces"), "{log}");

    let p1 = herdr.pass(1);
    let mut names: Vec<_> = p1.keys().cloned().collect();
    names.sort();
    assert_eq!(
        names,
        ["w1", "w2", "w3", "w4"],
        "every workspace is reported, even an unknown one"
    );
    assert_eq!(token(&p1["w1"], "res"), "█▉░░░  1.5G  0.0%");
    assert_eq!(token(&p1["w2"], "res"), "▋░░░░  512M  0.0%");
    assert_eq!(token(&p1["w3"], "res"), "▏░░░░    4M  0.0%");
    assert_eq!(token(&p1["w4"], "res"), "░░░░░    0M  0.0%");
    assert_eq!(token(&p1["w1"], "mem"), "1.5G");
    for r in p1.values() {
        assert_eq!(r["source"], "resmon");
        assert_eq!(r["ttl_ms"], 60_000);
        assert_eq!(r["tokens"].as_object().unwrap().len(), 3);
    }

    // Pass 2: w1 gained 30 ticks (103's counter fell, so it adds none), w2 gained 10.
    // dt is wall-clock, so check the ratio rather than the value.
    let p2 = herdr.pass(2);
    let (c1, c2) = (cpu(&p2["w1"]), cpu(&p2["w2"]));
    // 10 ticks at 100 Hz over a pass gap of at least 0.2 s is at most 50% of a core;
    // the low bound only allows for a slow machine.
    assert!(c2 > 5.0 && c2 <= 50.1, "w2 cpu {c2}");
    assert!((c1 / c2 - 3.0).abs() < 0.05, "w1 {c1} vs w2 {c2}");
    assert_eq!(cpu(&p2["w3"]), 0.0);
    assert_eq!(cpu(&p2["w4"]), 0.0);
    assert!(token(&p2["w1"], "res").ends_with(token(&p2["w1"], "cpu")));

    // Pass 3: 102 exited and 104 appeared with a large counter; a new pid adds memory, not CPU.
    let p3 = herdr.pass(3);
    assert_eq!(token(&p3["w1"], "res"), "██▌░░  2.0G  0.0%");

    // The shell pid is asked for once while it lives; a failing pane is asked every pass.
    let calls = herdr.process_info_calls.lock().unwrap();
    assert_eq!(calls["w1:p1"], 1);
    assert_eq!(calls["w4:p1"], 3);

    // herdr ignores a seq that is not above the last one for that workspace.
    let reports = herdr.reports.lock().unwrap();
    for ws in ["w1", "w2", "w3", "w4"] {
        let seqs: Vec<u64> = reports
            .iter()
            .filter(|(_, r)| r["workspace_id"] == ws)
            .map(|(_, r)| r["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs.len(), 3);
        assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{ws}: {seqs:?}");
    }
}

#[test]
fn exits_once_herdr_stops_answering() {
    let dir = scratch("e2e-down");
    let root = dir.join("proc");
    write_procs(&root, &[proc_(1, "init", 0, 0, 4)]);
    let start = Instant::now();
    let out = run(&dir, &dir.join("no-such.sock"), &root, 1000, 0.0);
    assert!(out.status.success());
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(log.contains("not listening for 12 passes"), "{log}");
    let exit_line = log.lines().find(|l| l.contains("exiting")).unwrap();
    assert!(
        exit_line.contains("no-such.sock"),
        "the exit line names the socket: {log}"
    );
    assert!(start.elapsed() < Duration::from_secs(10));
}

/// Stops the child even when an assertion fails first.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_second_copy_exits_while_the_first_runs() {
    let dir = scratch("e2e-lock");
    let root = dir.join("proc");
    write_procs(
        &root,
        &[proc_(1, "init", 0, 0, 4), proc_(100, "zsh", 1, 0, 4)],
    );
    let started = Arc::new(Mutex::new(false));
    let s = started.clone();
    let herdr = FakeHerdr::start(
        &dir,
        vec![Pane {
            pane_id: "w1:p1",
            workspace_id: "w1",
            shell_pid: Some(100),
        }],
        Box::new(move |_| *s.lock().unwrap() = true),
    );
    let first = KillOnDrop(
        command(&dir, &herdr.sock, &root, 1_000_000, 0.05)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !*started.lock().unwrap() {
        assert!(Instant::now() < deadline, "first copy never polled");
        std::thread::sleep(Duration::from_millis(10));
    }
    let second = run(&dir, &herdr.sock, &root, 1, 0.0);
    drop(first);
    assert!(String::from_utf8_lossy(&second.stderr).contains("already running"));
}

#[test]
fn ttl_covers_twelve_intervals() {
    let dir = scratch("e2e-ttl");
    let root = dir.join("proc");
    write_procs(
        &root,
        &[proc_(1, "init", 0, 0, 4), proc_(100, "zsh", 1, 0, 4)],
    );
    let herdr = FakeHerdr::start(
        &dir,
        vec![Pane {
            pane_id: "w1:p1",
            workspace_id: "w1",
            shell_pid: Some(100),
        }],
        Box::new(|_| {}),
    );
    let out = run(&dir, &herdr.sock, &root, 1, 10.0);
    assert!(out.status.success());
    assert_eq!(herdr.pass(1)["w1"]["ttl_ms"], 120_000);
}

#[test]
fn a_rejected_report_is_logged_and_the_rest_still_land() {
    let dir = scratch("e2e-reject");
    let root = dir.join("proc");
    write_procs(
        &root,
        &[
            proc_(1, "init", 0, 0, 4),
            proc_(100, "zsh", 1, 0, 4),
            proc_(200, "zsh", 1, 0, 4),
        ],
    );
    let herdr = FakeHerdr::start_rejecting(
        &dir,
        vec![
            Pane {
                pane_id: "a:p1",
                workspace_id: "a",
                shell_pid: Some(100),
            },
            Pane {
                pane_id: "b:p1",
                workspace_id: "b",
                shell_pid: Some(200),
            },
        ],
        Box::new(|_| {}),
        Some("a"),
    );
    let out = run(&dir, &herdr.sock, &root, 1, 0.0);
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    assert!(herdr.pass(1).contains_key("b"));
    let line = log
        .lines()
        .find(|l| l.contains("push a failed"))
        .unwrap_or_else(|| panic!("{log}"));
    assert!(line.contains("source_limit"), "{line}");
    assert!(log.contains("heartbeat: 1/2 spaces"), "{log}");
}
