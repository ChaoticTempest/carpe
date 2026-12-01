//! carpe: multiplex cargo target dirs across git worktrees.
//!
//! `carpe <cargo-args...>` picks a `CARGO_TARGET_DIR` from a small pool of
//! directories under `~/.cache/carpe/`, shared by every worktree of the
//! same repo, then execs `cargo` with that env var set.

mod lockfile;
mod meta;
mod prune;
mod repo;
mod slots;
mod utils;

use std::env;
use std::fs;
use std::process::Command;

#[cfg(unix)]
type LockFd = std::os::fd::RawFd;
#[cfg(not(unix))]
type LockFd = ();

use prune::run_prune;
use repo::{detect_context, RepoIdentity};
use slots::{collect_slots, scan_slots_with_total, select_slot};
#[cfg(not(unix))]
use utils::exit_with_status;
use utils::{
    bold, cache_root, check_storage_budget, cyan, dim, extract_manifest_path, format_size,
    format_time_ago, green, has_explicit_target_dir_flag, is_non_building_subcommand,
    normalize_args, real_cargo_cmd, run_toggle_override, status_header, warning_header, yellow,
};

fn main() {
    let mut raw_args: Vec<String> = env::args().skip(1).collect();
    if raw_args.first().map(String::as_str) == Some("carpe") {
        raw_args.remove(0);
    }
    let args = normalize_args(raw_args);

    match args.first().map(String::as_str) {
        None | Some("-h") | Some("--help") => {
            print_usage();
            std::process::exit(if args.is_empty() { 2 } else { 0 });
        }
        Some("-V") | Some("--version") => {
            println!("carpe 0.1.0");
        }
        Some("status") => {
            run_status();
        }
        Some("info") => {
            run_info();
        }
        Some("toggle-override") | Some("override") => {
            if let Err(e) = run_toggle_override() {
                eprintln!("carpe: failed to toggle cargo override: {e}");
                std::process::exit(1);
            }
        }
        Some("prune") => {
            run_prune(&args[1..]);
        }
        _ => {
            run_cargo(&args);
        }
    }
}

fn print_usage() {
    eprintln!("carpe: multiplex cargo target dirs across git worktrees");
    eprintln!();
    eprintln!("usage:");
    eprintln!("  carpe <cargo-args...>      run cargo with a coordinated CARGO_TARGET_DIR");
    eprintln!("  carpe status               show target-dir slots for the current repo");
    eprintln!(
        "  carpe info                 display detailed workspace, pool, and cache diagnostics"
    );
    eprintln!("  carpe toggle-override      toggle global cargo=carpe override in ~/.cargo/bin");
    eprintln!("  carpe prune [options]      remove target-dir slots not held by any cargo process");
    eprintln!();
    eprintln!("prune options:");
    eprintln!("  -i, --interactive          choose interactively which slots to prune");
    eprintln!("  -n, --dry-run              preview slots to prune without deleting files");
    eprintln!(
        "  --auto                     prune oldest slots until total size drops under budget"
    );
    eprintln!(
        "  --lru <num>                keep the <num> newest unlocked slots and prune older ones"
    );
    eprintln!(
        "  -a, --all                  prune across all repository pools under ~/.cache/carpe"
    );
}

fn run_cargo(args: &[String]) {
    if is_non_building_subcommand(args) {
        let mut cmd = real_cargo_cmd(args);
        cmd.args(args);
        spawn_or_exec_cargo(cmd, None);
    }

    let cwd = env::current_dir().expect("carpe: cannot read current directory");
    let base_dir = extract_manifest_path(args).unwrap_or_else(|| cwd.clone());
    let (identity, git_state) = detect_context(&base_dir);
    let root = cache_root();
    fs::create_dir_all(&root).expect("carpe: cannot create ~/.cache/carpe");

    let dir_name = identity.pool_name();
    let preferred = identity.read_preferred_slot();

    let (slot_idx, slot_path, lock) = match select_slot(&identity, &root, &git_state, args) {
        Ok(slot) => slot,
        Err(e) => {
            eprintln!("carpe: {e}");
            std::process::exit(1);
        }
    };

    let env_target_dir = env::var_os("CARGO_TARGET_DIR")
        .or_else(|| env::var_os("CARGO_BUILD_TARGET_DIR"))
        .filter(|s| !s.is_empty());

    if let Some(existing_env) = env_target_dir {
        eprintln!(
            "{} target directory is set in environment ({}), overriding with carpe slot {}",
            warning_header("Warning"),
            existing_env.to_string_lossy(),
            slot_path.display()
        );
    }

    if has_explicit_target_dir_flag(args) {
        eprintln!(
            "{} explicit --target-dir flag passed in arguments; Cargo CLI flag will take precedence over carpe slot {}",
            warning_header("Warning"),
            slot_path.display()
        );
    }

    match preferred {
        Some(p) if p != slot_idx => eprintln!(
            "{} preferred slot {dir_name}-{p} is busy, using {} instead (parallel build)",
            status_header("Carpe"),
            cyan(format!("{dir_name}-{slot_idx}"))
        ),
        _ => eprintln!(
            "{} using {}",
            status_header("Carpe"),
            cyan(slot_path.display())
        ),
    }

    let mut cmd = real_cargo_cmd(args);
    cmd.args(args).env("CARGO_TARGET_DIR", &slot_path);
    spawn_or_exec_cargo(cmd, lock_fd_for_exec(&lock));
}

