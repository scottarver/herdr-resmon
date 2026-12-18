//! Sums processes into workspaces by walking parent pids up to a pane's shell.

use std::collections::HashMap;

use crate::procfs::Proc;

/// Longest parent chain followed. Also ends a walk that a pid-reuse race turned into a loop.
pub const MAX_DEPTH: usize = 64;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub rss_kb: u64,
    /// CPU ticks since the previous sample.
    pub ticks: u64,
}

/// Adds each process to the workspace of its nearest ancestor (itself included)
/// listed in `shells` (pid -> workspace index). CPU counts only ticks since
/// `prev_ticks`: a new pid, or one whose counter went backwards because the pid
/// was reused, adds memory but no CPU.
pub fn attribute(
    procs: &HashMap<i32, Proc>,
    shells: &HashMap<i32, usize>,
    prev_ticks: &HashMap<i32, u64>,
    workspaces: usize,
) -> Vec<Usage> {
    let mut usage = vec![Usage::default(); workspaces];
    let mut owner: HashMap<i32, Option<usize>> = HashMap::with_capacity(procs.len());
    let mut path = Vec::with_capacity(MAX_DEPTH);
    for (&pid, p) in procs {
        path.clear();
        let mut cur = pid;
        while cur > 0
            && !owner.contains_key(&cur)
            && !shells.contains_key(&cur)
            && path.len() < MAX_DEPTH
        {
            path.push(cur);
            cur = procs.get(&cur).map_or(0, |p| p.ppid);
        }
        let found = shells
            .get(&cur)
            .copied()
            .or_else(|| owner.get(&cur).copied().flatten());
        for &q in &path {
            owner.insert(q, found);
        }
        let Some(u) = found.and_then(|ws| usage.get_mut(ws)) else {
            continue;
        };
        u.rss_kb += p.rss_kb;
        if let Some(&prev) = prev_ticks.get(&pid)
            && p.ticks >= prev
        {
            u.ticks += p.ticks - prev;
        }
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn p(ppid: i32, ticks: u64, rss_kb: u64) -> Proc {
        Proc {
            ppid,
            ticks,
            rss_kb,
        }
    }

    fn procs(list: &[(i32, Proc)]) -> HashMap<i32, Proc> {
        list.iter().copied().collect()
    }

    #[test]
    fn descendants_count_and_strangers_do_not() {
        let ps = procs(&[
            (1, p(0, 0, 1000)), // init
            (10, p(1, 0, 50)),  // the multiplexer: parent of the shells, not counted
            (100, p(10, 5, 1)), // shell of workspace 0
            (101, p(100, 9, 2)),
            (102, p(101, 9, 4)), // grandchild
            (200, p(10, 0, 8)),  // shell of workspace 1
            (300, p(1, 9, 16)),  // unrelated
        ]);
        let shells = HashMap::from([(100, 0), (200, 1)]);
        let prev = HashMap::from([(100, 5), (101, 4), (102, 9), (300, 0)]);
        let u = attribute(&ps, &shells, &prev, 2);
        assert_eq!(
            u[0],
            Usage {
                rss_kb: 7,
                ticks: 5
            }
        );
        assert_eq!(
            u[1],
            Usage {
                rss_kb: 8,
                ticks: 0
            }
        );
    }

    #[test]
    fn nearest_shell_wins() {
        // A pane's shell running inside another pane's tree belongs to its own pane.
        let ps = procs(&[
            (100, p(1, 0, 1)),
            (150, p(100, 0, 2)),
            (200, p(150, 0, 4)),
            (201, p(200, 0, 8)),
        ]);
        let shells = HashMap::from([(100, 0), (200, 1)]);
        let u = attribute(&ps, &shells, &HashMap::new(), 2);
        assert_eq!((u[0].rss_kb, u[1].rss_kb), (3, 12));
    }

    #[test]
    fn reused_pid_and_new_pid_add_no_cpu() {
        let ps = procs(&[
            (100, p(1, 10, 1)),
            (101, p(100, 3, 1)),
            (102, p(100, 50, 1)),
        ]);
        let shells = HashMap::from([(100, 0)]);
        // 101's counter fell from 900 to 3: a different process now has that pid. 102 is new.
        let prev = HashMap::from([(100, 4), (101, 900)]);
        assert_eq!(
            attribute(&ps, &shells, &prev, 1)[0],
            Usage {
                rss_kb: 3,
                ticks: 6
            }
        );
    }

    #[test]
    fn parent_loop_terminates() {
        // Two pids naming each other as parent, as a reuse race can briefly show.
        let ps = procs(&[(5, p(6, 0, 1)), (6, p(5, 0, 1)), (100, p(1, 0, 2))]);
        let shells = HashMap::from([(100, 0)]);
        assert_eq!(attribute(&ps, &shells, &HashMap::new(), 1)[0].rss_kb, 2);
    }

    #[test]
    fn shell_index_out_of_range_is_ignored() {
        let ps = procs(&[(100, p(1, 0, 2))]);
        let shells = HashMap::from([(100, 3)]);
        assert_eq!(
            attribute(&ps, &shells, &HashMap::new(), 1),
            vec![Usage::default()]
        );
    }

    /// Reference: walk each process up on its own, no memo.
    fn naive(procs: &HashMap<i32, Proc>, shells: &HashMap<i32, usize>, n: usize) -> Vec<u64> {
        let mut out = vec![0; n];
        for (&pid, pr) in procs {
            let mut cur = pid;
            for _ in 0..=MAX_DEPTH {
                if let Some(&ws) = shells.get(&cur) {
                    out[ws] += pr.rss_kb;
                    break;
                }
                match procs.get(&cur) {
                    Some(q) if q.ppid > 0 => cur = q.ppid,
                    _ => break,
                }
            }
        }
        out
    }

    proptest! {
        // A random forest: each pid's parent is a lower pid or 0, so chains stay acyclic
        // and shallow enough that the depth cap never decides the answer.
        #[test]
        fn matches_a_naive_walk(
            parents in proptest::collection::vec(0usize..8, 1..300),
            rss in proptest::collection::vec(0u64..1_000_000, 300),
            shell_picks in proptest::collection::vec((0usize..300, 0usize..5), 0..12),
        ) {
            let mut ps = HashMap::new();
            for (i, back) in parents.iter().enumerate() {
                let pid = i as i32 + 1;
                let ppid = if *back == 0 || *back > i { 0 } else { pid - *back as i32 };
                ps.insert(pid, Proc { ppid, ticks: 0, rss_kb: rss[i] });
            }
            let shells: HashMap<i32, usize> = shell_picks
                .iter()
                .filter(|(i, _)| *i < parents.len())
                .map(|&(i, ws)| (i as i32 + 1, ws))
                .collect();
            let got: Vec<u64> = attribute(&ps, &shells, &HashMap::new(), 5).iter().map(|u| u.rss_kb).collect();
            prop_assert_eq!(got, naive(&ps, &shells, 5));
        }
    }
}
