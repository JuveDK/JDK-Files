//! Closed tabs history grouped by close action (single tab or multi-tab batch/group).
//!
//! When a user closes one tab, reopening (`Ctrl+Shift+T`) restores just that tab.
//! When a user closes a group of tabs (Close other tabs, Close to left/right, Close all,
//! Close duplicates, Replace session, or closing a secondary window), all tabs from that
//! action are recorded as a single [`ClosedTabGroup`] in their original left-to-right order
//! so reopening restores the entire group at once — while still allowing individual tabs
//! inside any group to be inspected and reopened from the history menu.

use serde::{Deserialize, Serialize};

/// Maximum number of recent closed entries (single tabs or multi-tab groups) kept in history.
pub const MAX_CLOSED_GROUPS: usize = 25;

/// Snapshot of a closed tab, preserving dual-pane state and any custom tab title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedTab {
    /// Serialized location of the left (primary) pane (`""` for Home).
    pub left: String,
    /// Human-readable title captured when the tab was closed.
    pub title: String,
    /// Optional right pane `(serialized_location, right_was_active)` for split tabs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<(String, bool)>,
    /// Optional user-defined custom tab name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
}

impl ClosedTab {
    pub fn single(left: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            left: left.into(),
            title: title.into(),
            right: None,
            custom_name: None,
        }
    }

    /// Display name shown in menus and search: custom name if set, otherwise captured title.
    pub fn display_title(&self) -> &str {
        self.custom_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.title)
    }
}

/// Reason / batch origin for a closed tab group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosedGroupKind {
    Single,
    OtherTabs,
    LeftTabs,
    RightTabs,
    AllTabs,
    DuplicateTabs,
    ReplacedSession,
    ClosedWindow,
}

impl ClosedGroupKind {
    /// Human-readable Spanish label for group headers in menus and tooltips.
    pub fn label_es(self) -> &'static str {
        match self {
            Self::Single => "Pestaña cerrada",
            Self::OtherTabs => "Otras pestañas",
            Self::LeftTabs => "Pestañas a la izquierda",
            Self::RightTabs => "Pestañas a la derecha",
            Self::AllTabs => "Todas las pestañas",
            Self::DuplicateTabs => "Pestañas duplicadas",
            Self::ReplacedSession => "Sesión anterior",
            Self::ClosedWindow => "Ventana cerrada",
        }
    }
}

/// One history entry: either a single closed tab or a group of tabs closed together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedTabGroup {
    pub id: u64,
    pub kind: ClosedGroupKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Tabs in their original left-to-right visual order.
    pub tabs: Vec<ClosedTab>,
    /// Unix epoch timestamp in milliseconds when closed.
    #[serde(default)]
    pub closed_at_ms: i64,
}

impl ClosedTabGroup {
    /// True when this entry represents a multi-tab group (>1 tab).
    pub fn is_group(&self) -> bool {
        self.tabs.len() > 1
    }

    /// Number of tabs contained in this entry.
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// Primary display title for menus (group name for batches, tab title for singles).
    pub fn heading_es(&self) -> String {
        if self.is_group() {
            let base = self
                .label
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| self.kind.label_es());
            format!("{base} ({} pestañas)", self.tabs.len())
        } else if let Some(first) = self.tabs.first() {
            first.display_title().to_string()
        } else {
            self.kind.label_es().to_string()
        }
    }

    /// Compact summary of the first few tab titles in a group (e.g. "Descargas, Proyectos, +2").
    pub fn preview_summary(&self, max_names: usize) -> String {
        let shown: Vec<&str> = self
            .tabs
            .iter()
            .take(max_names.max(1))
            .map(ClosedTab::display_title)
            .collect();
        let remaining = self.tabs.len().saturating_sub(shown.len());
        if remaining > 0 {
            format!("{}, +{remaining}", shown.join(", "))
        } else {
            shown.join(", ")
        }
    }
}

/// Bounded LIFO stack of closed tab entries (most recent at index 0).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedTabsHistory {
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    groups: Vec<ClosedTabGroup>,
}

