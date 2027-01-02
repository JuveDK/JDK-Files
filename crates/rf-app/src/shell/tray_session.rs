//! Session-scoped persistence of captured notification-area icons (`%LOCALAPPDATA%\rustyfiles\tray-session.json`).
//!
//! When the shell host restarts (after an update, deploy, or reload) while other programs are already running, programs that ignore
//! `TaskbarCreated` or run elevated (blocked by UIPI from receiving our broadcast) never resend `NIM_ADD`. Persisting the last known
//! icon table lets the new host re-seed every icon whose owner window and process are verified live on startup, while dead or rebooted
//! entries are dropped immediately before reaching the model.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rf_win::tray_wire::{IconKey, IconVersion, WireGuid};
use rf_win::trayhost::{IconBitmap, SeedIcon, Snapshot};
use serde::{Deserialize, Serialize};

const FILE: &str = "tray-session.json";
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct SessionFile {
    version: u32,
    icons: Vec<CachedIcon>,
}

#[derive(Serialize, Deserialize)]
struct CachedIcon {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    guid: Option<[u8; 16]>,
    hwnd: u32,
    uid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    callback: Option<u32>,
    version: u32,
    version_known: bool,
    tip: String,
    state: u32,
    owner_pid: u32,
    owner_exe: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<CachedBitmap>,
}

#[derive(Serialize, Deserialize)]
struct CachedBitmap {
    w: u32,
    h: u32,
    bgra_b64: String,
}

fn session_cache_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    crate::settings::local_data_dir().map(|d| d.join(FILE))
}

/// Loads cached icons from the default local data directory. Returns an empty list on missing/corrupt files.
pub fn load() -> Vec<SeedIcon> {
    let Some(path) = session_cache_path() else {
        return Vec::new();
    };
    load_from(&path)
}

/// Saves live icons from `snap` to the default local data directory atomically.
pub fn save(snap: &Snapshot) {
    let Some(path) = session_cache_path() else {
        return;
    };
    save_to(&path, snap);
}

fn load_from(path: &Path) -> Vec<SeedIcon> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(file) = serde_json::from_slice::<SessionFile>(&bytes) else {
        return Vec::new();
    };
    if file.version != VERSION {
        return Vec::new();
    }
    file.icons
        .into_iter()
        .filter(|c| c.owner_pid != 0 && c.hwnd != 0)
        .map(|c| {
            let key = match c.guid {
                Some(bytes) => IconKey::Guid(WireGuid(bytes)),
                None => IconKey::Wnd { hwnd: c.hwnd, uid: c.uid },
            };
            let image = c.image.and_then(|b| {
                let raw = decode_b64(&b.bgra_b64)?;
                IconBitmap::new(b.w, b.h, raw).map(Arc::new)
            });
            SeedIcon {
                key,
                hwnd: c.hwnd,
                uid: c.uid,
                callback: c.callback,
                version: IconVersion::from_raw(c.version).unwrap_or(IconVersion::V0),
                version_known: c.version_known,
                tip: c.tip,
                state: c.state,
                image,
                owner_pid: c.owner_pid,
                owner_exe: c.owner_exe,
            }
        })
        .collect()
}

fn save_to(path: &Path, snap: &Snapshot) {
    let icons: Vec<CachedIcon> = snap
        .icons
        .iter()
        .filter(|i| i.owner_pid != 0 && i.hwnd != 0)
        .map(|i| CachedIcon {
            guid: match i.key {
                IconKey::Guid(g) => Some(g.0),
                IconKey::Wnd { .. } => None,
            },
            hwnd: i.hwnd,
            uid: i.uid,
            callback: i.callback,
            version: i.version.raw(),
            version_known: i.version_known,
            tip: i.tip.clone(),
            state: i.state,
            owner_pid: i.owner_pid,
            owner_exe: i.owner_exe.clone(),
            image: i.image.as_ref().map(|b| CachedBitmap {
                w: b.width,
                h: b.height,
                bgra_b64: encode_b64(&b.bgra),
            }),
        })
        .collect();
    let payload = SessionFile { version: VERSION, icons };
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        log::debug!("tray session: cannot create cache dir: {e}");
        return;
    }
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, &bytes) {
        log::debug!("tray session: cannot write temp cache: {e}");
        return;
    }
    if std::fs::rename(&tmp, path).is_err() {
        if let Err(e) = std::fs::write(path, &bytes) {
            log::debug!("tray session: cannot update cache: {e}");
        }
        if let Err(e) = std::fs::remove_file(&tmp) {
            log::debug!("tray session: cannot remove temp cache: {e}");
        }
    }
}

