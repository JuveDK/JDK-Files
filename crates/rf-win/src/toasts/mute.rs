//! Muting Windows' native notification banners via `IQuietHoursSettings` + zero-overhead WNF drift probe.
//!
//! Windows keeps the user's "Do not disturb" / Focus Assist profile through the COM interface
//! `IQuietHoursSettings`:
//! - `Microsoft.QuietHoursProfile.Unrestricted` (WNF `0`): native Windows banners & sounds ON.
//! - `Microsoft.QuietHoursProfile.PriorityOnly` (WNF `2`): hides ordinary banners, **but still lets
//!   priority / `Rank=1` / urgent apps show native Windows banners** (causing duplicate banners).
//! - `Microsoft.QuietHoursProfile.AlarmsOnly` (WNF `1`): silences **all** native Windows app banners
//!   (including priority apps) while still delivering every toast to `UserNotificationListener` so
//!   JDK-Files' own floating banners appear cleanly without duplicates.

use std::sync::Mutex;

use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR, PWSTR, w};

const CLSID_QUIET_HOURS: GUID = GUID::from_u128(0xf53321fa_34f8_4b7f_b9a3_361877cb94cf);
const OFF: PCWSTR = w!("Microsoft.QuietHoursProfile.Unrestricted");
const PRIORITY_ONLY: PCWSTR = w!("Microsoft.QuietHoursProfile.PriorityOnly");
const ALARMS_ONLY: PCWSTR = w!("Microsoft.QuietHoursProfile.AlarmsOnly");

/// `WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED` state name (`0x0D83063E_A3BF1C75`).
const WNF_QUIETHOURS_PROFILE: u64 = 0x0D83_063E_A3BF_1C75;

/// Serializes all COM reads/writes to `IQuietHoursSettings` so concurrent startup/settings threads
/// can never race and overwrite a mute with an unmute out of order.
static COM_LOCK: Mutex<()> = Mutex::new(());

// only the first two methods of the table are declared: nothing past them is called
#[windows::core::interface("6bff4732-81ec-4ffb-ae67-b6c1bc29631f")]
unsafe trait IQuietHoursSettings: IUnknown {
    unsafe fn get_profile(&self, id: *mut PWSTR) -> HRESULT;
    unsafe fn set_profile(&self, id: PCWSTR) -> HRESULT;
}

/// Runs `f` with the settings object, serialized and with COM ready on this thread.
fn with_settings<T>(f: impl FnOnce(&IQuietHoursSettings) -> windows::core::Result<T>) -> windows::core::Result<T> {
    let _guard = COM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: Standard STA COM init/instance/uninit paired with matching `CoUninitialize` only
    // when `CoInitializeEx` succeeded on this thread.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = CoCreateInstance::<_, IQuietHoursSettings>(&CLSID_QUIET_HOURS, None, CLSCTX_LOCAL_SERVER).and_then(|s| f(&s));
        if init.is_ok() {
            CoUninitialize();
        }
        result
    }
}

/// Reads the raw active Quiet Hours profile ID (`0` = Unrestricted, `1` = AlarmsOnly, `2` = PriorityOnly)
/// directly from Windows Notification Facility (`NtQueryWnfStateData`) in ~2 µs without COM overhead.
pub fn wnf_active_profile() -> Option<u32> {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryWnfStateData(
            state_name: *const u64,
            type_id: *const core::ffi::c_void,
            explicit_scope: *const core::ffi::c_void,
            change_stamp: *mut u32,
            buffer: *mut u8,
            buffer_size: *mut u32,
        ) -> i32;
    }
    let state_name = WNF_QUIETHOURS_PROFILE;
    let mut stamp: u32 = 0;
    let mut buf = [0u8; 16];
    let mut size: u32 = buf.len() as u32;
    // SAFETY: All pointers reference valid local stack storage and `size` matches `buf.len()`.
    let status = unsafe {
        NtQueryWnfStateData(
            &state_name,
            core::ptr::null(),
            core::ptr::null(),
            &mut stamp,
            buf.as_mut_ptr(),
            &mut size,
        )
    };
    if status == 0 && size >= 4 {
        Some(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
    } else {
        None
    }
}

/// Returns `Some(true)` when Windows Quiet Hours is `Unrestricted` (`0`, native Windows banners ON),
/// `Some(false)` when Windows is muted (`1` or `2`, Focus Assist / Do Not Disturb active), or
/// `None` if WNF cannot be queried.
pub fn wnf_is_unrestricted() -> Option<bool> {
    wnf_active_profile().map(|p| p == 0)
}

