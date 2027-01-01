//! One app's own sound level: read it, and turn it up or down by the mouse wheel's notches.
//!
//! WHY (issue 21, a user of the dock: "will be good control volume level per app by scrolling over app icon"). Windows keeps a level
//! for every program that plays sound (the "volume mixer"); the dock's icon is the nearest handle on a program there is.
//!
//! WHICH SOUNDS ARE AN APP'S. Windows names a sound session by the PROCESS that plays it, and that is often not the process of the
//! app's window: a browser plays from a helper process, an Electron app from a child. So a session belongs to the nearest process, going
//! up from the one that plays through its parents, that has a window on the dock ([`owner_of`]). "Nearest" matters: a player started
//! from a terminal has its own icon, and its sound is its own, not the terminal's. Three things end the walk with no owner: the shell's
//! process (nearly every program descends from it), this process (apps started from the dock are its children), and a "parent" that was
//! created AFTER its child: process numbers are reused, and such a parent is a newer program that only has the dead parent's number.
//!
//! WHAT IS CHANGED: the session's own level (`ISimpleAudioVolume`), the very value the volume mixer shows; the system's master level
//! is not touched. Every session of the app gets the same new level. Turning up takes the mute off, as the volume keys do.
//!
//! Everything here blocks for a few milliseconds (the audio service is asked across processes): call it off the UI thread. Two calls at
//! once would each read the old level and write the same new one; a lock makes each notch count.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::Win32::Foundation::{CloseHandle, FILETIME, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eCommunications,
    eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::Win32::UI::WindowsAndMessaging::{SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCWSTR, PWSTR};

use crate::dock::winops;
use crate::sysstatus::audio;

/// One notch of the wheel, in hundredths of the full level.
pub const STEP: i32 = 5;
/// How far up the parents a sound's owner is looked for.
const DEPTH: usize = 24;

/// An app's level: 0.0 to 1.0, and whether it is muted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub volume: f32,
    pub muted: bool,
}

impl Level {
    /// The level as the number the volume mixer shows (0 to 100).
    pub fn percent(&self) -> i32 {
        (self.volume.clamp(0.0, 1.0) * 100.0).round() as i32
    }
}

/// The level after `notches` of the wheel (up is positive): to the next multiple of [`STEP`] in that direction, then a step for each
/// further notch, never below 0 or above 100. Turning up takes the mute off; turning down leaves it.
pub fn stepped(now: Level, notches: i32) -> Level {
    if notches == 0 {
        return now;
    }
    let cur = now.percent();
    let grid = if notches > 0 { cur.div_euclid(STEP) } else { (cur + STEP - 1).div_euclid(STEP) };
    let next = ((grid + notches) * STEP).clamp(0, 100);
    Level { volume: next as f32 / 100.0, muted: now.muted && notches < 0 }
}

/// One level for an app with several sessions: the loudest of them, and muted only when all are.
pub fn combined(levels: &[Level]) -> Option<Level> {
    let first = *levels.first()?;
    Some(levels.iter().skip(1).fold(first, |a, l| Level { volume: a.volume.max(l.volume), muted: a.muted && l.muted }))
}

/// The whole notches in what the wheel has turned so far: `turned` (in notches, a part of one for a fine wheel or a touchpad) is added
/// to `rest`, the whole notches are taken out and returned, the part stays for the next event.
pub fn take_notches(rest: &mut f32, turned: f32) -> i32 {
    if !turned.is_finite() {
        return 0;
    }
    *rest += turned;
    let whole = rest.trunc();
    *rest -= whole;
    whole.clamp(-20.0, 20.0) as i32
}

/// The lines a wheel set to "one screen at a time" reports as pages, as the same number of notches: a page is one notch, so that a
/// page-at-a-time wheel moves volume, zoom and the like by one step per detent like any other (the toolkit gives such a wheel
/// pages, not lines).
pub fn notch_lines_of_pages(pages: f32) -> f32 {
    pages * 3.0
}

/// The notches in a wheel event the toolkit reports in lines (it multiplies each notch by the system's "lines per notch").
pub fn notches_of_lines(lines: f32, lines_per_notch: u32) -> f32 {
    // (0 lines and "a page at a time", which Windows writes as the largest number, are no divisor: three, the usual value)
    let per = if (1..=100).contains(&lines_per_notch) { lines_per_notch } else { 3 };
    lines / per as f32
}

/// The process a sound belongs to for the dock: the nearest of `pid` and its parents that has a window on the dock (`has_window`).
/// `None` when the walk reaches one of `stop` (the shell, this process), the system's processes, a parent that is gone, or a parent
/// that was created after its child (`created`: a time that only has to order two processes; 0 when it is not known, which is taken
/// on trust).
pub fn owner_of(pid: u32, parent_of: &dyn Fn(u32) -> Option<u32>, created: &dyn Fn(u32) -> u64, has_window: &dyn Fn(u32) -> bool, stop: &[u32]) -> Option<u32> {
    let stop_set: std::collections::HashSet<u32> = stop.iter().copied().collect();
    let mut at = pid;
    for _ in 0..DEPTH {
        if at <= 4 || stop_set.contains(&at) {
            return None;
        }
        if has_window(at) {
            return Some(at);
        }
        let parent = parent_of(at)?;
        if parent == at {
            return None;
        }
        let (mine, theirs) = (created(at), created(parent));
        if mine != 0 && theirs != 0 && theirs > mine {
            return None;
        }
        at = parent;
    }
    None
}

// ---------------------------------------------------------------- the system

/// Every process and its parent, as the system lists them now.
pub(crate) fn process_parents_snapshot() -> HashMap<u32, u32> {
    parents()
}

fn parents() -> HashMap<u32, u32> {
    let mut out = HashMap::new();
    // SAFETY: the snapshot handle is used and closed here; `dwSize` is set as the API asks.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            out.insert(e.th32ProcessID, e.th32ParentProcessID);
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// When a process was created (the system's 100 ns count); 0 when it cannot be asked (a program with more rights, or gone).
pub(crate) fn created_at(pid: u32) -> u64 {
    // SAFETY: the handle is closed here; the four times are plain out values.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return 0 };
        let (mut made, mut ended, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let ok = GetProcessTimes(handle, &mut made, &mut ended, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(handle);
        if ok { (u64::from(made.dwHighDateTime) << 32) | u64::from(made.dwLowDateTime) } else { 0 }
    }
}

/// The system's "lines per notch" of the wheel (what the toolkit multiplies a notch by).
pub fn wheel_lines() -> u32 {
    let mut lines = 3u32;
    // SAFETY: the out value is a u32, as this parameter asks.
    let _ = unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, Some(&mut lines as *mut u32 as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    lines
}

/// The processes behind windows (a Store app's frame counts as the app inside it), each once.
fn pids_of(windows: &[isize]) -> Vec<u32> {
    let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut out: Vec<u32> = Vec::new();
    for w in winops::refs(windows) {
        if let Some(pid) = winops::task_owner(w).and_then(|o| o.app_pid())
            && seen.insert(pid)
        {
            out.push(pid);
        }
    }
    out
}

/// A sound session that is in use: the process that plays it, whether it is the system's own sounds, and the handle on its level.
struct Session {
    pid: u32,
    system: bool,
    active: bool,
    volume: ISimpleAudioVolume,
    display_name: String,
    grouping: GUID,
}

/// Marker written into `GUID::data3` by `rf-player` so each open JDK-Files media window gets an
/// independent row and live output-device switching in the mixer.
const OWN_MEDIA_MARKER: u16 = 0x4A44;

fn guid_hex(g: &GUID) -> String {
    let mut s = format!("{:08x}{:04x}{:04x}", g.data1, g.data2, g.data3);
    for byte in g.data4 {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{byte:02x}");
    }
    s
}

fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: COM-allocated NUL-terminated UTF-16 string freed immediately via `CoTaskMemFree`.
    let out = unsafe { p.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    out
}

fn is_own_media_raw(display_name: &str, grouping: &GUID) -> bool {
    grouping.data3 == OWN_MEDIA_MARKER && !display_name.is_empty() && !display_name.starts_with('@')
}

fn is_own_media_session(s: &Session) -> bool {
    !s.system && is_own_media_raw(&s.display_name, &s.grouping)
}

/// Returns true if `pid` belongs to this JDK-Files / `rustyfiles.exe` binary (either the
/// `--shell` dock process or a sibling main explorer process).
fn is_self_executable_pid(pid: u32) -> bool {
    // SAFETY: `GetCurrentProcessId` is a lock-free Win32 getter.
    if pid == unsafe { GetCurrentProcessId() } {
        return true;
    }
    static SELF_EXE_LOWER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let self_exe = SELF_EXE_LOWER.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().to_ascii_lowercase())
    });
    let Some(want) = self_exe.as_deref() else {
        return false;
    };
    crate::tasklist::process_exe_path(pid)
        .is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(want))
}

