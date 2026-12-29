//! Universal Windows toast activation engine for JDK-Files (banners & notification history).
//!
//! When the user clicks a notification in Windows' native Action Center, Windows routes the click
//! straight to the exact project/window/tab/chat inside the app instead of merely focusing the
//! first window of the process. This module reproduces that exact activation pipeline for all
//! desktop, Electron, Chromium, and packaged (UWP/MSIX) apps:
//!
//! 1. **Safe protocol URI (`activationType="protocol"`):** opens the URI via the shell.
//! 2. **Native COM `INotificationActivationCallback` (`ToastActivatorCLSID`):** resolves the app's
//!    registered activator CLSID (from `AppUserModelId\CustomActivator`, Start Menu / Taskbar `.lnk`
//!    `PKEY_AppUserModel_ToastActivatorCLSID`, or running-exe `HKCU\Software\Classes\CLSID` entries)
//!    and invokes `Activate(appUserModelId, invokedArgs, nullptr, 0)` on an MTA thread with a bounded
//!    timeout. This is the exact callback used by Antigravity / VS Code / Electron (`type=click&tag=...`),
//!    Opera / Chrome / Edge (`notification_helper.exe` with profile + tab launch payload), Discord,
//!    Slack, and modern Win32 apps.
//! 3. **Packaged (UWP/MSIX) activation with arguments:** calls `IApplicationActivationManager` with
//!    the toast's `launch` arguments so Store apps jump directly to the referenced item.
//! 4. **Intelligent multi-window matching (fallback):** when a toast has no `launch` payload or its
//!    COM handler fails/expired, finds every running window of the app (even across AUMID variants
//!    like `electron.app.Antigravity` vs `Google.AntigravityIDE`) and scores each window title
//!    against the notification's title, body, and launch hints so multi-project/multi-window apps
//!    activate the exact matching window rather than blindly picking `tasks[0]`.
//! 5. **App launch fallback:** starts the app via `startapps::launch` if no window is running.
//!
//! PRIVACY: Notification texts and launch arguments are NEVER logged or written to disk.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{
    CLSCTX_ACTIVATE_32_BIT_SERVER, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED,
    CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR};

use crate::apps::App as AppEntry;
use crate::dock::identity;
use crate::dock::launch;
use crate::dock::model::looks_packaged;
use crate::dock::pins::{self, LinkFacts};
use crate::dock::startapps;
use crate::tasklist::Task;

use super::hint::notifications_dir;
use super::xml_actions::{self, ToastLinks};

/// How long to wait for a third-party COM toast activator before falling back.
const COM_ACTIVATE_TIMEOUT: Duration = Duration::from_millis(2_500);
/// Cache TTL for Start Menu `.lnk` and `HKCU\Software\Classes\CLSID` activator indexes.
const CACHE_TTL: Duration = Duration::from_secs(60);

/// `REGDB_E_CLASSNOTREG` (`0x80040154`): retry with `CLSCTX_ACTIVATE_32_BIT_SERVER` for WOW6432Node helpers.
const REGDB_E_CLASSNOTREG: i32 = 0x8004_0154_u32 as i32;

/// Describes a notification (or action button on a notification) to activate.
#[derive(Clone, Debug, Default)]
pub struct ToastTarget {
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub launch_uri: Option<String>,
    pub launch_args: Option<String>,
    /// Explicit foreground `<action arguments="...">` when clicking an action button.
    pub action_args: Option<String>,
}

/// What mechanism succeeded (useful for diagnostics and tests without exposing notification text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivationOutcome {
    ProtocolUri,
    ComActivator,
    PackagedWithArgs,
    MatchedWindow(isize),
    LaunchedApp,
    None,
}

#[repr(C)]
struct NotificationUserInputData {
    key: PCWSTR,
    value: PCWSTR,
}