/// Reads the current `IQuietHoursSettings` profile string (e.g. `Microsoft.QuietHoursProfile.AlarmsOnly`).
pub fn current_profile() -> Option<String> {
    with_settings(|s| {
        // SAFETY: `get_profile` returns a CoTaskMem-allocated UTF-16 string freed via `CoTaskMemFree`.
        unsafe {
            let mut id = PWSTR::null();
            s.get_profile(&mut id).ok()?;
            let text = if id.is_null() { None } else { Some(String::from_utf16_lossy(id.as_wide())) };
            CoTaskMemFree(Some(id.0 as *const _));
            Ok(text)
        }
    })
    .ok()
    .flatten()
}

/// Whether Windows' native banners are fully unrestricted ("Do not disturb" off). True when Windows cannot be asked.
pub fn banners_enabled() -> bool {
    match current_profile() {
        Some(p) => p.eq_ignore_ascii_case("Microsoft.QuietHoursProfile.Unrestricted"),
        None => wnf_active_profile().map_or(true, |v| v == 0),
    }
}

/// Whether Windows is already in strict `AlarmsOnly` mute (blocking even priority/Rank=1 native banners).
pub fn is_strictly_muted() -> bool {
    match current_profile() {
        Some(p) => p.eq_ignore_ascii_case("Microsoft.QuietHoursProfile.AlarmsOnly"),
        None => wnf_active_profile() == Some(1),
    }
}

/// Sets the exact `IQuietHoursSettings` profile string (used to restore the user's exact prior profile).
pub fn set_profile_name(profile: &str) -> bool {
    let target = if profile.eq_ignore_ascii_case("Microsoft.QuietHoursProfile.AlarmsOnly") {
        ALARMS_ONLY
    } else if profile.eq_ignore_ascii_case("Microsoft.QuietHoursProfile.PriorityOnly") {
        PRIORITY_ONLY
    } else {
        OFF
    };
    if let Err(e) = with_settings(|s| {
        // SAFETY: `target` is a static null-terminated UTF-16 literal.
        unsafe { s.set_profile(target).ok() }
    }) {
        log::warn!("toasts: cannot change Do not disturb profile ({profile}): {e}");
        return false;
    }
    true
}

/// Turns Windows' native banners on (`true` -> `Unrestricted`) or strictly off (`false` -> `AlarmsOnly`,
/// falling back to `PriorityOnly` only if `AlarmsOnly` is refused by the OS).
pub fn set_banners_enabled(on: bool) -> bool {
    if on {
        if let Err(e) = with_settings(|s| {
            // SAFETY: `OFF` is a static null-terminated UTF-16 literal.
            unsafe { s.set_profile(OFF).ok() }
        }) {
            log::warn!("toasts: cannot re-enable Windows banners: {e}");
            return false;
        }
        return banners_enabled();
    }
    // Prefer AlarmsOnly so even Rank=1 / Priority list apps (Opera, Antigravity, ScreenSketch, etc.)
    // never show a duplicate native Windows toast alongside JDK-Files' floating banners.
    let alarms_ok = with_settings(|s| {
        // SAFETY: `ALARMS_ONLY` is a static null-terminated UTF-16 literal.
        unsafe { s.set_profile(ALARMS_ONLY).ok() }
    })
    .is_ok();
    if alarms_ok && is_strictly_muted() {
        return true;
    }
    if let Err(e) = with_settings(|s| {
        // SAFETY: `PRIORITY_ONLY` is a static null-terminated UTF-16 literal.
        unsafe { s.set_profile(PRIORITY_ONLY).ok() }
    }) {
        log::warn!("toasts: cannot mute Windows banners: {e}");
        return false;
    }
    !banners_enabled()
}

#[cfg(test)]
mod tests {
    #[test]
    fn wnf_profile_query_returns_known_variant_on_windows() {
        if let Some(p) = super::wnf_active_profile() {
            assert!(p <= 2, "unexpected WNF QuietHours profile id: {p}");
        }
    }

    /// By hand, on a real desktop (flips to AlarmsOnly and restores the exact previous profile):
    /// `cargo test -p rf-win --lib toasts::mute -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn the_switch_reads_back_what_was_written_and_the_users_value_is_put_back() {
        let before = super::current_profile().unwrap_or_else(|| "Microsoft.QuietHoursProfile.Unrestricted".into());
        assert!(super::set_banners_enabled(false));
        let p_alarms = super::current_profile();
        let wnf_alarms = super::wnf_active_profile();
        eprintln!("AlarmsOnly -> COM={p_alarms:?} WNF={wnf_alarms:?}");
        assert!(super::is_strictly_muted(), "expected AlarmsOnly, got {p_alarms:?}");
        assert_ne!(wnf_alarms, Some(0), "AlarmsOnly must not report WNF Unrestricted (0)");
        assert!(super::set_banners_enabled(true));
        let p_off = super::current_profile();
        let wnf_off = super::wnf_active_profile();
        eprintln!("Unrestricted -> COM={p_off:?} WNF={wnf_off:?}");
        assert!(super::banners_enabled());
        assert!(super::set_profile_name(&before));
    }
}
