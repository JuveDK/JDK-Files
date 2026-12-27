//! Per-app low-latency simultaneous multi-peripheral audio mirroring via Windows 10/11
//! Process Loopback (`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`) + `IAudioClient3` minimum-period
//! shared render streams.
//!
//! Captures ONLY the target application's process tree (without requiring virtual audio drivers
//! or admin privileges) and pushes PCM frames directly to one or more secondary output devices
//! on a `TIME_CRITICAL` / MMCSS `"Pro Audio"` thread with active drift clamping to keep
//! inter-device desync at the physical minimum (~10–16 ms).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, S_OK, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, IAudioClient3, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, SetEvent,
    SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCSTR, PCWSTR, implement};

/// Marker written into `GUID::data3` of every mirror render session so `appvolume.rs` hides
/// our internal mirror outputs from the mixer's app list.
pub const MIRROR_SESSION_MARKER: u16 = 0x4A4D;

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const STILL_ACTIVE_CODE: u32 = 259;
const CAPTURE_BUFFER_HNS: i64 = 200_000; // 20 ms
const FALLBACK_RENDER_BUFFER_HNS: i64 = 200_000; // 20 ms
const MAX_QUEUED_MS: u32 = 18;
const ACTIVATE_TIMEOUT_MS: u32 = 2_000;

