use std::env;
use std::fs;
use std::io;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use dialoguer::console::style;

pub fn cyan(s: impl std::fmt::Display) -> String {
    style(s).cyan().to_string()
}

pub fn green(s: impl std::fmt::Display) -> String {
    style(s).green().to_string()
}

pub fn yellow(s: impl std::fmt::Display) -> String {
    style(s).yellow().to_string()
}

pub fn bold(s: impl std::fmt::Display) -> String {
    style(s).bold().to_string()
}

pub fn dim(s: impl std::fmt::Display) -> String {
    style(s).dim().to_string()
}

pub fn status_header(action: &str) -> String {
    style(format!("{action:>12}")).green().bold().to_string()
}

pub fn warning_header(action: &str) -> String {
    style(format!("{action:>12}")).yellow().bold().to_string()
}

pub fn canonicalize_best_effort(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

pub fn cache_root() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(env::temp_dir)
        .join("carpe")
}

pub fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

pub fn short_hash(s: &str) -> String {
    const OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;

    let mut hash = OFFSET_BASIS;
    for byte in s.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    format!("{hash:016x}")[..8].to_string()
}

pub fn has_explicit_target_dir_flag(args: &[String]) -> bool {
    for arg in args {
        if arg == "--target-dir" || arg.starts_with("--target-dir=") {
            return true;
        }
    }
    false
}

pub fn extract_manifest_path(args: &[String]) -> Option<PathBuf> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--manifest-path" {
            if i + 1 < args.len() {
                let p = PathBuf::from(&args[i + 1]);
                return p.parent().map(Path::to_path_buf);
            }
        } else if let Some(path_str) = args[i].strip_prefix("--manifest-path=") {
            let p = PathBuf::from(path_str);
            return p.parent().map(Path::to_path_buf);
        }
        i += 1;
    }
    None
}

pub fn normalize_args(raw_args: Vec<String>) -> Vec<String> {
    let args = if raw_args.len() == 1 && raw_args[0].contains(' ') {
        shell_words::split(&raw_args[0]).unwrap_or(raw_args)
    } else {
        raw_args
    };

    let mut normalized = Vec::new();
    for arg in args {
        if let Some(rest) = arg.strip_prefix("--features ") {
            normalized.push("--features".to_string());
            normalized.push(rest.trim().to_string());
        } else if let Some(rest) = arg.strip_prefix("--package ") {
            normalized.push("--package".to_string());
            normalized.push(rest.trim().to_string());
        } else if let Some(rest) = arg.strip_prefix("--target ") {
            normalized.push("--target".to_string());
            normalized.push(rest.trim().to_string());
        } else if let Some(rest) = arg.strip_prefix("--profile ") {
            normalized.push("--profile".to_string());
            normalized.push(rest.trim().to_string());
        } else if let Some(rest) = arg.strip_prefix("--manifest-path ") {
            normalized.push("--manifest-path".to_string());
            normalized.push(rest.trim().to_string());
        } else {
            normalized.push(arg);
        }
    }
    normalized
}

pub fn cargo_bin_dir() -> PathBuf {
    if let Ok(cargo_home) = env::var("CARGO_HOME") {
        if !cargo_home.trim().is_empty() {
            return PathBuf::from(cargo_home).join("bin");
        }
    }

    let default_home_bin = dirs::home_dir()
        .unwrap_or_else(env::temp_dir)
        .join(".cargo")
        .join("bin");

    if default_home_bin.exists() {
        return default_home_bin;
    }

    if let Ok(path_os) = env::var("PATH") {
        for dir in env::split_paths(&path_os) {
            let candidate = dir.join(if cfg!(windows) { "cargo.exe" } else { "cargo" });
            if candidate.is_file() {
                return dir;
            }
        }
    }

    default_home_bin
}

pub fn cargo_shim_path() -> PathBuf {
    cargo_bin_dir().join(if cfg!(windows) { "cargo.exe" } else { "cargo" })
}

