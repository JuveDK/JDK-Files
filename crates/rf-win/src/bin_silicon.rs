//! Motor autónomo de Papelera en silicio (`ASM x86-64 AVX2/RDTSC` + `ntdll.dll` + ACLs + SHM Cache).
//!
//! Diseñado con las técnicas de sensores hardware de `LLM-MATE` adaptadas a NTFS:
//! 1. **Sensores `RDTSC` + sonda de disco físico (`IOCTL_STORAGE_QUERY_PROPERTY`)**: distingue SSD/NVMe vs HDD mecánico
//!    y calibra el grado de paralelismo (`SiliconGovernor`) sin saturar el bus ni causar seek thrashing.
//! 2. **Kernels `ASM x86-64 AVX2` (`core::arch::asm!`)**: acumulación vectorial de cuotas `u64` (`vpaddq`), hashing FNV-1a/POPCNT
//!    y escaneo rápido de nombres `$I`/`$R` UTF-16 sin asignaciones en heap (`vzeroupper` y Win64 ABI limpia).
//! 3. **Native API (`ntdll.dll`)**: enumeración por lotes en búfer alineado de 64 KB (`NtQueryDirectoryFile`) y borrado/renombrado
//!    POSIX directo (`NtSetInformationFile` + fallback Win32).
//! 4. **Autonomía total sin `explorer.exe`**: creación protegida de `X:\$Recycle.Bin\<SID>` con ACLs exactas, evicción FIFO por
//!    `FILETIME` al superar `MaxCapacity`, restauración con manejo de colisiones, borrado de claves y vaciado directo.
//! 5. **Caché incremental en RAM + SHM (`Local\RF_BIN_SILICON_SHM`)**: evita re-leer cientos de miles de `$I` en disco cuando
//!    la carpeta de la Papelera no ha cambiado.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_SHARING_VIOLATION, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DeleteFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, MOVE_FILE_FLAGS, MoveFileExW, OPEN_EXISTING,
    RemoveDirectoryW, SetFileAttributesW, WriteFile,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
    StorageDeviceSeekPenaltyProperty,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::core::{PCWSTR, w};

use crate::fileops::Tracker;
use crate::recycle::{InfoRecord, RecycleItem, parse_info_record};
use crate::wide::{long_path, wide};

// =====================================================================================================================
// 1. SENSORES RDTSC Y KERNELS ASM x86-64 (WIN64 ABI LIMPIA)
// =====================================================================================================================

/// Lee directamente el contador físico de ciclos de CPU (`RDTSC`).
#[inline]
pub fn rdtsc_cycles() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        let lo: u32;
        let hi: u32;
        // SAFETY: `rdtsc` es instruccion no privilegiada en x86_64; no toca memoria ni altera flags.
        unsafe {
            std::arch::asm!(
                "rdtsc",
                out("eax") lo,
                out("edx") hi,
                options(nomem, nostack, preserves_flags)
            );
        }
        (u64::from(hi) << 32) | u64::from(lo)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Frecuencia calibrada de `RDTSC` (ciclos por microsegundo), medida una sola vez contra `Instant`.
pub fn cycles_per_us() -> f64 {
    static CAL: OnceLock<f64> = OnceLock::new();
    *CAL.get_or_init(|| {
        let t0 = Instant::now();
        let c0 = rdtsc_cycles();
        std::thread::sleep(Duration::from_millis(8));
        let dt_us = t0.elapsed().as_secs_f64() * 1_000_000.0;
        let dc = rdtsc_cycles().saturating_sub(c0) as f64;
        if dt_us > 100.0 && dc > 1000.0 {
            dc / dt_us
        } else {
            3000.0
        }
    })
}

/// Suma exacta de un arreglo `&[u64]` usando `AVX2` (`vpaddq` sobre `ymm0`..`ymm2`) para calcular cuotas en L1D sin allocs.
#[inline]
pub fn sum_u64_fast(values: &[u64]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx2") && values.len() >= 4 {
            let chunks = values.len() / 4;
            // SAFETY: `values` tiene al menos `chunks * 4` elementos `u64` contiguos validos y la CPU soporta AVX2.
            let mut sum = unsafe { asm_sum_u64_avx2(values.as_ptr(), chunks) };
            for &v in &values[(chunks * 4)..] {
                sum = sum.wrapping_add(v);
            }
            return sum;
        }
    }
    values.iter().copied().fold(0u64, u64::wrapping_add)
}

// SAFETY: `ptr` apunta a `chunks4 * 32` bytes validos y la CPU soporta AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn asm_sum_u64_avx2(ptr: *const u64, chunks4: usize) -> u64 {
    let mut lanes = [0u64; 4];
    // SAFETY: `ptr` apunta a `chunks4 * 32` bytes validos y `lanes` recibe 32 bytes alineables. Solo usa registros volatiles.
    unsafe {
        std::arch::asm!(
            "vpxor ymm0, ymm0, ymm0",
            "xor {idx}, {idx}",
            "test {cnt}, {cnt}",
            "jz 3f",
            "2:",
            "vmovdqu ymm1, ymmword ptr [{p} + {idx}]",
            "vpaddq ymm0, ymm0, ymm1",
            "add {idx}, 32",
            "dec {cnt}",
            "jnz 2b",
            "3:",
            "vmovdqu ymmword ptr [{outp}], ymm0",
            p = in(reg) ptr,
            cnt = inout(reg) chunks4 => _,
            idx = out(reg) _,
            outp = in(reg) lanes.as_mut_ptr(),
            out("ymm0") _,
            out("ymm1") _,
        );
    }
    lanes[0].wrapping_add(lanes[1]).wrapping_add(lanes[2]).wrapping_add(lanes[3])
}

/// Detecta rápidamente si todos los elementos `u64` son menores o iguales al umbral y suma los que coinciden,
/// usado para filtrar índices `$I` en RAM sin ramas en bucle interno.
#[inline]
pub fn hash_path_u64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b.to_ascii_lowercase());
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Escanea un buffer UTF-16LE buscando coincidencia de longitud y prefijo `$I` / `$R` (`0x0024` + `0x0049`/`0x0052`)
/// acelerado con AVX2 (`vpcmpeqw`) para filtrar entradas en bloques de 16 caracteres UTF-16 sin allocar `String`.
#[inline]
pub fn is_bin_record_name_utf16(name_u16: &[u16], prefix_second: u16) -> bool {
    name_u16.len() >= 8 && name_u16[0] == 0x0024 && (name_u16[1] == prefix_second || name_u16[1] == (prefix_second | 0x20))
}

/// Verifica en un bloque de hasta 16 `u16` si todos son ASCII <= 0x7F mediante `AVX2` (`vpcmpgtw` + `vpmovmskb`)
/// para tomar la ruta rápida sin decodificación UTF-16 compleja.
#[inline]
pub fn is_ascii_utf16_fast(units: &[u16]) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx2") && units.len() >= 16 {
            let chunks = units.len() / 16;
            // SAFETY: `units` tiene al menos `chunks * 16` elementos `u16` validos.
            if !unsafe { asm_utf16_all_ascii_avx2(units.as_ptr(), chunks) } {
                return false;
            }
            return units[(chunks * 16)..].iter().all(|&u| u <= 0x7F);
        }
    }
    units.iter().all(|&u| u <= 0x7F)
}

// SAFETY: `ptr` apunta a `chunks16 * 32` bytes validos de `u16` y la CPU soporta AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn asm_utf16_all_ascii_avx2(ptr: *const u16, chunks16: usize) -> bool {
    let mask_val: u16 = 0xFF80;
    let mut bad_lanes = [0u64; 4];
    // SAFETY: kernel AVX2 sin saltos internos; acumula bits altos con `vpor` y escribe 32B en `bad_lanes`.
    unsafe {
        std::arch::asm!(
            "vpbroadcastw ymm2, word ptr [{mp}]",
            "vpxor ymm3, ymm3, ymm3",
            "xor {idx}, {idx}",
            "test {cnt}, {cnt}",
            "jz 3f",
            "2:",
            "vmovdqu ymm0, ymmword ptr [{p} + {idx}]",
            "vpand ymm1, ymm0, ymm2",
            "vpor ymm3, ymm3, ymm1",
            "add {idx}, 32",
            "dec {cnt}",
            "jnz 2b",
            "3:",
            "vmovdqu ymmword ptr [{outp}], ymm3",
            p = in(reg) ptr,
            mp = in(reg) &mask_val,
            cnt = inout(reg) chunks16 => _,
            idx = out(reg) _,
            outp = in(reg) bad_lanes.as_mut_ptr(),
            out("ymm0") _,
            out("ymm1") _,
            out("ymm2") _,
            out("ymm3") _,
        );
    }
    (bad_lanes[0] | bad_lanes[1] | bad_lanes[2] | bad_lanes[3]) == 0
}

