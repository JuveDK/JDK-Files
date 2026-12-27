//! Centralized, lock-free runtime network permission gates for JDK-Files.
//!
//! Privacy-first defaults: every optional internet/LAN feature starts OFF (`false`) except
//! on-demand Add-ons (`true`), so zero background traffic occurs unless the user explicitly enables
//! a switch in Settings -> Privacidad y accesos a internet.

use std::sync::atomic::{AtomicBool, Ordering};

static ALLOW_ADDONS: AtomicBool = AtomicBool::new(true);
static ALLOW_WEATHER: AtomicBool = AtomicBool::new(false);
static ALLOW_CALENDARS: AtomicBool = AtomicBool::new(false);
static ALLOW_THEMES_MARKET: AtomicBool = AtomicBool::new(false);
static ALLOW_FERRY: AtomicBool = AtomicBool::new(false);
static ALLOW_EXTERNAL_LINKS: AtomicBool = AtomicBool::new(false);

/// Snapshot of the user's per-feature network switches from `Settings`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetPolicy {
    pub addons: bool,
    pub weather: bool,
    pub calendars: bool,
    pub themes_market: bool,
    pub ferry: bool,
    pub external_links: bool,
}

impl Default for NetPolicy {
    fn default() -> Self {
        Self {
            addons: true,
            weather: false,
            calendars: false,
            themes_market: false,
            ferry: false,
            external_links: false,
        }
    }
}

/// Applies all runtime network gates atomically (called on settings load and live reload).
pub fn apply(policy: NetPolicy) {
    ALLOW_ADDONS.store(policy.addons, Ordering::Relaxed);
    ALLOW_WEATHER.store(policy.weather, Ordering::Relaxed);
    ALLOW_CALENDARS.store(policy.calendars, Ordering::Relaxed);
    ALLOW_THEMES_MARKET.store(policy.themes_market, Ordering::Relaxed);
    ALLOW_FERRY.store(policy.ferry, Ordering::Relaxed);
    ALLOW_EXTERNAL_LINKS.store(policy.external_links, Ordering::Relaxed);
}

pub fn addons_allowed() -> bool {
    ALLOW_ADDONS.load(Ordering::Relaxed)
}

pub fn weather_allowed() -> bool {
    ALLOW_WEATHER.load(Ordering::Relaxed)
}

pub fn calendars_allowed() -> bool {
    ALLOW_CALENDARS.load(Ordering::Relaxed)
}

pub fn themes_market_allowed() -> bool {
    ALLOW_THEMES_MARKET.load(Ordering::Relaxed)
}

pub fn ferry_allowed() -> bool {
    ALLOW_FERRY.load(Ordering::Relaxed)
}

pub fn external_links_allowed() -> bool {
    ALLOW_EXTERNAL_LINKS.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_allows_only_addons_and_apply_toggles_gates() {
        let def = NetPolicy::default();
        assert!(def.addons);
        assert!(!def.weather && !def.calendars && !def.themes_market && !def.ferry && !def.external_links);

        apply(NetPolicy {
            addons: false,
            weather: true,
            calendars: true,
            themes_market: true,
            ferry: true,
            external_links: true,
        });
        assert!(!addons_allowed());
        assert!(weather_allowed() && calendars_allowed() && themes_market_allowed() && ferry_allowed() && external_links_allowed());

        // Restore privacy-first defaults so parallel tests stay deterministic.
        apply(NetPolicy::default());
        assert!(addons_allowed());
        assert!(!weather_allowed() && !calendars_allowed() && !themes_market_allowed() && !ferry_allowed() && !external_links_allowed());
    }
}