/// The output devices that are in use, each with its id (the system's own list: `EnumAudioEndpoints`).
fn endpoints(en: &IMMDeviceEnumerator) -> Vec<(String, IMMDevice)> {
    let mut out = Vec::new();
    // SAFETY: COM calls on interfaces the caller owns; each result is checked.
    unsafe {
        let Ok(devices) = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else { return out };
        for d in 0..devices.GetCount().unwrap_or(0) {
            let Ok(dev) = devices.Item(d) else { continue };
            let Some(id) = audio::device_id(&dev) else { continue };
            out.push((id, dev));
        }
    }
    out
}

fn enumerator() -> Option<IMMDeviceEnumerator> {
    crate::sysstatus::init_mta();
    // SAFETY: COM apartment is initialized once per thread (RAII balanced); the enumerator is owned by the caller.
    unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() }
}

/// The sessions of one output device that are in use; the system's own sounds only when `system` (they are no program's, but the
/// mixer has a row for them, as Windows' own has).
fn device_sessions(dev: &IMMDevice, system: bool) -> Vec<Session> {
    let mut out = Vec::new();
    // SAFETY: COM calls on interfaces this function owns; each result is checked.
    unsafe {
        let Ok(manager) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return out };
        let Ok(list) = manager.GetSessionEnumerator() else { return out };
        for i in 0..list.GetCount().unwrap_or(0) {
            let Ok(control) = list.GetSession(i) else { continue };
            let state = control.GetState().ok();
            if state == Some(AudioSessionStateExpired) {
                continue;
            }
            let active = state == Some(AudioSessionStateActive);
            let Ok(two) = control.cast::<IAudioSessionControl2>() else { continue };
            let is_system = two.IsSystemSoundsSession() == S_OK;
            if is_system && !system {
                continue;
            }
            let Ok(pid) = two.GetProcessId() else { continue };
            let Ok(volume) = control.cast::<ISimpleAudioVolume>() else { continue };
            let display_name = control.GetDisplayName().map(take_pwstr).unwrap_or_default();
            let grouping = control.GetGroupingParam().unwrap_or_default();
            // Hide our internal mirror sessions, any unnamed/stale sessions from THIS dock
            // `--shell` process (which only opens mirror/notification streams), and stale INACTIVE
            // unnamed ghosts from sibling `rustyfiles.exe` explorer processes — while preserving
            // active Media Foundation / rustdecoder video playbacks and named `OWN_MEDIA_MARKER` sessions.
            let is_own_media = is_own_media_raw(&display_name, &grouping);
            let is_cur_pid = pid == GetCurrentProcessId();
            if grouping.data3 == crate::audio_mirror::MIRROR_SESSION_MARKER
                || display_name == crate::audio_mirror::MIRROR_DISPLAY_TAG
                || (!is_system && !is_own_media && (is_cur_pid || (!active && is_self_executable_pid(pid))))
            {
                continue;
            }
            out.push(Session { pid, system: is_system, active, volume, display_name, grouping });
        }
    }
    out
}

/// Every program's session on every output device that is in use (an app can be sent to a device that is not the default one). The
/// system's own sounds are not a program's.
fn sessions() -> Vec<Session> {
    let Some(en) = enumerator() else { return Vec::new() };
    endpoints(&en).iter().flat_map(|(_, dev)| device_sessions(dev, false)).collect()
}

/// The sessions that are the app's, when its windows are `app_windows` and the windows of everything on the dock are `all_windows`.
fn sessions_of(app_windows: &[isize], all_windows: &[isize]) -> Vec<Session> {
    let app = pids_of(app_windows);
    if app.is_empty() {
        return Vec::new();
    }
    let mut windowed = pids_of(all_windows);
    for p in &app {
        if !windowed.contains(p) {
            windowed.push(*p);
        }
    }
    let all = sessions();
    if all.is_empty() {
        return all;
    }
    let tree = parents();
    let mut stop = vec![unsafe { GetCurrentProcessId() }];
    stop.extend(winops::shell_pid());
    // (an app whose window IS this process's or the shell's has no sessions by this rule: the walk ends at once)
    let owner = |pid: u32| owner_of(pid, &|p| tree.get(&p).copied(), &created_at, &|p| windowed.contains(&p), &stop);
    all.into_iter().filter(|s| owner(s.pid).is_some_and(|o| app.contains(&o))).collect()
}

/// Every program's sound session as the system lists it now, for a probe: the process that plays, the process the dock would give
/// the sound to (when the windows of everything on the dock are `all_windows`), and its level. Reads only.
pub fn probe(all_windows: &[isize]) -> Vec<(u32, Option<u32>, Option<Level>)> {
    let windowed = pids_of(all_windows);
    let tree = parents();
    let mut stop = vec![unsafe { GetCurrentProcessId() }];
    stop.extend(winops::shell_pid());
    sessions().iter().map(|s| (s.pid, owner_of(s.pid, &|p| tree.get(&p).copied(), &created_at, &|p| windowed.contains(&p), &stop), level_of(s))).collect()
}

fn level_of(s: &Session) -> Option<Level> {
    // SAFETY: plain getters of an interface this module holds.
    unsafe { Some(Level { volume: s.volume.GetMasterVolume().ok()?, muted: s.volume.GetMute().map(|b| b.as_bool()).unwrap_or(false) }) }
}

/// One change at a time (see the module's note).
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// How many sessions the app has now and their level; `(0, None)` when it plays through none. Reads only.
pub fn read(app_windows: &[isize], all_windows: &[isize]) -> (usize, Option<Level>) {
    let mine = sessions_of(app_windows, all_windows);
    let levels: Vec<Level> = mine.iter().filter_map(level_of).collect();
    (mine.len(), combined(&levels))
}

/// Turns the app's level by `notches` of the wheel and returns the level it has now; `None` when the app has no sound session (it
/// has played nothing yet): then nothing is changed.
pub fn nudge(app_windows: &[isize], all_windows: &[isize], notches: i32) -> Option<Level> {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mine = sessions_of(app_windows, all_windows);
    let levels: Vec<Level> = mine.iter().filter_map(level_of).collect();
    let now = combined(&levels)?;
    let next = stepped(now, notches);
    for s in &mine {
        // SAFETY: plain setters; a session that ended meanwhile refuses, which changes nothing.
        unsafe {
            let _ = s.volume.SetMasterVolume(next.volume, std::ptr::null());
            // (turning up takes the mute off every session; turning down touches no session's mute)
            if notches > 0 {
                let _ = s.volume.SetMute(false, std::ptr::null());
            }
        }
    }
    Some(next)
}