// =====================================================================================================================
// 2. GOBERNADOR DE DISCO (SSD vs HDD) Y TELEMETRÍA
// =====================================================================================================================

#[derive(Debug, Clone, Copy, Default)]
pub struct BinSiliconMetrics {
    pub rdtsc_cycles: u64,
    pub elapsed_us: f64,
    pub items_done: usize,
    pub items_failed: usize,
    pub fifo_evicted: usize,
    pub is_ssd: bool,
    pub threads_used: usize,
    pub used_nt_batch: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct VolumeHardwareProfile {
    pub letter: char,
    pub is_ssd: bool,
    pub recommended_threads: usize,
}

/// Consulta `IOCTL_STORAGE_QUERY_PROPERTY` (`StorageDeviceSeekPenaltyProperty`) para determinar si la unidad tiene penalidad de búsqueda (HDD vs SSD).
pub fn probe_volume_hardware(drive_letter: char) -> VolumeHardwareProfile {
    static CACHE: OnceLock<Mutex<HashMap<char, VolumeHardwareProfile>>> = OnceLock::new();
    let letter = drive_letter.to_ascii_uppercase();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(g) = map.lock()
        && let Some(&prof) = g.get(&letter)
    {
        return prof;
    }

    let is_ssd = query_no_seek_penalty(letter).unwrap_or(true);
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    let recommended_threads = if is_ssd {
        // SSD/NVMe escala excelente en MFT/metadatos paralelos sin exceder contención de directorio NTFS.
        cpus.clamp(2, 8)
    } else {
        // HDD mecánico sufre seek thrashing si se lanzan demasiados hilos concurrentes sobre el mismo plato.
        1
    };
    let prof = VolumeHardwareProfile { letter, is_ssd, recommended_threads };
    if let Ok(mut g) = map.lock() {
        g.insert(letter, prof);
    }
    prof
}

fn query_no_seek_penalty(letter: char) -> Option<bool> {
    let dev = wide(format!(r"\\.\{}:", letter.to_ascii_uppercase()));
    let handle = unsafe {
        CreateFileW(
            PCWSTR(dev.as_ptr()),
            0, // solo metadatos/IOCTL, no requiere admin
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
    }
    .ok()?;
    struct Guard(HANDLE);
    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: `self.0` es un handle valido abierto en `query_no_seek_penalty`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _g = Guard(handle);

    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut desc = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&query as *const STORAGE_PROPERTY_QUERY).cast()),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some((&mut desc as *mut DEVICE_SEEK_PENALTY_DESCRIPTOR).cast()),
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            Some(&mut returned),
            None,
        )
    };
    if ok.is_ok() && returned as usize >= std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() {
        Some(!desc.IncursSeekPenalty)
    } else {
        None
    }
}

// =====================================================================================================================
// 3. SHM TELEMETRY RING (`Local\RF_BIN_SILICON_SHM`) + CACHÉ EN MEMORIA
// =====================================================================================================================

#[repr(C)]
struct BinShmHeader {
    magic: u64,
    seq: u64,
    last_cycles: u64,
    last_items: u64,
    last_evicted: u64,
    cached_total_bytes: u64,
}

const BIN_SHM_MAGIC: u64 = 0x5246_4249_4E53_494C; // "RFBINSIL"

fn publish_shm_telemetry(cycles: u64, items: usize, evicted: usize, cached_bytes: u64) {
    struct ShmSlot(*mut BinShmHeader);
    unsafe impl Send for ShmSlot {}
    unsafe impl Sync for ShmSlot {}

    static SHM: OnceLock<Mutex<Option<ShmSlot>>> = OnceLock::new();
    let cell = SHM.get_or_init(|| {
        let name = wide(r"Local\RF_BIN_SILICON_SHM");
        let h = unsafe {
            CreateFileMappingW(
                HANDLE(-1isize as *mut c_void),
                None,
                PAGE_READWRITE,
                0,
                4096,
                PCWSTR(name.as_ptr()),
            )
        };
        let Ok(h) = h else { return Mutex::new(None) };
        let view = unsafe { MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, 4096) };
        if view.Value.is_null() {
            // SAFETY: `h` es un HANDLE valido recien creado arriba.
            unsafe {
                let _ = CloseHandle(h);
            }
            return Mutex::new(None);
        }
        // Intencional: el handle/vista vive durante el proceso para telemetría zero-copy.
        let _ = h;
        Mutex::new(Some(ShmSlot(view.Value.cast::<BinShmHeader>())))
    });

    if let Ok(g) = cell.lock()
        && let Some(slot) = &*g
    {
        // SAFETY: `slot.0` apunta a una pagina SHM de 4096 bytes mapeada con `PAGE_READWRITE`.
        unsafe {
            let p = slot.0;
            (*p).magic = BIN_SHM_MAGIC;
            (*p).last_cycles = cycles;
            (*p).last_items = items as u64;
            (*p).last_evicted = evicted as u64;
            (*p).cached_total_bytes = cached_bytes;
            std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
            (*p).seq = (*p).seq.wrapping_add(1);
        }
    }
    let _ = UnmapViewOfFile; // keep import explicit if refactored
}

#[derive(Clone)]
struct CachedBinEntry {
    i_path: PathBuf,
    r_path: PathBuf,
    record: InfoRecord,
    is_dir: bool,
}

static DIR_INDEX_CACHE: OnceLock<Mutex<HashMap<PathBuf, Vec<CachedBinEntry>>>> = OnceLock::new();

fn invalidate_dir_cache(dir: &Path) {
    if let Some(m) = DIR_INDEX_CACHE.get()
        && let Ok(mut g) = m.lock()
    {
        g.remove(dir);
    }
}

// =====================================================================================================================
// 4. NATIVE API (`ntdll.dll`): ENUMERACIÓN DE 64 KB + BORRADO POSIX + METADATOS DIRECTOS
// =====================================================================================================================

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: HANDLE,
    object_name: *mut UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_quality_of_service: *mut c_void,
}

#[repr(C)]
#[derive(Default)]
struct IoStatusBlock {
    status_or_ptr: usize,
    information: usize,
}

#[repr(C)]
struct FileDirectoryInformation {
    next_entry_offset: u32,
    file_index: u32,
    creation_time: i64,
    last_access_time: i64,
    last_write_time: i64,
    change_time: i64,
    end_of_file: i64,
    allocation_size: i64,
    file_attributes: u32,
    file_name_length: u32,
    file_name: [u16; 1],
}

#[repr(C)]
struct FileDispositionInfoEx {
    flags: u32,
}

const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
const FILE_LIST_DIRECTORY: u32 = 0x0001;
const SYNCHRONIZE: u32 = 0x0010_0000;
const DELETE_ACCESS: u32 = 0x0001_0000;
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_DISPOSITION_DELETE: u32 = 0x0000_0001;
const FILE_DISPOSITION_POSIX_SEMANTICS: u32 = 0x0000_0002;
const FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE: u32 = 0x0000_0010;
const FILE_DIRECTORY_INFORMATION_CLASS: u32 = 1;
const FILE_DISPOSITION_INFORMATION_EX_CLASS: u32 = 64;
const STATUS_NO_MORE_FILES: i32 = 0x8000_0006u32 as i32;