struct SendHandle(HANDLE);
// SAFETY: Win32 Event `HANDLE`s are kernel objects safe to signal/wait across threads.
unsafe impl Send for SendHandle {}
// SAFETY: Win32 Event `HANDLE`s are kernel objects safe to signal across threads.
unsafe impl Sync for SendHandle {}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationWaiter {
    event: SendHandle,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationWaiter_Impl {
    fn ActivateCompleted(&self, _operation: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        // SAFETY: `self.event.0` is a valid manual-reset Win32 event kept alive until wait completes.
        unsafe {
            let _ = SetEvent(self.event.0);
        }
        Ok(())
    }
}

struct ComMta(bool);
impl ComMta {
    fn enter() -> Self {
        // SAFETY: Balanced with `CoUninitialize` in `Drop` when initialization succeeded.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
    }
}
impl Drop for ComMta {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Matches successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

struct MmcssGuard {
    dll: windows::Win32::Foundation::HMODULE,
    handle: HANDLE,
    revert: Option<unsafe extern "system" fn(HANDLE) -> windows::core::BOOL>,
}

impl MmcssGuard {
    fn enter_pro_audio() -> Option<Self> {
        let dll_name: Vec<u16> = "avrt.dll\0".encode_utf16().collect();
        // SAFETY: Loads system `avrt.dll` dynamically and resolves standard MMCSS entry points.
        unsafe {
            let dll = LoadLibraryW(PCWSTR(dll_name.as_ptr())).ok()?;
            let set_sym = GetProcAddress(dll, PCSTR(c"AvSetMmThreadCharacteristicsW".as_ptr() as *const u8));
            let rev_sym = GetProcAddress(dll, PCSTR(c"AvRevertMmThreadCharacteristics".as_ptr() as *const u8));
            let Some(set_raw) = set_sym else {
                let _ = FreeLibrary(dll);
                return None;
            };
            let set_ptr = set_raw as *const ();
            if set_ptr.is_null() {
                let _ = FreeLibrary(dll);
                return None;
            }
            type SetFn = unsafe extern "system" fn(PCWSTR, *mut u32) -> HANDLE;
            type RevFn = unsafe extern "system" fn(HANDLE) -> windows::core::BOOL;
            let set_fn: SetFn = std::mem::transmute(set_ptr);
            let revert: Option<RevFn> = rev_sym.and_then(|p| {
                let rp = p as *const ();
                (!rp.is_null()).then(|| std::mem::transmute(rp))
            });
            let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
            let mut idx = 0u32;
            let handle = set_fn(PCWSTR(task.as_ptr()), &mut idx);
            if handle.is_invalid() || handle.0.is_null() {
                let _ = FreeLibrary(dll);
                return None;
            }
            Some(Self { dll, handle, revert })
        }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        // SAFETY: Reverts MMCSS handle acquired in `enter_pro_audio` and releases `avrt.dll`.
        unsafe {
            if let Some(rev) = self.revert {
                let _ = rev(self.handle);
            }
            let _ = FreeLibrary(self.dll);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn mirror_session_guid(seed: u32) -> GUID {
    let pid = std::process::id();
    GUID::from_values(pid ^ seed.rotate_left(11), (seed & 0xFFFF) as u16, MIRROR_SESSION_MARKER, [0x4A, 0x44, 0x4D, 0x52, 0x01, 0x02, 0x03, 0x04])
}

fn float_format(rate: u32, channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: channels,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * u32::from(channels) * 4,
        nBlockAlign: channels * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

fn is_process_alive(pid: u32) -> bool {
    if pid <= 4 {
        return false;
    }
    // SAFETY: Opens limited query handle and closes it immediately.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == STILL_ACTIVE_CODE
    }
}

fn build_loopback_propvariant(params: &mut AUDIOCLIENT_ACTIVATION_PARAMS) -> std::mem::ManuallyDrop<PROPVARIANT> {
    let blob = BLOB {
        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
        pBlobData: params as *mut _ as *mut u8,
    };
    let inner = PROPVARIANT_0_0 {
        vt: VT_BLOB,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: PROPVARIANT_0_0_0 { blob },
    };
    // Wrapped in `ManuallyDrop` so `PROPVARIANT::drop` never calls `PropVariantClear`/`CoTaskMemFree`
    // on the stack-allocated `params` buffer.
    std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(inner),
        },
    })
}

/// Activates a Windows 10/11 per-process loopback `IAudioClient` capturing `target_pid` and its process tree.
fn activate_process_loopback(target_pid: u32) -> Result<IAudioClient, String> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: target_pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let prop = build_loopback_propvariant(&mut params);
    // SAFETY: COM MTA is active on the caller thread; `params` and `ManuallyDrop<PROPVARIANT>` outlive
    // both `ActivateAudioInterfaceAsync` and its completion wait; `event` is closed after wait finishes.
    unsafe {
        let event = CreateEventW(None, true, false, PCWSTR::null()).map_err(|e| format!("CreateEventW: {e}"))?;
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationWaiter { event: SendHandle(event) }.into();
        let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*prop), &handler)
            .map_err(|e| {
                let _ = CloseHandle(event);
                format!("ActivateAudioInterfaceAsync: {e}")
            })?;
        let wait = WaitForSingleObject(event, ACTIVATE_TIMEOUT_MS);
        let _ = CloseHandle(event);
        if wait != WAIT_OBJECT_0 {
            return Err("process loopback activation timed out".into());
        }
        let mut hr = HRESULT(0);
        let mut unk: Option<IUnknown> = None;
        op.GetActivateResult(&mut hr, &mut unk).map_err(|e| format!("GetActivateResult: {e}"))?;
        if hr != S_OK {
            return Err(format!("process loopback activation failed: 0x{:08x}", hr.0 as u32));
        }
        let unk = unk.ok_or_else(|| "missing activated interface".to_string())?;
        unk.cast::<IAudioClient>().map_err(|e| format!("cast IAudioClient: {e}"))
    }
}

struct RenderTarget {
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    rate: u32,
    channels: u16,
    max_queued_frames: u32,
    started: bool,
    resample_phase: f64,
    prev_frame: [f32; 2],
    scratch: Vec<f32>,
}