// ------------------------------------------------------------------ the mixer: every output device, and the programs that play on it
//
// EarTrumpet's flyout, which a user wanted in the dock's own sound button so that he could do without it: a section for every output
// device that is in use (an app can be sent to a device that is not the default one, and then its slider on the default device's
// list is no slider at all), with the device's own master level, and under it the programs that play THERE. So a row is a program ON
// A DEVICE: the same program on two devices is two rows, each with the level of its sessions on that device.

/// One program (or individual JDK-Files media playback) in the mixer, on the device of its section.
#[derive(Clone, Debug, PartialEq)]
pub struct MixerApp {
    /// Stable key within the device: executable stem for regular apps, empty for system sounds,
    /// or `"session:<guid_hex>"` for independent JDK-Files media playback windows.
    pub key: String,
    /// Display label shown in the mixer (executable stem or media file name).
    pub name: String,
    /// The program's file and, for a packaged app, its package's id (its program lies under `WindowsApps`, which the shell reads no
    /// icon from): what the row's icon is drawn from. Neither for the system's own sounds.
    pub exe: Option<PathBuf>,
    pub package: Option<String>,
    /// The system's own sounds (Windows' "System sounds" row), no program's.
    pub system: bool,
    /// Process IDs backing this row's sessions on this device (used for per-app output routing).
    pub pids: Vec<u32>,
    /// Present for independent JDK-Files media sessions (`rf-player`): hex GUID for hot device switching.
    pub route_guid: Option<String>,
    /// True when at least one underlying WASAPI session is actively streaming (`AudioSessionStateActive`).
    pub active: bool,
    pub level: Level,
}

/// One output device in the mixer: its section's head and master level, and the programs that play on it.
#[derive(Clone, Debug, PartialEq)]
pub struct MixerDevice {
    pub id: String,
    pub name: String,
    /// The one Windows plays to now.
    pub default: bool,
    /// The device's own level (`IAudioEndpointVolume`), the one Windows' sound panel shows for it.
    pub level: Level,
    pub apps: Vec<MixerApp>,
}

/// A program's name in the mixer, from the file of the process that plays ("C:\...\chrome.exe": "chrome"); a process whose file
/// cannot be asked (a protected one) is named by its number.
pub fn mixer_name(exe: Option<&std::path::Path>, pid: u32) -> String {
    exe.and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| format!("#{pid}"))
}

/// The mixer's rows from the sessions as they were read, each with the id of the device it plays on: a program once per device,
/// however many processes and sessions it plays through there (a browser plays from helper processes that carry its file's name),
/// with the level `combined` gives them and the first file and package one of them had; by name, so the system's own sounds (no
/// name) lead.
pub fn mixer_rows(sessions: Vec<(String, MixerApp)>) -> Vec<(String, MixerApp)> {
    let mut rows: Vec<(String, MixerApp, Vec<Level>)> = Vec::new();
    for (device, app) in sessions {
        let row_key = if app.key.is_empty() && !app.system { app.name.as_str() } else { app.key.as_str() };
        match rows.iter_mut().find(|(d, a, _)| {
            let have_key = if a.key.is_empty() && !a.system { a.name.as_str() } else { a.key.as_str() };
            *d == device && have_key == row_key && a.system == app.system
        }) {
            Some((_, have, levels)) => {
                levels.push(app.level);
                if have.exe.is_none() {
                    have.exe = app.exe;
                }
                if have.package.is_none() {
                    have.package = app.package;
                }
                have.active |= app.active;
                let mut seen: std::collections::HashSet<u32> = have.pids.iter().copied().collect();
                for pid in app.pids {
                    if seen.insert(pid) {
                        have.pids.push(pid);
                    }
                }
            }
            None => {
                let level = app.level;
                rows.push((device, app, vec![level]));
            }
        }
    }
    let mut out: Vec<(String, MixerApp)> = rows
        .into_iter()
        .filter_map(|(device, mut app, levels)| {
            app.level = combined(&levels)?;
            Some((device, app))
        })
        .collect();
    out.sort_by_key(|(_, a)| (!a.system, a.name.to_lowercase(), a.key.clone()));
    out
}

/// The mixer's sections: the default device and every other device a program plays on, each with its rows, the default device first
/// and the others by name. Another device with nothing but the system's own sounds (a monitor's speakers Windows keeps ready) is left
/// out, as is a row of a device that is not in the list (it went while it was read).
pub fn mixer_devices(mut devices: Vec<MixerDevice>, rows: Vec<(String, MixerApp)>) -> Vec<MixerDevice> {
    for (device, app) in rows {
        if let Some(d) = devices.iter_mut().find(|d| d.id == device) {
            d.apps.push(app);
        }
    }
    devices.retain(|d| d.default || d.apps.iter().any(|a| !a.system));
    devices.sort_by_key(|d| (!d.default, d.name.to_lowercase()));
    devices
}

/// Like [`mixer_devices`], but preserves ALL active output peripherals (even idle ones with 0 apps)
/// so the side-by-side multi-peripheral mixer always shows e.g. Altavoces and Audífonos together
/// for one-click app routing. System-sounds rows on non-default idle devices are omitted for clarity.
pub fn mixer_devices_all(mut devices: Vec<MixerDevice>, rows: Vec<(String, MixerApp)>) -> Vec<MixerDevice> {
    for (device, app) in rows {
        if let Some(d) = devices.iter_mut().find(|d| d.id == device) {
            if !d.default && app.system {
                continue;
            }
            d.apps.push(app);
        }
    }
    devices.sort_by_key(|d| (!d.default, d.name.to_lowercase()));
    devices
}

/// Removes stale `AudioSessionStateInactive` ghost rows that Windows leaves behind on the old
/// peripheral after an app moves to another output, and keeps paused apps aligned with their
/// persisted `AudioPolicyConfig` target device so each app appears once in its true peripheral.
pub fn dedupe_across_devices(
    rows: Vec<(String, MixerApp)>,
    persisted_for: &HashMap<String, String>,
    valid_devices: &std::collections::HashSet<String>,
) -> Vec<(String, MixerApp)> {
    let mut active_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (_, app) in &rows {
        if !app.system && app.active {
            active_keys.insert(app.key.to_owned());
        }
    }
    let mut kept_inactive: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(rows.len());
    for (mut device, app) in rows {
        if app.system {
            out.push((device, app));
            continue;
        }
        if active_keys.contains(&app.key) {
            if app.active {
                out.push((device, app));
            }
            continue;
        }
        // App is currently paused/inactive: collapse any cross-device ghosts into one entry,
        // preferring its persisted AudioPolicyConfig destination if that peripheral is active.
        if !kept_inactive.insert(app.key.to_owned()) {
            continue;
        }
        if let Some(target) = persisted_for.get(&app.key)
            && valid_devices.contains(target)
        {
            device = target.to_owned();
        }
        out.push((device, app));
    }
    out
}

/// Extracts the bare MMDevice id (`{0.0.0.00000000}.{...}`) from a WinRT AudioPolicyConfig id.
pub fn extract_device_id(policy_id: &str) -> Option<String> {
    let trimmed = policy_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix(r"\\?\SWD#MMDEVAPI#") {
        let bare = rest.split('#').next()?.trim();
        return (!bare.is_empty()).then(|| bare.to_owned());
    }
    Some(trimmed.to_owned())
}
/// A session's stable key in the mixer: its program's stem, `"session:<guid>"` for independent
/// JDK-Files media playbacks, or empty for the system's own sounds.
fn session_key(s: &Session) -> String {
    if s.system {
        String::new()
    } else if is_own_media_session(s) {
        format!("session:{}", guid_hex(&s.grouping))
    } else {
        mixer_name(crate::tasklist::process_exe_path(s.pid).as_deref(), s.pid)
    }
}