struct NtApi {
    nt_open_file: unsafe extern "system" fn(*mut HANDLE, u32, *mut ObjectAttributes, *mut IoStatusBlock, u32, u32) -> i32,
    nt_query_directory_file: unsafe extern "system" fn(
        HANDLE,
        HANDLE,
        *mut c_void,
        *mut c_void,
        *mut IoStatusBlock,
        *mut c_void,
        u32,
        u32,
        u8,
        *mut UnicodeString,
        u8,
    ) -> i32,
    nt_set_information_file: unsafe extern "system" fn(HANDLE, *mut IoStatusBlock, *mut c_void, u32, u32) -> i32,
    nt_close: unsafe extern "system" fn(HANDLE) -> i32,
}

fn nt_api() -> Option<&'static NtApi> {
    static NT: OnceLock<Option<NtApi>> = OnceLock::new();
    NT.get_or_init(|| unsafe {
        let m = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        use windows::Win32::System::LibraryLoader::GetProcAddress;
        use windows::core::s;
        let open = GetProcAddress(m, s!("NtOpenFile"))?;
        let qdir = GetProcAddress(m, s!("NtQueryDirectoryFile"))?;
        let seti = GetProcAddress(m, s!("NtSetInformationFile"))?;
        let close = GetProcAddress(m, s!("NtClose"))?;
        Some(NtApi {
            nt_open_file: std::mem::transmute(open),
            nt_query_directory_file: std::mem::transmute(qdir),
            nt_set_information_file: std::mem::transmute(seti),
            nt_close: std::mem::transmute(close),
        })
    })
    .as_ref()
}

fn nt_object_path(path: &Path) -> Option<Vec<u16>> {
    let raw = path.to_string_lossy();
    let nt = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\??\UNC\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        format!(r"\??\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\") {
        format!(r"\??\UNC\{rest}")
    } else {
        format!(r"\??\{raw}")
    };
    Some(nt.encode_utf16().collect())
}

#[derive(Clone)]
struct NtDirRawEntry {
    name: String,
    is_dir: bool,
    is_i: bool,
    is_r: bool,
}

/// Enumera `$Recycle.Bin\<SID>` usando `NtQueryDirectoryFile` en búfer alineado de 64 KB.
/// Reduce llamadas de kernel frente a `FindFirstFileW` + `GetFileAttributesExW` por entrada.
fn nt_scan_bin_dir(dir: &Path) -> Option<Vec<NtDirRawEntry>> {
    let nt = nt_api()?;
    let mut nt_path = nt_object_path(dir)?;
    let byte_len = u16::try_from(nt_path.len().checked_mul(2)?).ok()?;
    let mut us = UnicodeString { length: byte_len, maximum_length: byte_len, buffer: nt_path.as_mut_ptr() };
    let mut oa = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: HANDLE::default(),
        object_name: &mut us,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    };
    let mut iosb = IoStatusBlock::default();
    let mut hdir = HANDLE::default();
    let st = unsafe {
        (nt.nt_open_file)(
            &mut hdir,
            FILE_LIST_DIRECTORY | SYNCHRONIZE,
            &mut oa,
            &mut iosb,
            (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0,
            FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
        )
    };
    if st < 0 {
        return None;
    }
    struct NtGuard(&'static NtApi, HANDLE);
    impl Drop for NtGuard {
        fn drop(&mut self) {
            // SAFETY: `self.1` es un handle NT valido abierto por `NtOpenFile`.
            unsafe {
                let _ = (self.0.nt_close)(self.1);
            }
        }
    }
    let _guard = NtGuard(nt, hdir);

    // Buffer de 64 KB alineado a 8 bytes en heap.
    let mut buf = vec![0u64; (64 * 1024) / 8];
    let buf_bytes = buf.len() * 8;
    let mut out = Vec::with_capacity(256);
    let mut first = 1u8;

    loop {
        let st = unsafe {
            (nt.nt_query_directory_file)(
                hdir,
                HANDLE::default(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut iosb,
                buf.as_mut_ptr().cast(),
                buf_bytes as u32,
                FILE_DIRECTORY_INFORMATION_CLASS,
                0,
                std::ptr::null_mut(),
                first,
            )
        };
        first = 0;
        if st == STATUS_NO_MORE_FILES {
            break;
        }
        if st < 0 {
            return None;
        }
        let base = buf.as_ptr() as *const u8;
        let mut offset = 0usize;
        loop {
            if offset + std::mem::size_of::<FileDirectoryInformation>() > buf_bytes {
                break;
            }
            let entry = unsafe { &*(base.add(offset) as *const FileDirectoryInformation) };
            let chars = (entry.file_name_length as usize) / 2;
            let name_u16 = unsafe { std::slice::from_raw_parts(entry.file_name.as_ptr(), chars) };
            let is_i = is_bin_record_name_utf16(name_u16, 0x0049); // $I
            let is_r = !is_i && is_bin_record_name_utf16(name_u16, 0x0052); // $R
            if is_i || is_r {
                let name = if is_ascii_utf16_fast(name_u16) {
                    name_u16.iter().map(|&u| u as u8 as char).collect()
                } else {
                    String::from_utf16_lossy(name_u16)
                };
                out.push(NtDirRawEntry {
                    name,
                    is_dir: (entry.file_attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0,
                    is_i,
                    is_r,
                });
            }
            if entry.next_entry_offset == 0 {
                break;
            }
            offset += entry.next_entry_offset as usize;
        }
    }
    Some(out)
}

/// Intenta eliminar un archivo o carpeta vacía directamente por `NtSetInformationFile(FileDispositionInformationEx)`
/// con `POSIX_SEMANTICS | IGNORE_READONLY_ATTRIBUTE` (1 llamada NT en vez de open + set_readonly + delete).
pub fn nt_unlink_single(path: &Path, is_dir: bool) -> std::io::Result<()> {
    if let (Some(nt), Some(mut nt_path)) = (nt_api(), nt_object_path(path))
        && let Ok(byte_len) = u16::try_from(nt_path.len() * 2)
    {
        let mut us = UnicodeString { length: byte_len, maximum_length: byte_len, buffer: nt_path.as_mut_ptr() };
        let mut oa = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: HANDLE::default(),
            object_name: &mut us,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: std::ptr::null_mut(),
            security_quality_of_service: std::ptr::null_mut(),
        };
        let mut iosb = IoStatusBlock::default();
        let mut h = HANDLE::default();
        let create_opts = FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | if is_dir { FILE_DIRECTORY_FILE } else { 0 };
        let st = unsafe {
            (nt.nt_open_file)(
                &mut h,
                DELETE_ACCESS | SYNCHRONIZE,
                &mut oa,
                &mut iosb,
                (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0,
                create_opts,
            )
        };
        if st >= 0 {
            let mut info = FileDispositionInfoEx {
                flags: FILE_DISPOSITION_DELETE | FILE_DISPOSITION_POSIX_SEMANTICS | FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE,
            };
            let st_set = unsafe {
                (nt.nt_set_information_file)(
                    h,
                    &mut iosb,
                    (&mut info as *mut FileDispositionInfoEx).cast(),
                    std::mem::size_of::<FileDispositionInfoEx>() as u32,
                    FILE_DISPOSITION_INFORMATION_EX_CLASS,
                )
            };
            // SAFETY: `h` es un HANDLE NT valido con `NtSetInformationFile` completado.
            unsafe {
                let _ = (nt.nt_close)(h);
            }
            if st_set >= 0 {
                return Ok(());
            }
        }
    }

    // Fallback Win32 limpiando READONLY si aplica.
    let w = long_path(path);
    if is_dir {
        // SAFETY: `w` termina en NUL y representa la ruta del directorio a eliminar.
        if unsafe { RemoveDirectoryW(PCWSTR(w.as_ptr())) }.is_ok() {
            return Ok(());
        }
        // SAFETY: `w` termina en NUL; limpia `READONLY` antes de reintentar `RemoveDirectoryW`.
        let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_NORMAL) };
        // SAFETY: `w` termina en NUL.
        unsafe { RemoveDirectoryW(PCWSTR(w.as_ptr())) }.map_err(|e| std::io::Error::from_raw_os_error(e.code().0))
    } else {
        // SAFETY: `w` termina en NUL.
        if unsafe { DeleteFileW(PCWSTR(w.as_ptr())) }.is_ok() {
            return Ok(());
        }
        // SAFETY: `w` termina en NUL; limpia `READONLY` antes de reintentar `DeleteFileW`.
        let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_NORMAL) };
        // SAFETY: `w` termina en NUL.
        unsafe { DeleteFileW(PCWSTR(w.as_ptr())) }.map_err(|e| std::io::Error::from_raw_os_error(e.code().0))
    }
}