/// Official Windows `INotificationActivationCallback` interface (`NotificationActivationCallback.h`).
// SAFETY: Exact Win32 COM vtable layout for IID `53e31837-6600-4a81-9395-75cffe746f94` inheriting `IUnknown`.
#[windows::core::interface("53e31837-6600-4a81-9395-75cffe746f94")]
unsafe trait INotificationActivationCallback: IUnknown {
    unsafe fn activate(
        &self,
        app_user_model_id: PCWSTR,
        invoked_args: PCWSTR,
        data: *const NotificationUserInputData,
        count: u32,
    ) -> HRESULT;
}

/// Opens a safe protocol URI (`https://`, `ms-settings:`, etc.) via the Windows shell.
pub fn open_protocol_uri(uri: String) -> bool {
    crate::look::win::allow_any_foreground();
    let ok = crate::sta::call(Duration::from_secs(15), move || crate::shell::open(Path::new(&uri)))
        .and_then(Result::ok)
        .is_some();
    if !ok {
        log::warn!("notifications (activate): protocol URI could not be opened");
    }
    ok
}

/// Runs the full universal toast activation pipeline. Blocks briefly (COM / window enumeration), so
/// always call from a background worker thread, never from the UI thread.
pub fn activate_toast(mut target: ToastTarget) -> ActivationOutcome {
    crate::look::win::allow_any_foreground();

    // Hydrate missing XML launch payload (covers notification history clicks & late WAL flushes).
    if target.action_args.is_none() && target.launch_uri.is_none() && target.launch_args.is_none() {
        hydrate_links_from_db(&mut target);
    }

    // 1. Explicit protocol URI (only when no foreground action button was clicked).
    if target.action_args.is_none()
        && let Some(uri) = target.launch_uri.clone()
        && open_protocol_uri(uri)
    {
        return ActivationOutcome::ProtocolUri;
    }

    let groups = identity::running_groups();
    let invoked_args = target
        .action_args
        .as_deref()
        .or(target.launch_args.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // 2. Native COM `INotificationActivationCallback` (Antigravity, Electron, Chrome, Opera, Discord, etc.).
    if let Some(args) = invoked_args {
        let clsids = resolve_activator_clsids(&target, &groups);
        if !clsids.is_empty() && invoke_com_activators_bounded(clsids, &target.app_id, args) {
            log::info!("notifications (activate): COM ToastActivator succeeded for '{}'", target.app_id);
            return ActivationOutcome::ComActivator;
        }
    }

    // 3. Packaged (UWP/MSIX) activation passing the exact launch arguments.
    if let Some(args) = invoked_args
        && looks_packaged(&target.app_id)
        && crate::activate::packaged_with(&target.app_id, args, crate::activate::Late::Log).is_ok()
    {
        log::info!("notifications (activate): packaged activation with args succeeded for '{}'", target.app_id);
        return ActivationOutcome::PackagedWithArgs;
    }

    // 4. Intelligent multi-window matching across all running windows of the app.
    if let Some(hwnd) = best_matching_window(&groups, &target) {
        launch::activate(hwnd);
        return ActivationOutcome::MatchedWindow(hwnd);
    }

    // 5. Fallback: start the app if no running window exists.
    if !target.app_id.trim().is_empty() {
        let app = AppEntry { name: target.app_name.clone(), id: target.app_id.clone() };
        if startapps::launch(&app).is_ok() {
            return ActivationOutcome::LaunchedApp;
        }
        log::debug!("notifications (activate): startapps::launch failed for '{}'", target.app_id);
    }
    ActivationOutcome::None
}

fn hydrate_links_from_db(target: &mut ToastTarget) {
    let Some(dir) = notifications_dir().filter(|d| d.is_dir()) else { return };
    let ToastLinks { launch_uri, launch_args, .. } = xml_actions::lookup_links(&dir, &target.title, &target.body);
    target.launch_uri = launch_uri;
    target.launch_args = launch_args;
}

// ------------------------------------------------------------------ COM CLSID resolution & invocation

struct ShortcutActivatorIndex {
    by_aumid: HashMap<String, GUID>,
    aumid_to_exe: HashMap<String, String>,
    by_exe: HashMap<String, GUID>,
    by_stem: HashMap<String, GUID>,
    hkcu_by_exe: HashMap<String, Vec<GUID>>,
    built_at: Option<Instant>,
}

impl Default for ShortcutActivatorIndex {
    fn default() -> Self {
        Self {
            by_aumid: HashMap::new(),
            aumid_to_exe: HashMap::new(),
            by_exe: HashMap::new(),
            by_stem: HashMap::new(),
            hkcu_by_exe: HashMap::new(),
            built_at: None,
        }
    }
}

fn activator_cache() -> &'static Mutex<ShortcutActivatorIndex> {
    static CACHE: OnceLock<Mutex<ShortcutActivatorIndex>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ShortcutActivatorIndex::default()))
}

