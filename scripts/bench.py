#!/usr/bin/env python3
"""End-to-end benchmark suite for carpe.

Scenarios
---------
startup : carpe process startup and wrapper overhead on a non-building cargo
          command (carpe metadata) versus direct cargo.
builds  : cold/warm `cargo check` runs across two git worktrees, comparing
          carpe (shared slot pool) with direct cargo (per-worktree target dirs),
          and counting crates recompiled on each run.
scan    : `status`, `info`, and `prune --auto --dry-run` against small and
          large synthetic caches.

All fixtures live in a temporary directory. carpe runs with HOME pointed at the
fixture (so its cache is isolated), while RUSTUP_HOME/CARGO_HOME are preserved
so the normal toolchain still works. Nothing in the real carpe cache is touched.

Usage
-----
    python3 scripts/bench.py --build
    python3 scripts/bench.py --scenario startup --iterations 10
    python3 scripts/bench.py --scenario builds --iterations 3
    python3 scripts/bench.py --scenario scan --iterations 5 --json results.json

The synthetic build fixture is intentionally tiny and dependency-free: it
validates the harness and exposes regressions, but it is not a representative
affinity benchmark. Use it as a starting point, not as product truth.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import math
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

try:
    import fcntl
except ImportError:  # pragma: no cover - Windows
    fcntl = None

REPO_ROOT = Path(__file__).resolve().parent.parent
ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")


class BenchError(RuntimeError):
    pass


def strip_ansi(text: str) -> str:
    return ANSI_RE.sub("", text)


def run(cmd: list[str], cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess:
    proc = subprocess.run(
        cmd,
        cwd=str(cwd),
        env=env,
        capture_output=True,
        text=True,
        errors="replace",
    )
    if proc.returncode != 0:
        output = strip_ansi((proc.stdout or "") + (proc.stderr or "")).strip()
        raise BenchError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"cwd: {cwd}\n{output[-2000:]}"
        )
    return proc


def timed(
    cmd: list[str], cwd: Path, env: dict[str, str]
) -> tuple[float, int]:
    start = time.perf_counter()
    proc = run(cmd, cwd, env)
    elapsed = time.perf_counter() - start
    lines = strip_ansi((proc.stderr or "") + "\n" + (proc.stdout or "")).splitlines()
    # `cargo check` emits "Checking ..." while a full build emits "Compiling ...".
    compiled = sum(
        1
        for line in lines
        if line.strip().startswith(("Compiling ", "Checking "))
    )
    return elapsed, compiled


def timed_with_slot(
    cmd: list[str], cwd: Path, env: dict[str, str], pool: str
) -> tuple[float, int, int]:
    start = time.perf_counter()
    proc = run(cmd, cwd, env)
    elapsed = time.perf_counter() - start
    output = strip_ansi((proc.stderr or "") + "\n" + (proc.stdout or ""))
    match = re.search(
        rf"\busing\s+(?:.*[/\\])?{re.escape(pool)}-(\d+)(?:\s|$)",
        output,
        re.MULTILINE,
    )
    if not match:
        raise BenchError(
            f"could not identify selected {pool} slot from output:\n{output}"
        )
    lines = output.splitlines()
    compiled = sum(
        1
        for line in lines
        if line.strip().startswith(("Compiling ", "Checking "))
    )
    return elapsed, compiled, int(match.group(1))


def require_slot(actual: int, expected: int, case: str) -> None:
    if actual != expected:
        raise BenchError(
            f"{case} selected slot {actual}, expected slot {expected}; "
            "the benchmark would not be measuring the intended slot reuse"
        )


def next_slot_index(cache_root: Path, pool: str) -> int:
    indices = []
    prefix = f"{pool}-"
    for entry in cache_root.iterdir():
        name = entry.name
        if name.startswith(prefix):
            try:
                indices.append(int(name[len(prefix) :]))
            except ValueError:
                continue
    return max(indices, default=-1) + 1


def summarize(name: str, samples: list[float], compiled: list[int], iterations: int) -> dict:
    ordered = sorted(samples)
    # Nearest-rank percentile. A p95 is only meaningful with enough samples;
    # below 20 we report None rather than a disguised max.
    p95 = None
    if len(ordered) >= 20:
        rank = max(1, math.ceil(0.95 * len(ordered)))
        p95 = round(ordered[min(len(ordered) - 1, rank - 1)] * 1000.0, 1)
    return {
        "scenario": name.split(":", 1)[0],
        "case": name.split(":", 1)[1] if ":" in name else name,
        "iterations": iterations,
        "median_ms": round(statistics.median(ordered) * 1000.0, 1),
        "p95_ms": p95,
        "min_ms": round(ordered[0] * 1000.0, 1),
        "max_ms": round(ordered[-1] * 1000.0, 1),
        "samples_ms": [round(sample * 1000.0, 1) for sample in samples],
        "median_compiled_crates": int(statistics.median(compiled)) if compiled else 0,
    }


def measure_warm(
    label: str, cmd: list[str], cwd: Path, env: dict[str, str], iterations: int
) -> dict:
    timed(cmd, cwd, env)  # warm-up, not measured
    samples: list[float] = []
    compiled: list[int] = []
    for _ in range(iterations):
        elapsed, crates = timed(cmd, cwd, env)
        samples.append(elapsed)
        compiled.append(crates)
    return summarize(label, samples, compiled, iterations)


def measure_cold(
    label: str,
    cmd: list[str],
    cwd: Path,
    env: dict[str, str],
    iterations: int,
    reset,
) -> dict:
    samples: list[float] = []
    compiled: list[int] = []
    for _ in range(iterations):
        reset()
        elapsed, crates = timed(cmd, cwd, env)
        samples.append(elapsed)
        compiled.append(crates)
    return summarize(label, samples, compiled, iterations)


def base_env(home: Path) -> dict[str, str]:
    real_home = Path(os.environ.get("HOME", str(Path.home())))
    env = os.environ.copy()
    env["HOME"] = str(home)

    # dirs::cache_dir() uses XDG_CACHE_HOME on Linux, HOME/Library/Caches on
    # macOS, and LOCALAPPDATA on Windows. Force all of them under the fixture
    # so carpe's cache root can never resolve to the user's real cache.
    xdg_cache = home / "xdg-cache"
    xdg_config = home / "xdg-config"
    xdg_data = home / "xdg-data"
    local_appdata = home / "local-appdata"
    for directory in (xdg_cache, xdg_config, xdg_data, local_appdata):
        directory.mkdir(parents=True, exist_ok=True)
    env["XDG_CACHE_HOME"] = str(xdg_cache)
    env["XDG_CONFIG_HOME"] = str(xdg_config)
    env["XDG_DATA_HOME"] = str(xdg_data)
    env["LOCALAPPDATA"] = str(local_appdata)
    env["APPDATA"] = str(local_appdata)
    env["USERPROFILE"] = str(home)

    # Keep the real toolchain/cargo locations reachable (registry/toolchain).
    # CARGO_HOME may receive Cargo lock/cache writes; fixtures have no
    # dependencies, but this is a documented side effect. RUSTUP_HOME must be
    # real or rustup cannot find installed toolchains.
    env.setdefault("RUSTUP_HOME", str(real_home / ".rustup"))
    env.setdefault("CARGO_HOME", str(real_home / ".cargo"))

    # Never inherit state that changes which target dir, toolchain, fingerprint
    # mode, or cache budget carpe uses.
    for key in (
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_BUILD_FINGERPRINT",
        "CARPE_CARGO_PATH",
        "CARPE_MAX_STORAGE_GB",
        "CARPE_CI",
    ):
        env.pop(key, None)
    env["CARGO_TERM_COLOR"] = "never"
    env["CARGO_TERM_PROGRESS_WHEN"] = "never"
    return env


def parse_field(text: str, field: str) -> str:
    match = re.search(rf"^{re.escape(field)}:\s+(.+)$", strip_ansi(text), re.MULTILINE)
    if not match:
        raise BenchError(f"could not parse {field!r} from output:\n{text[:2000]}")
    return match.group(1).strip()


def assert_within(path: Path, root: Path) -> None:
    resolved = path.resolve()
    root_resolved = root.resolve()
    if resolved != root_resolved and root_resolved not in resolved.parents:
        raise BenchError(
            f"refusing destructive operation outside the fixture: "
            f"{resolved} is not under {root_resolved}"
        )


def clear_under(path: Path, root: Path) -> None:
    """Recursively delete a path only after proving it is inside the fixture."""
    assert_within(path, root)
    shutil.rmtree(path, ignore_errors=True)


def write(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content)


def git(repo: Path, *args: str) -> None:
    run(["git", "-C", str(repo), *args], REPO_ROOT, os.environ.copy())


def make_startup_fixture(root: Path) -> Path:
    fixture = root / "startup"
    write(
        fixture / "Cargo.toml",
        "[package]\nname = \"bench-startup\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    write(fixture / "src" / "main.rs", "fn main() {}\n")
    return fixture


def make_build_fixture(root: Path) -> tuple[Path, Path]:
    repo = root / "build-repo"
    write(
        repo / "Cargo.toml",
        "[workspace]\nmembers = [\"alpha\", \"beta\"]\nresolver = \"2\"\n",
    )
    write(
        repo / "alpha" / "Cargo.toml",
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    write(repo / "alpha" / "src" / "lib.rs", "pub fn alpha() -> u32 {\n    1\n}\n")
    write(
        repo / "beta" / "Cargo.toml",
        "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n"
        "[dependencies]\nalpha = { path = \"../alpha\" }\n",
    )
    write(
        repo / "beta" / "src" / "lib.rs",
        "pub fn beta() -> u32 {\n    alpha::alpha() + 1\n}\n",
    )
    write(repo / ".gitignore", "/target\n")

    git(repo, "init", "-q")
    git(repo, "config", "user.email", "bench@example.com")
    git(repo, "config", "user.name", "Bench")
    git(repo, "config", "commit.gpgsign", "false")
    git(repo, "add", ".")
    git(repo, "commit", "-qm", "init")

    worktree = root / "build-wt"
    git(repo, "worktree", "add", "-q", str(worktree), "-b", "feature")
    return repo, worktree


def make_scan_fixture(root: Path) -> Path:
    fixture = root / "scan-fixture"
    write(
        fixture / "Cargo.toml",
        "[package]\nname = \"bench-scan\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    write(fixture / "src" / "main.rs", "fn main() {}\n")
    return fixture


def populate_cache(
    cache_root: Path,
    pool: str,
    *,
    slots: int,
    files_per_slot: int,
    extra_pools: int,
    allowed_root: Path,
) -> None:
    clear_under(cache_root, allowed_root)
    payload = b"x" * 1024

    def make_slot(path: Path) -> None:
        path.mkdir(parents=True)
        for i in range(files_per_slot):
            (path / f"artifact-{i:05d}.o").write_bytes(payload)

    for idx in range(slots):
        make_slot(cache_root / f"{pool}-{idx}")
    for p in range(extra_pools):
        for idx in range(2):
            make_slot(cache_root / f"other{p}-deadbeef-{idx}")
    state = cache_root / "state"
    state.mkdir(parents=True, exist_ok=True)
    (state / "marker").write_bytes(b"1")


def scenario_startup(
    args, carpe: Path, root: Path, env: dict[str, str]
) -> list[dict]:
    fixture = make_startup_fixture(root)
    cases = [
        ("startup:carpe-version", [str(carpe), "--version"]),
        ("startup:cargo-metadata", ["cargo", "metadata", "--no-deps", "--format-version", "1"]),
        (
            "startup:carpe-metadata",
            [str(carpe), "metadata", "--no-deps", "--format-version", "1"],
        ),
    ]
    return [
        measure_warm(label, cmd, fixture, env, args.iterations)
        for label, cmd in cases
    ]


def slot_lock_paths(cache_root: Path, pool: str, index: int) -> list[Path]:
    """Find lock files used by either the legacy or stable lock protocol."""
    slot = cache_root / f"{pool}-{index}"
    candidates = (
        slot / ".carpe-lock",
        cache_root / ".locks" / f"{pool}-{index}.lock",
    )
    paths = [path for path in candidates if path.is_file()]
    if not paths:
        raise BenchError(
            f"could not detect a lock protocol for {pool}-{index}; "
            "expected an in-slot .carpe-lock or a stable .locks/<slot>.lock"
        )
    return paths


@contextlib.contextmanager
def hold_slot_lock(cache_root: Path, pool: str, index: int, allowed_root: Path):
    """Hold whichever legacy/stable lock files the tested carpe created."""
    if fcntl is None:
        raise BenchError("contended-slot case requires Unix flock support")
    paths = slot_lock_paths(cache_root, pool, index)
    handles = []
    try:
        for path in paths:
            assert_within(path, allowed_root)
            handles.append(open(path, "a+"))
            fcntl.flock(handles[-1].fileno(), fcntl.LOCK_EX)
        yield
    finally:
        for handle in reversed(handles):
            fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
            handle.close()


def diverge_worktree(worktree: Path) -> None:
    lib = worktree / "beta" / "src" / "lib.rs"
    write(lib, lib.read_text() + "\n// diverged for benchmark\n")
    git(worktree, "add", ".")
    git(worktree, "commit", "-qm", "diverge")


def measure_contended_b(
    label: str,
    carpe_check: list[str],
    repo: Path,
    worktree: Path,
    cache_root: Path,
    pool: str,
    env: dict[str, str],
    iterations: int,
    allowed_root: Path,
) -> dict:
    samples: list[float] = []
    compiled: list[int] = []
    for _ in range(iterations):
        clear_under(cache_root, allowed_root)
        _, _, slot_a = timed_with_slot(carpe_check, repo, env, pool)
        expected_b = next_slot_index(cache_root, pool)
        # While A's actual selected slot is held, B must allocate another one.
        with hold_slot_lock(cache_root, pool, slot_a, allowed_root):
            elapsed, crates, slot_b = timed_with_slot(
                carpe_check, worktree, env, pool
            )
        require_slot(slot_b, expected_b, f"{label} contended B")
        samples.append(elapsed)
        compiled.append(crates)
    result = summarize(label, samples, compiled, iterations)
    result["contended_slot"] = slot_a
    result["selected_slot"] = slot_b
    return result


def measure_switch_back(
    carpe_check: list[str],
    repo: Path,
    worktree: Path,
    cache_root: Path,
    pool: str,
    env: dict[str, str],
    iterations: int,
    allowed_root: Path,
) -> list[dict]:
    """Warm two worktree slots, then measure strict A→B alternation."""
    clear_under(cache_root, allowed_root)
    _, _, slot_a = timed_with_slot(carpe_check, repo, env, pool)
    expected_b = next_slot_index(cache_root, pool)

    # Force B to establish its own preferred slot while A's slot is busy. The
    # protocol-aware helper supports both main's in-slot lock and PR #7's
    # stable lock, including the stable implementation's legacy-lock probe.
    with hold_slot_lock(cache_root, pool, slot_a, allowed_root):
        _, _, slot_b = timed_with_slot(carpe_check, worktree, env, pool)
    require_slot(slot_b, expected_b, "switch-back setup B")

    samples_a: list[float] = []
    compiled_a: list[int] = []
    samples_b: list[float] = []
    compiled_b: list[int] = []
    for _ in range(iterations):
        elapsed, crates, selected = timed_with_slot(carpe_check, repo, env, pool)
        require_slot(selected, slot_a, "switch-back A")
        samples_a.append(elapsed)
        compiled_a.append(crates)

        elapsed, crates, selected = timed_with_slot(carpe_check, worktree, env, pool)
        require_slot(selected, slot_b, "switch-back B")
        samples_b.append(elapsed)
        compiled_b.append(crates)

    results = [
        summarize("builds:carpe-switch-back-a", samples_a, compiled_a, iterations),
        summarize("builds:carpe-switch-back-b", samples_b, compiled_b, iterations),
    ]
    results[0]["selected_slot"] = slot_a
    results[1]["selected_slot"] = slot_b
    return results


def scenario_builds(
    args, carpe: Path, root: Path, env: dict[str, str]
) -> list[dict]:
    repo, worktree = make_build_fixture(root)
    info = run([str(carpe), "info"], repo, env)
    combined = info.stdout + info.stderr
    cache_root = Path(parse_field(combined, "Cache Root"))
    pool = parse_field(combined, "Pool Name")
    assert_within(cache_root, root)
    clear_under(cache_root, root)
    clear_under(repo / "target", root)
    clear_under(worktree / "target", root)

    carpe_check = [str(carpe), "check"]
    direct_check = ["cargo", "check"]
    results: list[dict] = []

    def reset_carpe_cache() -> None:
        clear_under(cache_root, root)

    def reset_carpe_with_a_warm() -> None:
        clear_under(cache_root, root)
        run(carpe_check, repo, env)  # slot 0 now belongs to worktree A

    def reset_direct(repo_path: Path):
        def reset() -> None:
            clear_under(repo_path / "target", root)

        return reset

    results.append(
        measure_cold(
            "builds:carpe-cold-a",
            carpe_check,
            repo,
            env,
            args.iterations,
            reset_carpe_cache,
        )
    )
    results.append(
        measure_warm("builds:carpe-warm-a", carpe_check, repo, env, args.iterations)
    )
    # Same HEAD as A: affinity should reuse slot 0 across worktrees.
    results.append(
        measure_cold(
            "builds:carpe-second-worktree-same-head",
            carpe_check,
            worktree,
            env,
            args.iterations,
            reset_carpe_with_a_warm,
        )
    )
    results.append(
        measure_warm(
            "builds:carpe-warm-b", carpe_check, worktree, env, args.iterations
        )
    )
    results.extend(
        measure_switch_back(
            carpe_check,
            repo,
            worktree,
            cache_root,
            pool,
            env,
            args.iterations,
            root,
        )
    )

    if fcntl is not None:
        results.append(
            measure_contended_b(
                "builds:carpe-contended-b",
                carpe_check,
                repo,
                worktree,
                cache_root,
                pool,
                env,
                args.iterations,
                root,
            )
        )
    else:
        print("skipping contended-slot case: flock unavailable", file=sys.stderr)

    # Diverge B: slot 0 is free but its recorded HEAD no longer matches.
    # carpe still reuses it and lets Cargo recompile the changed crate.
    diverge_worktree(worktree)
    results.append(
        measure_cold(
            "builds:carpe-diverged-b",
            carpe_check,
            worktree,
            env,
            args.iterations,
            reset_carpe_with_a_warm,
        )
    )

    results.append(
        measure_cold(
            "builds:direct-cold-a",
            direct_check,
            repo,
            env,
            args.iterations,
            reset_direct(repo),
        )
    )
    results.append(
        measure_warm("builds:direct-warm-a", direct_check, repo, env, args.iterations)
    )
    results.append(
        measure_cold(
            "builds:direct-cold-b",
            direct_check,
            worktree,
            env,
            args.iterations,
            reset_direct(worktree),
        )
    )
    results.append(
        measure_warm(
            "builds:direct-warm-b", direct_check, worktree, env, args.iterations
        )
    )
    return results


def scenario_correctness(
    args, carpe: Path, root: Path, env: dict[str, str]
) -> list[dict]:
    """Safety probe, not a timing benchmark.

    Writes invalid source into worktree B *before* building worktree A, then
    checks B. A correct tool must fail to compile B. If the run exits 0, carpe
    reused A's artifacts even though B's source is different and older than
    those artifacts (Cargo's fingerprinting is mtime-based).
    """
    repo, worktree = make_build_fixture(root)
    info = run([str(carpe), "info"], repo, env)
    cache_root = Path(parse_field(info.stdout + info.stderr, "Cache Root"))
    assert_within(cache_root, root)
    clear_under(cache_root, root)
    clear_under(repo / "target", root)
    clear_under(worktree / "target", root)

    write(worktree / "beta" / "src" / "lib.rs", "this is not rust\n")
    run([str(carpe), "check"], repo, env)  # A populates slot 0 from valid source

    start = time.perf_counter()
    proc = subprocess.run(
        [str(carpe), "check"],
        cwd=str(worktree),
        env=env,
        capture_output=True,
        text=True,
        errors="replace",
    )
    elapsed = time.perf_counter() - start
    combined = strip_ansi((proc.stdout or "") + "\n" + (proc.stderr or ""))
    # A nonzero exit is only a pass if it is the expected diagnostic for beta;
    # a toolchain/network/argument error must not masquerade as success.
    expected_diagnostic = "could not compile `beta`" in combined

    if proc.returncode == 0:
        status = "fail"
        print(
            "\nCORRECTNESS FAIL: worktree B had invalid source, but `carpe check` "
            "exited 0 by reusing A's artifacts.\n"
            "  This masks compile errors when slot sources differ and B's files "
            "are older than A's build. See scripts/README.md and "
            "https://github.com/ChaoticTempest/carpe/issues/12.",
            file=sys.stderr,
        )
    elif expected_diagnostic:
        status = "pass"
    else:
        status = "error"
        print(
            "\nCORRECTNESS ERROR: worktree B failed, but not with the expected "
            f"`beta` compile diagnostic (exit {proc.returncode}).\n"
            + combined[-800:],
            file=sys.stderr,
        )

    return [
        {
            "scenario": "correctness",
            "case": "cross-worktree-stale-reuse",
            "iterations": 1,
            "median_ms": round(elapsed * 1000.0, 1),
            "p95_ms": None,
            "min_ms": round(elapsed * 1000.0, 1),
            "max_ms": round(elapsed * 1000.0, 1),
            "samples_ms": [round(elapsed * 1000.0, 1)],
            "median_compiled_crates": 0,
            "status": status,
            "expected_diagnostic": expected_diagnostic,
        }
    ]


def scenario_scan(
    args, carpe: Path, root: Path, env: dict[str, str]
) -> list[dict]:
    fixture = make_scan_fixture(root)
    info = run([str(carpe), "info"], fixture, env)
    combined = info.stdout + info.stderr
    pool = parse_field(combined, "Pool Name")
    cache_root = Path(parse_field(combined, "Cache Root"))
    assert_within(cache_root, root)
    results: list[dict] = []

    sizes = [("small", 25, 100), ("large", 4, args.scan_files)]
    for label, slots, files_per_slot in sizes:
        populate_cache(
            cache_root,
            pool,
            slots=slots,
            files_per_slot=files_per_slot,
            extra_pools=1,
            allowed_root=root,
        )
        budget_env = env.copy()
        budget_env["CARPE_MAX_STORAGE_GB"] = "0.000001"
        cases = [
            (f"scan:status-{label}", [str(carpe), "status"]),
            (f"scan:info-{label}", [str(carpe), "info"]),
            (
                f"scan:prune-auto-dry-{label}",
                [str(carpe), "prune", "--auto", "--dry-run"],
            ),
        ]
        for case_label, cmd in cases:
            results.append(
                measure_warm(case_label, cmd, fixture, budget_env, args.iterations)
            )

    return results


def build_carpe() -> Path:
    run(
        ["cargo", "build", "--release", "--bin", "carpe"],
        REPO_ROOT,
        os.environ.copy(),
    )
    return REPO_ROOT / "target" / "release" / "carpe"


def print_table(results: list[dict]) -> None:
    headers = (
        "scenario",
        "case",
        "median ms",
        "p95 ms",
        "min ms",
        "max ms",
        "crates",
        "slot",
    )
    rows = [
        (
            r["scenario"],
            r["case"],
            f"{r['median_ms']:.1f}",
            f"{r['p95_ms']:.1f}" if r["p95_ms"] is not None else "n/a",
            f"{r['min_ms']:.1f}",
            f"{r['max_ms']:.1f}",
            str(r["median_compiled_crates"]),
            (
                f"{r['selected_slot']} (blocked {r['contended_slot']})"
                if "contended_slot" in r
                else str(r.get("selected_slot", "-"))
            ),
        )
        for r in results
    ]
    widths = [max(len(str(row[i])) for row in ([headers] + rows)) for i in range(len(headers))]
    print("  ".join(h.ljust(widths[i]) for i, h in enumerate(headers)))
    print("  ".join("-" * widths[i] for i in range(len(headers))))
    for row in rows:
        print("  ".join(str(cell).ljust(widths[i]) for i, cell in enumerate(row)))


def main() -> int:
    parser = argparse.ArgumentParser(description="carpe end-to-end benchmarks")
    parser.add_argument(
        "--scenario",
        choices=["all", "startup", "builds", "scan", "correctness"],
        default="all",
        help="which scenario to run (default: all; correctness is opt-in)",
    )
    parser.add_argument(
        "--iterations",
        type=int,
        default=5,
        help="measured iterations per case (default: 5)",
    )
    parser.add_argument(
        "--scan-files",
        type=int,
        default=5000,
        help="files per large-cache slot (default: 5000)",
    )
    parser.add_argument(
        "--carpe",
        type=Path,
        default=None,
        help="carpe binary (default: target/release/carpe)",
    )
    parser.add_argument(
        "--build",
        action="store_true",
        help="build the release binary before benchmarking",
    )
    parser.add_argument(
        "--json", type=Path, default=None, help="write results as JSON to this path"
    )
    parser.add_argument(
        "--keep",
        action="store_true",
        help="keep the temporary fixture directory (path is printed)",
    )
    args = parser.parse_args()

    if args.iterations < 1:
        parser.error("--iterations must be positive")

    carpe = args.carpe
    if args.build or carpe is None:
        carpe = build_carpe()
    carpe = carpe.resolve()
    if not carpe.is_file():
        raise BenchError(f"carpe binary not found: {carpe}")

    workdir = Path(tempfile.mkdtemp(prefix="carpe-bench-"))
    home = workdir / "home"
    home.mkdir()
    env = base_env(home)
    results: list[dict] = []

    try:
        if args.scenario in ("all", "startup"):
            results.extend(scenario_startup(args, carpe, workdir, env))
        if args.scenario in ("all", "builds"):
            results.extend(scenario_builds(args, carpe, workdir, env))
        if args.scenario in ("all", "scan"):
            results.extend(scenario_scan(args, carpe, workdir, env))
        # Opt-in safety probe: `all` deliberately excludes it so timing runs do
        # not fail on the known cross-worktree staleness bug.
        if args.scenario == "correctness":
            results.extend(scenario_correctness(args, carpe, workdir, env))
    finally:
        if args.keep:
            print(f"fixtures kept at: {workdir}", file=sys.stderr)
        else:
            shutil.rmtree(workdir, ignore_errors=True)

    try:
        revision = subprocess.check_output(
            ["git", "rev-parse", "--short", "HEAD"], cwd=str(REPO_ROOT), text=True
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        revision = "unknown"

    payload = {
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "carpe": str(carpe),
        "revision": revision,
        "iterations": args.iterations,
        "platform": platform.platform(),
        "python": platform.python_version(),
        "results": results,
    }

    print()
    print_table(results)
    for result in results:
        if "status" in result:
            print(
                f"\n{result['case']}: {result['status'].upper()} "
                f"({result['median_ms']:.1f} ms)"
            )
    failed = any(result.get("status") in ("fail", "error") for result in results)
    print()
    print(
        "Note: the build fixture is synthetic and dependency-free. It validates "
        "harness behavior, not real-world affinity wins. Use median and raw "
        "samples; p95 is nearest-rank and only reported with >=20 iterations."
    )

    if args.json:
        args.json.write_text(json.dumps(payload, indent=2) + "\n")
        print(f"JSON written to {args.json}")

    return 1 if failed else 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except BenchError as error:
        print(f"benchmark failed: {error}", file=sys.stderr)
        raise SystemExit(1)
