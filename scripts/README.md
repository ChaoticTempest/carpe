# carpe benchmarks

`bench.py` is an end-to-end measurement harness for carpe. It is intentionally
dependency-free (Python 3 standard library + `git`/`cargo` on `PATH`).

## What it measures

| Scenario | Cases | Primary signals |
| --- | --- | --- |
| `startup` | `carpe --version`, `cargo metadata`, `carpe metadata` | wrapper/process overhead |
| `builds` | cold/warm `cargo check` in two git worktrees, carpe vs direct cargo, plus switch-back runs | wall time, crates recompiled |
| `scan` | `status`, `info`, `prune --auto --dry-run` on small and large synthetic caches | wall time at different cache scales |
| `correctness` (opt-in) | invalid source in worktree B after A populated a slot | pass/fail for stale artifact reuse |

Every case reports median, p95, min, max, and the median number of
`Checking ...` / `Compiling ...` lines. That last number is the important one
for affinity questions: a warm run that recompiles crates is a cache-reuse
failure even if wall time looks acceptable on a tiny fixture.

## Usage

```sh
# Build the release binary and run everything with defaults
python3 scripts/bench.py --build

# Focused runs
python3 scripts/bench.py --scenario startup --iterations 10
python3 scripts/bench.py --scenario builds --iterations 3
python3 scripts/bench.py --scenario scan --iterations 5 --scan-files 20000

# Safety probe (see below)
python3 scripts/bench.py --scenario correctness

# Machine-readable output for tracking over time
python3 scripts/bench.py --json bench-results.json
```

Useful flags:

- `--iterations N` — measured repetitions per case (default 5).
- `--scan-files N` — files per large-cache slot (default 5000).
- `--carpe PATH` — benchmark a specific binary instead of `target/release/carpe`.
- `--keep` — keep fixtures and print their path for inspection.
- `--json PATH` — write a timestamped JSON report.

## Isolation

carpe runs with `HOME` pointed at a temporary directory, so its cache and
markers never touch your real `~/.cache/carpe` (or macOS `~/Library/Caches/carpe`).
`RUSTUP_HOME` / `CARGO_HOME` are preserved so toolchains keep working.
`CARGO_TARGET_DIR` and `CARGO_BUILD_TARGET_DIR` are removed from the child
environment so carpe must choose the slot itself. `CARGO_TERM_COLOR=never` keeps
output parseable.

The build fixture is a two-crate dependency-free workspace committed to a git
repository with one linked worktree. It is deliberately tiny: it makes the
harness fast and deterministic, but it is **not** representative of a real
project's dependency graph. Treat the numbers as a regression signal, not as a
claim about your repository.

## Known correctness probe

`--scenario correctness` writes invalid source into worktree B *before* worktree A
builds, then runs `carpe check` in B. A correct tool must fail. On current code
it exits 0: carpe reuses A's slot and Cargo's mtime-based fingerprinting treats
B's older files as fresh, so A's artifacts are reused for different source.

This is opt-in (not part of `all`) so timing runs stay green, but it is a real
correctness hazard, not a benchmark artifact. It applies whenever a slot is
shared across worktrees whose source differs and whose files predate the cached
build — including masking compile errors. The `carpe-diverged-b` timing case is
the same mechanism without the deliberate error: a 0 recompiled-crate count
there means artifacts from another commit were reused, not that the build was
correct.

Do not treat cross-worktree zero-recompile results as wins until stale-reuse is
fixed.

## Interpreting results

- Compare medians and p95, never single runs.
- For `builds`, a warm/switch case reporting more than 0 recompiled crates means
  carpe reused the wrong slot (or none).
- Direct-cargo cold cases show the per-worktree rebuild cost that carpe is meant
  to avoid; carpe cold cases show the cost of populating a new slot.
- `scan` scales with total cached files. Use `--scan-files` to reproduce large
  caches; a difference between small and large cases is the signal to watch if
  `info` or `prune --auto` feels slow.

## What this suite does not answer

- Whether affinity scoring beats a simpler "preferred slot first" policy. That
  needs a representative repository with real dependencies, multiple profiles,
  and controlled commits. A future experiment should run the same switching
  scenarios with both policies and compare rebuild counts, wall time, and disk
  usage.
- Tail latency under concurrent builds. The harness runs cases serially; add a
  concurrent variant only if that scenario matters to you.
- Exact production cache sizes. Synthetic 1 KB files approximate file-count
  scaling, not Cargo's real artifact sizes.
