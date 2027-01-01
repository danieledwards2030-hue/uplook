//! Local backup and restore of Uplook settings and optional `history.db`.
//! Never backs up or restores the Starlink login, lock files, or satellite cache.

use chrono::Local;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MANIFEST_FILE: &str = "uplook-backup.json";
const MAX_BACKUP_JSON_BYTES: u64 = 16 * 1024 * 1024;
const MAX_BACKUP_DB_BYTES: u64 = 512 * 1024 * 1024;

/// Strict allowlist of JSON configuration files eligible for backup and restore.
pub const BACKUP_SETTINGS_FILES: &[&str] = &[
    "rules.json",
    "device-prefs.json",
    "alerts-prefs.json",
    "device-notify.json",
    "dish-locations.json",
    "energy-prefs.json",
    "theme.json",
    "setup-helper.json",
    "dish-configs.json",
    "router-configs.json",
    "router-mesh-configs.json",
    "pending-reboots.json",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupManifest {
    version: u32,
    created_at: String,
    app_version: String,
    files: Vec<String>,
    has_history: bool,
}

#[derive(Debug, Clone)]
pub struct BackupPreview {
    pub folder: PathBuf,
    pub created_at: String,
    pub app_version: String,
    pub files: Vec<String>,
    pub has_history: bool,
}

#[derive(Debug, Clone)]
pub struct BackupReport {
    pub folder: PathBuf,
    pub files: Vec<String>,
    pub included_history: bool,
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
    let file = open_nofollow(src_path).map_err(|e| format!("Could not read {label}: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("Could not inspect {label}: {e}"))?;
    if !meta.file_type().is_file() {
        return Err(format!("{label} is not a regular file."));
    }
    if meta.len() > max_bytes {
        return Err(format!("{label} is too large to process safely."));
    }
    let mut dst_opts = File::options();
    dst_opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut dst_opts, 0o600);
    let mut dst = dst_opts
        .open(dst_path)
        .map_err(|e| format!("Could not create {label}: {e}"))?;
    let mut limited = file.take(max_bytes.saturating_add(1));
    let copied = std::io::copy(&mut limited, &mut dst)
        .map_err(|e| format!("Could not copy {label}: {e}"))?;
    if copied > max_bytes {
        drop(dst);
        let _ = fs::remove_file(dst_path);
        return Err(format!("{label} is too large to process safely."));
    }
    Ok(())
}

fn create_private_dir(path: &Path) -> Result<(), String> {
    let mut b = fs::DirBuilder::new();
    b.recursive(false);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(path).map_err(|e| e.to_string())
}

fn unique_backup_dir(dest_parent: &Path) -> Result<PathBuf, String> {
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let base = dest_parent.join(format!("uplook-backup-{stamp}"));
    if !base.exists() {
        return Ok(base);
    }
    for n in 2..=999u32 {
        let cand = dest_parent.join(format!("uplook-backup-{stamp}-{n}"));
        if !cand.exists() {
            return Ok(cand);
        }
    }
    Err("Too many backup folders with the same timestamp.".into())
}

fn validate_json_file(path: &Path, label: &str) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("Could not read {label}: {e}"))?;
    let _: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{label} is not valid JSON: {e}"))?;
    Ok(())
}

fn validate_sqlite_file(path: &Path) -> Result<(), String> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("history.db could not be opened: {e}"))?;
    conn.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA,
        false,
    )
    .map_err(|e| format!("Could not harden history.db check: {e}"))?;
    let ok: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(|e| format!("history.db check failed: {e}"))?;
    if !ok.eq_ignore_ascii_case("ok") {
        return Err(format!("history.db failed integrity check: {ok}"));
    }
    Ok(())
}

/// Create a private local backup folder under `dest_parent`. Never copies `login` or lock files.
pub fn create_backup(
    src_folder: &Path,
    dest_parent: &Path,
    include_history: bool,
    app_version: &str,
) -> Result<BackupReport, String> {
    fs::create_dir_all(dest_parent).map_err(|e| format!("Could not open backup folder: {e}"))?;
    let backup_dir = unique_backup_dir(dest_parent)?;
    create_private_dir(&backup_dir)?;

    let res = (|| -> Result<BackupReport, String> {
        let mut files = Vec::new();
        for name in BACKUP_SETTINGS_FILES {
            let src = src_folder.join(name);
            let meta = match fs::symlink_metadata(&src) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("Could not read {name}: {e}")),
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                continue;
            }
            let dst = backup_dir.join(name);
            copy_bounded(&src, &dst, MAX_BACKUP_JSON_BYTES, name)?;
            validate_json_file(&dst, name)?;
            files.push((*name).to_owned());
        }

        let mut included_history = false;
        let db_src = src_folder.join("history.db");
        let db_is_regular = fs::symlink_metadata(&db_src)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file());
        if include_history && db_is_regular {
            let db_dst = backup_dir.join("history.db");
            let dst_str = db_dst
                .to_str()
                .ok_or_else(|| "Backup folder path is not valid UTF-8.".to_owned())?;
            let conn =
                Connection::open(&db_src).map_err(|e| format!("Could not open history.db: {e}"))?;
            conn.set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA,
                false,
            )
            .map_err(|e| format!("Could not configure history.db: {e}"))?;
            conn.busy_timeout(Duration::from_secs(5))
                .map_err(|e| format!("Could not wait on history.db: {e}"))?;
            conn.execute("VACUUM INTO ?1", [dst_str])
                .map_err(|e| format!("Could not snapshot history.db: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&db_dst, fs::Permissions::from_mode(0o600));
            }
            included_history = true;
        }

        let manifest = BackupManifest {
            version: 1,
            created_at: Local::now().format("%Y-%m-%d %H:%M").to_string(),
            app_version: app_version.to_owned(),
            files: files.clone(),
            has_history: included_history,
        };
        uplook_cloud::write_private_json(&backup_dir, MANIFEST_FILE, &manifest)
            .map_err(|e| format!("Could not write backup manifest: {e}"))?;

        Ok(BackupReport {
            folder: backup_dir.clone(),
            files,
            included_history,
        })
    })();

    if res.is_err() {
        let _ = fs::remove_dir_all(&backup_dir);
    }
    res
}

