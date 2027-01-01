//! Shared, persistent history of recently closed tabs and closed tab groups
//! (`%LOCALAPPDATA%\rustyfiles\closed_tabs.json`).
//!
//! Shared across all open JDK-Files windows so closing a tab, a batch of tabs,
//! or an entire secondary window can be restored immediately from any window.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
pub use rf_core::closed_tabs::{
    ClosedGroupKind, ClosedTab, ClosedTabGroup, ClosedTabsHistory, compact_path, relative_time_es,
};

const FILE: &str = "closed_tabs.json";
const SAVE_DEBOUNCE: Duration = Duration::from_millis(600);

#[derive(Default)]
struct Store {
    history: ClosedTabsHistory,
    loaded: bool,
    loaded_mtime: Option<SystemTime>,
    save_pending: bool,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store::default()));

fn storage_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    crate::settings::local_data_dir().map(|d| d.join(FILE))
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn ensure_closed_tabs_loaded(st: &mut Store) {
    let Some(path) = storage_path() else {
        st.loaded = true;
        return;
    };
    let disk_mtime = file_mtime(&path);
    if st.loaded {
        // Reload if another JDK-Files process updated `closed_tabs.json` on disk.
        if st.save_pending || disk_mtime.is_none() || disk_mtime == st.loaded_mtime {
            return;
        }
    }
    st.loaded = true;
    st.loaded_mtime = disk_mtime;
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(mut parsed) = serde_json::from_slice::<ClosedTabsHistory>(&bytes)
    {
        parsed.normalize_after_load();
        st.history = parsed;
    }
}

fn schedule_save(st: &mut Store) {
    if cfg!(test) || st.save_pending {
        return;
    }
    st.save_pending = true;
    let _ = std::thread::Builder::new()
        .name("rf-closed-tabs-save".into())
        .spawn(|| {
            std::thread::sleep(SAVE_DEBOUNCE);
            flush_to_disk();
        });
}

fn flush_to_disk() {
    let snapshot = {
        let mut st = STORE.lock();
        st.save_pending = false;
        st.history.clone()
    };
    let Some(path) = storage_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(&snapshot) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &bytes).is_ok() {
            if std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::rename(&tmp, &path);
            }
            let mtime = file_mtime(&path);
            STORE.lock().loaded_mtime = mtime;
        }
    }
}

pub fn is_empty() -> bool {
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    st.history.is_empty()
}

pub fn group_count() -> usize {
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    st.history.len()
}

pub fn latest() -> Option<ClosedTabGroup> {
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    st.history.latest().cloned()
}

pub fn snapshot() -> Vec<ClosedTabGroup> {
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    st.history.groups().to_vec()
}

pub fn record_single(tab: ClosedTab) {
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    st.history.push_single(tab, now_ms());
    schedule_save(&mut st);
}

pub fn record_group(kind: ClosedGroupKind, label: Option<String>, tabs: Vec<ClosedTab>) {
    if tabs.is_empty() {
        return;
    }
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    if st.history.push_group(kind, label, tabs, now_ms()).is_some() {
        schedule_save(&mut st);
    }
}

pub fn pop_latest() -> Option<ClosedTabGroup> {
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    let out = st.history.pop_latest();
    if out.is_some() {
        schedule_save(&mut st);
    }
    out
}

pub fn take_group(group_id: u64) -> Option<ClosedTabGroup> {
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    let out = st.history.take_group(group_id);
    if out.is_some() {
        schedule_save(&mut st);
    }
    out
}

pub fn take_tab(group_id: u64, tab_ix: usize) -> Option<ClosedTab> {
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    let out = st.history.take_tab(group_id, tab_ix);
    if out.is_some() {
        schedule_save(&mut st);
    }
    out
}

pub fn clear() {
    let mut st = STORE.lock();
    ensure_closed_tabs_loaded(&mut st);
    if !st.history.is_empty() {
        st.history.clear();
        schedule_save(&mut st);
    }
}
