//! Best-effort extraction of toast launch payloads and actions from Windows' notification
//! database (`wpndatabase.db-wal` / `wpndatabase.db`) for unpackaged apps.
//!
//! WHY: WinRT's `UserNotificationListener` exposes text elements (`ToastGeneric`), not `<actions>`
//! buttons or `<toast launch="...">` attributes. Windows stores the full XML payload of recent
//! toasts in `%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db-wal` (and flushes them
//! to `wpndatabase.db`). Reading the tail of those files in shared read-only mode
//! (`FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`, never locking Windows) and scanning
//! `<toast ...>...</toast>` fragments with `roxmltree` lets us:
//! - extract `<toast launch="...">` arguments so JDK-Files can invoke the app's native Windows
//!   `INotificationActivationCallback` COM handler (focusing the exact project/conversation in
//!   Antigravity/VS Code/Electron, or the exact profile/tab in Opera/Chrome/Edge),
//! - surface safe protocol actions (`https://`, `http://`, `ms-settings:`, `mailto:`, etc.) and
//!   foreground action buttons directly on floating banners.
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

/// A clickable foreground action button extracted from a toast's XML `<actions>` block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastForegroundAction {
    pub label: String,
    pub arguments: String,
}

/// Extracted activation metadata for a toast: an optional safe protocol `launch` URI, an optional
/// raw foreground `launch` payload for native COM / UWP activation, and up to 3 action buttons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToastLinks {
    pub launch_uri: Option<String>,
    pub launch_args: Option<String>,
    pub actions: Vec<ToastAction>,
    pub foreground_actions: Vec<ToastForegroundAction>,
}

impl ToastLinks {
    /// Whether any activation payload or clickable action was extracted.
    pub fn has_any(&self) -> bool {
        self.launch_uri.is_some()
            || self.launch_args.is_some()
            || !self.actions.is_empty()
            || !self.foreground_actions.is_empty()
    }
}

/// Maximum tail bytes scanned per database file (keeps lookups fast while covering history toasts).
const MAX_SCAN_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SNIPPET_BYTES: usize = 32_768;
const MAX_LAUNCH_ARGS_LEN: usize = 4096;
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
        "https"
            | "http"
            | "mailto"
            | "ms-settings"
            | "ms-windows-store"
            | "whatsapp"
            | "tg"
            | "discord"
            | "slack"
            | "msteams"
            | "teams"
            | "spotify"
            | "antigravity"
            | "vscode"
            | "vscode-insiders"
            | "cursor"
            | "notion"
            | "linear"
            | "obsidian"
            | "steam"
    )
}

fn is_implicit_protocol_uri(trimmed: &str) -> bool {
    trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("ms-settings:")
        || trimmed.starts_with("mailto:")
}

fn clean_launch_args(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_LAUNCH_ARGS_LEN {
        return None;
    }
    if trimmed.chars().any(|c| c == '\0') {
        return None;
    }
    Some(trimmed.to_string())
}

fn parse_toast_doc_links(doc: &roxmltree::Document<'_>) -> ToastLinks {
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
        if (launch_is_proto || is_implicit_protocol_uri(trimmed)) && is_safe_protocol_uri(trimmed) {
            out.launch_uri = Some(trimmed.to_string());
        } else if !launch_is_proto {
            out.launch_args = clean_launch_args(trimmed);
        }
    }

    collect_actions(root, &mut out);
    out
}

