//! Offline Drives Inventory: takes compact searchable snapshots of removable/external drives
//! (or any folder) and stores them in `%LOCALAPPDATA%\rustyfiles\offline_drives.json` so files on
//! unplugged USB/external disks can still be located instantly.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfflineEntry {
    pub rel_path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveSnapshot {
    pub id: String,
    pub label: String,
    pub root: String,
    pub captured_unix: i64,
    pub total_files: usize,
    pub total_bytes: u64,
    pub entries: Vec<OfflineEntry>,
}

#[derive(Debug, Clone)]
pub struct OfflineHit {
    pub drive_label: String,
    pub drive_root: String,
    pub rel_path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    snapshots: Vec<DriveSnapshot>,
}

fn store_path() -> anyhow::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA no disponible"))?;
    Ok(base.join("rustyfiles").join("offline_drives.json"))
}

fn load_from(path: &Path) -> StoreFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_to(path: &Path, store: &StoreFile) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let bytes = serde_json::to_vec(store)?;
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Walks `root` up to `max_entries` (default 150,000) skipping noisy system folders and persists the snapshot.
pub fn capture_snapshot(root: &Path, label: &str) -> anyhow::Result<DriveSnapshot> {
    let store_file = store_path()?;
    capture_snapshot_into(root, label, &store_file, 150_000)
}

pub(crate) fn capture_snapshot_into(root: &Path, label: &str, store_file: &Path, max_entries: usize) -> anyhow::Result<DriveSnapshot> {
    anyhow::ensure!(root.is_dir(), "La ruta no existe o no es una carpeta.");
    let mut entries = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut total_files = 0usize;
    let mut total_bytes = 0u64;

    while let Some(dir) = stack.pop() {
        if entries.len() >= max_entries {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for item in rd.flatten() {
            if entries.len() >= max_entries {
                break;
            }
            let p = item.path();
            let name = item.file_name();
            let name_s = name.to_string_lossy();
            if name_s.eq_ignore_ascii_case("$RECYCLE.BIN") || name_s.eq_ignore_ascii_case("System Volume Information") {
                continue;
            }
            let Ok(meta) = item.metadata() else { continue };
            let is_dir = meta.is_dir();
            let size = if is_dir { 0 } else { meta.len() };
            let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().into_owned();
            if !is_dir {
                total_files += 1;
                total_bytes = total_bytes.saturating_add(size);
            } else if !meta.file_type().is_symlink() {
                stack.push(p);
            }
            entries.push(OfflineEntry { rel_path: rel, is_dir, size });
        }
    }

    let root_str = root.to_string_lossy().into_owned();
    let id = root_str.trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let now = chrono::Utc::now().timestamp();
    let snap = DriveSnapshot {
        id: id.clone(),
        label: if label.trim().is_empty() { root_str.clone() } else { label.trim().to_string() },
        root: root_str,
        captured_unix: now,
        total_files,
        total_bytes,
        entries,
    };

    let mut store = load_from(store_file);
    store.snapshots.retain(|s| s.id != id);
    store.snapshots.push(snap.clone());
    save_to(store_file, &store)?;
    Ok(snap)
}

/// Lists saved offline drive snapshots (metadata + entries).
pub fn list_snapshots() -> Vec<DriveSnapshot> {
    store_path().map(|p| load_from(&p).snapshots).unwrap_or_default()
}

/// Deletes a saved offline snapshot by `id`.
pub fn delete_snapshot(id: &str) -> anyhow::Result<()> {
    let path = store_path()?;
    let mut store = load_from(&path);
    store.snapshots.retain(|s| s.id != id);
    save_to(&path, &store)
}

/// Case-insensitive substring search across every saved offline drive snapshot.
pub fn search_offline(query: &str, limit: usize) -> Vec<OfflineHit> {
    let Ok(path) = store_path() else { return Vec::new() };
    search_offline_in(&path, query, limit)
}

pub(crate) fn search_offline_in(store_file: &Path, query: &str, limit: usize) -> Vec<OfflineHit> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || limit == 0 {
        return Vec::new();
    }
    let store = load_from(store_file);
    let mut hits = Vec::new();
    for snap in &store.snapshots {
        for e in &snap.entries {
            if e.rel_path.to_lowercase().contains(&needle) {
                hits.push(OfflineHit {
                    drive_label: snap.label.clone(),
                    drive_root: snap.root.clone(),
                    rel_path: e.rel_path.clone(),
                    is_dir: e.is_dir,
                    size: e.size,
                });
                if hits.len() >= limit {
                    return hits;
                }
            }
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_and_searches_unplugged_drive_snapshot() {
        let dir = std::env::temp_dir().join(format!("rf-offline-drv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fake_usb = dir.join("USB_BACKUP");
        std::fs::create_dir_all(fake_usb.join("Fotos")).unwrap();
        std::fs::write(fake_usb.join("Fotos").join("vacaciones_2026.jpg"), b"12345").unwrap();
        let db = dir.join("offline_drives.json");

        let snap = capture_snapshot_into(&fake_usb, "USB Respaldo", &db, 1000).unwrap();
        assert_eq!(snap.total_files, 1);
        assert_eq!(snap.total_bytes, 5);
        // Simulate unplugging the drive by deleting the source folder
        std::fs::remove_dir_all(&fake_usb).unwrap();

        let hits = search_offline_in(&db, "vacaciones", 50);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].drive_label, "USB Respaldo");
        assert!(hits[0].rel_path.ends_with("vacaciones_2026.jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