fn toast_exe_key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

fn stem_key(p: &Path) -> Option<String> {
    p.file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.trim().to_lowercase())
        .filter(|s| s.len() >= 2)
}

/// Parses a standard Windows GUID string (`{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}` or without braces).
pub fn parse_activator_guid(raw: &str) -> Option<GUID> {
    let hex_str = raw.trim().trim_start_matches('{').trim_end_matches('}');
    let mut parts = hex_str.split('-');
    let d1 = u32::from_str_radix(parts.next()?, 16).ok()?;
    let d2 = u16::from_str_radix(parts.next()?, 16).ok()?;
    let d3 = u16::from_str_radix(parts.next()?, 16).ok()?;
    let d4a = parts.next()?;
    let d4b = parts.next()?;
    if parts.next().is_some() || d4a.len() != 4 || d4b.len() != 12 {
        return None;
    }
    let b0 = u8::from_str_radix(&d4a[0..2], 16).ok()?;
    let b1 = u8::from_str_radix(&d4a[2..4], 16).ok()?;
    let mut d4 = [0u8; 8];
    d4[0] = b0;
    d4[1] = b1;
    for i in 0..6 {
        d4[2 + i] = u8::from_str_radix(&d4b[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(GUID::from_values(d1, d2, d3, d4))
}

fn registry_custom_activator(app_id: &str) -> Option<GUID> {
    let trimmed = app_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let hkcu_sub = format!(r"Software\Classes\AppUserModelId\{trimmed}");
    let hklm_sub = format!(r"SOFTWARE\Classes\AppUserModelId\{trimmed}");
    let candidates = [
        windows_registry::CURRENT_USER.open(&hkcu_sub).ok(),
        windows_registry::LOCAL_MACHINE.open(&hklm_sub).ok(),
        windows_registry::CLASSES_ROOT.open(&format!(r"AppUserModelId\{trimmed}")).ok(),
    ];
    for key in candidates.into_iter().flatten() {
        if let Ok(val) = key.get_string("CustomActivator")
            && let Some(guid) = parse_activator_guid(&val)
        {
            return Some(guid);
        }
    }
    None
}

fn collect_shortcut_activators(dir: &Path, depth: usize, idx: &mut ShortcutActivatorIndex) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|k| k.is_dir()) {
            if depth > 0 {
                collect_shortcut_activators(&path, depth - 1, idx);
            }
            continue;
        }
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
            continue;
        }
        if let Some(facts) = pins::read_link(&path) {
            record_link_facts(&facts, idx);
        }
    }
}

fn record_link_facts(facts: &LinkFacts, idx: &mut ShortcutActivatorIndex) {
    let clsid = facts.toast_activator_clsid.as_deref().and_then(parse_activator_guid);
    let exe_key = (!facts.target.as_os_str().is_empty()).then(|| toast_exe_key(&facts.target));
    if let Some(aumid) = facts.aumid.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let aumid_lower = aumid.to_lowercase();
        if let Some(guid) = clsid {
            idx.by_aumid.entry(aumid_lower.clone()).or_insert(guid);
        }
        if let Some(exe) = exe_key.as_ref() {
            idx.aumid_to_exe.entry(aumid_lower).or_insert_with(|| exe.clone());
        }
    }
    if let Some(guid) = clsid {
        if let Some(exe) = exe_key {
            idx.by_exe.entry(exe).or_insert(guid);
        }
        if let Some(stem) = stem_key(&facts.target) {
            idx.by_stem.entry(stem).or_insert(guid);
        }
    }
}