impl RenderTarget {
    /// Tries `IAudioClient3::InitializeSharedAudioStream` at the hardware's minimum engine period
    /// (~2.67–5.33 ms on Windows 11) for ultra-low inter-device desync.
    // SAFETY: Caller ensures COM MTA is active on the current thread and `dev` is a valid `IMMDevice`.
    unsafe fn try_open_low_latency(dev: &windows::Win32::Media::Audio::IMMDevice, guid: &GUID) -> Option<Self> {
        let c3 = dev.Activate::<IAudioClient3>(CLSCTX_ALL, None).ok()?;
        let mix = c3.GetMixFormat().ok()?;
        let wf = *mix;
        let float_ok = wf.wBitsPerSample == 32
            && (wf.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
                || (wf.wFormatTag == 0xFFFE && (*(mix as *const WAVEFORMATEXTENSIBLE)).SubFormat.data1 == 3));
        if !float_ok || wf.nChannels == 0 || wf.nChannels > 8 {
            CoTaskMemFree(Some(mix as *const _));
            return None;
        }
        let (mut def_p, mut fund_p, mut min_p, mut max_p) = (0u32, 0u32, 0u32, 0u32);
        if c3.GetSharedModeEnginePeriod(mix, &mut def_p, &mut fund_p, &mut min_p, &mut max_p).is_err() {
            CoTaskMemFree(Some(mix as *const _));
            return None;
        }
        let period = min_p.max(1);
        let init_ok = c3.InitializeSharedAudioStream(0, period, mix, Some(guid)).is_ok()
            || (def_p != period && c3.InitializeSharedAudioStream(0, def_p.max(1), mix, Some(guid)).is_ok());
        CoTaskMemFree(Some(mix as *const _));
        if !init_ok {
            return None;
        }
        let buffer_frames = c3.GetBufferSize().ok()?;
        let render = c3.GetService::<IAudioRenderClient>().ok()?;
        let client: IAudioClient = c3.cast().ok()?;
        let rate = wf.nSamplesPerSec.max(8_000);
        let max_queued = (rate * MAX_QUEUED_MS / 1000).max(period * 2).min(buffer_frames.saturating_sub(1).max(1));
        Some(Self {
            client,
            render,
            buffer_frames,
            rate,
            channels: wf.nChannels,
            max_queued_frames: max_queued,
            started: false,
            resample_phase: 0.0,
            prev_frame: [0.0; 2],
            scratch: Vec::with_capacity(4096),
        })
    }

    fn open(device_id: &str, seed: u32) -> Result<Self, String> {
        // SAFETY: COM MTA is active on the mirror worker thread; COM mix format is freed with `CoTaskMemFree`.
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
            let w = wide(device_id);
            let dev = en.GetDevice(PCWSTR(w.as_ptr())).map_err(|e| format!("GetDevice: {e}"))?;
            let guid = mirror_session_guid(seed);
            if let Some(low_lat) = Self::try_open_low_latency(&dev, &guid) {
                return Ok(low_lat);
            }
            // Fallback: low-latency 20 ms shared stream with WASAPI auto-conversion.
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).map_err(|e| format!("IAudioClient: {e}"))?;
            let mix = client.GetMixFormat().map_err(|e| format!("GetMixFormat: {e}"))?;
            let rate = (*mix).nSamplesPerSec.max(8_000);
            CoTaskMemFree(Some(mix as *const _));
            let wf = float_format(rate, 2);
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, FALLBACK_RENDER_BUFFER_HNS, 0, &wf, Some(&guid))
                .map_err(|e| format!("Initialize render: {e}"))?;
            let buffer_frames = client.GetBufferSize().map_err(|e| format!("GetBufferSize: {e}"))?;
            let render: IAudioRenderClient = client.GetService().map_err(|e| format!("IAudioRenderClient: {e}"))?;
            let max_queued = (rate * MAX_QUEUED_MS / 1000).min(buffer_frames.saturating_sub(1).max(1));
            Ok(Self {
                client,
                render,
                buffer_frames,
                rate,
                channels: 2,
                max_queued_frames: max_queued,
                started: false,
                resample_phase: 0.0,
                prev_frame: [0.0; 2],
                scratch: Vec::with_capacity(4096),
            })
        }
    }

    fn push_stereo(&mut self, src_stereo: &[f32], src_frames: usize, src_rate: u32, silent: bool) {
        if src_frames == 0 {
            return;
        }
        // SAFETY: COM MTA is active; `GetCurrentPadding`, `GetBuffer`, `ReleaseBuffer`, `Start` on owned interfaces.
        unsafe {
            let padding = self.client.GetCurrentPadding().unwrap_or(self.buffer_frames);
            // Active drift & latency guard: if this secondary device falls behind > MAX_QUEUED_MS,
            // drop stale incoming frames to stay locked in minimum-desync sync.
            if padding >= self.max_queued_frames {
                if !self.started {
                    let _ = self.client.Start();
                    self.started = true;
                }
                return;
            }
            let room = self.buffer_frames.saturating_sub(padding) as usize;
            if room == 0 {
                return;
            }
            let ch = self.channels as usize;
            if silent {
                let out_frames = if src_rate == self.rate {
                    src_frames
                } else {
                    ((src_frames as u64 * u64::from(self.rate)) / u64::from(src_rate.max(1))) as usize
                }
                .min(room);
                if out_frames == 0 {
                    return;
                }
                if let Ok(ptr) = self.render.GetBuffer(out_frames as u32) {
                    let _ = self.render.ReleaseBuffer(out_frames as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                    if !self.started {
                        let _ = self.client.Start();
                        self.started = true;
                    }
                    let _ = ptr;
                }
                return;
            }
            let out_frames = prepare_frames(src_stereo, src_rate, self.rate, ch, &mut self.resample_phase, &mut self.prev_frame, &mut self.scratch);
            let write_frames = out_frames.min(room);
            if write_frames == 0 {
                return;
            }
            if let Ok(ptr) = self.render.GetBuffer(write_frames as u32) {
                let total_samples = write_frames * ch;
                let dst = std::slice::from_raw_parts_mut(ptr as *mut f32, total_samples);
                dst.copy_from_slice(&self.scratch[..total_samples]);
                let _ = self.render.ReleaseBuffer(write_frames as u32, 0);
                if !self.started {
                    let _ = self.client.Start();
                    self.started = true;
                }
            }
        }
    }
}

