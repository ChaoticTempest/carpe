# carpe benchmarks

`bench.py` is an end-to-end measurement harness for carpe. It is intentionally
dependency-free (Python 3 standard library + `git`/`cargo` on `PATH`).

## What it measures

| Scenario | Cases | Primary signals |
| --- | --- | --- |
| `startup` | `carpe --version`, `cargo metadata`, `carpe metadata` | wrapper/process overhead |
| `builds` | cold/warm `cargo check` in two git worktrees, carpe vs direct cargo, plus alternating switch-back runs | wall time, crates recompiled, selected slot |
| `scan` | `status`, `info`, `prune --auto --dry-run` on small and large synthetic caches | wall time at different cache scales |
| `correctness` (opt-in) | invalid source in worktree B after A populated a slot | pass/fail for stale artifact reuse |

Every case reports median, min, max, the raw samples (in JSON), and the median
number of `Checking ...` / `Compiling ...` lines. That last number is the
important one for affinity questions: a warm run that recompiles crates is a
cache-reuse failure even if wall time looks acceptable on a tiny fixture.

`p95_ms` uses the nearest-rank method and is only reported when there are at
least 20 measured iterations. With fewer samples it prints `n/a` and the JSON
value is `null`; use the raw `samples_ms` array instead of inventing a tail
estimate from five runs.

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

carpe runs with every platform cache location forced under the fixture:

- `HOME` → `<fixture>/home` (macOS `~/Library/Caches`).
- `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` → fixture subdirectories
  (Linux).
- `LOCALAPPDATA`, `APPDATA`, `USERPROFILE` → fixture subdirectories (Windows).

Before any recursive deletion, the harness resolves the cache root reported by
`carpe info` and aborts unless it is inside the fixture directory. Destructive
helpers (`clear_under`) enforce the same check.

`RUSTUP_HOME` and `CARGO_HOME` are preserved so toolchains and registry caches
keep working. This means Cargo may write lock/cache metadata to your real
`CARGO_HOME`; fixtures have no external dependencies, so this is minimal, but
it is a deliberate side effect of keeping realistic toolchain behavior. If you
need complete isolation, point `CARGO_HOME` at a temporary directory and accept
the extra `rustup which cargo` resolution path.

`CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR`, `CARGO_BUILD_FINGERPRINT`, and
`CARPE_*` overrides are removed from the child environment so carpe must choose
the slot itself. `CARGO_TERM_COLOR=never` keeps output parseable.

The build fixture is a two-crate dependency-free workspace committed to a git
repository with one linked worktree. It is deliberately tiny: it makes the
harness fast and deterministic, but it is **not** representative of a real
project's dependency graph. Treat the numbers as a regression signal, not as a
claim about your repository.

The switch-back cases alternate worktree A then B on every measured iteration.
Setup gives each worktree a distinct preferred slot while holding A's lock,
then each run asserts that it selected that expected slot. The contention case
does the same protocol-aware lock detection and asserts that B selected the
newly allocated slot, rather than assuming a particular lock-file layout.

## Known correctness probe

`--scenario correctness` writes invalid source into worktree B *before* worktree A
builds, then runs `carpe check` in B. A correct tool must fail. On current code
it exits 0: carpe reuses A's slot and Cargo's mtime-based fingerprinting treats
B's older files as fresh, so A's artifacts are reused for different source.

The probe passes only when B exits nonzero **and** the output contains the
expected `could not compile \`beta\`` diagnostic. Any other failure is reported
as an error, not a pass. When the probe fails or errors, the script exits
nonzero.

This is opt-in (not part of `all`) so timing runs stay green, but it is a real
correctness hazard, not a benchmark artifact. It applies whenever a slot is
shared across worktrees whose source differs and whose files predate the cached
build — including masking compile errors. The `carpe-diverged-b` timing case is
the same mechanism without the deliberate error: a 0 recompiled-crate count
there means artifacts from another commit were reused, not that the build was
correct.

Do not treat cross-worktree zero-recompile results as wins until stale-reuse is
fixed. Tracking issue:
[#12](https://github.com/ChaoticTempest/carpe/issues/12).

## Interpreting results

- Compare medians and raw samples, never single runs. Report p95 only with at
  least 20 iterations (nearest-rank); otherwise it is `n/a`.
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