fn extract_exe_from_command(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path_str = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next()?
    } else if let Some(pos) = trimmed.to_ascii_lowercase().find(".exe") {
        &trimmed[..pos + 4]
    } else {
        trimmed.split_whitespace().next()?
    };
    let clean = path_str.trim();
    (!clean.is_empty()).then(|| clean.replace('/', "\\").to_lowercase())
}

fn collect_hkcu_local_servers() -> HashMap<String, Vec<GUID>> {
    let mut map: HashMap<String, Vec<GUID>> = HashMap::new();
    let mut seen: HashSet<u128> = HashSet::new();
    let Ok(clsid_root) = windows_registry::CURRENT_USER.open(r"Software\Classes\CLSID") else {
        return map;
    };
    let Ok(names) = clsid_root.keys() else { return map };
    for name in names {
        let Some(guid) = parse_activator_guid(&name) else { continue };
        if !seen.insert(guid.to_u128()) {
            continue;
        }
        let Ok(sub) = clsid_root.open(&format!(r"{name}\LocalServer32")) else { continue };
        let Ok(cmd) = sub.get_string("") else { continue };
        let Some(exe) = extract_exe_from_command(&cmd) else { continue };
        map.entry(exe).or_default().push(guid);
    }
    map
}

fn refresh_index_if_stale(idx: &mut ShortcutActivatorIndex) {
    if idx.built_at.is_some_and(|t| t.elapsed() < CACHE_TTL) {
        return;
    }
    idx.by_aumid.clear();
    idx.aumid_to_exe.clear();
    idx.by_exe.clear();
    idx.by_stem.clear();
    for root in crate::apps_direct::start_menu_roots() {
        collect_shortcut_activators(&root, 4, idx);
    }
    if let Some(pin_dir) = pins::pin_folder() {
        collect_shortcut_activators(&pin_dir, 1, idx);
    }
    idx.hkcu_by_exe = collect_hkcu_local_servers();
    idx.built_at = Some(Instant::now());
}

fn push_unique(out: &mut Vec<GUID>, seen: &mut HashSet<u128>, guid: GUID) {
    if seen.insert(guid.to_u128()) {
        out.push(guid);
    }
}

fn resolve_activator_clsids(target: &ToastTarget, groups: &[(String, Vec<Task>)]) -> Vec<GUID> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(g) = registry_custom_activator(&target.app_id) {
        push_unique(&mut out, &mut seen, g);
    }

    let mut idx = activator_cache().lock().unwrap_or_else(|p| p.into_inner());
    refresh_index_if_stale(&mut idx);

    let aumid_lower = target.app_id.trim().to_lowercase();
    if !aumid_lower.is_empty() {
        if let Some(&g) = idx.by_aumid.get(&aumid_lower) {
            push_unique(&mut out, &mut seen, g);
        }
        if let Some(exe) = idx.aumid_to_exe.get(&aumid_lower).cloned()
            && let Some(&g) = idx.by_exe.get(&exe)
        {
            push_unique(&mut out, &mut seen, g);
        }
    }

    // Cross-link via running windows matching this app (handles AUMID variants like
    // `electron.app.Antigravity` vs `Google.AntigravityIDE` and apps like Discord whose
    // CLSID is registered directly under `HKCU\Software\Classes\CLSID`).
    let matched_tasks = collect_app_tasks(groups, target);
    for task in &matched_tasks {
        let Some(exe) = task.exe.as_deref() else { continue };
        let key = toast_exe_key(exe);
        if let Some(&g) = idx.by_exe.get(&key) {
            push_unique(&mut out, &mut seen, g);
        }
        if let Some(stem) = stem_key(exe)
            && let Some(&g) = idx.by_stem.get(&stem)
        {
            push_unique(&mut out, &mut seen, g);
        }
        if let Some(list) = idx.hkcu_by_exe.get(&key) {
            for &g in list {
                push_unique(&mut out, &mut seen, g);
            }
        }
    }

    // Last resort: match `.lnk` exe stem against normalized app_name / app_id tail when app is closed.
    if out.is_empty() {
        for alias in app_aliases(target) {
            if let Some(&g) = idx.by_stem.get(&alias) {
                push_unique(&mut out, &mut seen, g);
            }
        }
    }

    out
}