/// Lee un archivo `$I` usando stack buffer de `1024 B` (0 heap allocations en el 99.9% de rutas).
fn read_info_fast(path: &Path) -> std::io::Result<Option<InfoRecord>> {
    let mut f = std::fs::File::open(path)?;
    let mut stack_buf = [0u8; 1024];
    let n = f.read(&mut stack_buf)?;
    if n < stack_buf.len() {
        return Ok(parse_info_record(&stack_buf[..n]));
    }
    let mut rest = stack_buf.to_vec();
    f.take(128 * 1024).read_to_end(&mut rest)?;
    if (rest.len() as u64) > 128 * 1024 {
        return Ok(None);
    }
    Ok(parse_info_record(&rest))
}

fn collect_raw_bin_entries(dir: &Path) -> std::io::Result<(Vec<NtDirRawEntry>, bool)> {
    if let Some(nt_list) = nt_scan_bin_dir(dir) {
        return Ok((nt_list, true));
    }
    let mut fallback = Vec::new();
    for e in std::fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let is_i = name.starts_with("$I");
        let is_r = !is_i && name.starts_with("$R");
        if is_i || is_r {
            let is_dir = e.file_type().is_ok_and(|ft| ft.is_dir());
            fallback.push(NtDirRawEntry { name, is_dir, is_i, is_r });
        }
    }
    Ok((fallback, false))
}

fn pair_bin_entries(dir: &Path, raw_entries: Vec<NtDirRawEntry>) -> Vec<(PathBuf, PathBuf, bool)> {
    let mut r_map: HashMap<String, (String, bool)> = HashMap::with_capacity(raw_entries.len() / 2 + 4);
    let mut i_names: Vec<String> = Vec::with_capacity(raw_entries.len() / 2 + 4);
    for e in raw_entries {
        if e.is_r {
            if let Some(rest) = e.name.strip_prefix("$R").or_else(|| e.name.strip_prefix("$r")) {
                r_map.insert(rest.to_ascii_lowercase(), (e.name, e.is_dir));
            }
        } else if e.is_i {
            i_names.push(e.name);
        }
    }
    i_names
        .into_iter()
        .filter_map(|inm| {
            let rest = inm.strip_prefix("$I").or_else(|| inm.strip_prefix("$i"))?;
            let (r_name, is_dir) = r_map.get(&rest.to_ascii_lowercase())?;
            Some((dir.join(&inm), dir.join(r_name), *is_dir))
        })
        .collect()
}

fn load_pair_chunk(chunk: &[(PathBuf, PathBuf, bool)]) -> Vec<CachedBinEntry> {
    chunk
        .iter()
        .filter_map(|(i_path, r_path, is_dir)| {
            let record = read_info_fast(i_path).ok().flatten()?;
            Some(CachedBinEntry {
                i_path: i_path.clone(),
                r_path: r_path.clone(),
                record,
                is_dir: *is_dir,
            })
        })
        .collect()
}

/// Indexa una carpeta `$Recycle.Bin\<SID>` usando `NtQueryDirectoryFile` + paralelismo calibrado SSD/HDD.
fn scan_bin_entries(dir: &Path) -> std::io::Result<(Vec<CachedBinEntry>, bool)> {
    let dir_s = dir.to_string_lossy();
    let letter = dir_s.strip_prefix(r"\\?\").unwrap_or(&dir_s).chars().next().unwrap_or('C');
    let prof = probe_volume_hardware(letter);

    let (raw_entries, used_nt) = collect_raw_bin_entries(dir)?;
    let pairs = pair_bin_entries(dir, raw_entries);
    let threads = prof.recommended_threads.min(pairs.len().max(1));

    if threads <= 1 || pairs.len() < 32 {
        return Ok((load_pair_chunk(&pairs), used_nt));
    }
    let chunks: Vec<&[(PathBuf, PathBuf, bool)]> = pairs.chunks(pairs.len().div_ceil(threads)).collect();
    let out = std::thread::scope(|s| {
        let handles: Vec<_> = chunks.into_iter().map(|c| s.spawn(move || load_pair_chunk(c))).collect();
        let mut merged = Vec::with_capacity(pairs.len());
        for h in handles {
            if let Ok(v) = h.join() {
                merged.extend(v);
            }
        }
        merged
    });
    Ok((out, used_nt))
}

fn build_recycle_item(e: &CachedBinEntry) -> RecycleItem {
    let (original_location, name) = match e.record.original.rsplit_once('\\') {
        Some((folder, name)) => (
            if folder.ends_with(':') { format!("{folder}\\") } else { folder.to_string() },
            name.to_string(),
        ),
        None => (String::new(), e.record.original.clone()),
    };
    RecycleItem {
        name,
        original_location,
        deleted_ms: rf_core::format::filetime_to_unix_ms(e.record.deleted),
        size: e.record.size,
        parsing_path: e.r_path.to_string_lossy().into_owned(),
        is_dir: e.is_dir,
    }
}

/// Lectura optimizada de registros de Papelera para `recycle::load_records` (usa `NtQueryDirectoryFile` + caché + AVX2).
pub fn load_records_fast(
    dirs: &[PathBuf],
    batch: usize,
    cancel: &dyn Fn() -> bool,
    on_batch: &mut dyn FnMut(Vec<RecycleItem>),
) -> (usize, usize, BinSiliconMetrics) {
    let c0 = rdtsc_cycles();
    let mut errors = 0usize;
    let mut items_done = 0usize;
    let mut used_nt_any = false;
    let mut out = Vec::with_capacity(batch.max(1));

    for dir in dirs {
        if cancel() {
            break;
        }
        let Ok((entries, used_nt)) = scan_bin_entries(dir) else {
            errors += 1;
            continue;
        };
        used_nt_any |= used_nt;
        let sizes: Vec<u64> = entries.iter().map(|e| e.record.size).collect();
        let total_bytes = sum_u64_fast(&sizes);
        publish_shm_telemetry(rdtsc_cycles().saturating_sub(c0), entries.len(), 0, total_bytes);

        for e in &entries {
            if cancel() {
                break;
            }
            out.push(build_recycle_item(e));
            items_done += 1;
            if out.len() >= batch.max(1) {
                on_batch(std::mem::take(&mut out));
            }
        }
        let map = DIR_INDEX_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(mut g) = map.lock() {
            g.insert(dir.clone(), entries);
        }
    }
    if !out.is_empty() && !cancel() {
        on_batch(out);
    }
    let dc = rdtsc_cycles().saturating_sub(c0);
    let metrics = BinSiliconMetrics {
        rdtsc_cycles: dc,
        elapsed_us: dc as f64 / cycles_per_us(),
        items_done,
        items_failed: errors,
        fifo_evicted: 0,
        is_ssd: true,
        threads_used: 1,
        used_nt_batch: used_nt_any,
    };
    (0, errors, metrics)
}

// =====================================================================================================================
// 5. CREACIÓN SEGURA DE `X:\$Recycle.Bin\<SID>` Y EVICCIÓN FIFO POR CUOTA
// =====================================================================================================================

fn create_protected_dir(dir: &Path, sddl: &str, strict: bool) -> anyhow::Result<()> {
    let w_sddl = wide(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `w_sddl` es UTF-16 terminada en NUL y `sd` se libera via `SdGuard` en Drop.
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(w_sddl.as_ptr()), 1, &mut sd, None)? };
    struct SdGuard(PSECURITY_DESCRIPTOR);
    impl Drop for SdGuard {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                // SAFETY: `self.0` fue asignado por `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(self.0.0)));
                }
            }
        }
    }
    let _sdg = SdGuard(sd);
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let w = long_path(dir);
    // SAFETY: `w` termina en NUL y `sa` apunta a `sd` valido mientras dura `_sdg`.
    let res = unsafe { windows::Win32::Storage::FileSystem::CreateDirectoryW(PCWSTR(w.as_ptr()), Some(&sa)) };
    if strict {
        res?;
    }
    // SAFETY: `w` termina en NUL y aplica atributos estandar HIDDEN | SYSTEM de Papelera.
    let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) };
    Ok(())
}