impl Drop for RenderTarget {
    fn drop(&mut self) {
        // SAFETY: Stops owned `IAudioClient` cleanly before releasing COM references.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Converts interleaved stereo float32 PCM (`src_rate`) into `dst_ch`-channel PCM at `dst_rate`.
pub(crate) fn prepare_frames(
    src_stereo: &[f32],
    src_rate: u32,
    dst_rate: u32,
    dst_ch: usize,
    phase: &mut f64,
    prev_frame: &mut [f32; 2],
    out: &mut Vec<f32>,
) -> usize {
    out.clear();
    let src_frames = src_stereo.len() / 2;
    if src_frames == 0 || dst_ch == 0 {
        return 0;
    }
    if src_rate == dst_rate {
        out.reserve(src_frames * dst_ch);
        for pair in src_stereo.chunks_exact(2) {
            push_channels(out, pair[0], pair[1], dst_ch);
        }
        *prev_frame = [src_stereo[(src_frames - 1) * 2], src_stereo[(src_frames - 1) * 2 + 1]];
        return src_frames;
    }
    let step = f64::from(src_rate.max(1)) / f64::from(dst_rate.max(1));
    let mut frames_written = 0usize;
    let mut pos = *phase;
    let limit = src_frames as f64;
    while pos < limit {
        let (l, r) = sample_linear(src_stereo, *prev_frame, pos);
        push_channels(out, l, r, dst_ch);
        frames_written += 1;
        pos += step;
    }
    *phase = pos - limit;
    *prev_frame = [src_stereo[(src_frames - 1) * 2], src_stereo[(src_frames - 1) * 2 + 1]];
    frames_written
}

fn sample_linear(src: &[f32], prev: [f32; 2], pos: f64) -> (f32, f32) {
    let idx = pos.floor() as isize;
    let frac = (pos - idx as f64) as f32;
    let get = |i: isize| -> [f32; 2] {
        if i < 0 {
            prev
        } else {
            let u = (i as usize).min(src.len() / 2 - 1);
            [src[u * 2], src[u * 2 + 1]]
        }
    };
    let a = get(idx);
    let b = get(idx + 1);
    (a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac)
}

fn push_channels(out: &mut Vec<f32>, l: f32, r: f32, dst_ch: usize) {
    match dst_ch {
        1 => out.push((l + r) * 0.5),
        2 => {
            out.push(l);
            out.push(r);
        }
        n => {
            out.push(l);
            out.push(r);
            for _ in 2..n {
                out.push(0.0);
            }
        }
    }
}

fn run_mirror_worker(target_pid: u32, target_devices: Vec<String>, stop: Arc<AtomicBool>, stop_event: SendHandle) {
    let _com = ComMta::enter();
    // SAFETY: Raises mirror audio thread priority to `TIME_CRITICAL` for sub-ms packet dispatch.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
    let _mmcss = MmcssGuard::enter_pro_audio();

    let mut renders: Vec<RenderTarget> = Vec::with_capacity(target_devices.len());
    for (i, dev_id) in target_devices.iter().enumerate() {
        match RenderTarget::open(dev_id, target_pid.wrapping_add(i as u32 + 1)) {
            Ok(rt) => renders.push(rt),
            Err(e) => log::warn!("audio_mirror: render open failed on {dev_id}: {e}"),
        }
    }
    if renders.is_empty() {
        return;
    }
    // Capture at the first secondary device's native sample rate to avoid resampling on the primary mirror.
    let capture_rate = renders[0].rate;
    let capture_client = match activate_process_loopback(target_pid) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("audio_mirror: process loopback failed for pid {target_pid}: {e}");
            return;
        }
    };
    let wf = float_format(capture_rate, 2);
    // SAFETY: `capture_client` is owned by this thread; `cap_event` is closed before function exit.
    let (capture, cap_event) = unsafe {
        let Ok(cap_event) = CreateEventW(None, false, false, PCWSTR::null()) else {
            return;
        };
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
        if let Err(e) = capture_client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, CAPTURE_BUFFER_HNS, 0, &wf, None) {
            log::warn!("audio_mirror: capture Initialize failed for pid {target_pid}: {e}");
            let _ = CloseHandle(cap_event);
            return;
        }
        if capture_client.SetEventHandle(cap_event).is_err() {
            let _ = CloseHandle(cap_event);
            return;
        }
        let Ok(capture) = capture_client.GetService::<IAudioCaptureClient>() else {
            let _ = CloseHandle(cap_event);
            return;
        };
        if capture_client.Start().is_err() {
            let _ = CloseHandle(cap_event);
            return;
        }
        (capture, cap_event)
    };

    let handles = [cap_event, stop_event.0];
    let mut alive_ticks = 0u32;
    while !stop.load(Ordering::Acquire) {
        // SAFETY: Both event handles remain valid for the entire loop lifetime.
        let waited = unsafe { WaitForMultipleObjects(&handles, false, 30) };
        if stop.load(Ordering::Acquire) || waited.0 == WAIT_OBJECT_0.0 + 1 {
            break;
        }
        drain_capture_packets(&capture, capture_rate, &mut renders);
        alive_ticks = alive_ticks.wrapping_add(1);
        if alive_ticks.is_multiple_of(80) && !is_process_alive(target_pid) {
            break;
        }
    }

    // SAFETY: Clean shutdown of capture client and event handle.
    unsafe {
        let _ = capture_client.Stop();
        let _ = CloseHandle(cap_event);
    }
}