pub fn cargo_backup_path() -> PathBuf {
    cargo_bin_dir().join(if cfg!(windows) {
        "cargo.real.exe"
    } else {
        "cargo.real"
    })
}

pub fn which_bin(name: &str) -> Option<PathBuf> {
    let filename = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    if let Ok(path_os) = env::var("PATH") {
        for dir in env::split_paths(&path_os) {
            let candidate = dir.join(&filename);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(_: &fs::Metadata, _: &fs::Metadata) -> bool {
    false
}

/// True only when `candidate` is the very same file as the `rustup` executable
/// in its canonicalized bin directory. On Unix a rustup proxy is a symlink or
/// hardlink to rustup, detected via `dev`/`ino`. On non-Unix platforms (e.g.
/// Windows, where rustup proxies are copies rather than links) this check
/// conservatively returns false so cargo is resolved via `rustup which cargo`
/// for toolchain selection. A merely co-located cargo, e.g. a distro cargo in
/// `/usr/bin`, does not qualify either.
fn is_rustup_proxy(candidate_canon: &Path, bin_dir_canon: &Path) -> bool {
    let Some(parent) = candidate_canon.parent() else {
        return false;
    };
    if parent != bin_dir_canon {
        return false;
    }
    let rustup = parent.join(if cfg!(windows) {
        "rustup.exe"
    } else {
        "rustup"
    });
    let (Ok(cargo_meta), Ok(rustup_meta)) = (fs::metadata(candidate_canon), fs::metadata(&rustup))
    else {
        return false;
    };
    same_file(&cargo_meta, &rustup_meta)
}

pub fn real_cargo_cmd(args: &[String]) -> Command {
    if let Ok(path) = env::var("CARPE_CARGO_PATH") {
        let mut cmd = Command::new(path);
        cmd.env("_CARPE_RECURSION_GUARD", "1");
        return cmd;
    }

    let backup = cargo_backup_path();
    if backup.is_file() {
        let mut cmd = Command::new(backup);
        cmd.env("_CARPE_RECURSION_GUARD", "1");
        return cmd;
    }

    let (toolchain_opt, _) = extract_toolchain(args);
    if let Some(toolchain) = toolchain_opt {
        if let Some(rustup_path) = which_bin("rustup") {
            let mut cmd = Command::new(rustup_path);
            cmd.arg(format!("+{toolchain}")).arg("cargo");
            cmd.env("_CARPE_RECURSION_GUARD", "1");
            return cmd;
        }
    }

    // Cheap, subprocess-free path: rustup's own proxy resolves the toolchain
    // implicitly, so it is safe to use directly. Anything else in PATH must go
    // through `rustup which cargo` first to honour rust-toolchain.toml,
    // RUSTUP_TOOLCHAIN and rustup's default toolchain.
    let rustup_bin_dir = canonicalize_best_effort(&cargo_bin_dir());
    if let Ok(cur_exe) = env::current_exe() {
        let cur_canon = canonicalize_best_effort(&cur_exe);
        if let Ok(path_os) = env::var("PATH") {
            for dir in env::split_paths(&path_os) {
                let candidate = dir.join(if cfg!(windows) { "cargo.exe" } else { "cargo" });
                if !candidate.is_file() || is_carpe_shim(&candidate) {
                    continue;
                }
                let candidate_canon = canonicalize_best_effort(&candidate);
                if candidate_canon == cur_canon
                    || !is_rustup_proxy(&candidate_canon, &rustup_bin_dir)
                {
                    continue;
                }
                let mut cmd = Command::new(candidate);
                cmd.env("_CARPE_RECURSION_GUARD", "1");
                return cmd;
            }
        }
    }

    if let Ok(rustup_cargo) = Command::new("rustup").arg("which").arg("cargo").output() {
        if rustup_cargo.status.success() {
            if let Ok(path_str) = String::from_utf8(rustup_cargo.stdout) {
                let path = PathBuf::from(path_str.trim());
                if let Ok(cur_exe) = env::current_exe() {
                    let cur_canon = canonicalize_best_effort(&cur_exe);
                    let path_canon = canonicalize_best_effort(&path);
                    if path_canon != cur_canon && path.is_file() {
                        let mut cmd = Command::new(path);
                        cmd.env("_CARPE_RECURSION_GUARD", "1");
                        return cmd;
                    }
                }
            }
        }
    }

    if let Ok(cur_exe) = env::current_exe() {
        let cur_canon = canonicalize_best_effort(&cur_exe);
        if let Ok(path_os) = env::var("PATH") {
            for dir in env::split_paths(&path_os) {
                let candidate = dir.join(if cfg!(windows) { "cargo.exe" } else { "cargo" });
                let candidate_canon = canonicalize_best_effort(&candidate);
                if candidate_canon != cur_canon && candidate.is_file() {
                    let mut cmd = Command::new(candidate);
                    cmd.env("_CARPE_RECURSION_GUARD", "1");
                    return cmd;
                }
            }
        }
    }

    let mut cmd = Command::new("cargo");
    cmd.env("_CARPE_RECURSION_GUARD", "1");
    cmd
}

/// Detects a carpe wrapper: the marker scripts written by `run_toggle_override`
/// or a symlink pointing at carpe.
pub fn is_carpe_shim(path: &Path) -> bool {
    const MAX_SHIM_BYTES: u64 = 4096;

    // A symlink can be classified without opening (possibly huge) target.
    if let Ok(link_meta) = fs::symlink_metadata(path) {
        if link_meta.is_symlink() {
            if let Ok(target) = fs::read_link(path) {
                if target.to_string_lossy().contains("carpe") {
                    return true;
                }
            }
        }
    }

    // Shim scripts are tiny; never read whole native cargo/rustup binaries.
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > MAX_SHIM_BYTES {
        return false;
    }

    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut buf = Vec::new();
    if file.take(MAX_SHIM_BYTES).read_to_end(&mut buf).is_err() {
        return false;
    }
    std::str::from_utf8(&buf)
        .is_ok_and(|content| content.contains("# carpe-shim") || content.contains("rem carpe-shim"))
}

pub fn is_override_enabled() -> bool {
    is_carpe_shim(&cargo_shim_path())
}

pub fn run_toggle_override() -> io::Result<()> {
    let shim_path = cargo_shim_path();
    let backup_path = cargo_backup_path();

    if is_override_enabled() {
        disable_override(&shim_path, &backup_path)?;
        println!("disabling cargo=carpe");
    } else {
        let cur_exe = env::current_exe()?.to_string_lossy().into_owned();
        enable_override(&shim_path, &backup_path, &cur_exe)?;
        println!("enabling cargo=carpe");
    }
    Ok(())
}

fn enable_override(shim_path: &Path, backup_path: &Path, cur_exe: &str) -> io::Result<()> {
    let mut backed_up = false;
    if shim_path.exists() && !backup_path.exists() {
        // Preserve the original cargo before replacing it with the shim.
        fs::rename(shim_path, backup_path)?;
        backed_up = true;
    } else if shim_path.exists() && backup_path.exists() && !is_carpe_shim(shim_path) {
        // Never overwrite a real cargo when the backup slot is already taken.
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "{} exists and {} is already present; refusing to overwrite",
                shim_path.display(),
                backup_path.display()
            ),
        ));
    }

    let parent = shim_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no parent directory", shim_path.display()),
        )
    })?;
    fs::create_dir_all(parent)?;

    match write_shim(shim_path, cur_exe) {
        Ok(()) => Ok(()),
        Err(e) => {
            // Leave the user with a working cargo rather than a half-written
            // shim: restore the backup if this call created it.
            if backed_up {
                let _ = fs::rename(backup_path, shim_path);
            }
            Err(e)
        }
    }
}