/// A device's own level, as Windows' sound panel shows it.
fn device_level(dev: &IMMDevice) -> Option<Level> {
    // SAFETY: plain getters of an interface activated here.
    unsafe {
        let ep = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok()?;
        Some(Level { volume: ep.GetMasterVolumeLevelScalar().ok()?, muted: ep.GetMute().map(|b| b.as_bool()).unwrap_or(false) })
    }
}

fn build_session_row(device_id: &str, s: &Session) -> Option<(String, MixerApp)> {
    let level = level_of(s)?;
    let (exe, package) = if s.system {
        (None, None)
    } else {
        (crate::tasklist::process_exe_path(s.pid), crate::dock::identity::process_aumid(s.pid))
    };
    let (key, display, route_guid) = if s.system {
        (String::new(), String::new(), None)
    } else if is_own_media_session(s) {
        let hex = guid_hex(&s.grouping);
        (format!("session:{hex}"), s.display_name.to_owned(), Some(hex))
    } else {
        let stem = mixer_name(exe.as_deref(), s.pid);
        (stem.to_owned(), stem, None)
    };
    let pids = if s.system || s.pid == 0 { Vec::new() } else { vec![s.pid] };
    Some((
        device_id.to_owned(),
        MixerApp { key, name: display, exe, package, system: s.system, pids, route_guid, active: s.active, level },
    ))
}

fn read_persisted_map(rows: &[(String, MixerApp)], devices: &[MixerDevice]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(policy) = PolicyFactory::open() else { return out };
    for (_, app) in rows {
        if app.system || app.route_guid.is_some() || out.contains_key(&app.key) {
            continue;
        }
        for &pid in &app.pids {
            let Some(raw) = policy.get_persisted(pid) else { continue };
            let Some(bare) = extract_device_id(&raw) else { continue };
            if let Some(matched) = devices.iter().find(|d| d.id.eq_ignore_ascii_case(&bare)) {
                out.insert(app.key.to_owned(), matched.id.to_owned());
                break;
            }
        }
    }
    out
}

/// Every active output peripheral (including idle ones) with all programs and independent
/// JDK-Files media playbacks currently routed to each peripheral (deduplicated against stale
/// inactive ghosts left behind after moving an app across peripherals).
pub fn mixer_all_outputs() -> Vec<MixerDevice> {
    let (devices, rows) = read_mixer_raw();
    let valid: std::collections::HashSet<String> = devices.iter().map(|d| d.id.to_owned()).collect();
    let persisted = read_persisted_map(&rows, &devices);
    let clean = dedupe_across_devices(rows, &persisted, &valid);
    let live_keys: std::collections::HashSet<String> = clean.iter().map(|(_, a)| a.key.to_owned()).collect();
    crate::audio_mirror::prune_stale_media(&live_keys);
    mixer_devices_all(devices, clean)
}

fn read_mixer_raw() -> (Vec<MixerDevice>, Vec<(String, MixerApp)>) {
    let Some(en) = enumerator() else { return (Vec::new(), Vec::new()) };
    // SAFETY: a plain getter; a PC with no output has no default one.
    let default = unsafe { en.GetDefaultAudioEndpoint(eRender, eConsole).ok().and_then(|d| audio::device_id(&d)) };
    let mut devices = Vec::new();
    let mut sessions = Vec::new();
    for (id, dev) in endpoints(&en) {
        let Some(level) = device_level(&dev) else { continue };
        // SAFETY: a plain getter of the device's properties.
        let name = unsafe { audio::friendly_name(&dev) }.unwrap_or_else(|| id.to_owned());
        for s in device_sessions(&dev, true) {
            if let Some(row) = build_session_row(&id, &s) {
                sessions.push(row);
            }
        }
        devices.push(MixerDevice { default: default.as_deref() == Some(id.as_str()), id, name, level, apps: Vec::new() });
    }
    (devices, mixer_rows(sessions))
}

/// Every output device that is in use, with the programs that play on it now (and the system's own sounds). Reads only; blocks a
/// few ms per device.
pub fn mixer() -> Vec<MixerDevice> {
    let (devices, rows) = read_mixer_raw();
    mixer_devices(devices, rows)
}

/// What a level or mute change in the mixer is asked for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Target {
    App { device: String, key: String },
    Device(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WriteOp {
    Volume(f32),
    Mute(bool),
}

/// Coalesced pending mixer mutations for one target so a rapid `Volume` + `Mute` burst
/// preserves both changes in chronological order instead of dropping one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PendingOp {
    volume: Option<f32>,
    mute: Option<bool>,
}

impl PendingOp {
    fn merge(&mut self, op: WriteOp) {
        match op {
            WriteOp::Volume(v) => {
                let clamped = v.clamp(0.0, 1.0);
                self.volume = Some(clamped);
                if clamped > 0.0 {
                    self.mute = Some(false);
                }
            }
            WriteOp::Mute(m) => {
                self.mute = Some(m);
            }
        }
    }
}

/// The device of that id, when it is still there.
fn device_by_id(en: &IMMDeviceEnumerator, id: &str) -> Option<IMMDevice> {
    let w = crate::wide::wide(id);
    // SAFETY: `w` is a NUL-ended id that outlives the call.
    unsafe { en.GetDevice(PCWSTR(w.as_ptr())).ok() }
}

fn apply_session_pending(s: &Session, op: PendingOp) {
    // SAFETY: plain COM setters on an active session owned by caller.
    unsafe {
        if let Some(v) = op.volume {
            let _ = s.volume.SetMasterVolume(v.clamp(0.0, 1.0), std::ptr::null());
        }
        if let Some(m) = op.mute {
            let _ = s.volume.SetMute(m, std::ptr::null());
        }
    }
}

fn apply_device_pending(dev: &IMMDevice, op: PendingOp) {
    // SAFETY: plain COM setters on an activated `IAudioEndpointVolume`.
    unsafe {
        let Ok(ep) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) else { return };
        if let Some(v) = op.volume {
            let _ = ep.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null());
        }
        if let Some(m) = op.mute {
            let _ = ep.SetMute(m, std::ptr::null());
        }
    }
}

fn apply_mixer_op(target: &Target, op: PendingOp) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Some(en) = enumerator() else { return };
    match target {
        Target::App { device, key } => {
            let mut applied = 0usize;
            if let Some(dev) = device_by_id(&en, device) {
                for s in device_sessions(&dev, true).iter().filter(|s| session_key(s) == *key) {
                    apply_session_pending(s, op);
                    applied += 1;
                }
            }
            // Fallback for paused apps whose persisted AudioPolicyConfig remapped them to `device`
            // while their inactive WASAPI session still lives on the previous peripheral.
            if applied == 0 {
                for (id, dev) in endpoints(&en) {
                    if id.eq_ignore_ascii_case(device) {
                        continue;
                    }
                    for s in device_sessions(&dev, true).iter().filter(|s| session_key(s) == *key) {
                        apply_session_pending(s, op);
                    }
                }
            }
        }
        Target::Device(id) => {
            if let Some(dev) = device_by_id(&en, id) {
                apply_device_pending(&dev, op);
            }
        }
    }
}