/// Inspect and validate a backup folder before asking the user to restore it.
pub fn inspect_backup(backup_dir: &Path) -> Result<BackupPreview, String> {
    let dir_meta = fs::symlink_metadata(backup_dir)
        .map_err(|_| "That backup folder was not found.".to_owned())?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err("That backup path is not a regular folder.".into());
    }
    let manifest_path = backup_dir.join(MANIFEST_FILE);
    let file = open_nofollow(&manifest_path)
        .map_err(|_| "This folder does not contain an Uplook backup manifest.".to_owned())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() || meta.len() > 256 * 1024 {
        return Err("The backup manifest is invalid.".into());
    }
    let mut buf = String::new();
    file.take(256 * 1024)
        .read_to_string(&mut buf)
        .map_err(|e| format!("Could not read backup manifest: {e}"))?;
    let manifest: BackupManifest = serde_json::from_str(&buf)
        .map_err(|e| format!("The backup manifest could not be read: {e}"))?;
    for name in &manifest.files {
        if !BACKUP_SETTINGS_FILES.contains(&name.as_str()) {
            return Err(format!("Backup lists an unexpected file: {name}"));
        }
    }
    let db_path = backup_dir.join("history.db");
    let has_history = manifest.has_history
        && fs::symlink_metadata(&db_path)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file());
    Ok(BackupPreview {
        folder: backup_dir.to_path_buf(),
        created_at: manifest.created_at,
        app_version: manifest.app_version,
        files: manifest.files,
        has_history,
    })
}

fn clear_dir(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(path);
        } else {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// Restore a validated backup into `dst_folder`. Refuses while the background recorder is running.
/// Never modifies or replaces the saved Starlink `login`.
pub fn restore_backup(
    backup_dir: &Path,
    dst_folder: &Path,
    include_history: bool,
) -> Result<BackupReport, String> {
    let _recorder_lock = crate::record::try_lock_recorder(dst_folder)?;
    let preview = inspect_backup(backup_dir)?;
    fs::create_dir_all(dst_folder).map_err(|e| e.to_string())?;

    let staging = dst_folder.join(".restore-staging");
    let rollback = dst_folder.join(".restore-rollback");
    clear_dir(&staging);
    clear_dir(&rollback);
    create_private_dir(&staging)?;
    if let Err(e) = create_private_dir(&rollback) {
        let _ = fs::remove_dir_all(&staging);
        return Err(e);
    }

    let res = (|| -> Result<BackupReport, String> {
        let mut staged_files = Vec::new();
        for name in &preview.files {
            if !BACKUP_SETTINGS_FILES.contains(&name.as_str()) {
                return Err(format!("Backup lists an unexpected file: {name}"));
            }
            let src = backup_dir.join(name);
            let dst = staging.join(name);
            copy_bounded(&src, &dst, MAX_BACKUP_JSON_BYTES, name)?;
            validate_json_file(&dst, name)?;
            staged_files.push(name.clone());
        }

        let mut restored_history = false;
        if include_history && preview.has_history {
            let src = backup_dir.join("history.db");
            let dst = staging.join("history.db");
            copy_bounded(&src, &dst, MAX_BACKUP_DB_BYTES, "history.db")?;
            validate_sqlite_file(&dst)?;
            restored_history = true;
        }

        let mut to_install: Vec<String> = Vec::with_capacity(staged_files.len() + 1);
        if restored_history {
            to_install.push("history.db".into());
        }
        to_install.extend(staged_files.iter().cloned());

        let mut backed_up: Vec<String> = Vec::new();
        let mut installed: Vec<String> = Vec::new();
        let swap = (|| -> Result<(), String> {
            for name in &to_install {
                let target = dst_folder.join(name);
                if fs::symlink_metadata(&target).is_ok() {
                    fs::rename(&target, rollback.join(name))
                        .map_err(|e| format!("Could not prepare {name} for restore: {e}"))?;
                    backed_up.push(name.clone());
                }
                fs::rename(staging.join(name), &target)
                    .map_err(|e| format!("Could not install {name}: {e}"))?;
                installed.push(name.clone());
            }
            Ok(())
        })();

        if let Err(err) = swap {
            for name in installed.iter().rev() {
                if !backed_up.contains(name) {
                    let _ = fs::remove_file(dst_folder.join(name));
                }
            }
            for name in backed_up.iter().rev() {
                let _ = fs::rename(rollback.join(name), dst_folder.join(name));
            }
            return Err(err);
        }

        if restored_history {
            // Remove stale WAL/SHM only after the new history.db is safely in place.
            let _ = fs::remove_file(dst_folder.join("history.db-wal"));
            let _ = fs::remove_file(dst_folder.join("history.db-shm"));
        }

        Ok(BackupReport {
            folder: backup_dir.to_path_buf(),
            files: staged_files,
            included_history: restored_history,
        })
    })();

    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_dir_all(&rollback);
    res
}