// Only Unix exec needs the lock FD; on other platforms the lock is simply
// held by the parent until spawn+wait finishes.
#[cfg(unix)]
fn lock_fd_for_exec(lock: &lockfile::Lock) -> Option<LockFd> {
    Some(lock.raw_fd())
}

#[cfg(not(unix))]
fn lock_fd_for_exec(_lock: &lockfile::Lock) -> Option<LockFd> {
    None
}

fn spawn_or_exec_cargo(mut cmd: Command, lock_fd: Option<LockFd>) -> ! {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        if let Some(fd) = lock_fd {
            // Clear CLOEXEC in the would-be cargo image so the flock on the
            // slot lock survives exec(); otherwise the slot is unlocked for
            // the entire build and another carpe can steal it.
            unsafe {
                cmd.pre_exec(move || lockfile::clear_cloexec(fd));
            }
        }
        let err = cmd.exec();
        eprintln!("carpe: failed to exec cargo: {err}");
        std::process::exit(1);
    }

    #[cfg(not(unix))]
    {
        let _ = lock_fd; // no exec on non-Unix; spawn+wait semantics unchanged
        let status = cmd
            .status()
            .expect("carpe: failed to spawn cargo (is it in PATH?)");
        exit_with_status(status);
    }
}

fn run_status() {
    let cwd = env::current_dir().expect("carpe: cannot read current directory");
    let identity = RepoIdentity::detect(&cwd);
    let pool_name = identity.pool_name();

    println!("Pool:      {}", cyan(&pool_name));
    println!("Marker:    {}", dim(identity.marker_path().display()));
    println!(
        "Preferred: {}",
        identity
            .read_preferred_slot()
            .map(green)
            .unwrap_or_else(|| dim("none"))
    );

    let root = cache_root();
    if !root.exists() {
        println!("Slots:     (cache root ~/.cache/carpe does not exist yet)");
        return;
    }

    let pref = identity.read_preferred_slot();
    // Status is per-repo: measure only this pool. The global cache budget is an
    // explicit diagnostic in `carpe info` (and enforced by `prune --auto`), so
    // a small project's status does not pay for every other cached repo.
    let slots = collect_slots(&root, Some(&pool_name), pref);

    if slots.is_empty() {
        println!("Slots:     (none exist for this pool yet)");
        return;
    }

    println!("\nSlots:");
    let mut total_size = 0u64;
    for s in &slots {
        total_size += s.size_bytes;
        let status_str = if s.is_busy {
            yellow("LOCKED/BUSY")
        } else if s.is_preferred {
            green("free, preferred")
        } else {
            green("free")
        };

        println!(
            "  {:<25} {:<10} [{}] (modified: {})",
            cyan(&s.name),
            format_size(s.size_bytes),
            status_str,
            dim(format_time_ago(s.mtime))
        );
    }
    println!("\nTotal pool size: {}", bold(format_size(total_size)));
}

fn run_info() {
    let cwd = env::current_dir().expect("carpe: cannot read current directory");
    let identity = RepoIdentity::detect(&cwd);
    let pool_name = identity.pool_name();
    let root = cache_root();
    let git_common = repo::git_common_dir(&cwd);
    let git_dir = repo::git_dir(&cwd);

    println!("{}", bold("Carpe System & Workspace Info:"));
    println!("{}", dim("------------------------------"));
    println!("CWD:            {}", cwd.display());
    println!("Workspace Root: {}", identity.name_source.display());
    println!("Pool Name:      {}", cyan(&pool_name));
    println!("Cache Root:     {}", dim(root.display()));
    println!("Marker Path:    {}", dim(identity.marker_path().display()));
    println!(
        "Preferred Slot: {}",
        identity
            .read_preferred_slot()
            .map(green)
            .unwrap_or_else(|| dim("none"))
    );

    if let Some(common) = git_common {
        println!("Git Common Dir: {}", dim(common.display()));
    } else {
        println!("Git Common Dir: (none - non-git cargo workspace)");
    }
    if let Some(gdir) = git_dir {
        println!("Git Worktree:   {}", dim(gdir.display()));
    }

    if root.exists() {
        let pref = identity.read_preferred_slot();
        let scan = scan_slots_with_total(&root, Some(&pool_name), pref);
        let slots = scan.slots;
        let free_count = slots.iter().filter(|s| !s.is_busy).count();
        let busy_count = slots.iter().filter(|s| s.is_busy).count();
        let total_size: u64 = slots.iter().map(|s| s.size_bytes).sum();
        println!(
            "\nSlot Pool Stats: {} total slots ({}, {}), total size {}",
            slots.len(),
            green(format!("{free_count} free")),
            yellow(format!("{busy_count} busy")),
            bold(format_size(total_size))
        );
        check_storage_budget(scan.total_bytes);
    } else {
        println!("\nSlot Pool Stats: Cache directory does not exist yet.");
    }
}