/// Sends a level or mute change to the mixer's thread, coalescing rapid drags per target
/// without allowing `Volume` and `Mute` operations to clobber each other.
fn queue_op(target: Target, op: WriteOp) {
    static QUEUE: std::sync::OnceLock<std::sync::mpsc::Sender<(Target, WriteOp)>> = std::sync::OnceLock::new();
    let tx = QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(Target, WriteOp)>();
        let spawned = std::thread::Builder::new().name("rf-mixer".into()).spawn(move || {
            while let Ok((first_target, first_op)) = rx.recv() {
                let mut latest: HashMap<Target, PendingOp> = HashMap::new();
                latest.entry(first_target).or_default().merge(first_op);
                while let Ok((target, op)) = rx.try_recv() {
                    latest.entry(target).or_default().merge(op);
                }
                for (target, pending) in latest {
                    apply_mixer_op(&target, pending);
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("mixer: the thread did not start: {e}");
        }
        tx
    });
    let _ = tx.send((target, op));
}

/// The user dragged a program's slider in the mixer: every session of that key on `device` gets
/// the level; sessions on another device keep theirs. Returns at once.
pub fn set_mixer_level(device: &str, key: &str, volume: f32) {
    queue_op(Target::App { device: device.to_string(), key: key.to_string() }, WriteOp::Volume(volume));
}

/// Mutes or unmutes a program/session row in the mixer on `device`.
pub fn set_mixer_muted(device: &str, key: &str, muted: bool) {
    queue_op(Target::App { device: device.to_string(), key: key.to_string() }, WriteOp::Mute(muted));
}

/// The user dragged a device's own slider in the mixer: its master level, whether or not it is the default device. Returns at once.
pub fn set_device_level(device: &str, volume: f32) {
    queue_op(Target::Device(device.to_string()), WriteOp::Volume(volume));
}

/// Mutes or unmutes an output peripheral's master endpoint in the mixer.
pub fn set_device_muted(device: &str, muted: bool) {
    queue_op(Target::Device(device.to_string()), WriteOp::Mute(muted));
}

// ------------------------------------------------------------------ per-app audio output routing (IAudioPolicyConfigFactory)

/// `DEVINTERFACE_AUDIO_RENDER` device interface class GUID used by Windows' AudioPolicyConfig.
const DEVINTERFACE_AUDIO_RENDER: &str = "{e6327cad-dcec-4949-ae8a-991e976a79d2}";
/// `IAudioPolicyConfigFactoryVariantFor21H2` (Windows 10 21H2 / Windows 11 21H2–25H2+).
const IID_AUDIO_POLICY_21H2: GUID = GUID::from_u128(0xab3d4648_e242_459f_b02f_541c70306324);
/// `IAudioPolicyConfigFactoryVariantForDownlevel` (Windows 10 1803–20H2).
const IID_AUDIO_POLICY_DOWNLEVEL: GUID = GUID::from_u128(0x2a59116d_6c4f_45e0_a74f_707e3fef9258);

type SetPersistedFn = unsafe extern "system" fn(*mut std::ffi::c_void, u32, EDataFlow, ERole, *mut std::ffi::c_void) -> HRESULT;
type GetPersistedFn = unsafe extern "system" fn(*mut std::ffi::c_void, u32, EDataFlow, ERole, *mut *mut std::ffi::c_void) -> HRESULT;
type ReleaseFn = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;

/// Formats an MMDevice endpoint id (`{0.0.0.00000000}.{...}`) into the WinRT device interface id
/// expected by `IAudioPolicyConfigFactory::SetPersistedDefaultAudioEndpoint`.
pub fn policy_endpoint_id(device_id: &str) -> String {
    let trimmed = device_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with(r"\\?\SWD#MMDEVAPI#") {
        return trimmed.to_string();
    }
    format!(r"\\?\SWD#MMDEVAPI#{trimmed}#{DEVINTERFACE_AUDIO_RENDER}")
}

struct PolicyFactory {
    raw: *mut std::ffi::c_void,
}

impl PolicyFactory {
    fn open() -> Option<Self> {
        crate::sysstatus::init_mta();
        let class = HSTRING::from("Windows.Media.Internal.AudioPolicyConfig");
        // SAFETY: COM MTA is initialized; `RoGetActivationFactory` returns an `IUnknown` factory
        // which we query against known `IAudioPolicyConfigFactory` IIDs.
        let unk: windows::core::IUnknown = unsafe { RoGetActivationFactory(&class) }.ok()?;
        for iid in [IID_AUDIO_POLICY_21H2, IID_AUDIO_POLICY_DOWNLEVEL] {
            let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let hr = unsafe { unk.query(&iid, &mut ptr) };
            if hr.is_ok() && !ptr.is_null() {
                return Some(Self { raw: ptr });
            }
        }
        None
    }

    /// Calls vtable slot 25 (`SetPersistedDefaultAudioEndpoint`) for `eConsole`, `eMultimedia`, and `eCommunications`.
    fn set_persisted(&self, pid: u32, endpoint_device_id: &str) -> bool {
        const _: () = assert!(std::mem::size_of::<HSTRING>() == std::mem::size_of::<*mut std::ffi::c_void>());
        let formatted = policy_endpoint_id(endpoint_device_id);
        let hstr = HSTRING::from(formatted);
        // SAFETY: `HSTRING` is a `#[repr(transparent)]` WinRT `HSTRING` handle (`*mut c_void`, null for empty).
        // `hstr` stays alive across all three role calls; slot 25 is `SetPersistedDefaultAudioEndpoint`.
        unsafe {
            let raw_hstr: *mut std::ffi::c_void = std::mem::transmute_copy(&hstr);
            let vtbl = *(self.raw as *const *const *const std::ffi::c_void);
            let func: SetPersistedFn = std::mem::transmute(*vtbl.add(25));
            let hr1 = func(self.raw, pid, eRender, eConsole, raw_hstr);
            let hr2 = func(self.raw, pid, eRender, eMultimedia, raw_hstr);
            let hr3 = func(self.raw, pid, eRender, eCommunications, raw_hstr);
            drop(hstr);
            hr1.is_ok() || hr2.is_ok() || hr3.is_ok()
        }
    }

    fn get_persisted(&self, pid: u32) -> Option<String> {
        let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: slot 26 is `GetPersistedDefaultAudioEndpoint`; `HSTRING` owns the returned handle.
        unsafe {
            let vtbl = *(self.raw as *const *const *const std::ffi::c_void);
            let func: GetPersistedFn = std::mem::transmute(*vtbl.add(26));
            let hr = func(self.raw, pid, eRender, eConsole, &mut out);
            if hr.is_err() {
                return None;
            }
            if out.is_null() {
                return Some(String::new());
            }
            let h: HSTRING = std::mem::transmute(out);
            Some(h.to_string_lossy())
        }
    }
}

impl Drop for PolicyFactory {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: slot 2 of `IUnknown` is `Release`.
            unsafe {
                let vtbl = *(self.raw as *const *const *const std::ffi::c_void);
                let release: ReleaseFn = std::mem::transmute(*vtbl.add(2));
                release(self.raw);
            }
        }
    }
}

/// Collects every running PID whose executable path matches `exe` (case-insensitive) so
/// multi-process apps (Opera, Chrome, Edge, Discord, Spotify, Electron) route every browser,
/// renderer, and audio-utility subprocess together.
pub(crate) fn sibling_pids_for_exe(exe: &std::path::Path) -> Vec<u32> {
    let target = exe.to_string_lossy().to_ascii_lowercase();
    let mut out = Vec::new();
    for pid in parents().into_keys() {
        if pid <= 4 {
            continue;
        }
        if let Some(p) = crate::tasklist::process_exe_path(pid)
            && p.to_string_lossy().eq_ignore_ascii_case(&target)
        {
            out.push(pid);
        }
    }
    out
}