fn drain_capture_packets(capture: &IAudioCaptureClient, capture_rate: u32, renders: &mut [RenderTarget]) {
    // SAFETY: `GetNextPacketSize`/`GetBuffer`/`ReleaseBuffer` called in balanced pairs on owned `IAudioCaptureClient`.
    unsafe {
        while let Ok(packet_frames) = capture.GetNextPacketSize() {
            if packet_frames == 0 {
                break;
            }
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            if capture.GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None).is_err() {
                break;
            }
            let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
            if frames > 0 {
                let sample_count = (frames as usize).saturating_mul(2);
                let pcm: &[f32] = if silent {
                    &[]
                } else {
                    std::slice::from_raw_parts(data_ptr as *const f32, sample_count)
                };
                for r in renders.iter_mut() {
                    r.push_stereo(pcm, frames as usize, capture_rate, silent);
                }
            }
            let _ = capture.ReleaseBuffer(frames);
        }
    }
}

/// Resolves the root ancestor PID(s) sharing the same executable so `PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE`
/// captures the app AND every browser/audio-utility child subprocess reliably.
fn resolve_capture_root_pids(pids: &[u32], exe: Option<&Path>) -> Vec<u32> {
    let parent_map = crate::appvolume::process_parents_snapshot();
    let target_exe = exe
        .map(|p| p.to_string_lossy().to_ascii_lowercase())
        .or_else(|| pids.first().and_then(|&p| crate::tasklist::process_exe_path(p)).map(|p| p.to_string_lossy().to_ascii_lowercase()));

    let mut roots: Vec<u32> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    for &start_pid in pids {
        if start_pid <= 4 {
            continue;
        }
        let mut cur = start_pid;
        for _ in 0..16 {
            let Some(&parent) = parent_map.get(&cur) else { break };
            if parent <= 4 || parent == cur {
                break;
            }
            let same_exe = target_exe.as_deref().is_some_and(|want| {
                crate::tasklist::process_exe_path(parent)
                    .is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(want))
            });
            if same_exe {
                cur = parent;
            } else {
                break;
            }
        }
        if seen.insert(cur) {
            roots.push(cur);
        }
    }
    roots
}