fn invoke_com_activators_bounded(clsids: Vec<GUID>, app_id: &str, invoked_args: &str) -> bool {
    let app_id = app_id.to_string();
    let invoked_args = invoked_args.to_string();
    let (tx, rx) = mpsc::channel::<bool>();
    let spawned = std::thread::Builder::new().name("rf-toast-com-activate".into()).spawn(move || {
        let ok = invoke_com_activators_here(&clsids, &app_id, &invoked_args);
        let _ = tx.send(ok);
    });
    if spawned.is_err() {
        return false;
    }
    rx.recv_timeout(COM_ACTIVATE_TIMEOUT).unwrap_or(false)
}

fn invoke_com_activators_here(clsids: &[GUID], app_id: &str, invoked_args: &str) -> bool {
    let aumid_w = crate::wide::wide(app_id);
    let args_w = crate::wide::wide(invoked_args);
    // SAFETY: Standard COM MTA initialization paired with `CoUninitialize` only when init succeeds;
    // `aumid_w` and `args_w` are NUL-terminated UTF-16 slices live for every `activate` call.
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut succeeded = false;
        for &clsid in clsids {
            let mut obj = CoCreateInstance::<_, INotificationActivationCallback>(
                &clsid,
                None,
                CLSCTX_LOCAL_SERVER | CLSCTX_INPROC_SERVER,
            );
            if let Err(ref e) = obj
                && e.code().0 == REGDB_E_CLASSNOTREG
            {
                obj = CoCreateInstance::<_, INotificationActivationCallback>(
                    &clsid,
                    None,
                    CLSCTX_LOCAL_SERVER | CLSCTX_ACTIVATE_32_BIT_SERVER,
                );
            }
            match obj {
                Ok(cb) => {
                    let hr = cb.activate(PCWSTR(aumid_w.as_ptr()), PCWSTR(args_w.as_ptr()), std::ptr::null(), 0);
                    if hr.is_ok() {
                        succeeded = true;
                        break;
                    }
                    log::debug!("notifications (activate): COM Activate returned {:#010x}", hr.0);
                }
                Err(e) => {
                    log::debug!("notifications (activate): CoCreateInstance({clsid:?}) failed ({:#010x})", e.code().0);
                }
            }
        }
        if init.is_ok() {
            CoUninitialize();
        }
        succeeded
    }
}

// ------------------------------------------------------------------ Intelligent multi-window matching