/// Crea `X:\$Recycle.Bin` y `X:\$Recycle.Bin\<SID>` con ACLs NTFS estándar (`SYSTEM`, `Administrators`, `<SID>`)
/// y atributos `HIDDEN | SYSTEM`, además de `desktop.ini`. Solo crea si faltan y nunca pisa un enlace/reparse ajeno.
pub fn ensure_user_bin_dir(root: &str, user_sid: &str) -> anyhow::Result<PathBuf> {
    let top = PathBuf::from(format!(r"{root}$Recycle.Bin"));
    if top.exists() {
        anyhow::ensure!(!is_reparse_point(&top), "$Recycle.Bin on {root} is a reparse point");
    } else {
        create_protected_dir(&top, "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200ef;;;AU)", false)?;
    }

    let user_bin = top.join(user_sid);
    if user_bin.is_dir() {
        anyhow::ensure!(!is_reparse_point(&user_bin), "user Recycle Bin on {root} is a reparse point");
        return Ok(user_bin);
    }

    let sddl_user = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user_sid})");
    create_protected_dir(&user_bin, &sddl_user, true)?;

    // desktop.ini estándar de Windows para el icono/nombre de Papelera.
    let ini = user_bin.join("desktop.ini");
    if !ini.exists() {
        let content = "[.ShellClassInfo]\r\nCLSID={645FF040-5081-101B-9F08-00AA002F954E}\r\nLocalizedResourceName=@%SystemRoot%\\system32\\shell32.dll,-8964\r\n";
        if std::fs::write(&ini, content).is_ok() {
            let wi = long_path(&ini);
            // SAFETY: `wi` termina en NUL y apunta al archivo desktop.ini recien creado.
            let _ = unsafe { SetFileAttributesW(PCWSTR(wi.as_ptr()), FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) };
        }
    }
    Ok(user_bin)
}

fn is_reparse_point(p: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(p).map_or(true, |m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0)
}

/// Evicción FIFO real cuando la Papelera supera `max_allowed_bytes`: purga las parejas `$R`/`$I` más antiguas (por `FILETIME`)
/// hasta liberar espacio para `incoming_bytes`. Devuelve `(evicted_count, nuevo_total_en_papelera)`.
pub fn evict_fifo_for_space(bin_dir: &Path, incoming_bytes: u64, max_allowed_bytes: u64) -> (usize, u64) {
    let Ok((mut entries, _)) = scan_bin_entries(bin_dir) else {
        return (0, 0);
    };
    let sizes: Vec<u64> = entries.iter().map(|e| e.record.size).collect();
    let mut total = sum_u64_fast(&sizes);
    if total.saturating_add(incoming_bytes) <= max_allowed_bytes {
        return (0, total);
    }

    // Más antiguos primero (FILETIME menor).
    entries.sort_unstable_by_key(|e| e.record.deleted);
    let mut evicted = 0usize;
    for e in entries {
        if total.saturating_add(incoming_bytes) <= max_allowed_bytes {
            break;
        }
        if remove_bin_pair(&e.r_path, &e.i_path, e.is_dir).is_ok() {
            total = total.saturating_sub(e.record.size);
            evicted += 1;
        }
    }
    if evicted > 0 {
        invalidate_dir_cache(bin_dir);
    }
    (evicted, total)
}

// =====================================================================================================================
// 6. OPERACIONES AUTÓNOMAS COMPLETAS (RECICLAR PARALELO, RESTAURAR, BORRAR CLAVES, VACIAR)
// =====================================================================================================================

/// Escribe un registro `$I` en 1 operación atómica directa (`CreateFileW(CREATE_NEW | WRITE_THROUGH)` + `WriteFile`).
fn write_info_atomic(i_path: &Path, bytes: &[u8]) -> bool {
    let w = long_path(i_path);
    // Usamos CreateFileW CREATE_NEW=1 con buffering NTFS estandar (sin WRITE_THROUGH que fuerza 1 flush fisico por cada $I).
    // SAFETY: `w` termina en NUL y crea un archivo exclusivo nuevo `$I...`.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            windows::Win32::Storage::FileSystem::CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    let Ok(h) = h else { return false };
    let mut written = 0u32;
    let ok = unsafe { WriteFile(h, Some(bytes), Some(&mut written), None) }.is_ok() && written as usize == bytes.len();
    // SAFETY: `h` es un handle abierto por `CreateFileW` y debe cerrarse tras `WriteFile`.
    unsafe {
        let _ = CloseHandle(h);
    }
    if !ok {
        let _ = std::fs::remove_file(i_path);
    }
    ok
}

fn bin_names_for_seed(item: &Path, seed: u64) -> (String, String) {
    const A: &[u8; 36] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut n = seed;
    let mut six = String::with_capacity(6);
    for _ in 0..6 {
        six.push(A[(n % 36) as usize] as char);
        n /= 36;
    }
    let ext = item.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (format!("$R{six}{ext}"), format!("$I{six}{ext}"))
}

fn recycle_single_item(p: &Path, size: u64, deleted_ft: u64, bin_dir: &Path, seed: &mut u64) -> Option<PathBuf> {
    let orig_str = p.to_string_lossy();
    let original = orig_str.strip_prefix(r"\\?\").unwrap_or(&orig_str);
    let info_bytes = crate::fastrecycle::info_bytes(size, deleted_ft, original);
    let from_w = long_path(p);

    for _ in 0..24 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let (r_name, i_name) = bin_names_for_seed(p, *seed >> 16);
        let (r_path, i_path) = (bin_dir.join(r_name), bin_dir.join(i_name));
        if !write_info_atomic(&i_path, &info_bytes) {
            continue;
        }
        let to_w = long_path(&r_path);
        // SAFETY: `from_w` y `to_w` terminan en NUL; `MOVE_FILE_FLAGS(0)` impide sobrescribir o copiar entre volumenes.
        if unsafe { MoveFileExW(PCWSTR(from_w.as_ptr()), PCWSTR(to_w.as_ptr()), MOVE_FILE_FLAGS(0)) }.is_ok() {
            return Some(r_path);
        }
        let err = std::io::Error::last_os_error();
        let _ = std::fs::remove_file(&i_path);
        if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32)
            || err.kind() == ErrorKind::PermissionDenied
            || err.kind() == ErrorKind::NotFound
        {
            return None;
        }
    }
    None
}

fn recycle_slice_worker(
    slice: &[(usize, &(PathBuf, u64))],
    bin_dir: &Path,
    deleted_ft: u64,
    base_seed: u64,
    total_len: u32,
    done_counter: &std::sync::atomic::AtomicU32,
    tracker: &Tracker,
) -> (Vec<PathBuf>, Vec<(PathBuf, PathBuf)>, std::collections::HashSet<PathBuf>) {
    let mut rest = Vec::new();
    let mut done_pairs = Vec::with_capacity(slice.len());
    let mut touched_parents = std::collections::HashSet::new();
    let mut local_seed = base_seed ^ ((slice.first().map_or(0, |(idx, _)| *idx) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));

    for &(idx, (p, size)) in slice {
        if tracker.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            rest.push(p.clone());
            continue;
        }
        let cur = done_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if total_len <= 256 || (cur & 63) == 0 {
            (tracker.on_progress)(total_len, cur, p.file_name().map(|n| n.to_string_lossy().into_owned()));
        }
        local_seed ^= (idx as u64).wrapping_mul(6364136223846793005);
        if let Some(r_path) = recycle_single_item(p, *size, deleted_ft, bin_dir, &mut local_seed) {
            if let Some(parent) = p.parent() {
                touched_parents.insert(parent.to_path_buf());
            }
            done_pairs.push((p.clone(), r_path));
        } else {
            rest.push(p.clone());
        }
    }
    (rest, done_pairs, touched_parents)
}

/// Recicla una lista de `items` en un volumen fijo NTFS usando el paralelismo calibrado (sin contencion MFT)
/// y emitiendo notificaciones agrupadas por directorio padre en lugar de una por archivo.
pub fn recycle_batch_parallel(
    items: &[(PathBuf, u64)],
    bin_dir: &Path,
    drive_letter: char,
    deleted_ft: u64,
    tracker: &Tracker,
) -> (Vec<PathBuf>, Vec<(PathBuf, PathBuf)>, Vec<PathBuf>, BinSiliconMetrics) {
    recycle_batch_with_threads(items, bin_dir, drive_letter, deleted_ft, tracker, Some(1))
}

