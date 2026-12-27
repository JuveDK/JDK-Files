//! Best-effort extraction of safe protocol actions and launch URIs from Windows' notification
//! database (`wpndatabase.db-wal` / `wpndatabase.db`) for unpackaged apps.
//!
//! WHY: WinRT's `UserNotificationListener` exposes text elements (`ToastGeneric`), not `<actions>`
//! buttons or `<toast launch="...">` attributes. Windows stores the full XML payload of recent
//! toasts in `%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db-wal` (and flushes them
//! to `wpndatabase.db`). By reading the tail of those files in shared read-only mode
//! (`FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`, never locking Windows) and scanning
//! `<toast ...>...</toast>` fragments with `roxmltree`, we can surface safe protocol actions
//! (`https://`, `http://`, `ms-settings:`, `mailto:`, etc.) directly on Rustyfiles' floating banner.
//!
//! PRIVACY: Notification texts and XML payloads are NEVER logged or persisted to disk.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

/// A clickable protocol action extracted from a toast's XML `<actions>` block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastAction {
    pub label: String,
    pub protocol_uri: String,
}

/// Extracted protocol links for a toast: an optional top-level `launch` URI and up to 3 action buttons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToastLinks {
    pub launch_uri: Option<String>,
    pub actions: Vec<ToastAction>,
}

/// Maximum tail bytes scanned per database file (keeps lookups <2 ms in RAM).
const MAX_SCAN_BYTES: u64 = 512 * 1024;
const MAX_ACTIONS: usize = 3;
const MAX_LABEL_CHARS: usize = 32;

/// Win32 share flags: read + write + delete so Windows' notification service is never blocked.
const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;

/// Allowed non-executable URI schemes for one-click toast actions.
pub fn is_safe_protocol_uri(raw: &str) -> bool {
    let s = raw.trim();
    if s.len() < 4 || s.len() > 2048 || s.chars().any(|c| c.is_control()) {
        return false;
    }
    let Some((scheme, rest)) = s.split_once(':') else { return false };
    if rest.is_empty() {
        return false;
    }
    let lower = scheme.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "https" | "http" | "mailto" | "ms-settings" | "ms-windows-store" | "whatsapp" | "tg" | "discord" | "slack" | "msteams" | "spotify"
    )
}

/// Parses a single `<toast>...</toast>` XML snippet and returns safe protocol links if present.
pub fn parse_toast_xml_links(xml: &str) -> ToastLinks {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return ToastLinks::default();
    };
    let root = doc.root_element();
    if !root.has_tag_name("toast") {
        return ToastLinks::default();
    }

    let mut out = ToastLinks::default();
    let launch_is_proto = root
        .attribute("activationType")
        .is_some_and(|v| v.eq_ignore_ascii_case("protocol"));
    if let Some(launch) = root.attribute("launch") {
        let trimmed = launch.trim();
        if (launch_is_proto || trimmed.starts_with("https://") || trimmed.starts_with("http://") || trimmed.starts_with("ms-settings:"))
            && is_safe_protocol_uri(trimmed)
        {
            out.launch_uri = Some(trimmed.to_string());
        }
    }

    for node in root.descendants() {
        if out.actions.len() >= MAX_ACTIONS {
            break;
        }
        if !node.has_tag_name("action") {
            continue;
        }
        let Some(args) = node.attribute("arguments").map(str::trim) else { continue };
        let Some(label) = node.attribute("content").map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let is_proto = node
            .attribute("activationType")
            .is_some_and(|v| v.eq_ignore_ascii_case("protocol"));
        if (is_proto || args.starts_with("https://") || args.starts_with("http://") || args.starts_with("ms-settings:"))
            && is_safe_protocol_uri(args)
        {
            let short_label: String = label.chars().take(MAX_LABEL_CHARS).collect();
            if !out.actions.iter().any(|a| a.protocol_uri == args) {
                out.actions.push(ToastAction { label: short_label, protocol_uri: args.to_string() });
            }
        }
    }
    out
}