/// Routes a mixer row (either an independent JDK-Files media playback or an external Windows app)
/// to `target_device_id` (`IMMDevice::GetId()` string). Runs safely off the UI thread.
pub fn route_mixer_app(pids: &[u32], exe: Option<&std::path::Path>, route_guid: Option<&str>, target_device_id: &str) -> bool {
    if let Some(hex) = route_guid.filter(|s| !s.is_empty()) {
        crate::audio_mirror::record_media_mirrors(&format!("session:{hex}"), &[]);
        return write_media_route_file(hex, target_device_id, None, &[]);
    }
    let mut all_pids: std::collections::HashSet<u32> = pids.iter().copied().filter(|&p| p > 4).collect();
    if let Some(exe_path) = exe {
        all_pids.extend(sibling_pids_for_exe(exe_path));
    } else if let Some(&first) = pids.first()
        && let Some(exe_path) = crate::tasklist::process_exe_path(first)
    {
        all_pids.extend(sibling_pids_for_exe(&exe_path));
    }
    if all_pids.is_empty() {
        return false;
    }
    let Some(policy) = PolicyFactory::open() else {
        log::warn!("mixer: Windows AudioPolicyConfig factory unavailable on this OS build");
        return false;
    };
    let mut ok = false;
    for pid in all_pids {
        if policy.set_persisted(pid, target_device_id) {
            ok = true;
        }
    }
    ok
}

/// Atomically writes a `.route` command file for `rf-player` (write temp + rename) so the
/// 25 ms player poller never observes a partially written or truncated file.
fn write_media_route_file(
    hex: &str,
    primary_device_id: &str,
    primary_override: Option<(f32, bool)>,
    extras: &[(String, f32, bool)],
) -> bool {
    let dir = std::env::temp_dir().join("jdkfiles-audio-routes");
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let mut payload = String::from(primary_device_id);
    if let Some((vol, muted)) = primary_override {
        use std::fmt::Write as _;
        let _ = write!(&mut payload, "|{:.4}|{}", vol.clamp(0.0, 1.0), u8::from(muted));
    }
    for (dev_id, vol, muted) in extras {
        use std::fmt::Write as _;
        let m = u8::from(*muted);
        let _ = write!(&mut payload, "\n{dev_id}|{:.4}|{m}", vol.clamp(0.0, 1.0));
    }
    let dst = dir.join(format!("{hex}.route"));
    let tmp = dir.join(format!("{hex}.route.tmp"));
    if std::fs::write(&tmp, &payload).is_err() {
        return false;
    }
    if std::fs::rename(&tmp, &dst).is_ok() {
        return true;
    }
    let _ = std::fs::remove_file(&dst);
    let ok = std::fs::rename(&tmp, &dst).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
    }
    ok
}

/// Serializes concurrent `set_app_outputs` background tasks so rapid peripheral chip clicks
/// always execute in FIFO order and never overwrite a newer route with an older one.
static ROUTE_LOCK: Mutex<()> = Mutex::new(());

/// Waits briefly for Windows AudioPolicyConfig to migrate an external app's WASAPI session onto
/// `primary_device_id`, then applies the promoted `(volume, muted)` directly onto the new session.
fn apply_promoted_level_on_device(primary_device_id: &str, app_key: &str, vol: f32, muted: bool) {
    let mut pending = PendingOp::default();
    pending.merge(WriteOp::Volume(vol));
    pending.merge(WriteOp::Mute(muted));
    for attempt in 0..5u8 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        let applied = {
            let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(en) = enumerator()
                && let Some(dev) = device_by_id(&en, primary_device_id)
            {
                let mut count = 0usize;
                for s in device_sessions(&dev, true).iter().filter(|s| session_key(s) == app_key) {
                    apply_session_pending(s, pending);
                    count += 1;
                }
                count > 0
            } else {
                false
            }
        };
        if applied {
            return;
        }
    }
    // Paused app whose session hasn't moved yet: apply via fallback queue across endpoints.
    set_mixer_level(primary_device_id, app_key, vol);
    set_mixer_muted(primary_device_id, app_key, muted);
}

/// Applies the complete set of active output peripherals for one mixer app:
/// - `primary_device_id` receives the app's native audio stream (via `AudioPolicyConfig` for external apps,
///   or the primary WASAPI sink for JDK-Files media windows).
/// - `extra_device_ids` play the exact same app simultaneously in low-latency sync (via native multi-sink
///   PCM fan-out for JDK-Files media players, or Windows 10/11 Process Loopback + event-driven WASAPI for external apps).
/// - `promoted_level` optionally carries the exact `(volume, muted)` of a secondary peripheral promoted to primary.
#[allow(clippy::too_many_arguments)]
pub fn set_app_outputs(
    app_key: &str,
    pids: &[u32],
    exe: Option<&std::path::Path>,
    route_guid: Option<&str>,
    primary_device_id: &str,
    extra_device_ids: &[String],
    change_primary: bool,
    promoted_level: Option<(f32, bool)>,
) -> bool {
    let _route_guard = ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let extras: Vec<String> = extra_device_ids
        .iter()
        .filter(|id| !id.trim().is_empty() && id.as_str() != primary_device_id)
        .cloned()
        .collect();
    if let Some(hex) = route_guid.filter(|s| !s.is_empty()) {
        crate::audio_mirror::record_media_mirrors(app_key, &extras);
        let states = crate::audio_mirror::media_mirror_states(app_key);
        return write_media_route_file(hex, primary_device_id, promoted_level, &states);
    }
    let mut ok = true;
    if change_primary {
        ok &= route_mixer_app(pids, exe, None, primary_device_id);
    }
    let mirror_ok = crate::audio_mirror::set_external_mirrors(app_key, pids, exe, &extras);
    if change_primary && let Some((vol, muted)) = promoted_level {
        apply_promoted_level_on_device(primary_device_id, app_key, vol, muted);
    }
    ok && mirror_ok
}

/// Sets the independent volume (`0.0..=1.0`) for `app_key` on a secondary mirrored peripheral.
pub fn set_app_mirror_level(
    app_key: &str,
    route_guid: Option<&str>,
    primary_device_id: &str,
    mirror_device_id: &str,
    volume: f32,
) {
    crate::audio_mirror::set_mirror_level(app_key, mirror_device_id, volume);
    if let Some(hex) = route_guid.filter(|s| !s.is_empty()) {
        let states = crate::audio_mirror::media_mirror_states(app_key);
        let _ = write_media_route_file(hex, primary_device_id, None, &states);
    }
}

