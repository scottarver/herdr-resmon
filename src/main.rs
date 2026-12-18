use std::fs::File;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use herdr_resmon::herdr::{CallErr, Client, default_socket_path};
use herdr_resmon::log;
use herdr_resmon::sampler::{Config, Sampler};

/// Passes in a row with nothing listening before the sampler exits.
const DOWN_PASSES_TO_EXIT: u32 = 12;

fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn main() {
    let sock = default_socket_path();
    // Set by tests and the benchmark: stop after N passes and drop the sleep floor.
    let passes: Option<u64> = std::env::var("HERDR_RESMON_PASSES")
        .ok()
        .and_then(|v| v.parse().ok());
    let floor = if passes.is_some() { 0.0 } else { 0.5 };
    let interval = env_f64("HERDR_RESMON_INTERVAL", 5.0).max(floor);
    // Outlives a few slow or failed passes on a loaded machine, and still clears
    // a dead sampler's numbers within a minute.
    let ttl_ms = ((interval * 12.0).max(60.0) * 1000.0) as u64;

    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let lock_path = Path::new(&runtime).join("herdr-resmon.lock");
    let lock = match File::create(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            log!("cannot open lock {}: {e}", lock_path.display());
            std::process::exit(1);
        }
    };
    if lock.try_lock().is_err() {
        log!("already running, exiting");
        return;
    }

    // SAFETY: sysconf only reads system constants.
    let (clk_tck, page_size) = unsafe {
        (
            libc::sysconf(libc::_SC_CLK_TCK),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    let cfg = Config {
        proc_root: std::env::var_os("HERDR_RESMON_PROC")
            .map_or_else(|| "/proc".into(), PathBuf::from),
        ttl_ms,
        mem_full_gb: env_f64("HERDR_RESMON_MEM_FULL_GB", 4.0),
        clk_tck: if clk_tck > 0 { clk_tck as f64 } else { 100.0 },
        page_kb: (page_size.max(1024) / 1024) as u64,
    };
    let seq_start = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_millis() as u64);
    log!(
        "starting (interval {interval}s, ttl {ttl_ms}ms, socket {})",
        sock.display()
    );
    let mut sampler = Sampler::new(Client::new(sock), cfg, seq_start);

    let interval = Duration::from_secs_f64(interval);
    let mut done: u64 = 0;
    let mut down: u32 = 0;
    loop {
        let start = Instant::now();
        match sampler.sample() {
            Ok((pushed, total)) => {
                down = 0;
                if done.is_multiple_of(12) {
                    log!(
                        "heartbeat: {pushed}/{total} spaces, pass {:.3}s",
                        start.elapsed().as_secs_f64()
                    );
                }
            }
            Err(CallErr::Down(e)) => {
                down += 1;
                if down >= DOWN_PASSES_TO_EXIT {
                    log!("herdr not listening for {down} passes ({e}), exiting");
                    return;
                }
            }
            Err(e) => log!("sample failed: {e}"),
        }
        done += 1;
        if passes.is_some_and(|n| done >= n) {
            return;
        }
        sleep(
            interval
                .saturating_sub(start.elapsed())
                .max(Duration::from_secs_f64(floor)),
        );
    }
}