fn collect_actions(root: roxmltree::Node<'_, '_>, out: &mut ToastLinks) {
    for node in root.descendants() {
        if !node.has_tag_name("action") {
            continue;
        }
        let Some(args) = node.attribute("arguments").map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let Some(label) = node.attribute("content").map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let act_type = node.attribute("activationType").unwrap_or("foreground");
        let is_proto = act_type.eq_ignore_ascii_case("protocol");
        let short_label: String = label.chars().take(MAX_LABEL_CHARS).collect();

        if (is_proto || is_implicit_protocol_uri(args)) && is_safe_protocol_uri(args) {
            if out.actions.len() < MAX_ACTIONS && !out.actions.iter().any(|a| a.protocol_uri == args) {
                out.actions.push(ToastAction { label: short_label, protocol_uri: args.to_string() });
            }
        } else if act_type.eq_ignore_ascii_case("foreground")
            && out.foreground_actions.len() < MAX_ACTIONS
            && let Some(clean_args) = clean_launch_args(args)
            && !out.foreground_actions.iter().any(|a| a.arguments == clean_args)
        {
            out.foreground_actions.push(ToastForegroundAction { label: short_label, arguments: clean_args });
        }
    }
}

/// Parses a single `<toast>...</toast>` XML snippet and returns activation payloads and safe links.
pub fn parse_toast_xml_links(xml: &str) -> ToastLinks {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return ToastLinks::default();
    };
    parse_toast_doc_links(&doc)
}

