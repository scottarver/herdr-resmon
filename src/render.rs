//! Turns a workspace's totals into the sidebar token strings.

const EIGHTHS: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
const CELLS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tokens {
    /// "512M", "1.5G".
    pub mem: String,
    /// "12.5%"; 100% is one full core.
    pub cpu: String,
    /// A five-cell memory bar, full at `full_gb`, then mem and cpu padded so rows line up.
    pub res: String,
}

pub fn tokens(rss_kb: u64, cpu_pct: f64, full_gb: f64) -> Tokens {
    let gb = rss_kb as f64 / 1_048_576.0;
    let mem = if gb >= 1.0 {
        format!("{gb:.1}G")
    } else {
        format!("{}M", rss_kb / 1024)
    };
    let mut eighths = ((gb / full_gb).min(1.0) * (CELLS * 8) as f64 + 0.5) as usize;
    if eighths == 0 && rss_kb > 0 {
        eighths = 1;
    }
    let (full, rem) = (eighths / 8, eighths % 8);
    let mut bar = "█".repeat(full);
    bar.push_str(EIGHTHS[rem]);
    let used = full + usize::from(rem > 0);
    bar.push_str(&"░".repeat(CELLS.saturating_sub(used)));
    let cpu = format!("{cpu_pct:.1}%");
    let res = format!("{bar} {mem:>5} {cpu:>5}");
    Tokens { mem, cpu, res }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1_048_576;

    #[test]
    fn empty_workspace_shows_an_empty_track() {
        assert_eq!(tokens(0, 0.0, 4.0).res, "░░░░░    0M  0.0%");
    }

    #[test]
    fn any_memory_shows_at_least_one_eighth() {
        assert_eq!(tokens(1, 0.0, 4.0).res, "▏░░░░    0M  0.0%");
    }

    #[test]
    fn units_switch_at_one_gib() {
        assert_eq!(tokens(GIB - 1024, 0.0, 4.0).mem, "1023M");
        assert_eq!(tokens(GIB, 0.0, 4.0).mem, "1.0G");
    }

    #[test]
    fn bar_fills_in_eighths_and_caps_at_full() {
        assert_eq!(tokens(GIB * 3 / 2, 0.0, 4.0).res, "█▉░░░  1.5G  0.0%");
        assert_eq!(tokens(GIB * 2, 0.0, 4.0).res, "██▌░░  2.0G  0.0%");
        assert_eq!(tokens(GIB * 4, 0.0, 4.0).res, "█████  4.0G  0.0%");
        assert_eq!(tokens(GIB * 64, 0.0, 4.0).res, "█████ 64.0G  0.0%");
    }

    #[test]
    fn every_bar_is_five_cells() {
        for kb in (0..=GIB * 5).step_by(GIB as usize / 37) {
            let res = tokens(kb, 0.0, 4.0).res;
            assert_eq!(
                res.split(' ').next().unwrap().chars().count(),
                CELLS,
                "{res}"
            );
        }
    }

    #[test]
    fn cpu_over_one_core() {
        assert_eq!(tokens(GIB, 412.34, 4.0).res, "█▎░░░  1.0G 412.3%");
    }
}
