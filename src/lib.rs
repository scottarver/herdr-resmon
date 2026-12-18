//! Samples per-workspace CPU and memory and reports it to herdr as sidebar tokens.

pub mod attribute;
pub mod herdr;
pub mod procfs;
pub mod render;
pub mod sampler;

/// Writes one timestamped line to stderr, which herdr keeps in the plugin log.
pub fn log_line(msg: std::fmt::Arguments<'_>) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let t = secs as libc::time_t;
    // SAFETY: localtime_r writes only into the tm we own.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    eprintln!(
        "{:02}:{:02}:{:02} resmon: {msg}",
        tm.tm_hour, tm.tm_min, tm.tm_sec
    );
}

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { $crate::log_line(format_args!($($a)*)) };
}
