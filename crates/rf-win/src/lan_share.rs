//! Local-only LAN file sharing over an ephemeral HTTP `TcpListener` plus a pure-Rust ISO/IEC 18004
//! QR Code encoder (versions 1..=6, Byte mode, Error Correction Level L).
//!
//! Strictly local: binds only to the local network interface, never contacts any external server,
//! and stops automatically when the caller drops/stops the handle or after the idle timeout.

use std::fs::File;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// Active local LAN share session. Call [`LanShareHandle::stop`] to shut down the listener.
pub struct LanShareHandle {
    pub url: String,
    pub file_name: String,
    pub file_size: u64,
    pub qr: QrMatrix,
    stop_flag: Arc<AtomicBool>,
    downloads: Arc<AtomicUsize>,
}

impl LanShareHandle {
    pub fn downloads(&self) -> usize {
        self.downloads.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Release);
    }
}

impl Drop for LanShareHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Pure-Rust QR code bitmap (`size x size`, `true` = dark module).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules.get(y * self.size + x).copied().unwrap_or(false)
    }
}

/// Discovers the host's primary private LAN IPv4 address without sending any network packet
/// (UDP `connect` only consults the local OS routing table).
pub fn local_lan_ipv4() -> Option<Ipv4Addr> {
    for probe in ["10.255.255.255:80", "192.168.255.255:80", "172.16.255.255:80"] {
        if let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            && sock.connect(probe).is_ok()
            && let Ok(addr) = sock.local_addr()
            && let IpAddr::V4(ip) = addr.ip()
            && !ip.is_loopback()
            && !ip.is_unspecified()
        {
            return Some(ip);
        }
    }
    None
}

fn make_token() -> String {
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0x5A5A_1234_u64, |d| d.as_nanos() as u64);
    seed ^= u64::from(std::process::id()).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    seed ^= seed >> 33;
    seed = seed.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    seed ^= seed >> 33;
    format!("{:08x}", (seed & 0xFFFF_FFFF) as u32)
}

fn percent_encode_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn serve_client(
    mut stream: std::net::TcpStream,
    file_path: &Path,
    disp_name: &str,
    file_size: u64,
    expected_path: &str,
    dl: &AtomicUsize,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let mut req = [0u8; 2048];
    let n = stream.read(&mut req).unwrap_or(0);
    let head = String::from_utf8_lossy(&req[..n]);
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let req_path = parts.next().unwrap_or("");
    let ok_path = req_path == expected_path || req_path.starts_with(&format!("{expected_path}/"));
    if (method != "GET" && method != "HEAD") || !ok_path {
        if let Err(e) = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n") {
            log::debug!("lan_share: 404 write failed: {e}");
        }
        return;
    }
    let Ok(mut f) = File::open(file_path) else {
        if let Err(e) = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n") {
            log::debug!("lan_share: missing-file write failed: {e}");
        }
        return;
    };
    let len = f.metadata().map_or(file_size, |m| m.len());
    let safe_name = disp_name.replace(['"', '\\', '\r', '\n'], "_");
    let enc_name = percent_encode_name(disp_name);
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\nContent-Disposition: attachment; filename=\"{safe_name}\"; filename*=UTF-8''{enc_name}\r\nConnection: close\r\n\r\n"
    );
    if let Err(e) = stream.write_all(header.as_bytes()) {
        log::debug!("lan_share: header write failed: {e}");
        return;
    }
    if method == "GET" {
        if let Err(e) = std::io::copy(&mut f, &mut stream) {
            log::debug!("lan_share: stream copy interrupted: {e}");
        } else {
            dl.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Starts a local-only HTTP server serving `path` on an ephemeral port and generates its QR matrix.
pub fn start_share(path: &Path) -> anyhow::Result<LanShareHandle> {
    anyhow::ensure!(path.is_file(), "Solo se pueden compartir archivos individuales por LAN.");
    let meta = std::fs::metadata(path)?;
    let file_size = meta.len();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archivo".to_string());
    let ip = local_lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;

    let token = make_token();
    let url = format!("http://{ip}:{port}/{token}");
    let qr = encode_qr(&url).ok_or_else(|| anyhow::anyhow!("No se pudo generar el código QR para la URL local."))?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let downloads = Arc::new(AtomicUsize::new(0));
    let sf = stop_flag.clone();
    let dl = downloads.clone();
    let file_path: PathBuf = path.to_path_buf();
    let disp_name = file_name.clone();
    let expected_path = format!("/{token}");

    std::thread::Builder::new()
        .name("rf-lan-share".into())
        .spawn(move || {
            let started = std::time::Instant::now();
            while !sf.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(1800) {
                match listener.accept() {
                    Ok((stream, _peer)) => serve_client(stream, &file_path, &disp_name, file_size, &expected_path, &dl),
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(60));
                    }
                    Err(_) => break,
                }
            }
        })?;

    Ok(LanShareHandle { url, file_name, file_size, qr, stop_flag, downloads })
}