/// Scans raw bytes (e.g. a WAL or SQLite page slice) for `<toast ...>...</toast>` payloads matching
/// `needle` (non-empty title or body fragment) from newest (end of buffer) to oldest, returning the
/// first matching toast's safe protocol links.
pub fn find_links_in_bytes(bytes: &[u8], needle: &str) -> ToastLinks {
    let needle = needle.trim();
    if needle.len() < 3 {
        return ToastLinks::default();
    }
    let text = String::from_utf8_lossy(bytes);
    let mut search_end = text.len();
    // Walk backwards so the most recent WAL frame wins.
    while let Some(end_rel) = text[..search_end].rfind("</toast>") {
        let end_abs = end_rel + "</toast>".len();
        let start_abs = match text[..end_rel].rfind("<toast") {
            Some(s) => s,
            None => break,
        };
        let snippet = &text[start_abs..end_abs];
        if snippet.len() <= 16_384 && snippet.contains(needle) {
            let links = parse_toast_xml_links(snippet);
            if links.launch_uri.is_some() || !links.actions.is_empty() {
                return links;
            }
        }
        search_end = start_abs;
    }
    ToastLinks::default()
}

/// Looks up safe protocol actions for a recently arrived toast in Windows' notification folder.
pub fn lookup_links(notifications_dir: &Path, title: &str, body: &str) -> ToastLinks {
    let primary = title.trim();
    let fallback = body.lines().map(str::trim).find(|l| l.len() >= 4).unwrap_or("");
    let needle = if primary.len() >= 3 { primary } else { fallback };
    if needle.len() < 3 {
        return ToastLinks::default();
    }
    for name in ["wpndatabase.db-wal", "wpndatabase.db"] {
        let path = notifications_dir.join(name);
        if let Some(buf) = read_tail_shared(&path, MAX_SCAN_BYTES) {
            let links = find_links_in_bytes(&buf, needle);
            if links.launch_uri.is_some() || !links.actions.is_empty() {
                return links;
            }
        }
    }
    ToastLinks::default()
}

fn read_tail_shared(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let mut file = OpenOptions::new().read(true).share_mode(SHARE_ALL).open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let start = len.saturating_sub(max_bytes);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf).ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_protocol_actions_and_launch_uri_while_rejecting_unsafe_schemes() {
        let xml = r#"<toast activationType="protocol" launch="https://github.com/Koimsurai/Arke">
            <visual><binding template="ToastGeneric"><text>New Release</text><text>v1.4 is out</text></binding></visual>
            <actions>
                <action content="Ver cambios" activationType="protocol" arguments="https://github.com/Koimsurai/Arke/releases" />
                <action content="Abrir Ajustes" activationType="protocol" arguments="ms-settings:notifications" />
                <action content="Ejecutar" activationType="protocol" arguments="file:///C:/Windows/System32/cmd.exe" />
                <action content="Interno" activationType="foreground" arguments="reply_id=42" />
            </actions>
        </toast>"#;
        let links = parse_toast_xml_links(xml);
        assert_eq!(links.launch_uri.as_deref(), Some("https://github.com/Koimsurai/Arke"));
        assert_eq!(links.actions.len(), 2);
        assert_eq!(links.actions[0].label, "Ver cambios");
        assert_eq!(links.actions[0].protocol_uri, "https://github.com/Koimsurai/Arke/releases");
        assert_eq!(links.actions[1].protocol_uri, "ms-settings:notifications");
    }

    #[test]
    fn finds_newest_matching_toast_in_binary_wal_buffer() {
        let mut blob = Vec::new();
        blob.extend_from_slice(b"\x00\x01\xffSQLiteWAL");
        blob.extend_from_slice(br#"<toast><visual><binding template="ToastGeneric"><text>Alerta Build</text></binding></visual><actions><action content="Viejo" activationType="protocol" arguments="https://old.example" /></actions></toast>"#);
        blob.extend_from_slice(b"\x00\xfe\x12noise");
        blob.extend_from_slice(br#"<toast><visual><binding template="ToastGeneric"><text>Alerta Build</text></binding></visual><actions><action content="Nuevo" activationType="protocol" arguments="https://new.example" /></actions></toast>"#);
        let links = find_links_in_bytes(&blob, "Alerta Build");
        assert_eq!(links.actions.len(), 1);
        assert_eq!(links.actions[0].label, "Nuevo");
        assert_eq!(links.actions[0].protocol_uri, "https://new.example");
    }
}