/// Sets the independent mute state for `app_key` on a secondary mirrored peripheral.
pub fn set_app_mirror_muted(
    app_key: &str,
    route_guid: Option<&str>,
    primary_device_id: &str,
    mirror_device_id: &str,
    muted: bool,
) {
    crate::audio_mirror::set_mirror_muted(app_key, mirror_device_id, muted);
    if let Some(hex) = route_guid.filter(|s| !s.is_empty()) {
        let states = crate::audio_mirror::media_mirror_states(app_key);
        let _ = write_media_route_file(hex, primary_device_id, None, &states);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_page_at_a_time_wheel_is_one_notch_per_detent() {
        // (Windows writes "one screen at a time" as the largest number of lines per notch: three, the usual value, is taken)
        assert_eq!(super::notches_of_lines(super::notch_lines_of_pages(1.0), u32::MAX), 1.0);
        assert_eq!(super::notches_of_lines(super::notch_lines_of_pages(-2.0), u32::MAX), -2.0);
        assert_eq!(super::notches_of_lines(super::notch_lines_of_pages(0.25), 3), 0.25);
    }

    use super::*;

    #[test]
    fn the_mixer_names_a_program_by_its_file_and_lists_it_once() {
        use std::path::Path;
        assert_eq!(mixer_name(Some(Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe")), 7), "chrome");
        assert_eq!(mixer_name(Some(Path::new(r"D:\Oyun\Forza Horizon.exe")), 7), "Forza Horizon");
        assert_eq!(mixer_name(None, 4812), "#4812");
        let rows = mixer_rows(vec![on("hp", "Spotify", 80, false), on("hp", "chrome", 40, false), on("hp", "chrome", 40, false), on("hp", "discord", 100, true)]);
        assert_eq!(shown(&rows), [("hp", "chrome", 40, false), ("hp", "discord", 100, true), ("hp", "Spotify", 80, false)]);
        assert!(mixer_rows(Vec::new()).is_empty());
    }

    /// A session as it is read: the device it plays on, the program and its level.
    fn on(device: &str, name: &str, percent: i32, muted: bool) -> (String, MixerApp) {
        (
            device.into(),
            MixerApp {
                key: name.into(),
                name: name.into(),
                exe: None,
                package: None,
                system: false,
                pids: Vec::new(),
                route_guid: None,
                active: true,
                level: Level { volume: percent as f32 / 100.0, muted },
            },
        )
    }

    #[test]
    fn independent_jdkfiles_media_sessions_do_not_collapse_into_one_row() {
        let s1 = (
            "hp".to_string(),
            MixerApp {
                key: "session:aaaa".into(),
                name: "song1.mp3".into(),
                exe: None,
                package: None,
                system: false,
                pids: vec![100],
                route_guid: Some("aaaa".into()),
                active: true,
                level: Level { volume: 0.7, muted: false },
            },
        );
        let s2 = (
            "hp".to_string(),
            MixerApp {
                key: "session:bbbb".into(),
                name: "clip2.mp4".into(),
                exe: None,
                package: None,
                system: false,
                pids: vec![100],
                route_guid: Some("bbbb".into()),
                active: true,
                level: Level { volume: 0.3, muted: false },
            },
        );
        let rows = mixer_rows(vec![s1, s2]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1.name, "clip2.mp4");
        assert_eq!(rows[1].1.name, "song1.mp3");
    }

    #[test]
    fn dedupe_drops_inactive_ghost_on_old_device_and_remaps_paused_persisted_app() {
        let mut old_ghost = on("speakers", "opera", 80, false);
        old_ghost.1.active = false;
        let new_active = on("headphones", "opera", 80, false);
        let mut paused = on("speakers", "spotify", 60, false);
        paused.1.active = false;
        let valid: std::collections::HashSet<String> = ["speakers".into(), "headphones".into()].into_iter().collect();
        let persisted: HashMap<String, String> = [("spotify".into(), "headphones".into())].into_iter().collect();
        let clean = dedupe_across_devices(vec![old_ghost, new_active, paused], &persisted, &valid);
        assert_eq!(clean.len(), 2);
        assert!(clean.iter().all(|(d, _)| d == "headphones"));
        assert_eq!(
            extract_device_id(r"\\?\SWD#MMDEVAPI#{0.0.0.00000000}.{71FE}#{e6327cad-dcec-4949-ae8a-991e976a79d2}"),
            Some("{0.0.0.00000000}.{71FE}".into())
        );
    }

    #[test]
    fn policy_config_roundtrip_on_this_windows_build() {
        let Some(policy) = PolicyFactory::open() else {
            panic!("AudioPolicyConfig factory could not be opened on this Windows build");
        };
        let devices = mixer_all_outputs();
        assert!(!devices.is_empty(), "expected at least one active audio render endpoint");
        let target = &devices[0].id;
        let pid = std::process::id();
        assert!(policy.set_persisted(pid, target), "SetPersistedDefaultAudioEndpoint failed");
        let read_back = policy.get_persisted(pid).expect("GetPersistedDefaultAudioEndpoint failed");
        assert!(read_back.to_ascii_lowercase().contains(&target.to_ascii_lowercase()), "got {read_back:?}, expected {target:?}");
        // Clean up persisted test entry for this test runner PID.
        assert!(policy.set_persisted(pid, ""));
    }

    fn shown(rows: &[(String, MixerApp)]) -> Vec<(&str, &str, i32, bool)> {
        rows.iter().map(|(d, a)| (d.as_str(), a.name.as_str(), a.level.percent(), a.level.muted)).collect()
    }

    #[test]
    fn a_program_on_two_devices_is_two_rows_each_with_its_own_level() {
        let rows = mixer_rows(vec![on("hp", "chrome", 40, false), on("kulaklik", "chrome", 90, false), on("hp", "chrome", 60, true)]);
        assert_eq!(shown(&rows), [("hp", "chrome", 60, false), ("kulaklik", "chrome", 90, false)]);
        // the row keeps the file and the package the first of its sessions that had them gave
        let mut later = on("hp", "Spotify", 50, false);
        later.1.exe = Some(PathBuf::from(r"C:\Program Files\WindowsApps\Spotify\Spotify.exe"));
        later.1.package = Some("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify".into());
        let rows = mixer_rows(vec![on("hp", "Spotify", 30, false), later]);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].1.exe.is_some() && rows[0].1.package.is_some());
        // the system's own sounds (no name, no file) lead their device's programs
        let mut system = on("hp", "", 70, false);
        system.1.system = true;
        let rows = mixer_rows(vec![on("hp", "Audacity", 50, false), system]);
        assert!(rows[0].1.system && rows[1].1.name == "Audacity");
    }

    #[test]
    fn the_default_device_leads_the_mixer_and_the_others_follow_by_name() {
        let dev = |id: &str, name: &str, default: bool| MixerDevice { id: id.into(), name: name.into(), default, level: Level { volume: 0.5, muted: false }, apps: Vec::new() };
        let devices = vec![
            dev("tv", "LG TV (NVIDIA High Definition Audio)", false),
            dev("hp", "Hoparlör (Realtek)", true),
            dev("bt", "AirPods", false),
            dev("mon", "GO27Q24 (AMD High Definition Audio)", false),
        ];
        let mut system = on("mon", "", 90, false);
        system.1.system = true;
        let rows = mixer_rows(vec![on("hp", "chrome", 40, false), on("bt", "Spotify", 80, false), on("bt", "chrome", 20, false), on("gone", "vlc", 100, false), system]);
        let out = mixer_devices(devices, rows);
        let ids: Vec<&str> = out.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["hp", "bt"], "another device with no program on it, or only the system's sounds, is left out");
        let apps = |i: usize| out[i].apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>();
        assert_eq!(apps(0), ["chrome"]);
        assert_eq!(apps(1), ["chrome", "Spotify"], "a device's programs by name, as before");
        let quiet = mixer_devices(vec![dev("hp", "Hoparlör (Realtek)", true)], Vec::new());
        assert_eq!(quiet.len(), 1, "the default device keeps its section and its own slider with nothing playing");
        assert!(out.iter().all(|d| d.apps.iter().all(|a| a.name != "vlc")), "a device that went while it was read takes its rows with it");
        assert!(mixer_devices(Vec::new(), Vec::new()).is_empty());
    }

    /// On the PC it is run on, by hand: how many devices and programs the mixer has now (not which). Reads only.
    #[test]
    #[ignore = "reads the sound sessions of the PC it runs on; run by hand"]
    fn what_this_pc_plays() {
        let m = mixer();
        assert!(m.is_empty() || m.iter().any(|d| d.default), "non-empty mixer must include a default device");
    }

    #[test]
    fn pending_op_preserves_both_volume_and_mute_in_burst() {
        let mut p = PendingOp::default();
        p.merge(WriteOp::Volume(0.45));
        p.merge(WriteOp::Mute(true));
        assert_eq!(p.volume, Some(0.45));
        assert_eq!(p.mute, Some(true));

        let mut p2 = PendingOp::default();
        p2.merge(WriteOp::Mute(true));
        p2.merge(WriteOp::Volume(0.6));
        assert_eq!(p2.volume, Some(0.6));
        assert_eq!(p2.mute, Some(false), "raising volume above 0 unmutes cleanly");
    }

    fn at(percent: i32) -> Level {
        Level { volume: percent as f32 / 100.0, muted: false }
    }

    #[test]
    fn a_notch_goes_to_the_next_multiple_of_the_step() {
        assert_eq!(stepped(at(50), 1).percent(), 55);
        assert_eq!(stepped(at(50), -1).percent(), 45);
        // from between two steps: to the next one in that direction, not a whole step further
        assert_eq!(stepped(at(63), 1).percent(), 65);
        assert_eq!(stepped(at(63), -1).percent(), 60);
        assert_eq!(stepped(at(63), 3).percent(), 75);
        assert_eq!(stepped(at(63), -2).percent(), 55);
        // the ends
        assert_eq!(stepped(at(98), 1).percent(), 100);
        assert_eq!(stepped(at(100), 4).percent(), 100);
        assert_eq!(stepped(at(3), -1).percent(), 0);
        assert_eq!(stepped(at(0), -5).percent(), 0);
        assert_eq!(stepped(at(0), 1).percent(), 5);
        // nothing turned: as it was, to the last digit
        assert_eq!(stepped(Level { volume: 0.634, muted: true }, 0), Level { volume: 0.634, muted: true });
        // a level out of range is read as the nearest end
        assert_eq!(stepped(Level { volume: 1.7, muted: false }, -1).percent(), 95);
    }

    #[test]
    fn turning_up_takes_the_mute_off_and_turning_down_leaves_it() {
        let muted = Level { volume: 0.4, muted: true };
        assert_eq!(stepped(muted, 1), Level { volume: 0.45, muted: false });
        assert_eq!(stepped(muted, -1), Level { volume: 0.35, muted: true });
        assert!(!stepped(at(40), -1).muted && !stepped(at(40), 1).muted);
    }

    #[test]
    fn several_sessions_read_as_the_loudest_and_are_muted_only_together() {
        assert_eq!(combined(&[]), None);
        assert_eq!(combined(&[at(30)]), Some(at(30)));
        assert_eq!(combined(&[at(30), at(80), at(10)]), Some(at(80)));
        let m = |p: i32| Level { volume: p as f32 / 100.0, muted: true };
        assert_eq!(combined(&[m(30), at(20)]), Some(at(30)), "one of them still sounds");
        assert_eq!(combined(&[m(30), m(60)]), Some(m(60)));
    }

    #[test]
    fn the_wheel_gives_whole_notches_and_keeps_the_rest() {
        let mut rest = 0.0;
        assert_eq!(take_notches(&mut rest, 1.0), 1);
        assert_eq!(take_notches(&mut rest, -2.0), -2);
        // a fine wheel: four quarter turns are one notch
        assert_eq!((take_notches(&mut rest, 0.25), take_notches(&mut rest, 0.25), take_notches(&mut rest, 0.25)), (0, 0, 0));
        assert_eq!(take_notches(&mut rest, 0.25), 1);
        assert!(rest.abs() < 1e-6);
        // back and forth cancels
        assert_eq!((take_notches(&mut rest, 0.6), take_notches(&mut rest, -0.6)), (0, 0));
        assert_eq!(take_notches(&mut rest, f32::NAN), 0);
        assert_eq!(take_notches(&mut rest, 500.0), 20, "one event never turns the level through more than its range");
        // the toolkit's lines: three to a notch by default, whatever the system says
        assert_eq!(notches_of_lines(3.0, 3), 1.0);
        assert_eq!(notches_of_lines(-6.0, 3), -2.0);
        assert_eq!(notches_of_lines(5.0, 5), 1.0);
        assert_eq!(notches_of_lines(3.0, 0), 1.0);
        assert_eq!(notches_of_lines(3.0, u32::MAX), 1.0, "a page at a time");
    }

    /// A small world: pid -> (parent, created).
    fn owner(pid: u32, world: &[(u32, u32, u64)], windows: &[u32], stop: &[u32]) -> Option<u32> {
        let parent = |p: u32| world.iter().find(|w| w.0 == p).map(|w| w.1);
        let created = |p: u32| world.iter().find(|w| w.0 == p).map_or(0, |w| w.2);
        owner_of(pid, &parent, &created, &|p| windows.contains(&p), stop)
    }

    #[test]
    fn a_sound_belongs_to_the_nearest_process_with_a_window() {
        // shell 100 -> browser 200 (window) -> audio helper 210;  shell -> terminal 300 (window) -> shell 310 -> player 320 (window) -> helper 330
        let world = [(100, 4, 10), (200, 100, 20), (210, 200, 30), (300, 100, 40), (310, 300, 50), (320, 310, 60), (330, 320, 70), (400, 100, 80)];
        let (windows, stop) = ([200, 300, 320], [100, 999]);
        assert_eq!(owner(200, &world, &windows, &stop), Some(200), "the app's own process");
        assert_eq!(owner(210, &world, &windows, &stop), Some(200), "its helper");
        assert_eq!(owner(310, &world, &windows, &stop), Some(300));
        assert_eq!(owner(320, &world, &windows, &stop), Some(320), "a player started from a terminal is its own, not the terminal's");
        assert_eq!(owner(330, &world, &windows, &stop), Some(320));
        // a program without a window, started by the shell: nobody's (the shell is not an owner, though everything descends from it)
        assert_eq!(owner(400, &world, &windows, &stop), None);
        assert_eq!(owner(100, &world, &[100], &stop), None, "the shell itself is never an owner");
        // the system's processes, a process that is not listed, a parent that is gone
        assert_eq!(owner(0, &world, &windows, &stop), None);
        assert_eq!(owner(4, &world, &windows, &stop), None);
        assert_eq!(owner(5000, &world, &windows, &stop), None);
        assert_eq!(owner(600, &[(600, 601, 5)], &[601], &stop), Some(601), "a parent the list no longer has is still asked for its window");
        assert_eq!(owner(600, &[(600, 601, 5)], &[], &stop), None);
    }

    #[test]
    fn a_parent_number_that_a_newer_process_took_is_not_a_parent() {
        // helper 210 was started by a process 200 that ended; a new program got the number 200 later and has a window
        let world = [(200, 100, 90), (210, 200, 30)];
        assert_eq!(owner(210, &world, &[200], &[100]), None);
        // the true parent is older
        let world = [(200, 100, 20), (210, 200, 30)];
        assert_eq!(owner(210, &world, &[200], &[100]), Some(200));
        // a time that is not known is taken on trust (a program with more rights cannot be asked)
        let world = [(200, 100, 0), (210, 200, 30)];
        assert_eq!(owner(210, &world, &[200], &[100]), Some(200));
        // a list that goes round in a circle ends
        let world = [(700, 701, 1), (701, 700, 1)];
        assert_eq!(owner(700, &world, &[], &[]), None);
        assert_eq!(owner(800, &[(800, 800, 1)], &[], &[]), None);
    }

    /// On the PC the tests run on: reading never fails, an app without windows has no sound, and nothing is changed for it.
    #[test]
    fn an_app_without_windows_has_no_sound_and_nothing_is_changed() {
        assert_eq!(read(&[], &[]), (0, None));
        assert_eq!(read(&[0x7FFF_FFF1], &[0x7FFF_FFF1]), (0, None));
        assert_eq!(nudge(&[], &[], 3), None);
        assert_eq!(nudge(&[0x7FFF_FFF1], &[], -3), None);
        assert!((1..=100).contains(&wheel_lines()) || wheel_lines() == u32::MAX || wheel_lines() == 0);
        // (the tree and the times are read without failing; this process has a parent and a time)
        let me = std::process::id();
        assert!(parents().contains_key(&me));
        assert_ne!(created_at(me), 0);
    }
}