fn extract_doc_texts(doc: &roxmltree::Document<'_>) -> (String, String) {
    let mut texts = doc
        .root_element()
        .descendants()
        .filter(|n| n.has_tag_name("text"))
        .filter_map(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let title = texts.next().unwrap_or_default().to_string();
    let body = texts.collect::<Vec<_>>().join("\n");
    (title, body)
}

fn norm_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn text_matches_prefix(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// Scores how well a parsed toast XML's `<text>` elements match the expected `(title, body)`.
/// Higher is better: 3 = exact title + body match, 2 = title + body line match, 1 = title or body only.
fn match_tier(xml_title: &str, xml_body: &str, target_title: &str, target_body: &str) -> u8 {
    let xt = norm_text(xml_title);
    let xb = norm_text(xml_body);
    let tt = norm_text(target_title);
    let tb = norm_text(target_body);

    let title_exact = !tt.is_empty() && text_matches_prefix(&xt, &tt);
    let body_exact = !tb.is_empty() && text_matches_prefix(&xb, &tb);

    if title_exact && (tb.is_empty() || body_exact) {
        return 3;
    }
    let body_line_hit = !tb.is_empty()
        && target_body
            .lines()
            .map(norm_text)
            .filter(|l| l.len() >= 4)
            .any(|l| xb.contains(&l) || xt.contains(&l));
    if title_exact && body_line_hit {
        return 2;
    }
    if title_exact || body_exact {
        return 1;
    }
    if !tt.is_empty() && tt.len() >= 4 && (xt.contains(&tt) || xb.contains(&tt)) {
        return 1;
    }
    if body_line_hit {
        return 1;
    }
    0
}

/// Scans raw bytes (e.g. a WAL or SQLite page slice) for `<toast ...>...</toast>` payloads matching
/// `title` and `body` from newest (end of buffer) to oldest, preferring exact title + body matches
/// so simultaneous notifications from the same app (e.g. multiple Antigravity projects) each bind
/// to their own `<toast launch="...">` payload.
pub fn find_links_in_bytes_exact(bytes: &[u8], title: &str, body: &str) -> ToastLinks {
    let primary = title.trim();
    let fallback = body.lines().map(str::trim).find(|l| l.len() >= 3).unwrap_or("");
    if primary.len() < 2 && fallback.len() < 3 {
        return ToastLinks::default();
    }

    let text = String::from_utf8_lossy(bytes);
    let mut search_end = text.len();
    let mut best: Option<(u8, ToastLinks)> = None;

    while let Some(end_rel) = text[..search_end].rfind("</toast>") {
        let end_abs = end_rel + "</toast>".len();
        let Some(start_abs) = text[..end_rel].rfind("<toast") else { break };
        let snippet = &text[start_abs..end_abs];
        search_end = start_abs;

        if snippet.len() > MAX_SNIPPET_BYTES {
            continue;
        }
        let Ok(doc) = roxmltree::Document::parse(snippet) else { continue };
        let (xt, xb) = extract_doc_texts(&doc);
        let tier = match_tier(&xt, &xb, title, body);
        if tier == 0 {
            continue;
        }
        let links = parse_toast_doc_links(&doc);
        if !links.has_any() {
            continue;
        }
        if tier == 3 {
            return links;
        }
        if best.as_ref().is_none_or(|(b, _)| tier > *b) {
            best = Some((tier, links));
        }
    }
    best.map(|(_, links)| links).unwrap_or_default()
}

/// Convenience wrapper scanning for a single needle (used by legacy callers and unit tests).
pub fn find_links_in_bytes(bytes: &[u8], needle: &str) -> ToastLinks {
    find_links_in_bytes_exact(bytes, needle, "")
}

/// Looks up activation metadata and safe actions for a toast in Windows' notification folder.
pub fn lookup_links(notifications_dir: &Path, title: &str, body: &str) -> ToastLinks {
    if title.trim().len() < 2 && body.trim().len() < 3 {
        return ToastLinks::default();
    }
    for name in ["wpndatabase.db-wal", "wpndatabase.db"] {
        let path = notifications_dir.join(name);
        if let Some(buf) = read_tail_shared(&path, MAX_SCAN_BYTES) {
            let links = find_links_in_bytes_exact(&buf, title, body);
            if links.has_any() {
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
        assert_eq!(links.launch_args, None);
        assert_eq!(links.actions.len(), 2);
        assert_eq!(links.actions[0].label, "Ver cambios");
        assert_eq!(links.actions[0].protocol_uri, "https://github.com/Koimsurai/Arke/releases");
        assert_eq!(links.actions[1].protocol_uri, "ms-settings:notifications");
        assert_eq!(links.foreground_actions.len(), 1);
        assert_eq!(links.foreground_actions[0].label, "Interno");
        assert_eq!(links.foreground_actions[0].arguments, "reply_id=42");
    }

    #[test]
    fn extracts_foreground_launch_args_for_electron_and_chromium_toasts() {
        let electron = r#"<toast launch="type=click&amp;tag=13017731479522197485">
            <visual><binding template="ToastGeneric"><text>Antigravity</text><text>NEUTRO terminó la compilación</text></binding></visual>
        </toast>"#;
        let l1 = parse_toast_xml_links(electron);
        assert_eq!(l1.launch_uri, None);
        assert_eq!(l1.launch_args.as_deref(), Some("type=click&tag=13017731479522197485"));

        let chromium = r#"<toast launch="0|1|Default|OperaSoftware.OperaWebBrowser.1783385242|0|https://web.whatsapp.com/|n#abc">
            <visual><binding template="ToastGeneric"><text>WhatsApp</text><text>Nuevo mensaje</text></binding></visual>
        </toast>"#;
        let l2 = parse_toast_xml_links(chromium);
        assert_eq!(l2.launch_uri, None);
        assert_eq!(
            l2.launch_args.as_deref(),
            Some("0|1|Default|OperaSoftware.OperaWebBrowser.1783385242|0|https://web.whatsapp.com/|n#abc")
        );
    }

    #[test]
    fn disambiguates_same_title_notifications_by_body_for_multiple_projects() {
        let mut blob = Vec::new();
        blob.extend_from_slice(br#"<toast launch="type=click&amp;tag=111"><visual><binding template="ToastGeneric"><text>Tarea completada</text><text>Proyecto NEUTRO listo</text></binding></visual></toast>"#);
        blob.extend_from_slice(b"\x00\xff\x11");
        blob.extend_from_slice(br#"<toast launch="type=click&amp;tag=222"><visual><binding template="ToastGeneric"><text>Tarea completada</text><text>Proyecto Linter-IA listo</text></binding></visual></toast>"#);

        let a = find_links_in_bytes_exact(&blob, "Tarea completada", "Proyecto NEUTRO listo");
        let b = find_links_in_bytes_exact(&blob, "Tarea completada", "Proyecto Linter-IA listo");
        assert_eq!(a.launch_args.as_deref(), Some("type=click&tag=111"));
        assert_eq!(b.launch_args.as_deref(), Some("type=click&tag=222"));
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
