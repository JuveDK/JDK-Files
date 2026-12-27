//! Read-only reader for Windows 11's Start Menu pinned layout (`start2.bin`) and Start layout
//! preference (`HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\Start_Layout`).
//!
//! `start2.bin` lives at:
//! `%LOCALAPPDATA%\Packages\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\LocalState\start2.bin`
//!
//! Container format (Windows 11 StartMenuExperienceHost):
//! - `0x00..0x10`: 16-byte magic GUID
//! - `0x10..0x20`: 16-byte header constant
//! - `0x20..0x24`: `u32` LE `ft_low` (FILETIME low 32 bits)
//! - `0x24..0x28`: `u32` LE `ft_high` (FILETIME high 32 bits)
//! - `0x28..0x2C`: `u32` LE `total_len` (`ct_len + 0x200`)
//! - `0x2C..0x2C+pre_pad`: random pre-padding (`pre_pad = pad_mt.gen() & 0x1FF`)
//! - `0x2C+pre_pad..+ct_len`: AES-256-CBC (PKCS#7) ciphertext of UTF-8 JSON `{ "pinnedList": [...] }`
//!
//! Decryption uses Windows' built-in CNG (`bcrypt.dll`) with zero external crypto crates and never
//! modifies `start2.bin`.

use std::path::{Path, PathBuf};

use serde_json::Value;

const START_MENU_PKG: &str = "Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy";
const HEADER_LEN: usize = 44;
const PAD_TOTAL: usize = 0x200;
const SEED_XOR_SYM: u32 = 0x3B21_D91E;
const SEED_XOR_PAD: u32 = 0x00AF_4D97;

/// One pinned application entry decoded from Windows 11's Start Menu (`start2.bin`), in exact
/// display order, carrying the folder/group name when the pin belongs to a Start Menu group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinStartPin {
    /// Bare AppID / AUMID / known-folder path (with leading `W~` / `P~` stripped).
    pub id: String,
    /// Optional Start Menu folder name (`Some(...)` when grouped; unnamed Windows folders receive
    /// distinct generated names so separate groups never collapse together).
    pub folder: Option<String>,
}

/// Windows 11 Start Menu layout density (`HKCU\...\Explorer\Advanced\Start_Layout`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinStartLayout {
    /// `0`: Default (3 rows of pins, 3 rows of recommended).
    Balanced,
    /// `1`: More pins (4 rows of pins, 1 row of recommended).
    MorePins,
    /// `2`: More recommendations (2 rows of pins, 4 rows of recommended).
    MoreRecs,
}

/// Reads Windows 11's configured Start layout mode from the registry (defaults to `Balanced`).
pub fn windows_start_layout() -> WinStartLayout {
    let val = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced")
        .and_then(|k| k.get_u32("Start_Layout"))
        .unwrap_or(0);
    match val {
        1 => WinStartLayout::MorePins,
        2 => WinStartLayout::MoreRecs,
        _ => WinStartLayout::Balanced,
    }
}