/// Picks the best running window for `target` across all open windows of the app.
///
/// Handles:
/// - AUMID mismatches between toast sender and window group (e.g. `electron.app.Antigravity` vs
///   `Google.AntigravityIDE` or exe-path groups),
/// - Multiple open windows of the same app (e.g. several Antigravity/VS Code workspaces or Opera/Chrome
///   windows) by scoring each window's title against the notification's title, body, and launch hints.
pub fn best_matching_window(groups: &[(String, Vec<Task>)], target: &ToastTarget) -> Option<isize> {
    let candidates = collect_app_tasks(groups, target);
    if candidates.is_empty() {
        return None;
    }
    if candidates.len() == 1 {
        return Some(candidates[0].hwnd);
    }

    let app_noise = app_noise_tokens(target, &candidates);
    let phrases = extract_phrases(target, &app_noise);
    let weighted_tokens = extract_weighted_tokens(target, &app_noise);

    if phrases.is_empty() && weighted_tokens.is_empty() {
        return Some(candidates[0].hwnd);
    }

    let normalized_titles: Vec<String> = candidates.iter().map(|t| fold_lower(&t.title)).collect();
    let title_token_sets: Vec<HashSet<String>> = normalized_titles.iter().map(|t| tokenize(t).into_iter().collect()).collect();

    let mut best_idx = 0usize;
    let mut best_score = 0u32;

    for (i, norm_title) in normalized_titles.iter().enumerate() {
        if norm_title.is_empty() {
            continue;
        }
        let mut score = 0u32;
        for (phrase, weight) in &phrases {
            if norm_title.contains(phrase.as_str()) {
                score = score.saturating_add(*weight);
            }
        }
        for (tok, weight) in &weighted_tokens {
            if !title_token_sets[i].contains(tok.as_str()) {
                continue;
            }
            let len_bonus = (tok.chars().count().min(14)) as u32;
            let unique_matches = title_token_sets.iter().filter(|set| set.contains(tok.as_str())).count();
            let idf_bonus = if unique_matches == 1 { 18 } else { 0 };
            score = score.saturating_add(weight * (4 + len_bonus) + idf_bonus);
        }
        if score > best_score {
            best_score = score;
            best_idx = i;
        }
    }

    Some(candidates[best_idx].hwnd)
}

fn collect_app_tasks<'a>(groups: &'a [(String, Vec<Task>)], target: &ToastTarget) -> Vec<&'a Task> {
    let id = target.app_id.trim();
    // Tier 1: exact group key match (fast path).
    if !id.is_empty() {
        if let Some((_, tasks)) = groups.iter().find(|(g, _)| g.eq_ignore_ascii_case(id))
            && !tasks.is_empty()
        {
            return tasks.iter().collect();
        }
        let by_task_id: Vec<&Task> = groups
            .iter()
            .flat_map(|(_, ts)| ts.iter())
            .filter(|t| t.app_id.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(id)))
            .collect();
        if !by_task_id.is_empty() {
            return by_task_id;
        }
    }

    // Tier 2: alias match against exe stem or group key (handles AUMID divergence such as
    // `electron.app.Antigravity` vs `Google.AntigravityIDE` or `OperaSoftware.OperaWebBrowser.*`).
    let aliases = app_aliases(target);
    if aliases.is_empty() {
        return Vec::new();
    }
    let mut matched = Vec::new();
    for (group_key, tasks) in groups {
        let group_lower = group_key.to_lowercase();
        for task in tasks {
            let stem = task.exe.as_deref().and_then(stem_key);
            let hit = aliases.iter().any(|alias| {
                stem.as_deref().is_some_and(|s| s == alias || (alias.len() >= 5 && s.contains(alias.as_str())))
                    || (alias.len() >= 5 && group_lower.contains(alias.as_str()))
            });
            if hit {
                matched.push(task);
            }
        }
    }
    matched
}

fn app_aliases(target: &ToastTarget) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |raw: &str| {
        let tok = fold_lower(raw);
        if tok.len() >= 3 && !is_generic_app_segment(&tok) && !out.contains(&tok) {
            out.push(tok);
        }
    };
    for part in target.app_id.split(['.', '!', '_', '\\', '/', ' ', '-']) {
        add(part);
        if let Some(stripped) = part.to_ascii_lowercase().strip_suffix("ide") {
            add(stripped);
        }
    }
    for part in target.app_name.split_whitespace() {
        add(part);
    }
    out
}

fn is_generic_app_segment(s: &str) -> bool {
    matches!(
        s,
        "app"
            | "exe"
            | "com"
            | "org"
            | "net"
            | "inc"
            | "llc"
            | "google"
            | "microsoft"
            | "windows"
            | "electron"
            | "squirrel"
            | "software"
            | "browser"
            | "webbrowser"
            | "navegador"
            | "desktop"
            | "client"
            | "notification"
            | "notifications"
            | "notificacion"
            | "bildirim"
    )
}

