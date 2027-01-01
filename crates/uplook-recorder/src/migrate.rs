//! Moving existing Uplook data into the Mac App Store App Group container.
//! - Cargo version: `prepare_to_move` stops recording, removes the LaunchAgent,
//!   confirms the recorder exited, and writes `ready-to-move.json` (never touches `login`).
//! - App Store version: `import_from_folder` copies the 8 approved data files into a
//!   staging directory (never lock files, never `login`), verifies SQLite integrity and
//!   JSON validity on the staged copies, refuses unless the old recorder is stopped,
//!   and NEVER modifies anything in the source folder.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, Instant};

pub const SETUP_STATE_FILE: &str = "setup-state.json";
pub const READY_TO_MOVE_FILE: &str = "ready-to-move.json";

/// Exact list of files eligible to move from an existing Uplook folder.
/// Lock files (`*.lock`) and `login` are deliberately excluded.
pub const IMPORT_FILES: &[&str] = &[
    "history.db",
    "rules.json",
    "device-prefs.json",
    "alerts-prefs.json",
    "pending-reboots.json",
    "router-configs.json",
    "router-mesh-configs.json",
    "dish-configs.json",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SetupState {
    pub mode: String,
    pub at_ms: u64,
    #[serde(default)]
    pub imported_files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ImportReport {
    pub imported_files: Vec<String>,
    pub skipped_missing: Vec<String>,
}

fn now_ms_u64() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn write_atomic_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = path.with_file_name(format!("{name}.{}.{seq}.tmp", std::process::id()));
    let res = (|| -> std::io::Result<()> {
        let mut opts = File::options();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        std::io::Write::write_all(&mut f, bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res.map_err(|e| e.to_string())
}

/// True when the App Store app has finished its first-run choice (Import or Start fresh).
/// Always `true` on unsandboxed builds.
pub fn is_setup_complete(folder: &Path) -> bool {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        read_setup_state(folder).is_some_and(|s| s.mode == "imported" || s.mode == "fresh")
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        let _ = folder;
        true
    }
}

pub fn read_setup_state(folder: &Path) -> Option<SetupState> {
    let text = fs::read_to_string(folder.join(SETUP_STATE_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn mark_setup_fresh(folder: &Path) -> Result<(), String> {
    let state = SetupState {
        mode: "fresh".into(),
        at_ms: now_ms_u64(),
        imported_files: Vec::new(),
    };
    let bytes = serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?;
    write_atomic_private(&folder.join(SETUP_STATE_FILE), &bytes)
}

/// Used by the unsandboxed cargo version: turns off background recording, removes its
/// LaunchAgent (or desktop entry), waits to confirm the recorder has stopped, and writes
/// `ready-to-move.json`. Never touches the saved login or history.
pub fn prepare_to_move(folder: &Path) -> Result<(), String> {
    crate::autostart::turn_off(folder)?;
    let deadline = Instant::now() + Duration::from_secs(8);
    while crate::record::is_running(folder) {
        if Instant::now() >= deadline {
            return Err(
                "The background recorder did not stop yet. Quit it and try Prepare to move again."
                    .into(),
            );
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    let marker = json!({
        "stoppedAtMs": now_ms_u64(),
    });
    let bytes = serde_json::to_vec_pretty(&marker).map_err(|e| e.to_string())?;
    write_atomic_private(&folder.join(READY_TO_MOVE_FILE), &bytes)
}

fn open_nofollow(path: &Path) -> Result<File, std::io::Error> {
    let mut opts = File::options();
    opts.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NOFOLLOW);
    opts.open(path)
}

fn copy_bounded(
    src_path: &Path,
    dst_path: &Path,
    max_bytes: u64,
    label: &str,
) -> Result<(), String> {
    use std::io::Read;
    let file = open_nofollow(src_path).map_err(|e| format!("Could not read {label}: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("Could not inspect {label}: {e}"))?;
    if !meta.file_type().is_file() {
        return Err(format!("{label} is not a regular file."));
    }
    if meta.len() > max_bytes {
        return Err(format!("{label} is too large to import safely."));
    }
    let mut dst_opts = File::options();
    dst_opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut dst_opts, 0o600);
    let mut dst = dst_opts
        .open(dst_path)
        .map_err(|e| format!("Could not copy {label}: {e}"))?;
    let mut limited = file.take(max_bytes.saturating_add(1));
    let copied = std::io::copy(&mut limited, &mut dst)
        .map_err(|e| format!("Could not copy {label}: {e}"))?;
    if copied > max_bytes {
        drop(dst);
        let _ = fs::remove_file(dst_path);
        return Err(format!("{label} is too large to import safely."));
    }
    Ok(())
}

/// Check non-destructively whether `src`'s recorder is stopped.
/// Never creates, modifies, or deletes any file in `src`.
fn verify_source_stopped(src: &Path) -> Result<(), String> {
    let ready = open_nofollow(&src.join(READY_TO_MOVE_FILE)).map_err(|_| {
        "Run \"Prepare to move\" in the old Uplook app first so Uplook can confirm its recorder is stopped."
            .to_owned()
    })?;
    if !ready
        .metadata()
        .map_err(|_| {
            "Run \"Prepare to move\" in the old Uplook app first so Uplook can confirm its recorder is stopped."
                .to_owned()
        })?
        .is_file()
    {
        return Err(
            "Run \"Prepare to move\" in the old Uplook app first so Uplook can confirm its recorder is stopped."
                .into(),
        );
    }
    let lock_path = src.join("recorder.lock");
    match open_nofollow(&lock_path) {
        Ok(file) => {
            if file.try_lock().is_err() {
                return Err(
                    "The old recorder is still running. Run \"Prepare to move\" in the old Uplook app and wait for it to stop."
                        .into(),
                );
            }
            let _ = file.unlock();
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "Could not check whether the old recorder is stopped: {e}"
            ));
        }
    }
    Ok(())
}

/// Copy, verify, and atomically install the approved data files from `src` into `dst`.
/// Refuses unless the old recorder is confirmed stopped. Never writes to `src`.
pub fn import_from_folder(src: &Path, dst: &Path) -> Result<ImportReport, String> {
    const MAX_IMPORT_JSON_BYTES: u64 = 16 * 1024 * 1024;
    const MAX_IMPORT_DB_BYTES: u64 = 512 * 1024 * 1024;

    let src_meta =
        fs::symlink_metadata(src).map_err(|_| "The chosen folder does not exist.".to_owned())?;
    if src_meta.file_type().is_symlink() || !src_meta.is_dir() {
        return Err("The chosen folder is not a regular folder.".into());
    }
    if src == dst {
        return Err("Choose the old Uplook data folder, not the App Store folder.".into());
    }
    verify_source_stopped(src)?;

    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    let staging = dst.join(".import-staging");
    if let Ok(meta) = fs::symlink_metadata(&staging) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&staging);
        } else {
            let _ = fs::remove_dir_all(&staging);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&staging)
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let result = (|| -> Result<ImportReport, String> {
        let mut imported_files = Vec::new();
        let mut skipped_missing = Vec::new();

        for name in IMPORT_FILES {
            let src_file = src.join(name);
            let meta = match fs::symlink_metadata(&src_file) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    skipped_missing.push((*name).to_owned());
                    continue;
                }
                Err(e) => return Err(format!("Could not read {name}: {e}")),
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(format!("{name} is not a regular file."));
            }
            let max_bytes = if *name == "history.db" {
                MAX_IMPORT_DB_BYTES
            } else {
                MAX_IMPORT_JSON_BYTES
            };
            let staged = staging.join(name);
            copy_bounded(&src_file, &staged, max_bytes, name)?;

            if *name == "history.db" {
                // The newest history can still be in the -wal file. SQLite rebuilds -shm itself.
                let side = src.join(format!("{name}-wal"));
                match fs::symlink_metadata(&side) {
                    Ok(wal_meta) => {
                        if wal_meta.file_type().is_symlink() || !wal_meta.file_type().is_file() {
                            return Err("history.db-wal is not a regular file.".into());
                        }
                        copy_bounded(
                            &side,
                            &staging.join(format!("{name}-wal")),
                            MAX_IMPORT_DB_BYTES,
                            "history.db-wal",
                        )?;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("Could not read history.db-wal: {e}")),
                }
                let conn = rusqlite::Connection::open(&staged)
                    .map_err(|e| format!("history.db could not be opened: {e}"))?;
                conn.set_db_config(
                    rusqlite::config::DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA,
                    false,
                )
                .map_err(|e| format!("history.db could not be checked safely: {e}"))?;
                let unmerged: i64 = conn
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
                    .map_err(|e| format!("Could not add your newest history: {e}"))?;
                if unmerged != 0 {
                    return Err("Could not add your newest history. Try the import again.".into());
                }
                let check: String = conn
                    .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                    .map_err(|e| format!("history.db check failed: {e}"))?;
                drop(conn);
                if check != "ok" {
                    return Err(format!("history.db failed its integrity check ({check})."));
                }
                for suffix in ["-wal", "-shm"] {
                    let _ = fs::remove_file(staging.join(format!("{name}{suffix}")));
                }
            } else if name.ends_with(".json") {
                let text = fs::read_to_string(&staged)
                    .map_err(|e| format!("{name} could not be read: {e}"))?;
                serde_json::from_str::<Value>(&text)
                    .map_err(|e| format!("{name} is not valid JSON: {e}"))?;
            }

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&staged, fs::Permissions::from_mode(0o600));
            }
            imported_files.push((*name).to_owned());
        }

        if imported_files.is_empty() {
            return Err(
                "No Uplook data files were found in that folder. Check that you chose ~/Library/Application Support/uplook."
                    .into(),
            );
        }

        // Move verified files into place atomically.
        for name in &imported_files {
            if name == "history.db" {
                for suffix in ["-wal", "-shm"] {
                    let _ = fs::remove_file(dst.join(format!("{name}{suffix}")));
                }
            }
            fs::rename(staging.join(name), dst.join(name))
                .map_err(|e| format!("Could not move verified {name} into place: {e}"))?;
        }

        let state = SetupState {
            mode: "imported".into(),
            at_ms: now_ms_u64(),
            imported_files: imported_files.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&state).map_err(|e| e.to_string())?;
        write_atomic_private(&dst.join(SETUP_STATE_FILE), &bytes)?;

        Ok(ImportReport {
            imported_files,
            skipped_missing,
        })
    })();

    let _ = fs::remove_dir_all(&staging);
    result
}