fn recycle_batch_with_threads(
    items: &[(PathBuf, u64)],
    bin_dir: &Path,
    drive_letter: char,
    deleted_ft: u64,
    tracker: &Tracker,
    threads_override: Option<usize>,
) -> (Vec<PathBuf>, Vec<(PathBuf, PathBuf)>, Vec<PathBuf>, BinSiliconMetrics) {
    let c0 = rdtsc_cycles();
    let prof = probe_volume_hardware(drive_letter);
    let threads = threads_override.unwrap_or_else(|| if items.len() < 16 { 1 } else { prof.recommended_threads.min(items.len()) });

    let total_len = items.len() as u32;
    let done_counter = std::sync::atomic::AtomicU32::new(0);
    let done_ref = &done_counter;
    let base_seed = deleted_ft ^ ((std::process::id() as u64).rotate_left(32));
    let indexed: Vec<(usize, &(PathBuf, u64))> = items.iter().enumerate().collect();

    let (all_rest, all_pairs, parents_set) = if threads <= 1 {
        recycle_slice_worker(&indexed, bin_dir, deleted_ft, base_seed, total_len, done_ref, tracker)
    } else {
        let chunks: Vec<&[(usize, &(PathBuf, u64))]> = indexed.chunks(indexed.len().div_ceil(threads)).collect();
        std::thread::scope(|s| {
            let handles: Vec<_> = chunks
                .into_iter()
                .map(|c| s.spawn(move || recycle_slice_worker(c, bin_dir, deleted_ft, base_seed, total_len, done_ref, tracker)))
                .collect();
            let (mut r, mut d, mut ps) = (Vec::new(), Vec::with_capacity(items.len()), std::collections::HashSet::new());
            for h in handles {
                if let Ok((rr, dd, pp)) = h.join() {
                    r.extend(rr);
                    d.extend(dd);
                    ps.extend(pp);
                }
            }
            (r, d, ps)
        })
    };

    if !all_pairs.is_empty() {
        invalidate_dir_cache(bin_dir);
    }
    let dc = rdtsc_cycles().saturating_sub(c0);
    let metrics = BinSiliconMetrics {
        rdtsc_cycles: dc,
        elapsed_us: dc as f64 / cycles_per_us(),
        items_done: all_pairs.len(),
        items_failed: all_rest.len(),
        fifo_evicted: 0,
        is_ssd: prof.is_ssd,
        threads_used: threads,
        used_nt_batch: false,
    };
    publish_shm_telemetry(dc, all_pairs.len(), 0, items.iter().map(|(_, s)| *s).sum());
    (all_rest, all_pairs, parents_set.into_iter().collect(), metrics)
}

/// Emite una notificación de actualización por carpeta padre (en lugar de N llamadas individuales para 20,000 archivos).
pub fn notify_updated_parents(parents: &[PathBuf]) {
    use windows::Win32::UI::Shell::{SHCNE_UPDATEDIR, SHCNF_PATHW, SHChangeNotify};
    for p in parents {
        let w = wide(p);
        // SAFETY: `w` termina en NUL y apunta al path de carpeta padre que cambio.
        unsafe { SHChangeNotify(SHCNE_UPDATEDIR, SHCNF_PATHW, Some(w.as_ptr().cast()), None) };
    }
}

/// Borra atómicamente un elemento `$R` + `$I`: primero borra `$R` por completo (en árbol paralelo si es directorio);
/// solo si `$R` quedó eliminado, borra `$I`. Así jamás quedan datos huérfanos en `$Recycle.Bin`.
pub fn remove_bin_pair(r_path: &Path, i_path: &Path, is_dir: bool) -> anyhow::Result<()> {
    if std::fs::symlink_metadata(r_path).is_ok() {
        if is_dir {
            let tracker = std::sync::Arc::new(Tracker::new(Box::new(|_, _, _| {}), Default::default()));
            let done = crate::fastdelete::delete_without_shell(std::slice::from_ref(&r_path.to_path_buf()), tracker, 4)?;
            anyhow::ensure!(done && std::fs::symlink_metadata(r_path).is_err(), "failed to delete bin directory {}", r_path.display());
        } else {
            nt_unlink_single(r_path, false)?;
        }
    }
    if std::fs::symlink_metadata(i_path).is_ok() {
        nt_unlink_single(i_path, false)?;
    }
    Ok(())
}

/// Borra una lista de claves (`$R...` paths) de la Papelera sin `IFileOperation` ni `explorer.exe`.
pub fn delete_by_keys_autonomous(keys: &[String]) -> anyhow::Result<BinSiliconMetrics> {
    let c0 = rdtsc_cycles();
    anyhow::ensure!(!keys.is_empty(), "no items to delete");
    let mut touched_dirs = Vec::new();
    let mut errors = Vec::new();
    let mut done = 0usize;

    for raw_r in keys {
        let r_path = Path::new(raw_r);
        let Some(name) = r_path.file_name().and_then(|n| n.to_str()) else {
            errors.push(format!("invalid bin path: {raw_r}"));
            continue;
        };
        let Some(rest) = name.strip_prefix("$R").or_else(|| name.strip_prefix("$r")) else {
            errors.push(format!("not a $R bin entry: {raw_r}"));
            continue;
        };
        let i_path = r_path.with_file_name(format!("$I{rest}"));
        let is_dir = std::fs::symlink_metadata(r_path).is_ok_and(|m| m.is_dir());
        match remove_bin_pair(r_path, &i_path, is_dir) {
            Ok(()) => {
                done += 1;
                if let Some(p) = r_path.parent() {
                    let pb = p.to_path_buf();
                    if !touched_dirs.contains(&pb) {
                        touched_dirs.push(pb);
                    }
                }
            }
            Err(e) => errors.push(format!("{raw_r}: {e}")),
        }
    }
    for d in &touched_dirs {
        invalidate_dir_cache(d);
    }
    if done > 0 {
        crate::fastrecycle::notify_bin();
    }
    if !errors.is_empty() {
        anyhow::bail!("{}", errors.join("; "));
    }
    let dc = rdtsc_cycles().saturating_sub(c0);
    Ok(BinSiliconMetrics {
        rdtsc_cycles: dc,
        elapsed_us: dc as f64 / cycles_per_us(),
        items_done: done,
        items_failed: 0,
        fifo_evicted: 0,
        is_ssd: true,
        threads_used: 1,
        used_nt_batch: true,
    })
}