#[cfg(unix)]
fn write_shim(shim_path: &Path, cur_exe: &str) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let script = format!("#!/bin/sh\n# carpe-shim\nexec \"{cur_exe}\" \"$@\"\n");
    let file_name = shim_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let tmp_path =
        shim_path.with_file_name(format!(".{file_name}.carpe-tmp-{}", std::process::id()));

    let result = (|| {
        fs::write(&tmp_path, script)?;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755))?;
        // Atomic replacement: the shim is either the old file or complete.
        fs::rename(&tmp_path, shim_path)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(not(unix))]
fn write_shim(shim_path: &Path, cur_exe: &str) -> io::Result<()> {
    let script = format!("@echo off\r\nrem carpe-shim\r\n\"{cur_exe}\" %*\r\n");
    let cmd_path = shim_path.with_extension("cmd");
    fs::write(&cmd_path, &script)?;
    fs::write(shim_path, &script)
}

fn disable_override(shim_path: &Path, backup_path: &Path) -> io::Result<()> {
    #[cfg(not(unix))]
    let _ = fs::remove_file(shim_path.with_extension("cmd"));

    if backup_path.exists() {
        #[cfg(unix)]
        {
            // rename(2) replaces the existing shim atomically.
            fs::rename(backup_path, shim_path)?;
        }
        #[cfg(not(unix))]
        {
            // Windows rename does not replace an existing destination.
            match fs::remove_file(shim_path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            fs::rename(backup_path, shim_path)?;
        }
    } else {
        match fs::remove_file(shim_path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub fn extract_toolchain(args: &[String]) -> (Option<String>, &[String]) {
    if let Some(first) = args.first() {
        if first.starts_with('+') && first.len() > 1 {
            let toolchain = first[1..].to_string();
            return (Some(toolchain), &args[1..]);
        }
    }
    (None, args)
}

pub fn is_non_building_subcommand(args: &[String]) -> bool {
    let (_, sub_args) = extract_toolchain(args);
    let Some(first) = sub_args.first() else {
        return false;
    };
    let cmd = first.as_str();
    matches!(
        cmd,
        "fmt"
            | "add"
            | "remove"
            | "rm"
            | "metadata"
            | "tree"
            | "new"
            | "init"
            | "publish"
            | "search"
            | "login"
            | "logout"
            | "owner"
            | "vendor"
            | "yank"
    )
}

pub fn is_ci_environment() -> bool {
    env::var("CI")
        .map(|s| s == "true" || s == "1")
        .unwrap_or(false)
        || env::var("CARPE_CI")
            .map(|s| s == "true" || s == "1")
            .unwrap_or(false)
        || env::var_os("CONTINUOUS_INTEGRATION").is_some()
}

#[cfg(not(unix))]
pub fn exit_with_status(status: std::process::ExitStatus) -> ! {
    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(test)]
pub fn test_rand_nonce() -> u64 {
    use std::time::UNIX_EPOCH;
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

pub fn dir_size(path: &Path) -> u64 {
    let mut size = 0;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            // One metadata call per entry (fs::metadata follows symlinks, as
            // Path::is_dir and Path::metadata did before).
            if let Ok(meta) = fs::metadata(&p) {
                if meta.is_dir() {
                    size += dir_size(&p);
                } else {
                    size += meta.len();
                }
            }
        }
    }
    size
}

pub fn slot_mtime(path: &Path) -> Option<SystemTime> {
    let meta_path = path.join(".carpe-meta");
    if let Ok(content) = fs::read_to_string(&meta_path) {
        for line in content.lines() {
            if let Some(val) = line.strip_prefix("timestamp=") {
                if let Ok(ts) = val.parse::<u64>() {
                    return Some(UNIX_EPOCH + std::time::Duration::from_secs(ts));
                }
            }
        }
    }
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

pub fn check_storage_budget(total_bytes: u64) {
    let max_gb: f64 = env::var("CARPE_MAX_STORAGE_GB")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(128.0);

    let max_bytes = (max_gb * 1024.0 * 1024.0 * 1024.0) as u64;

    if total_bytes > max_bytes {
        eprintln!(
            "\n{}",
            yellow(format!(
                "carpe: warning: total cache size across all pools is {} (exceeds {:.1} GB storage budget)",
                format_size(total_bytes),
                max_gb
            ))
        );
        eprintln!("        run 'carpe prune -a' or 'carpe prune --lru 2' to reclaim disk space.");
    }
}

pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_time_ago(time: Option<SystemTime>) -> String {
    let Some(t) = time else {
        return "never".to_string();
    };
    let Ok(elapsed) = t.elapsed() else {
        return "recently".to_string();
    };

    let secs = elapsed.as_secs();
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_utility_functions() {
        assert_eq!(sanitize("my_repo.v1"), "my_repo-v1");
        assert_eq!(sanitize("my-normal-repo"), "my-normal-repo");
        assert_eq!(short_hash("hello"), short_hash("hello"));
        assert_ne!(short_hash("hello"), short_hash("world"));
        assert_eq!(short_hash("hello").len(), 8);
    }

    #[test]
    fn test_short_hash_known_answer() {
        // FNV-1a 64 of "hello" is a430d84680aabd0b; must stay stable across toolchains.
        assert_eq!(short_hash("hello"), "a430d846");
    }

    #[test]
    fn test_format_size_helper() {
        assert_eq!(format_size(500), "500 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(1048576 * 5), "5.0 MB");
        assert_eq!(format_size(1073741824 * 2), "2.00 GB");
    }

    #[test]
    fn test_cache_root_resolution() {
        let root = cache_root();
        assert!(
            root.ends_with("carpe"),
            "cache_root path must end with 'carpe'"
        );
    }

    #[test]
    fn test_explicit_target_dir_flag_detection() {
        assert!(has_explicit_target_dir_flag(&[
            "build".into(),
            "--target-dir".into(),
            "/tmp/target".into()
        ]));
        assert!(has_explicit_target_dir_flag(&[
            "build".into(),
            "--target-dir=/tmp/target".into()
        ]));
        assert!(!has_explicit_target_dir_flag(&[
            "build".into(),
            "--release".into()
        ]));
    }

    #[test]
    fn test_extract_manifest_path() {
        let p1 = extract_manifest_path(&[
            "build".into(),
            "--manifest-path".into(),
            "/my/project/Cargo.toml".into(),
        ]);
        assert_eq!(p1, Some(PathBuf::from("/my/project")));

        let p2 = extract_manifest_path(&[
            "build".into(),
            "--manifest-path=/my/project/Cargo.toml".into(),
        ]);
        assert_eq!(p2, Some(PathBuf::from("/my/project")));

        let p3 = extract_manifest_path(&["build".into(), "--release".into()]);
        assert_eq!(p3, None);
    }

    #[test]
    fn test_is_non_building_subcommand() {
        assert!(is_non_building_subcommand(&["fmt".into()]));
        assert!(is_non_building_subcommand(&["add".into(), "serde".into()]));
        assert!(is_non_building_subcommand(&["metadata".into()]));
        assert!(is_non_building_subcommand(&["tree".into()]));
        assert!(!is_non_building_subcommand(&["build".into()]));
        assert!(!is_non_building_subcommand(&["test".into()]));
        assert!(!is_non_building_subcommand(&["check".into()]));
    }

    #[test]
    fn test_check_storage_budget() {
        // The total is supplied by the caller's single cache scan.
        check_storage_budget(0);
        check_storage_budget(1024 * 1024);
    }

    #[test]
    fn test_extract_toolchain() {
        let args1 = vec!["+1.93.0".to_string(), "check".to_string()];
        let (tc1, rest1) = extract_toolchain(&args1);
        assert_eq!(tc1, Some("1.93.0".to_string()));
        assert_eq!(rest1, &["check"]);

        let args2 = vec!["build".to_string(), "--release".to_string()];
        let (tc2, rest2) = extract_toolchain(&args2);
        assert_eq!(tc2, None);
        assert_eq!(rest2, &["build", "--release"]);
    }

    #[test]
    fn test_normalize_args() {
        let raw1 = vec!["--features test-feature,debug-page".to_string()];
        let norm1 = normalize_args(raw1);
        assert_eq!(norm1, vec!["--features", "test-feature,debug-page"]);

        let raw2 = vec!["build --release --features foo".to_string()];
        let norm2 = normalize_args(raw2);
        assert_eq!(norm2, vec!["build", "--release", "--features", "foo"]);
    }

    #[test]
    fn test_is_ci_environment() {
        env::set_var("CARPE_CI", "true");
        assert!(is_ci_environment());
        env::remove_var("CARPE_CI");
    }

    #[test]
    fn test_toggle_override_helpers() {
        assert_eq!(
            cargo_shim_path().file_name().unwrap(),
            if cfg!(windows) { "cargo.exe" } else { "cargo" }
        );
        assert_eq!(
            cargo_backup_path().file_name().unwrap(),
            if cfg!(windows) {
                "cargo.real.exe"
            } else {
                "cargo.real"
            }
        );
    }

    #[test]
    fn test_real_cargo_cmd() {
        let cmd = real_cargo_cmd(&["build".into()]);
        assert!(!cmd.get_program().to_string_lossy().is_empty());
    }

    #[test]
    fn test_is_carpe_shim() {
        let root = env::temp_dir().join(format!("carpe_shim_test_{}", test_rand_nonce()));
        fs::create_dir_all(&root).unwrap();

        let script = root.join("cargo");
        fs::write(&script, "#!/bin/sh\n# carpe-shim\nexec carpe \"$@\"\n").unwrap();
        assert!(is_carpe_shim(&script));

        let plain = root.join("plain-cargo");
        fs::write(&plain, "#!/bin/sh\nexec /usr/bin/cargo \"$@\"\n").unwrap();
        assert!(!is_carpe_shim(&plain));

        // Non-UTF-8 binary data must not be treated as a shim.
        let binary = root.join("binary-cargo");
        let mut binary_bytes = vec![0xff, b'E', b'L', b'F', 0x00, 0x01, 0x02];
        binary_bytes.extend_from_slice(b"# carpe-shim\n");
        fs::write(&binary, binary_bytes).unwrap();
        assert!(!is_carpe_shim(&binary));

        // Oversized files are skipped entirely, even if a marker is present
        // just past the read limit.
        let oversized = root.join("oversized-cargo");
        let mut oversized_bytes = vec![b'x'; 4096];
        oversized_bytes.extend_from_slice(b"\n# carpe-shim\n");
        fs::write(&oversized, oversized_bytes).unwrap();
        assert!(!is_carpe_shim(&oversized));

        #[cfg(unix)]
        {
            let link = root.join("cargo-link");
            let _ = std::os::unix::fs::symlink(root.join("carpe-wrapper"), &link);
            assert!(is_carpe_shim(&link));
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_is_rustup_proxy_requires_same_file_as_rustup() {
        let root = env::temp_dir().join(format!("carpe_proxy_test_{}", test_rand_nonce()));
        let bin = root.join("rustup-bin");
        let distro = root.join("distro-bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&distro).unwrap();

        let rustup_name = if cfg!(windows) {
            "rustup.exe"
        } else {
            "rustup"
        };
        let cargo_name = if cfg!(windows) { "cargo.exe" } else { "cargo" };

        // A distinct cargo in a directory that also holds rustup must not qualify.
        fs::write(distro.join(rustup_name), "#!/bin/sh\n").unwrap();
        let distro_cargo = distro.join(cargo_name);
        fs::write(&distro_cargo, "#!/bin/sh\nexec /usr/bin/cargo \"$@\"\n").unwrap();
        assert!(
            !is_rustup_proxy(
                &canonicalize_best_effort(&distro_cargo),
                &canonicalize_best_effort(&distro)
            ),
            "a co-located but distinct cargo must not qualify"
        );

        #[cfg(unix)]
        {
            let rustup = bin.join(rustup_name);
            fs::write(&rustup, "#!/bin/sh\n").unwrap();

            // A hardlink shares rustup's inode under a distinct path, matching
            // the real-world rustup proxy layout.
            let hardlinked = bin.join(format!("{cargo_name}-hardlink"));
            fs::hard_link(&rustup, &hardlinked).unwrap();
            assert!(
                is_rustup_proxy(
                    &canonicalize_best_effort(&hardlinked),
                    &canonicalize_best_effort(&bin)
                ),
                "a hardlink to rustup qualifies"
            );

            // A symlink to rustup resolves to the same file as well.
            let cargo = bin.join(cargo_name);
            std::os::unix::fs::symlink(&rustup, &cargo).unwrap();
            assert!(
                is_rustup_proxy(
                    &canonicalize_best_effort(&cargo),
                    &canonicalize_best_effort(&bin)
                ),
                "a symlink to rustup qualifies"
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    fn cargo_names() -> (&'static str, &'static str) {
        if cfg!(windows) {
            ("cargo.exe", "cargo.real.exe")
        } else {
            ("cargo", "cargo.real")
        }
    }

    #[test]
    fn test_toggle_override_round_trip() {
        let root = env::temp_dir().join(format!("carpe_toggle_roundtrip_{}", test_rand_nonce()));
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let (shim_name, backup_name) = cargo_names();
        let shim = bin.join(shim_name);
        let backup = bin.join(backup_name);
        fs::write(&shim, "REAL-CARGO").unwrap();

        enable_override(&shim, &backup, "/fake/carpe").expect("enable should succeed");
        assert!(is_carpe_shim(&shim), "shim should carry the carpe marker");
        assert_eq!(
            fs::read_to_string(&backup).unwrap(),
            "REAL-CARGO",
            "original cargo must be preserved in the backup"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&shim).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "shim should be executable");
        }

        disable_override(&shim, &backup).expect("disable should succeed");
        assert_eq!(
            fs::read_to_string(&shim).unwrap(),
            "REAL-CARGO",
            "disabling must restore the original cargo"
        );
        assert!(!backup.exists(), "backup should be consumed on restore");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_toggle_override_refuses_to_overwrite_unknown_shim() {
        let root = env::temp_dir().join(format!("carpe_toggle_conflict_{}", test_rand_nonce()));
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let (shim_name, backup_name) = cargo_names();
        let shim = bin.join(shim_name);
        let backup = bin.join(backup_name);
        fs::write(&shim, "REAL-CARGO").unwrap();
        fs::write(&backup, "OLDER-BACKUP").unwrap();

        let err = enable_override(&shim, &backup, "/fake/carpe")
            .expect_err("must refuse to overwrite an unknown cargo");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&shim).unwrap(), "REAL-CARGO");
        assert_eq!(fs::read_to_string(&backup).unwrap(), "OLDER-BACKUP");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_toggle_override_disable_removes_shim_without_backup() {
        let root = env::temp_dir().join(format!("carpe_toggle_remove_{}", test_rand_nonce()));
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let (shim_name, backup_name) = cargo_names();
        let shim = bin.join(shim_name);
        let backup = bin.join(backup_name);
        fs::write(&shim, "#!/bin/sh\n# carpe-shim\nexec carpe \"$@\"\n").unwrap();

        disable_override(&shim, &backup).expect("disable should succeed");
        assert!(
            !shim.exists(),
            "shim should be removed when no backup exists"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