fn app_noise_tokens(target: &ToastTarget, candidates: &[&Task]) -> HashSet<String> {
    let mut noise: HashSet<String> = HashSet::new();
    for tok in tokenize(&fold_lower(&target.app_name)) {
        noise.insert(tok);
    }
    for alias in app_aliases(target) {
        noise.insert(alias);
    }
    if let Some(stem) = candidates.first().and_then(|t| t.exe.as_deref()).and_then(stem_key) {
        noise.insert(stem);
    }
    noise
}

fn extract_phrases(target: &ToastTarget, noise: &HashSet<String>) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut push_segments = |raw: &str, weight: u32| {
        for seg in raw.split(['\n', '|', '—', '–']).flat_map(|s| s.split(" - ")) {
            let norm = fold_lower(seg);
            if norm.chars().count() >= 4 && !noise.contains(&norm) && !out.iter().any(|(p, _)| p == &norm) {
                out.push((norm, weight));
            }
        }
    };
    push_segments(&target.title, 90);
    push_segments(&target.body, 55);
    out
}

fn extract_weighted_tokens(target: &ToastTarget, noise: &HashSet<String>) -> Vec<(String, u32)> {
    let mut map: HashMap<String, u32> = HashMap::new();
    let mut add_from = |raw: &str, weight: u32| {
        for tok in tokenize(&fold_lower(raw)) {
            if tok.chars().count() < 3 || noise.contains(&tok) || is_stop_word(&tok) {
                continue;
            }
            let entry = map.entry(tok).or_insert(0);
            *entry = (*entry).max(weight);
        }
    };
    add_from(&target.title, 3);
    add_from(&target.body, 2);
    if let Some(args) = target.launch_args.as_deref() {
        add_from(args, 2);
    }
    if let Some(args) = target.action_args.as_deref() {
        add_from(args, 2);
    }
    map.into_iter().collect()
}

fn fold_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        for lc in ch.to_lowercase() {
            let folded = match lc {
                'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
                'é' | 'è' | 'ë' | 'ê' => 'e',
                'í' | 'ì' | 'ï' | 'î' | 'ı' => 'i',
                'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
                'ú' | 'ù' | 'ü' | 'û' => 'u',
                'ñ' => 'n',
                'ç' => 'c',
                'ş' => 's',
                'ğ' => 'g',
                other => other,
            };
            if folded.is_whitespace() {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            } else {
                out.push(folded);
                prev_space = false;
            }
        }
    }
    out.trim().to_string()
}