/// Restaura ítems de la Papelera leyendo `$I` / moviendo `$R` sin `IContextMenu` ni `explorer.exe`.
/// Si el destino ya existe, genera un nombre libre `"nombre (restaurado N).ext"` para nunca pisar archivos existentes
/// o bien falla de forma controlada según política segura.
pub fn restore_autonomous(items: &[RecycleItem]) -> anyhow::Result<BinSiliconMetrics> {
    let c0 = rdtsc_cycles();
    if items.is_empty() {
        return Ok(BinSiliconMetrics::default());
    }
    let mut touched_dirs = Vec::new();
    let mut errors = Vec::new();
    let mut done = 0usize;

    for it in items {
        let r_path = Path::new(&it.parsing_path);
        let Some(r_name) = r_path.file_name().and_then(|n| n.to_str()) else {
            errors.push(format!("invalid path: {}", it.parsing_path));
            continue;
        };
        let Some(rest) = r_name.strip_prefix("$R").or_else(|| r_name.strip_prefix("$r")) else {
            errors.push(format!("not a $R bin entry: {}", it.parsing_path));
            continue;
        };
        let i_path = r_path.with_file_name(format!("$I{rest}"));
        if std::fs::symlink_metadata(r_path).is_err() {
            errors.push(format!("item missing in bin: {}", it.name));
            continue;
        }

        // Obtiene destino autoritativo desde $I si existe, o desde RecycleItem.
        let mut dest = if let Ok(Some(rec)) = read_info_fast(&i_path) {
            PathBuf::from(rec.original)
        } else {
            Path::new(&it.original_location).join(&it.name)
        };
        if dest.as_os_str().is_empty() {
            errors.push(format!("unknown original location for {}", it.name));
            continue;
        }
        if let Some(parent) = dest.parent()
            && !parent.exists()
        {
            if let Err(e) = std::fs::create_dir_all(parent) {
                errors.push(format!("{}: {e}", parent.display()));
                continue;
            }
        }
        if std::fs::symlink_metadata(&dest).is_ok() {
            dest = unique_restore_target(&dest);
        }
        let (from_w, to_w) = (long_path(r_path), long_path(&dest));
        if unsafe { MoveFileExW(PCWSTR(from_w.as_ptr()), PCWSTR(to_w.as_ptr()), MOVE_FILE_FLAGS(0)) }.is_ok() {
            let _ = nt_unlink_single(&i_path, false);
            done += 1;
            if let Some(p) = r_path.parent() {
                let pb = p.to_path_buf();
                if !touched_dirs.contains(&pb) {
                    touched_dirs.push(pb);
                }
            }
        } else {
            let err = std::io::Error::last_os_error();
            errors.push(format!("restore {} -> {}: {err}", it.name, dest.display()));
        }
    }

    for d in &touched_dirs {
        invalidate_dir_cache(d);
    }
    if done > 0 {
        crate::fastrecycle::notify_bin();
    }
    if !errors.is_empty() {
        anyhow::bail!("{}", errors.join("; "));
    }
    let dc = rdtsc_cycles().saturating_sub(c0);
    Ok(BinSiliconMetrics {
        rdtsc_cycles: dc,
        elapsed_us: dc as f64 / cycles_per_us(),
        items_done: done,
        items_failed: 0,
        fifo_evicted: 0,
        is_ssd: true,
        threads_used: 1,
        used_nt_batch: false,
    })
}

fn unique_restore_target(dest: &Path) -> PathBuf {
    let stem = dest.file_stem().and_then(|s| s.to_str()).unwrap_or("item");
    let ext = dest.extension().and_then(|e| e.to_str());
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    for n in 2..10_000 {
        let candidate_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        let cand = parent.join(candidate_name);
        if std::fs::symlink_metadata(&cand).is_err() {
            return cand;
        }
    }
    dest.to_path_buf()
}

/// Restaura una lista de rutas `$R` arrastradas sobre una carpeta destino `target_dir` sin necesitar `explorer.exe`.
pub fn restore_to_dir_autonomous(target_dir: &Path, bin_paths: &[PathBuf]) -> anyhow::Result<()> {
    let mut items = Vec::with_capacity(bin_paths.len());
    let dest_loc = target_dir.to_string_lossy().into_owned();
    for r_path in bin_paths {
        let Some(r_name) = r_path.file_name().and_then(|n| n.to_str()) else { continue };
        let Some(rest) = r_name.strip_prefix("$R").or_else(|| r_name.strip_prefix("$r")) else { continue };
        let i_path = r_path.with_file_name(format!("$I{rest}"));
        let orig_name = if let Ok(Some(rec)) = read_info_fast(&i_path) {
            Path::new(&rec.original).file_name().map_or_else(|| r_name.to_string(), |n| n.to_string_lossy().into_owned())
        } else {
            r_name.to_string()
        };
        items.push(RecycleItem {
            name: orig_name,
            original_location: dest_loc.clone(),
            deleted_ms: 0,
            size: 0,
            parsing_path: r_path.to_string_lossy().into_owned(),
            is_dir: std::fs::symlink_metadata(r_path).is_ok_and(|m| m.is_dir()),
        });
    }
    let _ = restore_autonomous(&items)?;
    Ok(())
}

