use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use chrono::Utc;
use tokio::process::Command;

use crate::config::Config;

const SEVEN_DAYS: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60); // check hourly
const DEFAULT_RETENTION_COUNT: usize = 12;

/// Resolve the backup directory (`opentask-api/backup` when run from repo root,
/// `backup` when run from inside `opentask-api/` or `/app`, or `BACKUP_DIR` env var).
pub fn resolve_backup_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("BACKUP_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    if Path::new("opentask-api").is_dir() {
        PathBuf::from("opentask-api").join("backup")
    } else {
        PathBuf::from("backup")
    }
}

fn retention_count() -> usize {
    std::env::var("BACKUP_RETENTION_COUNT")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_RETENTION_COUNT)
}

/// Return the age of the newest `opentask_backup_*.sql` file in `dir`, if any.
pub fn latest_backup_age(dir: &Path) -> Option<Duration> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut newest: Option<SystemTime> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("opentask_backup_") && name.ends_with(".sql") {
            if let Ok(meta) = entry.metadata() {
                if let Ok(modified) = meta.modified() {
                    if newest.map_or(true, |cur| modified > cur) {
                        newest = Some(modified);
                    }
                }
            }
        }
    }

    newest.and_then(|t| SystemTime::now().duration_since(t).ok())
}

/// Remove older `opentask_backup_*.sql` files beyond `keep` most recent.
fn prune_old_backups(dir: &Path, keep: usize) {
    if keep == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_str()?;
            if !(name.starts_with("opentask_backup_") && name.ends_with(".sql")) {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();

    // Newest first
    files.sort_by(|a, b| b.0.cmp(&a.0));

    for (_, old_path) in files.into_iter().skip(keep) {
        if let Err(e) = std::fs::remove_file(&old_path) {
            tracing::warn!("Failed to prune old backup {}: {e}", old_path.display());
        } else {
            tracing::info!("Pruned old database backup: {}", old_path.display());
        }
    }
}

/// Execute `pg_dump` for the `opentask` schema into `backup_dir`.
pub async fn run_backup_once(config: &Config, backup_dir: &Path) -> anyhow::Result<PathBuf> {
    tokio::fs::create_dir_all(backup_dir).await?;

    let timestamp = Utc::now().format("%Y%m%d_%H%M%S");
    let final_path = backup_dir.join(format!("opentask_backup_{timestamp}.sql"));
    let tmp_path = backup_dir.join(format!("opentask_backup_{timestamp}.sql.tmp"));

    let output = Command::new("pg_dump")
        .arg(&config.database_url)
        .arg("--schema=opentask")
        .arg("--no-owner")
        .arg("--no-privileges")
        .arg("--format=plain")
        .arg("--file")
        .arg(&tmp_path)
        .output()
        .await?;

    if !output.status.success() {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("pg_dump failed ({}): {}", output.status, stderr.trim());
    }

    tokio::fs::rename(&tmp_path, &final_path).await?;
    prune_old_backups(backup_dir, retention_count());
    Ok(final_path)
}

/// Spawn a background worker that keeps a `.sql` backup of the `opentask` schema
/// up to date every 7 days inside `opentask-api/backup`.
pub fn spawn_backup_worker(config: Config) {
    tokio::spawn(async move {
        // Give startup DB initialization a moment to finish
        tokio::time::sleep(Duration::from_secs(30)).await;

        let backup_dir = resolve_backup_dir();
        if let Err(e) = tokio::fs::create_dir_all(&backup_dir).await {
            tracing::error!("Failed to create backup directory {}: {e}", backup_dir.display());
            return;
        }

        tracing::info!(
            "Database auto-backup worker started (dir={}, interval=7d)",
            backup_dir.display()
        );

        loop {
            let needs_backup = match latest_backup_age(&backup_dir) {
                None => true,
                Some(age) => age >= SEVEN_DAYS,
            };

            if needs_backup {
                match run_backup_once(&config, &backup_dir).await {
                    Ok(path) => {
                        tracing::info!("Scheduled 7-day database backup saved: {}", path.display());
                    }
                    Err(e) => {
                        tracing::error!("Scheduled database backup failed: {e}");
                    }
                }
            }

            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_backup_age_detects_recent_file() {
        let dir = std::env::temp_dir().join(format!("opentask_backup_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert!(latest_backup_age(&dir).is_none());

        let file = dir.join("opentask_backup_20261129_000000.sql");
        std::fs::write(&file, "-- test").unwrap();

        let age = latest_backup_age(&dir).expect("should find backup file");
        assert!(age < Duration::from_secs(60));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_old_backups_keeps_newest_n() {
        let dir = std::env::temp_dir().join(format!("opentask_prune_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        for i in 1..=4 {
            let file = dir.join(format!("opentask_backup_2026112{i}_000000.sql"));
            std::fs::write(&file, format!("-- {i}")).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }

        prune_old_backups(&dir, 2);

        let remaining: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert_eq!(remaining.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
