//! Reads the parent, CPU ticks and resident memory of every process.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proc {
    pub ppid: i32,
    /// utime + stime, in clock ticks.
    pub ticks: u64,
    pub rss_kb: u64,
}

/// Every readable process under `root` (normally `/proc`). Processes that exit
/// mid-scan, and records that fail to parse, are skipped.
pub fn read_procs(root: &Path, page_kb: u64) -> HashMap<i32, Proc> {
    let mut procs = HashMap::with_capacity(1024);
    let Ok(dir) = fs::read_dir(root) else {
        return procs;
    };
    let Ok(root) = File::open(root) else {
        return procs;
    };
    let mut buf = Vec::new();
    for entry in dir.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let Some(f) = open_stat(&root, pid) else {
            continue;
        };
        let Ok(stat) = read_stat(f, &mut buf) else {
            continue;
        };
        if let Some(p) = parse_stat(stat, page_kb) {
            procs.insert(pid, p);
        }
    }
    procs
}

/// Parses one `/proc/<pid>/stat` record.
pub fn parse_stat(buf: &[u8], page_kb: u64) -> Option<Proc> {
    let rest = after_comm(buf)?;
    // After comm (field 2): state (3), ppid (4), ..., utime (14), stime (15), ..., rss (24).
    let mut fields = rest.split_ascii_whitespace();
    let ppid = fields.nth(1)?.parse().ok()?;
    let utime: u64 = fields.nth(9)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    let rss_pages: u64 = fields.nth(8)?.parse().ok()?;
    Some(Proc {
        ppid,
        ticks: utime.checked_add(stime)?,
        rss_kb: rss_pages.checked_mul(page_kb)?,
    })
}

/// The record after the last `)`: comm can hold spaces, parentheses,
/// newlines and bytes that are not UTF-8.
fn after_comm(buf: &[u8]) -> Option<&str> {
    if let Ok(stat) = std::str::from_utf8(buf) {
        return Some(stat.rsplit_once(')')?.1);
    }
    let close = buf.iter().rposition(|&b| b == b')')?;
    std::str::from_utf8(&buf[close + 1..]).ok()
}

fn read_stat(mut file: File, buf: &mut Vec<u8>) -> std::io::Result<&[u8]> {
    buf.resize(1024, 0);
    let n = match file.read(buf) {
        Err(e) if e.kind() == ErrorKind::Interrupted => 0,
        result => result?,
    };
    // A newline inside comm is legal, so only the end of the read says it is complete.
    if n < buf.len() && buf[..n].ends_with(b"\n") {
        return Ok(&buf[..n]);
    }
    buf.truncate(n);
    file.read_to_end(buf)?;
    Ok(buf)
}

fn open_stat(root: &File, pid: i32) -> Option<File> {
    let path = format!("{pid}/stat\0");
    loop {
        // SAFETY: openat saves resolving the root path once per pid. The directory fd
        // and the NUL-terminated path outlive the call, and File takes ownership of the fd.
        unsafe {
            let fd = libc::openat(
                root.as_raw_fd(),
                path.as_ptr().cast(),
                libc::O_RDONLY | libc::O_CLOEXEC,
            );
            if fd >= 0 {
                return Some(File::from_raw_fd(fd));
            }
        }
        if std::io::Error::last_os_error().kind() != ErrorKind::Interrupted {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn record(pid: i32, comm: &[u8], ppid: i32, utime: u64, stime: u64, rss: u64) -> Vec<u8> {
        let mut v = format!("{pid} (").into_bytes();
        v.extend_from_slice(comm);
        v.extend_from_slice(
            format!(
                ") S {ppid} {pid} {pid} 0 -1 4194560 120 0 0 0 {utime} {stime} 0 0 20 0 1 0 4242 9000000 {rss} 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n"
            )
            .as_bytes(),
        );
        v
    }

    #[test]
    fn reads_the_four_fields() {
        let p = parse_stat(&record(7, b"bash", 1, 30, 12, 250), 4).unwrap();
        assert_eq!(
            p,
            Proc {
                ppid: 1,
                ticks: 42,
                rss_kb: 1000
            }
        );
    }

    #[test]
    fn comm_with_parens_spaces_and_newline() {
        let p = parse_stat(&record(7, b"a) b (c)\n) S 99 ", 5, 1, 2, 3), 4).unwrap();
        assert_eq!(
            p,
            Proc {
                ppid: 5,
                ticks: 3,
                rss_kb: 12
            }
        );
    }

    #[test]
    fn comm_that_is_not_utf8() {
        let p = parse_stat(&record(7, b"\xff\xfe)", 5, 1, 2, 3), 4).unwrap();
        assert_eq!(p.ppid, 5);
    }

    #[test]
    fn truncated_record_is_rejected() {
        let full = record(7, b"bash", 1, 30, 12, 250);
        // Cut inside the rss field's predecessor so rss is missing.
        let cut = &full[..full.windows(7).position(|w| w == b"9000000").unwrap()];
        assert_eq!(parse_stat(cut, 4), None);
        assert_eq!(parse_stat(b"7 (bash", 4), None);
        assert_eq!(parse_stat(b"", 4), None);
    }

    #[test]
    fn non_numeric_field_is_rejected() {
        let bad = String::from_utf8(record(7, b"bash", 1, 30, 12, 250))
            .unwrap()
            .replace(" 30 12 ", " 30 x ");
        assert_eq!(parse_stat(bad.as_bytes(), 4), None);
    }

    #[test]
    fn record_longer_than_the_read_buffer() {
        let root = std::env::temp_dir().join(format!("resmon-long-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("7")).unwrap();
        fs::write(
            root.join("7/stat"),
            record(7, "x".repeat(3000).as_bytes(), 3, 4, 5, 6),
        )
        .unwrap();
        let procs = read_procs(&root, 4);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            procs.get(&7),
            Some(&Proc {
                ppid: 3,
                ticks: 9,
                rss_kb: 24
            })
        );
    }

    proptest! {
        // comm drawn mostly from the bytes that break naive parsers.
        #[test]
        fn any_comm_parses(
            comm in proptest::collection::vec(prop_oneof![
                Just(b')'), Just(b'('), Just(b' '), Just(b'\n'), Just(0xffu8), any::<u8>()
            ], 0..32),
            ppid in 0i32..i32::MAX,
            utime in 0u64..u64::MAX / 2,
            stime in 0u64..u64::MAX / 2,
            rss in 0u64..u32::MAX as u64,
        ) {
            let p = parse_stat(&record(1, &comm, ppid, utime, stime, rss), 4).unwrap();
            prop_assert_eq!(p, Proc { ppid, ticks: utime + stime, rss_kb: rss * 4 });
        }
    }
}