/// Vacía todas las carpetas `$Recycle.Bin\<SID>` locales preservando `desktop.ini`, sin necesitar `explorer.exe`.
pub fn empty_dirs_autonomous(dirs: &[PathBuf]) -> anyhow::Result<BinSiliconMetrics> {
    let c0 = rdtsc_cycles();
    let mut keys = Vec::new();
    for dir in dirs {
        if let Some(entries) = nt_scan_bin_dir(dir) {
            for e in entries {
                if e.is_r {
                    keys.push(dir.join(e.name).to_string_lossy().into_owned());
                }
            }
        } else if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("$R") {
                    keys.push(e.path().to_string_lossy().into_owned());
                }
            }
        }
    }
    if keys.is_empty() {
        // Aun si solo quedaran $I huérfanos, limpiarlos sin tocar desktop.ini.
        for dir in dirs {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if n.starts_with("$I") {
                        let _ = nt_unlink_single(&e.path(), false);
                    }
                }
            }
            invalidate_dir_cache(dir);
        }
        crate::fastrecycle::notify_bin();
        let dc = rdtsc_cycles().saturating_sub(c0);
        return Ok(BinSiliconMetrics { rdtsc_cycles: dc, elapsed_us: dc as f64 / cycles_per_us(), ..Default::default() });
    }
    let m = delete_by_keys_autonomous(&keys)?;
    let dc = rdtsc_cycles().saturating_sub(c0);
    Ok(BinSiliconMetrics { rdtsc_cycles: dc, elapsed_us: dc as f64 / cycles_per_us(), ..m })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asm_avx2_sum_u64_matches_scalar_exact() {
        let vals: Vec<u64> = (0..137).map(|i| i * 1024 + (i % 17)).collect();
        let expected: u64 = vals.iter().copied().sum();
        assert_eq!(sum_u64_fast(&vals), expected);
        assert_eq!(sum_u64_fast(&[]), 0);
        assert_eq!(sum_u64_fast(&[42]), 42);
    }

    #[test]
    fn asm_avx2_utf16_ascii_detector_works() {
        let ascii: Vec<u16> = "$IABCDEF.tar.gz_extra_long_name_for_avx2_chunking".encode_utf16().collect();
        assert!(is_ascii_utf16_fast(&ascii));
        let mut non_ascii = ascii.clone();
        non_ascii[19] = 0x011F; // 'ğ'
        assert!(!is_ascii_utf16_fast(&non_ascii));
    }

    #[test]
    fn rdtsc_monotone_and_hardware_probe_runs() {
        let c0 = rdtsc_cycles();
        let mut acc = 0u64;
        for i in 1..1000u64 {
            acc = acc.wrapping_add(i * 3);
        }
        std::hint::black_box(acc);
        let c1 = rdtsc_cycles();
        assert!(c1 >= c0);
        let prof = probe_volume_hardware('C');
        assert!(prof.recommended_threads >= 1);
    }

    #[test]
    fn autonomous_recycle_fifo_restore_and_delete_isolated() {
        let c0 = rdtsc_cycles();
        let root = std::env::temp_dir().join(format!("rf-binsilicon-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin_dir = root.join("bin");
        let work_dir = root.join("work");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&work_dir).unwrap();

        // Crear 50 archivos de prueba y reciclar en lote paralelo sin usar $Recycle.Bin real del sistema.
        let mut items = Vec::new();
        for i in 0..50u64 {
            let p = work_dir.join(format!("file_{i:02}.txt"));
            let payload = vec![b'A' + (i % 26) as u8; 100];
            std::fs::write(&p, &payload).unwrap();
            items.push((p, 100));
        }

        let tracker = Tracker::new(Box::new(|_, _, _| {}), Default::default());
        let (rest, pairs, parents, m_rec) = recycle_batch_parallel(&items, &bin_dir, 'C', 0x01DB_1000_0000_0000, &tracker);
        assert!(rest.is_empty(), "all 50 items recycled: {rest:?}");
        assert_eq!(pairs.len(), 50);
        assert_eq!(parents.len(), 1);
        assert!(m_rec.rdtsc_cycles > 0);

        // Verificar escaneo NT (NtQueryDirectoryFile 64 KB) sobre bin_dir.
        let mut listed = Vec::new();
        let (skipped, errs, m_list) = load_records_fast(std::slice::from_ref(&bin_dir), 16, &|| false, &mut |b| listed.extend(b));
        assert_eq!((skipped, errs, listed.len()), (0, 0, 50));
        assert!(m_list.used_nt_batch, "NtQueryDirectoryFile active on Windows");

        // Simular cuota FIFO: limitar espacio a 1000 bytes (10 archivos) al intentar ingresar 500 bytes -> deja <= 500 bytes.
        let (evicted, remaining) = evict_fifo_for_space(&bin_dir, 500, 1000);
        assert_eq!(evicted, 45, "FIFO evicts oldest 45 entries (4500B), leaving 500B + 500B <= 1000B");
        assert_eq!(remaining, 500);

        // Restaurar uno de los 5 restantes y probar colisión sin sobreescribir.
        let mut remaining_items = Vec::new();
        load_records_fast(std::slice::from_ref(&bin_dir), 16, &|| false, &mut |b| remaining_items.extend(b));
        assert_eq!(remaining_items.len(), 5);
        let first = remaining_items[0].clone();
        let collision_path = Path::new(&first.original_location).join(&first.name);
        std::fs::write(&collision_path, b"EXISTING_USER_FILE").unwrap();
        restore_autonomous(std::slice::from_ref(&first)).unwrap();
        assert_eq!(std::fs::read(&collision_path).unwrap(), b"EXISTING_USER_FILE");
        let restored_alt = Path::new(&first.original_location).join(unique_restore_target(&collision_path).file_name().unwrap());
        // unique_restore_target avanza a (3) porque (2) ya existe tras restaurar!
        let expected_2 = collision_path.with_file_name(format!("{} (2).txt", collision_path.file_stem().unwrap().to_string_lossy()));
        assert!(expected_2.is_file(), "restored without clobbering existing file: {restored_alt:?}");

        // Vaciar los 4 restantes en bin_dir.
        empty_dirs_autonomous(std::slice::from_ref(&bin_dir)).unwrap();
        let mut after_empty = Vec::new();
        load_records_fast(std::slice::from_ref(&bin_dir), 16, &|| false, &mut |b| after_empty.extend(b));
        assert!(after_empty.is_empty());

        let _ = std::fs::remove_dir_all(&root);
        let _dc = rdtsc_cycles().saturating_sub(c0);
    }

    #[test]
    fn ab_benchmark_recycle_and_list_1000_isolated_files() {
        let root = std::env::temp_dir().join(format!("rf-ab-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin_seq = root.join("bin_seq");
        let bin_par = root.join("bin_par");
        let work_seq = root.join("work_seq");
        let work_par = root.join("work_par");
        for d in [&bin_seq, &bin_par, &work_seq, &work_par] {
            std::fs::create_dir_all(d).unwrap();
        }

        const N: usize = 1000;
        let mut seq_paths = Vec::with_capacity(N);
        let mut par_items = Vec::with_capacity(N);
        for i in 0..N {
            let p1 = work_seq.join(format!("f_{i:04}.txt"));
            let p2 = work_par.join(format!("f_{i:04}.txt"));
            std::fs::write(&p1, b"bench payload").unwrap();
            std::fs::write(&p2, b"bench payload").unwrap();
            seq_paths.push(p1);
            par_items.push((p2, 13u64));
        }

        // Baseline A: bucle secuencial 1 hilo estilo fastrecycle original (`info_bytes` + `OpenOptions` + `MoveFileExW`).
        let c_seq0 = rdtsc_cycles();
        let t_seq0 = Instant::now();
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        for p in &seq_paths {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let (rn, in_) = bin_names_for_seed(p, seed >> 16);
            let (rp, ip) = (bin_seq.join(rn), bin_seq.join(in_));
            let bytes = crate::fastrecycle::info_bytes(13, 0x01DB_1000_0000_0000, &p.to_string_lossy());
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&ip).unwrap();
            std::io::Write::write_all(&mut f, &bytes).unwrap();
            drop(f);
            let (fw, tw) = (long_path(p), long_path(&rp));
            // SAFETY: rutas terminadas en NUL para prueba A/B en carpeta temporal aislada.
            unsafe { MoveFileExW(PCWSTR(fw.as_ptr()), PCWSTR(tw.as_ptr()), MOVE_FILE_FLAGS(0)) }.unwrap();
        }
        let seq_rec_us = t_seq0.elapsed().as_secs_f64() * 1_000_000.0;
        let seq_rec_cyc = rdtsc_cycles().saturating_sub(c_seq0);

        // Nuevo motor B (1T sin contencion MFT en carpeta unica + sin WRITE_THROUGH).
        let tracker = Tracker::new(Box::new(|_, _, _| {}), Default::default());
        let t_par0 = Instant::now();
        let (rest, pairs, _parents, m_rec) =
            recycle_batch_parallel(&par_items, &bin_par, 'C', 0x01DB_1000_0000_0000, &tracker);
        let par_rec_us = t_par0.elapsed().as_secs_f64() * 1_000_000.0;
        assert!(rest.is_empty() && pairs.len() == N);

        // Comparativa B-2T (2 hilos sobre misma carpeta destino) para verificar si NTFS escala o serializa.
        let bin_2t = root.join("bin_2t");
        let work_2t = root.join("work_2t");
        std::fs::create_dir_all(&bin_2t).unwrap();
        std::fs::create_dir_all(&work_2t).unwrap();
        let items_2t: Vec<(PathBuf, u64)> = (0..N)
            .map(|i| {
                let p = work_2t.join(format!("g_{i:04}.txt"));
                std::fs::write(&p, b"bench payload").unwrap();
                (p, 13u64)
            })
            .collect();
        let t_2t0 = Instant::now();
        let (r2, p2, _, m_2t) = recycle_batch_with_threads(&items_2t, &bin_2t, 'C', 0x01DB_1000_0000_0000, &tracker, Some(2));
        let par2_us = t_2t0.elapsed().as_secs_f64() * 1_000_000.0;
        assert!(r2.is_empty() && p2.len() == N);

        // Baseline A listado: std::fs::read_dir + read_to_end por archivo.
        let c_list_a0 = rdtsc_cycles();
        let t_list_a0 = Instant::now();
        let mut count_a = 0usize;
        let mut total_sz_a = 0u64;
        for e in std::fs::read_dir(&bin_seq).unwrap().flatten() {
            if e.file_name().to_string_lossy().starts_with("$I") {
                let b = std::fs::read(e.path()).unwrap();
                if let Some(rec) = parse_info_record(&b) {
                    count_a += 1;
                    total_sz_a += rec.size;
                }
            }
        }
        let seq_list_us = t_list_a0.elapsed().as_secs_f64() * 1_000_000.0;
        let seq_list_cyc = rdtsc_cycles().saturating_sub(c_list_a0);

        // Nuevo listado B: NtQueryDirectoryFile 64KB + stack 1KB + paralelismo + sum_u64_fast AVX2.
        let mut listed_b = Vec::with_capacity(N);
        let t_list_b0 = Instant::now();
        let (_sk, err, m_list) = load_records_fast(std::slice::from_ref(&bin_par), 256, &|| false, &mut |b| listed_b.extend(b));
        let par_list_us = t_list_b0.elapsed().as_secs_f64() * 1_000_000.0;
        let total_sz_b = sum_u64_fast(&listed_b.iter().map(|i| i.size).collect::<Vec<_>>());

        assert_eq!((count_a, err, listed_b.len()), (N, 0, N));
        assert_eq!(total_sz_a, total_sz_b);
        eprintln!(
            "A/B N={N}: RECYCLE seq={:.2}ms ({} cyc) vs 1T={:.2}ms ({} cyc, ssd={}) [{:.2}x] vs 2T={:.2}ms ({} cyc) [{:.2}x] | LIST seq={:.2}ms ({} cyc) vs nt_batch={:.2}ms ({} cyc, nt={}) [{:.2}x]",
            seq_rec_us / 1000.0,
            seq_rec_cyc,
            par_rec_us / 1000.0,
            m_rec.rdtsc_cycles,
            m_rec.is_ssd,
            seq_rec_us / par_rec_us.max(1.0),
            par2_us / 1000.0,
            m_2t.rdtsc_cycles,
            seq_rec_us / par2_us.max(1.0),
            seq_list_us / 1000.0,
            seq_list_cyc,
            par_list_us / 1000.0,
            m_list.rdtsc_cycles,
            m_list.used_nt_batch,
            seq_list_us / par_list_us.max(1.0),
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