const B64_ENC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_b64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ENC[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_ENC[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { B64_ENC[((triple >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64_ENC[(triple & 0x3F) as usize] as char } else { '=' });
    }
    out
}

fn b64_val(b: u8) -> Option<u32> {
    match b {
        b'A'..=b'Z' => Some(u32::from(b - b'A')),
        b'a'..=b'z' => Some(u32::from(b - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(b - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_b64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let v0 = b64_val(chunk[0])?;
        let v1 = b64_val(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if pad2 && !pad3 {
            return None;
        }
        let v2 = if pad2 { 0 } else { b64_val(chunk[2])? };
        let v3 = if pad3 { 0 } else { b64_val(chunk[3])? };
        let triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        out.push(((triple >> 16) & 0xFF) as u8);
        if !pad2 {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if !pad3 {
            out.push((triple & 0xFF) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rf_win::trayhost::{IconId, TrayIcon};

    fn unique_tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rf-tray-session-{}-{name}.json", std::process::id()))
    }

    #[test]
    fn base64_round_trips_all_lengths() {
        for len in 0..=17usize {
            let data: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let enc = encode_b64(&data);
            assert_eq!(decode_b64(&enc).as_deref(), Some(data.as_slice()), "len {len}");
        }
        assert!(decode_b64("abc").is_none());
        assert!(decode_b64("ab=a").is_none());
    }

    #[test]
    fn save_and_load_round_trip_guid_and_wnd_icons_with_pixels() {
        let path = unique_tmp("rt");
        let _ = std::fs::remove_file(&path);
        let guid = WireGuid::from_parts(0x11223344, 0x5566, 0x7788, [1, 2, 3, 4, 5, 6, 7, 8]);
        let bmp = Arc::new(IconBitmap::new(2, 2, vec![10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 1, 2, 3, 255]).unwrap());
        let snap = Snapshot {
            generation: 5,
            icons: vec![
                TrayIcon {
                    id: IconId(1),
                    key: IconKey::Guid(guid),
                    hwnd: 0x1004,
                    uid: 7,
                    callback: Some(0x8001),
                    version: IconVersion::V4,
                    version_known: true,
                    tip: "FirewallX".into(),
                    state: 0,
                    image: Some(bmp.clone()),
                    owner_pid: 7644,
                    owner_exe: "firewallx-tray.exe".into(),
                    added_seq: 1,
                    generation: 5,
                    image_generation: 1,
                    balloon: None,
                },
                TrayIcon {
                    id: IconId(2),
                    key: IconKey::Wnd { hwnd: 0x2008, uid: 1 },
                    hwnd: 0x2008,
                    uid: 1,
                    callback: Some(0x0405),
                    version: IconVersion::V0,
                    version_known: false,
                    tip: "WisprMEMORIAx".into(),
                    state: 0,
                    image: None,
                    owner_pid: 10040,
                    owner_exe: "wispr_memoriax.exe".into(),
                    added_seq: 2,
                    generation: 5,
                    image_generation: 0,
                    balloon: None,
                },
                // Zero-PID entries must be skipped
                TrayIcon {
                    id: IconId(3),
                    key: IconKey::Wnd { hwnd: 0x3000, uid: 1 },
                    hwnd: 0x3000,
                    uid: 1,
                    callback: None,
                    version: IconVersion::V0,
                    version_known: true,
                    tip: "Dead".into(),
                    state: 0,
                    image: None,
                    owner_pid: 0,
                    owner_exe: String::new(),
                    added_seq: 3,
                    generation: 5,
                    image_generation: 0,
                    balloon: None,
                },
            ],
        };
        save_to(&path, &snap);
        let seeds = load_from(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(seeds.len(), 2);
        assert_eq!(seeds[0].key, IconKey::Guid(guid));
        assert_eq!(seeds[0].version, IconVersion::V4);
        assert_eq!(seeds[0].image.as_deref(), Some(bmp.as_ref()));
        assert_eq!(seeds[0].owner_pid, 7644);
        assert_eq!(seeds[1].key, IconKey::Wnd { hwnd: 0x2008, uid: 1 });
        assert_eq!(seeds[1].callback, Some(0x0405));
        assert!(seeds[1].image.is_none());
    }

    #[test]
    fn corrupt_or_missing_file_returns_empty() {
        let path = unique_tmp("corrupt");
        std::fs::write(&path, b"{not valid json").expect("write corrupt fixture");
        assert!(load_from(&path).is_empty());
        let _ = std::fs::remove_file(&path);
        assert!(load_from(&path).is_empty());
    }
}