/// Default path to the current user's Windows 11 `start2.bin`.
pub fn default_start2_path() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let pkg = PathBuf::from(local).join("Packages").join(START_MENU_PKG);
    for sub in ["LocalState", "TempState", "RoamingState"] {
        let p = pkg.join(sub).join("start2.bin");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Reads and decodes the current user's Windows 11 `start2.bin` into ordered pins and groups.
/// Returns `None` if the file does not exist or cannot be decoded (e.g. Windows 10 or format change).
pub fn read_windows_start_pins(default_folder_base: &str) -> Option<Vec<WinStartPin>> {
    let path = default_start2_path()?;
    read_start2_file(&path, default_folder_base)
}

/// Reads and decodes a specific `start2.bin` file.
pub fn read_start2_file(path: &Path, default_folder_base: &str) -> Option<Vec<WinStartPin>> {
    let bytes = std::fs::read(path).ok()?;
    let json_text = decrypt_start2(&bytes)?;
    parse_pinned_list_json(&json_text, default_folder_base)
}

// ------------------------------------------------------------------ MT19937 key derivation

struct Mt19937 {
    mt: [u32; 624],
    idx: usize,
}

impl Mt19937 {
    fn new(seed: u32) -> Self {
        let mut mt = [0u32; 624];
        mt[0] = seed;
        for i in 1..624 {
            let prev = mt[i - 1];
            mt[i] = 1_812_433_253u32
                .wrapping_mul(prev ^ (prev >> 30))
                .wrapping_add(i as u32);
        }
        Self { mt, idx: 624 }
    }

    fn twist(&mut self) {
        for i in 0..624 {
            let y = (self.mt[i] & 0x8000_0000) | (self.mt[(i + 1) % 624] & 0x7FFF_FFFF);
            let mut next = self.mt[(i + 397) % 624] ^ (y >> 1);
            if (y & 1) != 0 {
                next ^= 0x9908_B0DF;
            }
            self.mt[i] = next;
        }
        self.idx = 0;
    }

    fn next_u32(&mut self) -> u32 {
        if self.idx >= 624 {
            self.twist();
        }
        let mut y = self.mt[self.idx];
        self.idx += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9D2C_5680;
        y ^= (y << 15) & 0xEFC6_0000;
        y ^= y >> 18;
        y
    }

    fn discard(&mut self, n: u32) {
        for _ in 0..n {
            let _ = self.next_u32();
        }
    }
}

fn uniform_uint(mt: &mut Mt19937, r: u32) -> u32 {
    if r == 0 {
        return 0;
    }
    if r == u32::MAX {
        return mt.next_u32();
    }
    let b = r.wrapping_add(1);
    let q_max = u32::MAX / b;
    let rem_full = u32::MAX % b == r;
    loop {
        let v = mt.next_u32();
        if rem_full || (v / b) < q_max {
            return v % b;
        }
    }
}

fn alpha_numeric(seed: u32, len: usize) -> Vec<u8> {
    let mut mt = Mt19937::new(seed);
    let skip = loop {
        let v = mt.next_u32();
        if (v / 0x3E9) <= 0x41_7873 {
            break v % 0x3E9;
        }
    };
    mt.discard(skip);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        let v = loop {
            let v = mt.next_u32();
            if (v / 0x60) <= 0x2AA_AAA9 {
                break v;
            }
        };
        out.push(((v % 0x60) + 0x20) as u8);
    }
    out
}

fn derive_key_iv(ft_low: u32, ft_high: u32) -> ([u8; 32], [u8; 16]) {
    let mut sym = Mt19937::new(ft_high ^ ft_low ^ SEED_XOR_SYM);
    let key_seed = sym.next_u32();
    let key_len = 64 + uniform_uint(&mut sym, 64) as usize;
    let iv_seed = sym.next_u32();
    let key_full = alpha_numeric(key_seed, key_len);
    let iv_full = alpha_numeric(iv_seed, 16);
    let mut key = [0u8; 32];
    let mut iv = [0u8; 16];
    key.copy_from_slice(&key_full[..32]);
    iv.copy_from_slice(&iv_full[..16]);
    (key, iv)
}

/// Decrypts a `start2.bin` container into its UTF-8 JSON payload using Windows CNG AES-256-CBC.
pub fn decrypt_start2(buf: &[u8]) -> Option<String> {
    if buf.len() < HEADER_LEN + PAD_TOTAL + 16 {
        return None;
    }
    let ft_low = u32::from_le_bytes(buf[0x20..0x24].try_into().ok()?);
    let ft_high = u32::from_le_bytes(buf[0x24..0x28].try_into().ok()?);
    let total_len = u32::from_le_bytes(buf[0x28..0x2C].try_into().ok()?) as usize;
    if total_len < PAD_TOTAL + 16 {
        return None;
    }
    let ct_len = total_len - PAD_TOTAL;
    let mut pad_mt = Mt19937::new(SEED_XOR_PAD ^ ft_low);
    let pre_pad = (pad_mt.next_u32() & 0x1FF) as usize;
    let ct_start = HEADER_LEN.checked_add(pre_pad)?;
    let ct_end = ct_start.checked_add(ct_len)?;
    if ct_end > buf.len() || ct_len % 16 != 0 {
        return None;
    }
    let ct = &buf[ct_start..ct_end];
    let (key, iv) = derive_key_iv(ft_low, ft_high);
    let plain = aes_256_cbc_decrypt(&key, &iv, ct)?;
    String::from_utf8(plain).ok()
}