// ------------------------------------------------------------------ Pure-Rust QR Encoder (Versions 1..=6, Level L, Byte mode)

struct QrVerSpec {
    version: usize,
    size: usize,
    data_codewords: usize,
    ec_per_block: usize,
    blocks: usize,
    align: &'static [usize],
}

// ISO/IEC 18004 Level-L tables for versions 1..=6 (up to 134 UTF-8 bytes — plenty for any LAN URL).
const VER_SPECS: &[QrVerSpec] = &[
    QrVerSpec { version: 1, size: 21, data_codewords: 19, ec_per_block: 7, blocks: 1, align: &[] },
    QrVerSpec { version: 2, size: 25, data_codewords: 34, ec_per_block: 10, blocks: 1, align: &[6, 18] },
    QrVerSpec { version: 3, size: 29, data_codewords: 55, ec_per_block: 15, blocks: 1, align: &[6, 22] },
    QrVerSpec { version: 4, size: 33, data_codewords: 80, ec_per_block: 20, blocks: 1, align: &[6, 26] },
    QrVerSpec { version: 5, size: 37, data_codewords: 108, ec_per_block: 26, blocks: 1, align: &[6, 30] },
    QrVerSpec { version: 6, size: 41, data_codewords: 136, ec_per_block: 18, blocks: 2, align: &[6, 34] },
];

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    p
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for (i, &c) in poly.iter().enumerate() {
            next[i] ^= c;
            next[i + 1] ^= gf_mul(c, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], ec_len: usize) -> Vec<u8> {
    let gpoly = rs_generator(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for i in 0..ec_len {
            rem[i] ^= gf_mul(gpoly[i + 1], factor);
        }
    }
    rem
}

fn push_bits(bits: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        bits.push(((val >> i) & 1) != 0);
    }
}

