//! CPU per pass on a synthetic 2,000-process tree. Run with
//! `cargo test --release --test bench -- --ignored --nocapture`.
//! Set HERDR_RESMON_BIN to time another build of the binary.

mod common;

use std::fs;
use std::os::unix::fs::symlink;

use common::*;

const WORKSPACES: i32 = 20;
const PER_WORKSPACE: i32 = 50;
const STRANGERS: i32 = 1000;
const PASSES: u64 = 300;
const RUNS: usize = 5;

fn tree(tick: u64) -> Vec<FakeProc> {
    let pk = page_kb();
    let mut ps = vec![proc_(1, "init", 0, tick, 16 * pk)];
    for w in 0..WORKSPACES {
        let shell = 1000 + w * 100;
        ps.push(proc_(shell, "zsh", 1, tick, 64 * pk));
        // Chains up to six deep: each process's parent is one of the few before it.
        for i in 1..PER_WORKSPACE {
            let parent = if i % 6 == 0 { shell } else { shell + i - 1 };
            ps.push(proc_(
                shell + i,
                "worker (x)",
                parent,
                tick * i as u64,
                (i as u64 % 7 + 1) * 256 * pk,
            ));
        }
    }
    for s in 0..STRANGERS {
        ps.push(proc_(100_000 + s, "daemon", 1, tick, 32 * pk));
    }
    ps
}

fn cpu_seconds_of_children() -> f64 {
    // SAFETY: getrusage fills the struct we pass.
    let ru = unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_CHILDREN, &mut ru);
        ru
    };
    let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

#[test]
#[ignore]
fn cpu_per_pass() {
    let dir = scratch("bench");
    write_procs(&dir.join("a"), &tree(10));
    write_procs(&dir.join("b"), &tree(20));
    let link = dir.join("proc");
    symlink("a", &link).unwrap();
    let flip = {
        let dir = dir.clone();
        move |n: u32| {
            let tmp = dir.join("proc.tmp");
            let _ = fs::remove_file(&tmp);
            symlink(if n.is_multiple_of(2) { "b" } else { "a" }, &tmp).unwrap();
            fs::rename(&tmp, dir.join("proc")).unwrap();
        }
    };
    let panes = (0..WORKSPACES)
        .map(|w| Pane {
            pane_id: Box::leak(format!("w{w}:p1").into_boxed_str()),
            workspace_id: Box::leak(format!("w{w}").into_boxed_str()),
            shell_pid: Some(1000 + w * 100),
        })
        .collect();
    let herdr = FakeHerdr::start(&dir, panes, Box::new(flip));
    let mut best = f64::MAX;
    for _ in 0..RUNS {
        let before = cpu_seconds_of_children();
        let out = run(&dir, &herdr.sock, &link, PASSES, 0.0);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        best = best.min(cpu_seconds_of_children() - before);
    }
    println!(
        "cpu_per_pass_us={:.1} ({} processes, {WORKSPACES} workspaces, best of {RUNS} x {PASSES} passes)",
        best / PASSES as f64 * 1e6,
        tree(0).len()
    );
}