fn aes_256_cbc_decrypt(key: &[u8; 32], iv: &[u8; 16], ciphertext: &[u8]) -> Option<Vec<u8>> {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_AES_ALGORITHM, BCRYPT_ALG_HANDLE, BCRYPT_BLOCK_PADDING, BCRYPT_CHAINING_MODE,
        BCRYPT_KEY_HANDLE, BCryptCloseAlgorithmProvider, BCryptDecrypt,
        BCryptDestroyKey, BCryptGenerateSymmetricKey, BCryptOpenAlgorithmProvider,
        BCryptSetProperty,
    };

    let mut alg = BCRYPT_ALG_HANDLE::default();
    // SAFETY: `alg` is a valid out-pointer and `BCRYPT_AES_ALGORITHM` is a static null-terminated UTF-16 string.
    unsafe {
        if BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_AES_ALGORITHM, None, Default::default()).is_err() {
            return None;
        }
    }

    struct AlgGuard(BCRYPT_ALG_HANDLE);
    impl Drop for AlgGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was successfully opened by `BCryptOpenAlgorithmProvider`.
            unsafe {
                let _ = BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
    let _alg_guard = AlgGuard(alg);

    let mode_bytes: Vec<u8> = "ChainingModeCBC\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    // SAFETY: `alg` is valid and `mode_bytes` is the null-terminated UTF-16LE `BCRYPT_CHAIN_MODE_CBC` string.
    unsafe {
        if BCryptSetProperty(alg.into(), BCRYPT_CHAINING_MODE, &mode_bytes, 0).is_err() {
            return None;
        }
    }

    let mut hkey = BCRYPT_KEY_HANDLE::default();
    // SAFETY: `alg` is valid, `key` is a 32-byte AES-256 key, and `hkey` receives the handle.
    unsafe {
        if BCryptGenerateSymmetricKey(alg, &mut hkey, None, key, 0).is_err() {
            return None;
        }
    }

    struct KeyGuard(BCRYPT_KEY_HANDLE);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was successfully created by `BCryptGenerateSymmetricKey`.
            unsafe {
                let _ = BCryptDestroyKey(self.0);
            }
        }
    }
    let _key_guard = KeyGuard(hkey);

    let mut iv_copy = *iv;
    let mut out = vec![0u8; ciphertext.len() + 16];
    let mut out_len = 0u32;
    // SAFETY: `hkey` is valid; `ciphertext`, `iv_copy`, and `out` are valid slices for the call duration.
    let status = unsafe {
        BCryptDecrypt(
            hkey,
            Some(ciphertext),
            None,
            Some(&mut iv_copy),
            Some(&mut out),
            &mut out_len,
            BCRYPT_BLOCK_PADDING,
        )
    };
    if status.is_err() {
        return None;
    }
    out.truncate(out_len as usize);
    Some(out)
}

// ------------------------------------------------------------------ JSON parsing

fn strip_prefix_tag(raw: &str) -> &str {
    raw.strip_prefix("W~")
        .or_else(|| raw.strip_prefix("P~"))
        .unwrap_or(raw)
        .trim()
}

fn next_unique_folder_name(used: &mut Vec<String>, requested: &str, default_base: &str) -> String {
    let base = requested.trim();
    let base = if base.is_empty() {
        let fallback = default_base.trim();
        if fallback.is_empty() { "Carpeta" } else { fallback }
    } else {
        base
    };
    if !used.iter().any(|u| u.eq_ignore_ascii_case(base)) {
        used.push(base.to_string());
        return base.to_string();
    }
    for n in 2..1000 {
        let cand = format!("{base} {n}");
        if !used.iter().any(|u| u.eq_ignore_ascii_case(&cand)) {
            used.push(cand.clone());
            return cand;
        }
    }
    base.to_string()
}