impl ClosedTabsHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Number of recorded history entries (single tabs + groups).
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    /// Total number of individual closed tabs across all stored entries.
    pub fn total_tabs(&self) -> usize {
        self.groups.iter().map(ClosedTabGroup::tab_count).sum()
    }

    /// Most recent entries first.
    pub fn groups(&self) -> &[ClosedTabGroup] {
        &self.groups
    }

    /// Most recently closed entry (single tab or group).
    pub fn latest(&self) -> Option<&ClosedTabGroup> {
        self.groups.first()
    }

    /// Records a single closed tab.
    pub fn push_single(&mut self, tab: ClosedTab, now_ms: i64) -> u64 {
        self.push_group(ClosedGroupKind::Single, None, vec![tab], now_ms)
            .unwrap_or(0)
    }

    /// Records one or more tabs closed together as a single history entry.
    ///
    /// Returns `None` when `tabs` is empty. If `tabs` has only 1 element and `kind`
    /// is a batch kind (other than `ClosedWindow`), it normalizes to `Single` so
    /// reopening and display stay concise.
    pub fn push_group(
        &mut self,
        kind: ClosedGroupKind,
        label: Option<String>,
        tabs: Vec<ClosedTab>,
        now_ms: i64,
    ) -> Option<u64> {
        if tabs.is_empty() {
            return None;
        }
        let normalized_kind = if tabs.len() == 1 && kind != ClosedGroupKind::ClosedWindow {
            ClosedGroupKind::Single
        } else {
            kind
        };
        let normalized_label = if tabs.len() == 1 { None } else { label };
        self.next_id = self.next_id.saturating_add(1).max(1);
        let id = self.next_id;
        self.groups.insert(
            0,
            ClosedTabGroup {
                id,
                kind: normalized_kind,
                label: normalized_label,
                tabs,
                closed_at_ms: now_ms,
            },
        );
        self.groups.truncate(MAX_CLOSED_GROUPS);
        Some(id)
    }

    /// Pops the most recently closed entry (either a single tab or an entire closed group).
    pub fn pop_latest(&mut self) -> Option<ClosedTabGroup> {
        if self.groups.is_empty() {
            None
        } else {
            Some(self.groups.remove(0))
        }
    }

    /// Removes and returns a specific group by `group_id`.
    pub fn take_group(&mut self, group_id: u64) -> Option<ClosedTabGroup> {
        let pos = self.groups.iter().position(|g| g.id == group_id)?;
        Some(self.groups.remove(pos))
    }

    /// Removes and returns a single tab from inside group `group_id`.
    ///
    /// If that was the last tab in the group, the group itself is removed.
    /// If only one tab remains in a batch group, its kind normalizes to `Single`.
    pub fn take_tab(&mut self, group_id: u64, tab_ix: usize) -> Option<ClosedTab> {
        let pos = self.groups.iter().position(|g| g.id == group_id)?;
        if tab_ix >= self.groups[pos].tabs.len() {
            return None;
        }
        let tab = self.groups[pos].tabs.remove(tab_ix);
        if self.groups[pos].tabs.is_empty() {
            self.groups.remove(pos);
        } else if self.groups[pos].tabs.len() == 1 {
            self.groups[pos].kind = ClosedGroupKind::Single;
            self.groups[pos].label = None;
        }
        Some(tab)
    }

    pub fn clear(&mut self) {
        self.groups.clear();
    }

    /// Cleans up after loading from disk: removes empty entries, caps size, and ensures unique monotonic IDs.
    pub fn normalize_after_load(&mut self) {
        self.groups.retain(|g| !g.tabs.is_empty());
        self.groups.truncate(MAX_CLOSED_GROUPS);
        let mut max_id = self.next_id;
        let mut seen = std::collections::HashSet::with_capacity(self.groups.len());
        for g in &mut self.groups {
            if g.id == 0 || !seen.insert(g.id) {
                max_id = max_id.saturating_add(1).max(1);
                g.id = max_id;
                seen.insert(g.id);
            } else if g.id > max_id {
                max_id = g.id;
            }
        }
        self.next_id = max_id;
    }
}

/// Formats a compact Spanish relative age string (e.g. `"ahora"`, `"hace 3 min"`, `"hace 2 h"`).
pub fn relative_time_es(closed_at_ms: i64, now_ms: i64) -> String {
    let diff_s = ((now_ms - closed_at_ms).max(0)) / 1000;
    if diff_s < 45 {
        "ahora".to_string()
    } else if diff_s < 3600 {
        format!("hace {} min", (diff_s / 60).max(1))
    } else if diff_s < 86_400 {
        format!("hace {} h", diff_s / 3600)
    } else {
        format!("hace {} d", diff_s / 86_400)
    }
}