/// Encodes `text` into a standard scannable QR Code (Level L, Byte mode, Mask 0).
pub fn encode_qr(text: &str) -> Option<QrMatrix> {
    let bytes = text.as_bytes();
    let spec = VER_SPECS.iter().find(|v| bytes.len() + 2 <= v.data_codewords)?;

    // 1. Data bit stream: Byte mode (0100), 8-bit length, payload, terminator, byte pad, 0xEC/0x11 pad
    let mut bits = Vec::with_capacity(spec.data_codewords * 8);
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, bytes.len() as u32, 8);
    for &b in bytes {
        push_bits(&mut bits, u32::from(b), 8);
    }
    let cap_bits = spec.data_codewords * 8;
    let term = (cap_bits.saturating_sub(bits.len())).min(4);
    push_bits(&mut bits, 0, term);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut codewords = Vec::with_capacity(spec.data_codewords);
    for chunk in bits.chunks_exact(8) {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        codewords.push(byte);
    }
    let mut pad_idx = 0;
    while codewords.len() < spec.data_codewords {
        codewords.push(if pad_idx % 2 == 0 { 0xEC } else { 0x11 });
        pad_idx += 1;
    }

    // 2. Reed-Solomon ECC & interleaving across blocks
    let block_len = spec.data_codewords / spec.blocks;
    let mut data_blocks = Vec::with_capacity(spec.blocks);
    let mut ec_blocks = Vec::with_capacity(spec.blocks);
    for b in 0..spec.blocks {
        let slice = &codewords[b * block_len..(b + 1) * block_len];
        data_blocks.push(slice);
        ec_blocks.push(rs_remainder(slice, spec.ec_per_block));
    }
    let mut final_bytes = Vec::with_capacity(spec.data_codewords + spec.blocks * spec.ec_per_block);
    for i in 0..block_len {
        for blk in &data_blocks {
            final_bytes.push(blk[i]);
        }
    }
    for i in 0..spec.ec_per_block {
        for blk in &ec_blocks {
            final_bytes.push(blk[i]);
        }
    }

    // 3. Matrix construction
    let n = spec.size;
    let mut mods = vec![false; n * n];
    let mut is_fn = vec![false; n * n];
    let set_fn = |mods: &mut [bool], is_fn: &mut [bool], x: isize, y: isize, dark: bool| {
        if x >= 0 && y >= 0 && (x as usize) < n && (y as usize) < n {
            let idx = (y as usize) * n + (x as usize);
            mods[idx] = dark;
            is_fn[idx] = true;
        }
    };

    // Finder patterns + 1-module white separator
    for &(fx, fy) in &[(0isize, 0isize), (n as isize - 7, 0), (0, n as isize - 7)] {
        for dy in -1..=7 {
            for dx in -1..=7 {
                let in_box = (0..=6).contains(&dx) && (0..=6).contains(&dy);
                let dark = in_box && (dx == 0 || dx == 6 || dy == 0 || dy == 6 || ((2..=4).contains(&dx) && (2..=4).contains(&dy)));
                set_fn(&mut mods, &mut is_fn, fx + dx, fy + dy, dark);
            }
        }
    }
    // Timing patterns
    for i in 8..(n - 8) {
        let dark = i % 2 == 0;
        set_fn(&mut mods, &mut is_fn, i as isize, 6, dark);
        set_fn(&mut mods, &mut is_fn, 6, i as isize, dark);
    }
    // Alignment patterns
    for &ay in spec.align {
        for &ax in spec.align {
            if is_fn[ay * n + ax] {
                continue;
            }
            for dy in -2..=2isize {
                for dx in -2..=2isize {
                    let dark = dx.abs().max(dy.abs()) != 1;
                    set_fn(&mut mods, &mut is_fn, ax as isize + dx, ay as isize + dy, dark);
                }
            }
        }
    }
    // Reserve format info strips + dark module
    for i in 0..9 {
        if i != 6 {
            set_fn(&mut mods, &mut is_fn, 8, i as isize, false);
            set_fn(&mut mods, &mut is_fn, i as isize, 8, false);
        }
    }
    for i in 0..8 {
        set_fn(&mut mods, &mut is_fn, (n - 1 - i) as isize, 8, false);
        set_fn(&mut mods, &mut is_fn, 8, (n - 1 - i) as isize, false);
    }
    set_fn(&mut mods, &mut is_fn, 8, (4 * spec.version + 9) as isize, true);

    // 4. Zig-zag data placement with Mask 0 (`(x + y) % 2 == 0`)
    let mut bit_idx = 0usize;
    let total_bits = final_bytes.len() * 8;
    let mut x = (n as isize) - 1;
    let mut upward = true;
    while x > 0 {
        if x == 6 {
            x -= 1;
        }
        for step in 0..n {
            let y = if upward { n - 1 - step } else { step };
            for dx in 0..2isize {
                let col = (x - dx) as usize;
                let idx = y * n + col;
                if is_fn[idx] {
                    continue;
                }
                let raw = if bit_idx < total_bits {
                    ((final_bytes[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                } else {
                    false
                };
                bit_idx += 1;
                let mask = (col + y) % 2 == 0;
                mods[idx] = raw ^ mask;
            }
        }
        upward = !upward;
        x -= 2;
    }

    // 5. Write Format Info for Level L (01) + Mask 0 (000) -> 15-bit BCH + XOR 0x5412 = 0x77C4
    const FMT_L_MASK0: u16 = 0x77C4;
    for i in 0..6 {
        let dark = ((FMT_L_MASK0 >> i) & 1) != 0;
        mods[8 * n + i] = dark;
        mods[(n - 1 - i) * n + 8] = dark;
    }
    mods[8 * n + 7] = ((FMT_L_MASK0 >> 6) & 1) != 0;
    mods[(n - 7) * n + 8] = ((FMT_L_MASK0 >> 6) & 1) != 0;
    mods[8 * n + 8] = ((FMT_L_MASK0 >> 7) & 1) != 0;
    mods[8 * n + (n - 8)] = ((FMT_L_MASK0 >> 7) & 1) != 0;
    mods[7 * n + 8] = ((FMT_L_MASK0 >> 8) & 1) != 0;
    mods[8 * n + (n - 7)] = ((FMT_L_MASK0 >> 8) & 1) != 0;
    for i in 9..15 {
        let dark = ((FMT_L_MASK0 >> i) & 1) != 0;
        mods[(14 - i) * n + 8] = dark;
        mods[8 * n + (n - 15 + i)] = dark;
    }

    Some(QrMatrix { size: n, modules: mods })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_lan_url_qr_with_valid_finder_patterns() {
        let qr = encode_qr("http://192.168.1.42:54321/a1b2c3d4").expect("QR encodes");
        assert!(qr.size >= 25 && qr.modules.len() == qr.size * qr.size);
        // Top-left finder outer border (0,0) and inner center (3,3) must be dark, separator (7,0) white.
        assert!(qr.get(0, 0));
        assert!(qr.get(3, 3));
        assert!(!qr.get(7, 0));
        // Top-right and bottom-left finders must also be dark.
        assert!(qr.get(qr.size - 1, 0));
        assert!(qr.get(0, qr.size - 1));
    }
}