fn tokenize(norm: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in norm.chars() {
        if ch.is_alphanumeric() {
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_stop_word(tok: &str) -> bool {
    matches!(
        tok,
        "the"
            | "and"
            | "for"
            | "with"
            | "from"
            | "this"
            | "that"
            | "your"
            | "has"
            | "have"
            | "was"
            | "are"
            | "new"
            | "done"
            | "task"
            | "completed"
            | "finished"
            | "ready"
            | "para"
            | "con"
            | "por"
            | "una"
            | "uno"
            | "los"
            | "las"
            | "del"
            | "que"
            | "esta"
            | "listo"
            | "termino"
            | "completado"
            | "nuevo"
            | "nueva"
            | "mensaje"
            | "https"
            | "http"
            | "www"
            | "com"
            | "org"
            | "net"
            | "web"
            | "type"
            | "click"
            | "tag"
            | "default"
            | "profile"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_task(hwnd: isize, title: &str, exe: &str, app_id: Option<&str>) -> Task {
        Task {
            hwnd,
            title: title.into(),
            pid: hwnd as u32,
            exe: Some(PathBuf::from(exe)),
            app_id: app_id.map(String::from),
            minimized: false,
            relaunch: None,
        }
    }

    #[test]
    fn parses_standard_and_braced_guids() {
        let g1 = parse_activator_guid("{7a4e036f-7cf4-4122-ad2d-b8938bffb601}").expect("braced guid");
        let g2 = parse_activator_guid("7A4E036F-7CF4-4122-AD2D-B8938BFFB601").expect("bare guid");
        assert_eq!(g1, g2);
        assert_eq!(g1.data1, 0x7a4e_036f);
        assert_eq!(g1.data2, 0x7cf4);
        assert_eq!(g1.data3, 0x4122);
        assert_eq!(g1.data4, [0xad, 0x2d, 0xb8, 0x93, 0x8b, 0xff, 0xb6, 0x01]);
        assert!(parse_activator_guid("not-a-guid").is_none());
    }

    #[test]
    fn selects_exact_antigravity_project_window_across_aumid_mismatch() {
        let groups = vec![(
            "google.antigravity".to_string(),
            vec![
                mk_task(101, "Contdor-Contexto - Antigravity", r"C:\Apps\Antigravity\Antigravity.exe", Some("Google.Antigravity")),
                mk_task(202, "NEUTRO - Antigravity", r"C:\Apps\Antigravity\Antigravity.exe", Some("Google.Antigravity")),
                mk_task(303, "Linter-IA - Antigravity", r"C:\Apps\Antigravity\Antigravity.exe", Some("Google.Antigravity")),
            ],
        )];
        let target = ToastTarget {
            app_id: "electron.app.Antigravity".into(),
            app_name: "Antigravity".into(),
            title: "Antigravity".into(),
            body: "El agente terminó en NEUTRO".into(),
            ..Default::default()
        };
        assert_eq!(best_matching_window(&groups, &target), Some(202));
    }

    #[test]
    fn selects_browser_window_from_chromium_launch_payload_domain() {
        let groups = vec![(
            "operasoftware.operawebbrowser.1783385242".to_string(),
            vec![
                mk_task(10, "YouTube - Opera", r"D:\Opera\opera.exe", Some("OperaSoftware.OperaWebBrowser.1783385242")),
                mk_task(20, "(3) WhatsApp - Opera", r"D:\Opera\opera.exe", Some("OperaSoftware.OperaWebBrowser.1783385242")),
                mk_task(30, "GitHub - Opera", r"D:\Opera\opera.exe", Some("OperaSoftware.OperaWebBrowser.1783385242")),
            ],
        )];
        let target = ToastTarget {
            app_id: "OperaSoftware.OperaWebBrowser.1783385242".into(),
            app_name: "Navegador Opera".into(),
            title: "Rodrigo Oliva".into(),
            body: "Hola amigo".into(),
            launch_args: Some("0|1|Default|OperaSoftware.OperaWebBrowser.1783385242|0|https://web.whatsapp.com/|n#123".into()),
            ..Default::default()
        };
        assert_eq!(best_matching_window(&groups, &target), Some(20));
    }

    #[test]
    fn preserves_frontmost_window_when_no_title_or_body_tokens_match() {
        let groups = vec![(
            "Chrome".to_string(),
            vec![
                mk_task(7, "Nueva pestaña - Google Chrome", r"C:\Chrome\chrome.exe", Some("Chrome")),
                mk_task(8, "Otra ventana - Google Chrome", r"C:\Chrome\chrome.exe", Some("Chrome")),
            ],
        )];
        let target = ToastTarget {
            app_id: "chrome".into(),
            app_name: "Google Chrome".into(),
            title: "Descarga finalizada".into(),
            body: "archivo.zip".into(),
            ..Default::default()
        };
        assert_eq!(best_matching_window(&groups, &target), Some(7));
    }

    #[test]
    fn extracts_quoted_and_unquoted_exe_paths_from_local_server32() {
        assert_eq!(
            extract_exe_from_command(r#""D:\Opera\142.0.6098.32\notification_helper.exe" /Embedding"#).as_deref(),
            Some(r"d:\opera\142.0.6098.32\notification_helper.exe")
        );
        assert_eq!(
            extract_exe_from_command(r"C:\Users\JDK\AppData\Local\Programs\Antigravity\Antigravity.exe").as_deref(),
            Some(r"c:\users\jdk\appdata\local\programs\antigravity\antigravity.exe")
        );
    }
}
