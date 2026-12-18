# herdr-resmon

[![CI](https://github.com/scottarver/herdr-resmon/actions/workflows/ci.yml/badge.svg)](https://github.com/scottarver/herdr-resmon/actions/workflows/ci.yml)

A [herdr](https://herdr.dev) plugin that shows how much memory and CPU each workspace is using, right in the sidebar.

```
api
█▉░░░  1.5G 12.0%
web
▋░░░░  512M  0.4%
notes
▏░░░░    4M  0.0%
```

herdr runs a shell per pane, and a workspace can hold many panes. Each one might be running a coding agent, a dev server, a test watcher and a language server. herdr-resmon adds up every process under each workspace's shells every 5 seconds, so you can see which workspace is eating the machine. Read down the bars and the biggest one stands out.

## Install

You need herdr 0.9.3 or later and a Rust toolchain (1.89 or later) on your `PATH`. Linux only, because it reads `/proc`.

```sh
herdr plugin install scottarver/herdr-resmon
```

herdr builds the plugin with `cargo build --release`. From then on the sampler starts with the herdr server. To start it in the server that is already running:

```sh
herdr plugin action invoke resmon.start
```

Then show the token in the sidebar by adding a row to `~/.config/herdr/config.toml`:

```toml
[ui.sidebar.spaces]
rows = [["state_icon", "workspace"], ["$res"]]
```

### Tokens

| Token | Example | What it shows |
|---|---|---|
| `$res` | `█▉░░░  1.5G 12.0%` | Memory bar, memory and CPU, padded so rows line up |
| `$mem` | `1.5G` | Resident memory of every process in the workspace |
| `$cpu` | `12.0%` | CPU since the last pass. 100% is one full core |

### Settings

The sampler reads these from its environment:

| Variable | Default | Meaning |
|---|---|---|
| `HERDR_RESMON_INTERVAL` | `5` | Seconds between passes (minimum 0.5) |
| `HERDR_RESMON_MEM_FULL_GB` | `4` | Memory that fills the five-cell bar |

## How it works

Each pass:

1. Asks herdr for every pane and its workspace (`pane.list`).
2. Asks for each pane's shell pid (`pane.process_info`) the first time it sees the pane. It keeps the answer while that pid exists.
3. Reads `/proc/<pid>/stat` for every process: parent pid, CPU ticks and resident pages.
4. Walks each process's parents up to the nearest pane shell and adds the process to that shell's workspace. Walks are memoised, so each pid is visited once.
5. Sends each workspace's tokens (`workspace.report_metadata`) with a 60-second TTL.

It talks to herdr's API socket directly. A request is one JSON line, and herdr answers with one line and closes the connection:

```json
{"id":"resmon:pane.list","method":"pane.list","params":{}}
{"id":"resmon:workspace.report_metadata","method":"workspace.report_metadata","params":{"workspace_id":"w1","source":"resmon","tokens":{"res":"█▉░░░  1.5G 12.0%","mem":"1.5G","cpu":"12.0%"},"seq":1797563151005,"ttl_ms":60000}}
```

### Decisions worth knowing about

- **The TTL is much longer than the interval.** herdr drops a token when its TTL runs out. If a pass runs late on a loaded machine, a short TTL blanks every workspace at once, and the sidebar flickers in waves. With 60 s, the sampler would have to miss eleven passes in a row before anything disappears. And if the sampler dies, its numbers still clear within a minute.
- **A workspace is always reported, even when nothing could be measured.** It shows `0M` rather than vanishing. If herdr can't answer for a pane on one pass, the last known shell pid is used.
- **CPU is a rate, not a lifetime average.** Each pass counts only the ticks added since the last one. A new pid adds memory but no CPU. So does a pid whose counter went backwards, which means the pid was reused.
- **Reports go out four at a time.** herdr orders `seq` per workspace and source, so reports to different workspaces can overlap without being dropped as stale.
- **It exits when herdr does.** After twelve passes in a row with nothing listening on the socket, the sampler exits. A lock file in `$XDG_RUNTIME_DIR` keeps a second copy from starting.

## History and performance

The first version was a shell script. Every pass forked `awk` once per process and ran the `herdr` CLI once per workspace. On a 12-core machine at load 50, with about 400 processes, a pass took around 6 seconds. With a 15-second TTL, slow passes let every token expire together, so the sidebar went blank in waves. Starved with `nice -n 19`, the sidebar was blank in 133 of 1,200 one-second checks.

The first fix read `/proc` directly, kept each pane's last known shell pid and raised the TTL to 60 seconds. It still ran the CLI. Under the same starvation (load 22–50) the sidebar was blank in 0 of 1,200 checks.

Then the sampler was rewritten in Rust to talk to the socket directly, so a pass starts no processes at all. Under the same starvation (load 6 that day) the sidebar was blank in 0 of 1,440 checks.

Then came a measured optimisation pass. Each change was kept only if the end-to-end correctness check still passed and it beat the run-to-run noise:

| Change | Why it is faster |
|---|---|
| Read each stat file with one `read` when it fits in 1 KiB | Skips the extra read that `read_to_end` makes to detect EOF |
| `openat` against one open `/proc` directory | Resolves `/proc` once per pass instead of once per process |
| Parse only the four fields needed, lazily | No vector of all 52 fields per process |
| `rsplit_once(')')` to find the end of the process name | Uses the standard library's optimised reverse search |
| Up to four reports in flight | Overlaps socket round trips instead of waiting on each one |

CPU per pass on the synthetic benchmark (2,001 processes, 20 workspaces, best of 5 runs of 300 passes; three alternating runs each):

| Build | CPU per pass |
|---|---|
| Before the optimisation pass | 18.1–19.1 ms |
| Now | 11.4–11.8 ms |

At the default 5-second interval, that's about 0.2% of one core on a busy machine. Resident memory is about 3 MB.

Run the benchmark yourself:

```sh
cargo test --release --test bench -- --ignored --nocapture
HERDR_RESMON_BIN=/path/to/other/herdr-resmon cargo test --release --test bench -- --ignored --nocapture
```

## Tests

```sh
cargo test
```

- **Unit and property tests** cover the parts that are easy to get wrong:
  - Parsing a stat record whose process name contains `)`, spaces, newlines or bytes that aren't UTF-8 (property-tested with names drawn mostly from those bytes).
  - Attributing a random process forest to workspaces, checked against a naive reference walk.
  - Bar rendering at its boundaries.
- **End-to-end tests** run the real binary against a fake `/proc` tree and a fake herdr socket. The tree changes between passes, and the tests check every token the binary sends. They cover:
  - two panes in one workspace,
  - a process name with parentheses,
  - a reused pid and a new pid,
  - a process that exits mid-scan,
  - a pane herdr cannot describe,
  - a rejected report,
  - the exit when herdr goes away,
  - the singleton lock.
- **Mutation testing** with [cargo-mutants](https://mutants.rs): of 129 mutants, 107 are caught (6 of them by timing out), 9 don't compile and 13 survive. Each survivor changes only speed or a branch that can't be triggered from a test: retrying on `EINTR`, the `O_CLOEXEC` flag bits, the bounds of the 1 KiB read fast path, the parent-walk loop guards, the in-flight queue boundary, and the fallback for a failing `sysconf`.

## Limitations

- Linux only.
- Resident memory counts shared pages once per process, so workspaces sharing large libraries look bigger than their real cost.
- A process that leaves its pane's tree, for example one daemonised or started with `setsid` and reparented to init, no longer counts toward any workspace.
- A parent chain deeper than 64 processes is not followed.

## License

MIT