struct ActiveWorker {
    stop: Arc<AtomicBool>,
    stop_event: SendHandle,
    thread: Option<JoinHandle<()>>,
}

impl ActiveWorker {
    fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        // SAFETY: Signals the manual-reset stop event so the worker wakes immediately.
        unsafe {
            let _ = SetEvent(self.stop_event.0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // SAFETY: Closes owned stop event handle after worker thread has exited.
        unsafe {
            let _ = CloseHandle(self.stop_event.0);
        }
    }
}

struct AppMirrorEntry {
    targets: Vec<String>,
    workers: Vec<ActiveWorker>,
}

impl AppMirrorEntry {
    fn any_alive(&self) -> bool {
        self.workers.iter().any(ActiveWorker::is_alive)
    }

    fn shutdown(self) {
        for w in self.workers {
            w.shutdown();
        }
    }
}

#[derive(Default)]
struct MirrorManager {
    external: HashMap<String, AppMirrorEntry>,
    /// Tracks multi-output extra targets for internal JDK-Files media players (`route_guid`).
    media_extras: HashMap<String, Vec<String>>,
}

static MANAGER: LazyLock<Mutex<MirrorManager>> = LazyLock::new(|| Mutex::new(MirrorManager::default()));

fn spawn_worker(root_pid: u32, devices: Vec<String>) -> Option<ActiveWorker> {
    // SAFETY: Creates a manual-reset Win32 event owned by `ActiveWorker`.
    let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let ev_bg = SendHandle(ev);
    let handle = thread::Builder::new()
        .name(format!("jdk-audio-mirror-{root_pid}"))
        .spawn(move || run_mirror_worker(root_pid, devices, stop_bg, ev_bg))
        .ok();
    match handle {
        Some(t) => Some(ActiveWorker { stop, stop_event: SendHandle(ev), thread: Some(t) }),
        None => {
            // SAFETY: Close unused event handle on spawn failure.
            unsafe {
                let _ = CloseHandle(ev);
            }
            None
        }
    }
}

/// Starts, updates, or stops simultaneous mirroring for an external Windows application.
/// `extra_targets` are the secondary device IDs (excluding the app's primary device).
pub fn set_external_mirrors(app_key: &str, pids: &[u32], exe: Option<&Path>, extra_targets: &[String]) -> bool {
    let mut cleaned: Vec<String> = extra_targets.iter().filter(|s| !s.trim().is_empty()).cloned().collect();
    cleaned.sort();
    cleaned.dedup();

    let mut mgr = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
    if cleaned.is_empty() {
        if let Some(old) = mgr.external.remove(app_key) {
            drop(mgr);
            old.shutdown();
        }
        return true;
    }
    if let Some(existing) = mgr.external.get(app_key)
        && existing.targets == cleaned
        && existing.any_alive()
    {
        return true;
    }
    let old = mgr.external.remove(app_key);
    drop(mgr);
    if let Some(prev) = old {
        prev.shutdown();
    }

    let roots = resolve_capture_root_pids(pids, exe);
    if roots.is_empty() {
        return false;
    }
    let workers: Vec<ActiveWorker> = roots
        .into_iter()
        .filter_map(|root_pid| spawn_worker(root_pid, cleaned.to_vec()))
        .collect();
    if workers.is_empty() {
        return false;
    }
    let mut mgr = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
    mgr.external.insert(app_key.to_owned(), AppMirrorEntry { targets: cleaned, workers });
    true
}

/// Records the active secondary output devices for an internal JDK-Files media playback session.
pub fn record_media_mirrors(app_key: &str, extra_targets: &[String]) {
    let mut mgr = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
    if extra_targets.is_empty() {
        mgr.media_extras.remove(app_key);
    } else {
        mgr.media_extras.insert(app_key.to_owned(), extra_targets.to_vec());
    }
}

/// Returns all currently active mirrored secondary device IDs per `app_key`, pruning exited workers.
pub fn active_mirrors() -> HashMap<String, Vec<String>> {
    let mut mgr = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
    let dead: Vec<String> = mgr
        .external
        .iter()
        .filter_map(|(k, v)| (!v.any_alive()).then_some(k.to_owned()))
        .collect();
    let mut to_close = Vec::new();
    for k in dead {
        if let Some(entry) = mgr.external.remove(&k) {
            to_close.push(entry);
        }
    }
    let mut out: HashMap<String, Vec<String>> = mgr
        .external
        .iter()
        .map(|(k, v)| (k.to_owned(), v.targets.to_vec()))
        .collect();
    out.extend(mgr.media_extras.iter().map(|(k, v)| (k.to_owned(), v.to_vec())));
    drop(mgr);
    for entry in to_close {
        entry.shutdown();
    }
    out
}

/// Stops all active audio mirror worker threads cleanly (called on dock exit).
pub fn stop_all() {
    let mut mgr = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
    let all: Vec<AppMirrorEntry> = mgr.external.drain().map(|(_, v)| v).collect();
    mgr.media_extras.clear();
    drop(mgr);
    for entry in all {
        entry.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_handles_identity_and_rate_conversion_cleanly() {
        let src = vec![0.25f32, -0.25, 0.5, -0.5, 0.75, -0.75, 1.0, -1.0];
        let mut phase = 0.0;
        let mut prev = [0.0; 2];
        let mut out = Vec::new();
        let n = prepare_frames(&src, 48_000, 48_000, 2, &mut phase, &mut prev, &mut out);
        assert_eq!(n, 4);
        assert_eq!(out, src);

        // Downsample 48 kHz -> 24 kHz to stereo: should yield 2 frames.
        phase = 0.0;
        prev = [0.0; 2];
        let n_half = prepare_frames(&src, 48_000, 24_000, 2, &mut phase, &mut prev, &mut out);
        assert_eq!(n_half, 2);
        assert_eq!(out.len(), 4);

        // Mono downmix.
        let n_mono = prepare_frames(&src, 48_000, 48_000, 1, &mut phase, &mut prev, &mut out);
        assert_eq!(n_mono, 4);
        assert!(out.iter().all(|&s| s.abs() < 1e-6), "equal opposite L/R sum to 0 in mono");
    }

    #[test]
    fn process_loopback_activates_on_this_windows_build() {
        let _com = ComMta::enter();
        let pid = std::process::id();
        let client = activate_process_loopback(pid).expect("Windows 11 Process Loopback must activate cleanly");
        let wf = float_format(48_000, 2);
        // SAFETY: Owned `IAudioClient` initialized in loopback mode on test thread.
        unsafe {
            let hr = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, CAPTURE_BUFFER_HNS, 0, &wf, None);
            assert!(hr.is_ok(), "loopback Initialize failed: {hr:?}");
            assert!(client.GetService::<IAudioCaptureClient>().is_ok());
        }
    }
}