/// Parses the decrypted `start2.bin` JSON payload into ordered `WinStartPin` items.
/// Preserves exact tile order, named folders, and assigns distinct names to separate unnamed
/// Windows 11 folders so they never merge into a single group.
pub fn parse_pinned_list_json(text: &str, default_folder_base: &str) -> Option<Vec<WinStartPin>> {
    let root: Value = serde_json::from_str(text).ok()?;
    let list = root.get("pinnedList")?.as_array()?;
    let mut out = Vec::new();
    let mut used_folders: Vec<String> = Vec::new();

    for entry in list {
        let is_folder = entry.get("pinType").and_then(Value::as_u64) == Some(2)
            || entry.get("items").and_then(Value::as_array).is_some();
        if is_folder {
            let Some(items) = entry.get("items").and_then(Value::as_array) else {
                continue;
            };
            let valid_ids: Vec<String> = items
                .iter()
                .filter_map(|it| it.get("id").and_then(Value::as_str))
                .map(strip_prefix_tag)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .collect();
            if valid_ids.is_empty() {
                continue;
            }
            let folder_name = if valid_ids.len() > 1 {
                let raw_name = entry.get("name").and_then(Value::as_str).unwrap_or("");
                Some(next_unique_folder_name(&mut used_folders, raw_name, default_folder_base))
            } else {
                None
            };
            for id in valid_ids {
                out.push(WinStartPin { id, folder: folder_name.clone() });
            }
        } else if let Some(raw_id) = entry.get("id").and_then(Value::as_str) {
            let id = strip_prefix_tag(raw_id);
            if !id.is_empty() {
                out.push(WinStartPin { id: id.to_string(), folder: None });
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_and_multiple_unnamed_folders_as_distinct_groups() {
        let json = r#"{
            "pinnedList": [
                { "id": "W~Microsoft.Windows.Explorer", "pinnedBy": 4 },
                {
                    "id": "{folder-1}", "pinType": 2, "name": "",
                    "items": [
                        { "id": "W~Microsoft.Office.WINWORD.EXE.15" },
                        { "id": "W~Microsoft.Office.EXCEL.EXE.15" }
                    ]
                },
                {
                    "id": "{folder-2}", "pinType": 2, "name": "IA",
                    "items": [
                        { "id": "P~Claude_pzs8sxrjxfjjc!Claude" },
                        { "id": "W~Google.Antigravity" }
                    ]
                },
                {
                    "id": "{folder-3}", "pinType": 2, "name": "",
                    "items": [
                        { "id": "W~com.squirrel.Discord.Discord" },
                        { "id": "W~Steam" }
                    ]
                },
                { "id": "P~Microsoft.Paint_8wekyb3d8bbwe!App" }
            ]
        }"#;
        let got = parse_pinned_list_json(json, "Carpeta").unwrap();
        assert_eq!(got.len(), 8);
        assert_eq!(got[0], WinStartPin { id: "Microsoft.Windows.Explorer".into(), folder: None });
        assert_eq!(got[1].folder.as_deref(), Some("Carpeta"));
        assert_eq!(got[2].folder.as_deref(), Some("Carpeta"));
        assert_eq!(got[3].folder.as_deref(), Some("IA"));
        assert_eq!(got[3].id, "Claude_pzs8sxrjxfjjc!Claude");
        assert_eq!(got[4].folder.as_deref(), Some("IA"));
        assert_eq!(got[5].folder.as_deref(), Some("Carpeta 2"));
        assert_eq!(got[6].folder.as_deref(), Some("Carpeta 2"));
        assert_eq!(got[7], WinStartPin { id: "Microsoft.Paint_8wekyb3d8bbwe!App".into(), folder: None });
    }

    #[test]
    fn live_windows_start2_decodes_cleanly_when_present() {
        if let Some(path) = default_start2_path() {
            let pins = read_start2_file(&path, "Carpeta").expect("start2.bin should decode cleanly on Windows 11");
            assert!(!pins.is_empty(), "decoded Windows Start pins should not be empty");
        }
    }
}