/// Shortens a long path cleanly on UTF-8 character boundaries for menu hints.
pub fn compact_path(path: &str, max_chars: usize) -> String {
    if path.is_empty() || max_chars < 6 {
        return path.to_string();
    }
    let count = path.chars().count();
    if count <= max_chars {
        return path.to_string();
    }
    let keep_tail = max_chars.saturating_sub(4);
    let tail: String = path
        .chars()
        .skip(count.saturating_sub(keep_tail))
        .collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_and_group_reopen_respect_lifo_and_preserve_order() {
        let mut h = ClosedTabsHistory::new();
        assert!(h.is_empty());

        h.push_single(ClosedTab::single(r"C:\Docs", "Documentos"), 1_000);
        let group_id = h
            .push_group(
                ClosedGroupKind::OtherTabs,
                None,
                vec![
                    ClosedTab::single(r"D:\Alpha", "Alpha"),
                    ClosedTab::single(r"D:\Beta", "Beta"),
                    ClosedTab::single(r"D:\Gamma", "Gamma"),
                ],
                2_000,
            )
            .expect("non-empty group");

        assert_eq!(h.len(), 2);
        assert_eq!(h.total_tabs(), 4);
        assert!(h.latest().unwrap().is_group());
        assert_eq!(h.latest().unwrap().id, group_id);
        assert_eq!(h.latest().unwrap().heading_es(), "Otras pestañas (3 pestañas)");
        assert_eq!(h.latest().unwrap().preview_summary(2), "Alpha, Beta, +1");

        // First Ctrl+Shift+T pops the entire 3-tab group in original left-to-right order.
        let popped_group = h.pop_latest().expect("group popped");
        assert_eq!(popped_group.tabs.len(), 3);
        assert_eq!(popped_group.tabs[0].title, "Alpha");
        assert_eq!(popped_group.tabs[1].title, "Beta");
        assert_eq!(popped_group.tabs[2].title, "Gamma");

        // Second Ctrl+Shift+T pops the single closed tab.
        let popped_single = h.pop_latest().expect("single popped");
        assert!(!popped_single.is_group());
        assert_eq!(popped_single.tabs.len(), 1);
        assert_eq!(popped_single.tabs[0].left, r"C:\Docs");
        assert!(h.is_empty());
    }

    #[test]
    fn take_tab_from_group_updates_group_and_removes_when_empty() {
        let mut h = ClosedTabsHistory::new();
        let gid = h
            .push_group(
                ClosedGroupKind::RightTabs,
                None,
                vec![
                    ClosedTab::single(r"C:\One", "One"),
                    ClosedTab::single(r"C:\Two", "Two"),
                ],
                5_000,
            )
            .unwrap();

        let first = h.take_tab(gid, 0).expect("take first tab");
        assert_eq!(first.title, "One");
        assert_eq!(h.len(), 1);
        assert!(!h.latest().unwrap().is_group());
        assert_eq!(h.latest().unwrap().kind, ClosedGroupKind::Single);
        assert_eq!(h.latest().unwrap().tabs[0].title, "Two");

        let second = h.take_tab(gid, 0).expect("take remaining tab");
        assert_eq!(second.title, "Two");
        assert!(h.is_empty());
    }

    #[test]
    fn single_tab_batch_normalizes_to_single_and_enforces_capacity_cap() {
        let mut h = ClosedTabsHistory::new();
        h.push_group(
            ClosedGroupKind::LeftTabs,
            Some("Left".into()),
            vec![ClosedTab::single(r"C:\Solo", "Solo")],
            100,
        );
        assert_eq!(h.latest().unwrap().kind, ClosedGroupKind::Single);
        assert_eq!(h.latest().unwrap().label, None);

        for i in 0..(MAX_CLOSED_GROUPS + 10) {
            h.push_single(ClosedTab::single(format!(r"C:\T{i}"), format!("T{i}")), i as i64 * 1000);
        }
        assert_eq!(h.len(), MAX_CLOSED_GROUPS);
        assert_eq!(h.latest().unwrap().tabs[0].title, format!("T{}", MAX_CLOSED_GROUPS + 9));
    }

    #[test]
    fn serialization_roundtrip_and_load_normalization_repair_duplicates() {
        let mut h = ClosedTabsHistory::new();
        h.push_group(
            ClosedGroupKind::AllTabs,
            None,
            vec![ClosedTab {
                left: r"D:\Work".into(),
                title: "Work".into(),
                right: Some((r"D:\Build".into(), true)),
                custom_name: Some("Dev".into()),
            }],
            9_000,
        );
        let json = serde_json::to_string(&h).unwrap();
        let mut loaded: ClosedTabsHistory = serde_json::from_str(&json).unwrap();
        loaded.groups.push(ClosedTabGroup {
            id: 0,
            kind: ClosedGroupKind::Single,
            label: None,
            tabs: vec![],
            closed_at_ms: 0,
        });
        loaded.normalize_after_load();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.latest().unwrap().tabs[0].display_title(), "Dev");
        assert_eq!(loaded.latest().unwrap().tabs[0].right, Some((r"D:\Build".into(), true)));
    }

    #[test]
    fn relative_time_and_compact_path_handle_unicode_safely() {
        assert_eq!(relative_time_es(10_000, 20_000), "ahora");
        assert_eq!(relative_time_es(0, 120_000), "hace 2 min");
        assert_eq!(relative_time_es(0, 7_200_000), "hace 2 h");
        assert_eq!(relative_time_es(0, 172_800_000), "hace 2 d");
        let p = r"D:\Proyectos\Música\Año_2026\Álbumes_Español";
        let short = compact_path(p, 20);
        assert!(short.starts_with('…'));
        assert!(short.chars().count() <= 20);
    }
}
