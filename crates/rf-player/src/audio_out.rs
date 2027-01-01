//! Ses çıkışı: WASAPI (paylaşımlı mod, AVX2 DSP + ayrı olay güdümlü çoklu çıkış aynaları)
//! ve testler için sessiz, gerçek zamanlı ilerleyen `NullSink`.

use std::time::Instant;

/// Oynatıcının sesi yazdığı yer. `write` alabildiği kadarını alır (kare sayısı döner); `played_frames`
/// hoparlörden çıkmış kare sayısıdır ve oynatma saati bundan hesaplanır.
pub trait AudioSink: Send {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;
    fn write(&mut self, interleaved: &[f32]) -> usize;
    fn played_frames(&self) -> u64;
    fn pause(&mut self, on: bool);
    fn set_volume(&mut self, v: f32);
    /// Kuyruktaki çalınmamış sesi atar (atlamada); `played_frames` sayacı korunur.
    fn flush(&mut self) {}
    /// Polls for an out-of-band output-device switch request; returns `true` when the sink reopened
    /// on another device (sample rate or channel count may have changed).
    fn poll_route(&mut self) -> bool {
        false
    }
}

/// Sessiz çıkış: yazılanı gerçek zamanda "çalar" (yazılandan ileri gitmez). Arabellek 200 ms.
pub struct NullSink {
    rate: u32,
    channels: u16,
    written: u64,
    /// Duraklatıldığında ya da kuyruk bittiğinde donmuş çalınan sayı.
    base: u64,
    since: Option<Instant>,
    manual: u64,
}

impl NullSink {
    pub fn new(rate: u32, channels: u16) -> NullSink {
        NullSink { rate, channels, written: 0, base: 0, since: None, manual: 0 }
    }

    /// Testler için: saati elle ilerletir.
    pub fn advance_frames(&mut self, n: u64) {
        self.manual += n;
    }

    fn realtime(&self) -> u64 {
        let run = self.since.map_or(0, |t| (t.elapsed().as_secs_f64() * self.rate as f64) as u64);
        (self.base + run).min(self.written)
    }
}

impl AudioSink for NullSink {
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn write(&mut self, interleaved: &[f32]) -> usize {
        let frames = (interleaved.len() / self.channels.max(1) as usize) as u64;
        let queued = self.written - self.realtime();
        let room = (self.rate as u64 / 5).saturating_sub(queued);
        let n = frames.min(room);
        if self.since.is_some() && self.realtime() == self.written {
            // Kuyruk boşalmıştı: saat yeni veriden başlar.
            self.base = self.written;
            self.since = Some(Instant::now());
        }
        self.written += n;
        n as usize
    }
    fn played_frames(&self) -> u64 {
        self.manual + self.realtime()
    }
    fn pause(&mut self, on: bool) {
        if on {
            self.base = self.realtime();
            self.since = None;
        } else if self.since.is_none() {
            self.since = Some(Instant::now());
        }
    }
    fn set_volume(&mut self, _v: f32) {}
    fn flush(&mut self) {
        self.base = self.realtime();
        self.written = self.base;
        if self.since.is_some() {
            self.since = Some(Instant::now());
        }
    }
}

#[cfg(windows)]
pub use wasapi::{wasapi_sink, wasapi_sink_named};

#[cfg(not(windows))]
pub fn wasapi_sink() -> anyhow::Result<Box<dyn AudioSink>> {
    anyhow::bail!("WASAPI audio output is Windows-only")
}

#[cfg(not(windows))]
pub fn wasapi_sink_named(_display_name: Option<&str>, _device_id: Option<&str>) -> anyhow::Result<Box<dyn AudioSink>> {
    anyhow::bail!("WASAPI audio output is Windows-only")
}

#[cfg(windows)]
mod wasapi {
    use super::AudioSink;
    use anyhow::Context;
    use rf_core::audio_dsp::{
        AsrcResampler, SpscConsumer, SpscProducer, apply_ramp_interleaved, expand_stereo_to_channels, scale_f32_in_place,
        scale_f32_into, stereo_ring,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioClient3,
        IAudioClock, IAudioRenderClient, IAudioSessionControl, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume,
        MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL, WaitForMultipleObjects,
    };
    use windows::core::{GUID, Interface, PCSTR, PCWSTR};

    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    /// Healthy primary shared buffer duration (80 ms): immune to decoder/OS scheduling jitter.
    const BUFFER_HNS: i64 = 800_000;
    /// Tight active primary fill ceiling when simultaneous mirrors are active (30 ms -> crisp response + phase lock).
    const PRIMARY_SYNC_QUEUE_MS: u32 = 30;
    /// Default ASRC target fill for secondary mirrors (dynamically phase-locked to primary padding).
    const MIRROR_ASRC_TARGET_MS: u32 = 16;
    /// Lock-free SPSC ring buffer capacity for each secondary mirror (~341 ms at 48 kHz).
    const MIRROR_RING_FRAMES: usize = 16_384;
    /// Marker written into `GUID::data3` for internal mirror outputs so the mixer hides duplicates.
    const MIRROR_SESSION_MARKER: u16 = 0x4A4D;
    /// Display-name sentinel stamped on internal mirror outputs so the mixer never lists them as `rustyfiles`.
    const MIRROR_DISPLAY_TAG: &str = "__jdk_mirror__";
    const ROUTE_POLL_EVERY: Duration = Duration::from_millis(25);

    static SESSION_SEQ: AtomicU32 = AtomicU32::new(1);

    #[derive(Clone, Copy)]
    struct PlayerEventHandle(HANDLE);
    // SAFETY: Win32 Event `HANDLE`s are kernel objects safe to signal/wait across threads.
    unsafe impl Send for PlayerEventHandle {}
    // SAFETY: Win32 Event `HANDLE`s are kernel objects safe to signal/wait across threads.
    unsafe impl Sync for PlayerEventHandle {}

    fn player_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn next_session_guid() -> GUID {
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0u64, |d| d.as_nanos() as u64);
        let b = ts.to_le_bytes();
        // Marker 0x4A44 ("JD") in data3 lets the dock mixer identify independent JDK-Files media sessions.
        GUID::from_values(pid ^ seq.rotate_left(13), seq as u16, 0x4A44, b)
    }

    fn mirror_guid_for(primary: GUID, idx: u16) -> GUID {
        GUID::from_values(primary.data1 ^ 0x5A5A_A5A5, primary.data2.wrapping_add(idx + 1), MIRROR_SESSION_MARKER, primary.data4)
    }

    fn guid_hex(g: &GUID) -> String {
        let mut s = format!("{:08x}{:04x}{:04x}", g.data1, g.data2, g.data3);
        for byte in g.data4 {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{byte:02x}");
        }
        s
    }

    fn route_file(g: &GUID) -> PathBuf {
        std::env::temp_dir().join("jdkfiles-audio-routes").join(format!("{}.route", guid_hex(g)))
    }

    fn fade_frames_for(rate: u32) -> usize {
        ((u64::from(rate.max(8_000)) * 5) / 1000).max(32) as usize
    }

    struct PlayerComMta(bool);
    impl PlayerComMta {
        fn enter() -> Self {
            // SAFETY: Initializes COM MTA once per thread, balanced by `CoUninitialize` on drop iff `is_ok()`.
            Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
        }
    }
    impl Drop for PlayerComMta {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Matches successful `CoInitializeEx` on this thread.
                unsafe { windows::Win32::System::Com::CoUninitialize() };
            }
        }
    }

    fn ensure_com() {
        thread_local! {
            static COM_MTA: PlayerComMta = PlayerComMta::enter();
        }
        COM_MTA.with(|_| {});
    }

    struct PlayerMmcssGuard {
        dll: windows::Win32::Foundation::HMODULE,
        handle: HANDLE,
        revert: Option<unsafe extern "system" fn(HANDLE) -> windows::core::BOOL>,
    }

    impl PlayerMmcssGuard {
        fn enter_pro_audio() -> Option<Self> {
            let dll_name: Vec<u16> = "avrt.dll\0".encode_utf16().collect();
            // SAFETY: Dynamically resolves MMCSS entry points from Windows system `avrt.dll`.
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

    impl Drop for PlayerMmcssGuard {
        fn drop(&mut self) {
            // SAFETY: Reverts acquired MMCSS task and releases `avrt.dll`.
            unsafe {
                if let Some(rev) = self.revert {
                    let _ = rev(self.handle);
                }
                let _ = FreeLibrary(self.dll);
            }
        }
    }

    struct OpenClient {
        client: IAudioClient,
        render: IAudioRenderClient,
        clock: IAudioClock,
        clock_freq: u64,
        buffer_frames: u32,
        rate: u32,
        channels: u16,
        actual_device_id: Option<String>,
    }

    struct PlayerMirrorGain {
        vol_bits: AtomicU32,
        muted: AtomicBool,
    }

    impl PlayerMirrorGain {
        fn new(vol: f32, muted: bool) -> Self {
            Self {
                vol_bits: AtomicU32::new(vol.clamp(0.0, 1.0).to_bits()),
                muted: AtomicBool::new(muted),
            }
        }

        fn set(&self, vol: f32, muted: bool) {
            self.vol_bits.store(vol.clamp(0.0, 1.0).to_bits(), Ordering::Release);
            self.muted.store(muted, Ordering::Release);
        }

        fn effective(&self) -> f32 {
            if self.muted.load(Ordering::Acquire) {
                0.0
            } else {
                f32::from_bits(self.vol_bits.load(Ordering::Acquire))
            }
        }
    }

    struct MirrorControl {
        stop: AtomicBool,
        paused: AtomicBool,
        clear_req: AtomicBool,
        /// Live primary output hardware queue depth in microseconds, used by mirrors to phase-lock to ~0 ms desync.
        primary_queued_us: AtomicU32,
    }

    /// Parses line 1 of a `.route` file: either `device_id` or `device_id|volume|muted`
    /// when a secondary mirrored peripheral is promoted to primary with its own level/mute.
    pub(super) fn parse_primary_route(line: &str) -> (String, Option<(f32, bool)>) {
        let mut parts = line.split('|');
        let dev = parts.next().unwrap_or("").trim().to_owned();
        let level = match (parts.next(), parts.next()) {
            (Some(v_str), Some(m_str)) => v_str
                .trim()
                .parse::<f32>()
                .ok()
                .map(|v| (v.clamp(0.0, 1.0), matches!(m_str.trim(), "1" | "true"))),
            _ => None,
        };
        (dev, level)
    }

    type RouteSpec = (String, Option<(f32, bool)>, Vec<(String, f32, bool)>);

    /// Reads and consumes the session's `.route` file: primary device (+ optional promoted level) and mirror extras.
    fn take_route_spec(guid: &GUID) -> Option<RouteSpec> {
        let path = route_file(guid);
        let raw = std::fs::read_to_string(&path).ok()?;
        let _ = std::fs::remove_file(&path);
        let mut lines = raw.lines().map(str::trim).filter(|s| !s.is_empty());
        let (primary, level) = parse_primary_route(lines.next()?);
        if primary.is_empty() {
            return None;
        }
        let extras = lines
            .map(parse_route_extra)
            .filter(|(id, _, _)| !id.is_empty() && !id.eq_ignore_ascii_case(&primary))
            .collect();
        Some((primary, level, extras))
    }

    /// Parses one extra route line (`device_id` or `device_id|volume|muted`).
    pub(super) fn parse_route_extra(line: &str) -> (String, f32, bool) {
        let mut parts = line.split('|');
        let dev = parts.next().unwrap_or("").trim().to_owned();
        let vol = parts
            .next()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .map_or(1.0, |v| v.clamp(0.0, 1.0));
        let muted = parts.next().is_some_and(|s| matches!(s.trim(), "1" | "true"));
        (dev, vol, muted)
    }

    /// Lock-free secondary output hub driven by a single event-driven `Pro Audio` WASAPI thread
    /// servicing all secondary peripherals via `WaitForMultipleObjects`, each with its own
    /// SPSC ring buffer, independent `PlayerMirrorGain`, and AVX2/FMA 4-point Hermite ASRC synchronizer.
    struct MirrorHub {
        device_ids: Vec<String>,
        src_rate: u32,
        producers: Vec<SpscProducer>,
        gains: Vec<Arc<PlayerMirrorGain>>,
        ctrl: Arc<MirrorControl>,
        stop_event: PlayerEventHandle,
        thread: Option<JoinHandle<()>>,
    }

    impl MirrorHub {
        fn open(
            specs: Vec<(String, f32, bool)>,
            primary_guid: GUID,
            src_rate: u32,
            paused: bool,
        ) -> Option<Self> {
            if specs.is_empty() {
                return None;
            }
            // SAFETY: Creates a manual-reset stop event owned by `MirrorHub` and closed in `Drop`.
            let ev = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
            let ctrl = Arc::new(MirrorControl {
                stop: AtomicBool::new(false),
                paused: AtomicBool::new(paused),
                clear_req: AtomicBool::new(false),
                primary_queued_us: AtomicU32::new(PRIMARY_SYNC_QUEUE_MS * 1_000),
            });
            let stored_ids: Vec<String> = specs.iter().map(|(id, _, _)| id.to_owned()).collect();
            let mut producers = Vec::with_capacity(specs.len());
            let mut gains = Vec::with_capacity(specs.len());
            let mut targets = Vec::with_capacity(specs.len());
            for (idx, (dev_id, vol, muted)) in specs.into_iter().enumerate() {
                let (prod, cons) = stereo_ring(MIRROR_RING_FRAMES);
                let g = Arc::new(PlayerMirrorGain::new(vol, muted));
                producers.push(prod);
                gains.push(Arc::clone(&g));
                targets.push((dev_id, mirror_guid_for(primary_guid, idx as u16), cons, g));
            }
            let ctrl_bg = Arc::clone(&ctrl);
            let stop_handle = PlayerEventHandle(ev);
            let handle = thread::Builder::new()
                .name("jdk-player-mirror".into())
                .spawn(move || run_player_mirror_hub(targets, src_rate, ctrl_bg, stop_handle))
                .ok();
            match handle {
                Some(t) => Some(Self {
                    device_ids: stored_ids,
                    src_rate,
                    producers,
                    gains,
                    ctrl,
                    stop_event: stop_handle,
                    thread: Some(t),
                }),
                None => {
                    // SAFETY: Thread spawn failed; no worker references `ev`.
                    unsafe {
                        let _ = CloseHandle(ev);
                    }
                    None
                }
            }
        }

        fn push_frames(&mut self, src: &[f32], src_ch: usize, volume: f32, primary_queued_us: u32) {
            self.ctrl.primary_queued_us.store(primary_queued_us, Ordering::Release);
            for p in &mut self.producers {
                let _ = p.push_interleaved(src, src_ch, volume);
            }
        }

        fn set_paused(&self, on: bool) {
            self.ctrl.paused.store(on, Ordering::Release);
        }

        fn request_flush(&self) {
            self.ctrl.clear_req.store(true, Ordering::Release);
        }

        fn update_levels(&self, specs: &[(String, f32, bool)]) {
            for (g, (_, vol, muted)) in self.gains.iter().zip(specs.iter()) {
                g.set(*vol, *muted);
            }
        }
    }

    impl Drop for MirrorHub {
        fn drop(&mut self) {
            self.ctrl.stop.store(true, Ordering::Release);
            // SAFETY: Wakes the mirror render hub thread immediately and closes event handle after join.
            unsafe {
                let _ = SetEvent(self.stop_event.0);
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            // SAFETY: Mirror hub thread has exited and no longer accesses `stop_event`.
            unsafe {
                let _ = CloseHandle(self.stop_event.0);
            }
        }
    }

    struct MirrorRenderStream {
        client: IAudioClient,
        render: IAudioRenderClient,
        event: HANDLE,
        buffer_frames: u32,
        max_queued_frames: u32,
        rate: u32,
        channels: u16,
    }

    impl MirrorRenderStream {
        /// Tries `IAudioClient3` minimum engine period (~2.67–5.33 ms) with `EVENTCALLBACK` so the
        /// mirror's hardware queue stays tiny and the ASRC can phase-lock precisely to the primary sink.
        // SAFETY: Caller ensures COM MTA is active on this thread and `dev` is a valid `IMMDevice`.
        unsafe fn try_connect_min_period(dev: &IMMDevice, guid: &GUID, event: HANDLE) -> Option<Self> {
            // SAFETY: Owned COM interfaces activated on this MTA thread; `mix` freed with `CoTaskMemFree`.
            unsafe {
                let c3 = dev.Activate::<IAudioClient3>(CLSCTX_ALL, None).ok()?;
                let mix = c3.GetMixFormat().ok()?;
                let wf = *mix;
                let rate = wf.nSamplesPerSec.clamp(8_000, 192_000);
                let channels = wf.nChannels.clamp(1, 8);
                let float_mix = wf.wBitsPerSample == 32
                    && (wf.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
                        || (wf.wFormatTag == 0xFFFE && (*(mix as *const WAVEFORMATEXTENSIBLE)).SubFormat.data1 == 3));
                if !float_mix {
                    CoTaskMemFree(Some(mix as *const _));
                    return None;
                }
                let (mut def_p, mut fund_p, mut min_p, mut max_p) = (0u32, 0u32, 0u32, 0u32);
                if c3.GetSharedModeEnginePeriod(mix, &mut def_p, &mut fund_p, &mut min_p, &mut max_p).is_err() {
                    CoTaskMemFree(Some(mix as *const _));
                    return None;
                }
                let period = min_p.max(1);
                let ev_flag = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
                let init_ok = c3.InitializeSharedAudioStream(ev_flag, period, mix, Some(guid)).is_ok()
                    || (def_p != period && c3.InitializeSharedAudioStream(ev_flag, def_p.max(1), mix, Some(guid)).is_ok());
                CoTaskMemFree(Some(mix as *const _));
                if !init_ok {
                    return None;
                }
                let client: IAudioClient = c3.cast().ok()?;
                if let Ok(ctrl) = client.GetService::<IAudioSessionControl>() {
                    let tag = player_wide(MIRROR_DISPLAY_TAG);
                    let _ = ctrl.SetDisplayName(PCWSTR(tag.as_ptr()), std::ptr::null());
                    let _ = ctrl.SetGroupingParam(guid, std::ptr::null());
                }
                client.SetEventHandle(event).ok()?;
                let buffer_frames = client.GetBufferSize().ok()?;
                let render: IAudioRenderClient = client.GetService().ok()?;
                let max_queued_frames = buffer_frames.min(period.saturating_mul(2).max(1));
                if max_queued_frames > 0
                    && let Ok(_ptr) = render.GetBuffer(max_queued_frames)
                {
                    let _ = render.ReleaseBuffer(max_queued_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                }
                client.Start().ok()?;
                Some(Self { client, render, event, buffer_frames, max_queued_frames, rate, channels })
            }
        }

        fn connect(device_id: &str, guid: &GUID) -> Option<Self> {
            // SAFETY: COM MTA is active on the mirror render thread; all handles freed on error or Drop.
            unsafe {
                let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
                let w = player_wide(device_id);
                let dev = en.GetDevice(PCWSTR(w.as_ptr())).ok()?;
                let event = CreateEventW(None, false, false, PCWSTR::null()).ok()?;
                if let Some(low_lat) = Self::try_connect_min_period(&dev, guid, event) {
                    return Some(low_lat);
                }
                let mut client: IAudioClient = match dev.Activate(CLSCTX_ALL, None) {
                    Ok(c) => c,
                    Err(_) => {
                        let _ = CloseHandle(event);
                        return None;
                    }
                };
                let Ok(mix) = client.GetMixFormat() else {
                    let _ = CloseHandle(event);
                    return None;
                };
                let wf = *mix;
                let rate = wf.nSamplesPerSec.clamp(8_000, 192_000);
                let mut channels = wf.nChannels.clamp(1, 8);
                let float_mix = wf.wBitsPerSample == 32
                    && (wf.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
                        || (wf.wFormatTag == 0xFFFE && (*(mix as *const WAVEFORMATEXTENSIBLE)).SubFormat.data1 == 3));
                let plain = |ch: u16| WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                    nChannels: ch,
                    nSamplesPerSec: rate,
                    nAvgBytesPerSec: rate * u32::from(ch) * 4,
                    nBlockAlign: ch * 4,
                    wBitsPerSample: 32,
                    cbSize: 0,
                };
                let ev_flag = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
                let conv = ev_flag | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                let mut init = if float_mix {
                    client.Initialize(AUDCLNT_SHAREMODE_SHARED, ev_flag, 0, 0, mix, Some(guid))
                } else {
                    client.Initialize(AUDCLNT_SHAREMODE_SHARED, conv, 0, 0, &plain(channels), Some(guid))
                };
                if init.is_err() {
                    if let Ok(c2) = dev.Activate(CLSCTX_ALL, None) {
                        client = c2;
                        channels = 2;
                        init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, conv, 0, 0, &plain(2), Some(guid));
                    }
                }
                CoTaskMemFree(Some(mix as *const _));
                if init.is_err() || client.SetEventHandle(event).is_err() {
                    let _ = CloseHandle(event);
                    return None;
                }
                // Stamp BOTH GroupingParam AND DisplayName so Windows' session enumerator never
                // exposes internal mirror streams as duplicate `rustyfiles` mixer rows.
                if let Ok(ctrl) = client.GetService::<IAudioSessionControl>() {
                    let tag = player_wide(MIRROR_DISPLAY_TAG);
                    let _ = ctrl.SetDisplayName(PCWSTR(tag.as_ptr()), std::ptr::null());
                    let _ = ctrl.SetGroupingParam(guid, std::ptr::null());
                }
                let Ok(buffer_frames) = client.GetBufferSize() else {
                    let _ = CloseHandle(event);
                    return None;
                };
                let Ok(render) = client.GetService::<IAudioRenderClient>() else {
                    let _ = CloseHandle(event);
                    return None;
                };
                let max_queued_frames = buffer_frames.min(((u64::from(rate) * 12) / 1000).max(128) as u32);
                if max_queued_frames > 0
                    && let Ok(_ptr) = render.GetBuffer(max_queued_frames)
                {
                    let _ = render.ReleaseBuffer(max_queued_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                }
                if client.Start().is_err() {
                    let _ = CloseHandle(event);
                    return None;
                }
                Some(Self { client, render, event, buffer_frames, max_queued_frames, rate, channels })
            }
        }
    }

    impl Drop for MirrorRenderStream {
        fn drop(&mut self) {
            // SAFETY: Stops owned `IAudioClient` and closes owned event handle.
            unsafe {
                let _ = self.client.Stop();
                let _ = CloseHandle(self.event);
            }
        }
    }

    struct ActiveMirror {
        stream: MirrorRenderStream,
        consumer: SpscConsumer,
        asrc: AsrcResampler,
        stereo_buf: Vec<f32>,
        gain: Arc<PlayerMirrorGain>,
        last_gain: f32,
    }

    /// Pumps one secondary mirror output; returns `false` if the endpoint was invalidated/unplugged.
    fn pump_mirror_output(o: &mut ActiveMirror, paused: bool, primary_queued_us: u32) -> bool {
        // SAFETY: Owned WASAPI interfaces accessed strictly on this COM MTA thread.
        unsafe {
            let padding = match o.stream.client.GetCurrentPadding() {
                Ok(p) => p,
                Err(e) => {
                    let code = e.code().0 as u32;
                    return code != 0x8889_0004 && code != 0x8889_0010 && code != 0x8889_0017;
                }
            };
            let target_cap = o.stream.max_queued_frames.min(o.stream.buffer_frames);
            let room = target_cap.saturating_sub(padding) as usize;
            if room == 0 {
                return true;
            }
            if paused {
                if let Ok(_ptr) = o.stream.render.GetBuffer(room as u32) {
                    let _ = o.stream.render.ReleaseBuffer(room as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                }
                return true;
            }
            // Dynamically phase-lock this mirror's ring buffer to `primary_queued - mirror_queued`
            // so both peripherals emit identical samples at the same millisecond (~0–2 ms desync).
            let mirror_queued_us = ((u64::from(target_cap) * 1_000_000) / u64::from(o.stream.rate.max(8_000))) as u32;
            let desired_ring_ms = (f64::from(primary_queued_us.saturating_sub(mirror_queued_us)) / 1000.0).clamp(6.0, 50.0);
            o.asrc.set_target_ms(desired_ring_ms);

            let ch = o.stream.channels as usize;
            let Some(total_samples) = room.checked_mul(ch).filter(|&s| s <= isize::MAX as usize / std::mem::size_of::<f32>()) else {
                return true;
            };
            let need_stereo = room * 2;
            if o.stereo_buf.len() < need_stereo {
                o.stereo_buf.resize(need_stereo, 0.0);
            }
            o.asrc.pull_stereo(&mut o.consumer, &mut o.stereo_buf[..need_stereo], room);
            let target_gain = o.gain.effective();
            if target_gain <= 1e-6 && o.last_gain <= 1e-6 {
                if let Ok(_ptr) = o.stream.render.GetBuffer(room as u32) {
                    let _ = o.stream.render.ReleaseBuffer(room as u32, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                }
                o.last_gain = 0.0;
                return true;
            }
            if (target_gain - o.last_gain).abs() > 1e-4 {
                apply_ramp_interleaved(&mut o.stereo_buf[..need_stereo], 2, o.last_gain, target_gain);
            } else if (target_gain - 1.0).abs() > 1e-4 {
                scale_f32_in_place(&mut o.stereo_buf[..need_stereo], target_gain);
            }
            o.last_gain = target_gain;
            if let Ok(ptr) = o.stream.render.GetBuffer(room as u32) {
                let dst = std::slice::from_raw_parts_mut(ptr as *mut f32, total_samples);
                expand_stereo_to_channels(&o.stereo_buf[..need_stereo], dst, ch);
                let _ = o.stream.render.ReleaseBuffer(room as u32, 0);
            }
            true
        }
    }

    fn rebuild_mirror_handles(stop_event: HANDLE, outs: &[ActiveMirror], handles: &mut Vec<HANDLE>) {
        handles.clear();
        handles.push(stop_event);
        for o in outs {
            handles.push(o.stream.event);
        }
    }

    fn run_player_mirror_hub(
        targets: Vec<(String, GUID, SpscConsumer, Arc<PlayerMirrorGain>)>,
        src_rate: u32,
        ctrl: Arc<MirrorControl>,
        stop_event: PlayerEventHandle,
    ) {
        let _com = PlayerComMta::enter();
        // SAFETY: Raises mirror render hub thread priority to `TIME_CRITICAL` for click-free sync.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        }
        let _mmcss = PlayerMmcssGuard::enter_pro_audio();

        let mut outs: Vec<ActiveMirror> = Vec::with_capacity(targets.len());
        for (dev_id, guid, consumer, gain) in targets {
            if let Some(stream) = MirrorRenderStream::connect(&dev_id, &guid) {
                let asrc = AsrcResampler::new(src_rate, stream.rate, MIRROR_ASRC_TARGET_MS);
                let stereo_buf = Vec::with_capacity((stream.buffer_frames as usize).max(512) * 2);
                let last_gain = gain.effective();
                outs.push(ActiveMirror { stream, consumer, asrc, stereo_buf, gain, last_gain });
            }
        }
        if outs.is_empty() {
            return;
        }

        let mut handles: Vec<HANDLE> = Vec::with_capacity(outs.len() + 1);
        rebuild_mirror_handles(stop_event.0, &outs, &mut handles);

        let mut was_paused = false;

        while !ctrl.stop.load(Ordering::Acquire) && !outs.is_empty() {
            // SAFETY: All handles remain valid for the entire loop lifetime.
            let waited = unsafe { WaitForMultipleObjects(&handles, false, 10) };
            if ctrl.stop.load(Ordering::Acquire) || waited.0 == WAIT_OBJECT_0.0 {
                break;
            }

            if ctrl.clear_req.swap(false, Ordering::AcqRel) {
                for o in &mut outs {
                    o.consumer.clear();
                    o.asrc.reset();
                }
            }

            let paused = ctrl.paused.load(Ordering::Acquire);
            if !paused && was_paused {
                for o in &mut outs {
                    o.asrc.reset();
                }
            }
            was_paused = paused;

            let primary_queued_us = ctrl.primary_queued_us.load(Ordering::Acquire);
            let before = outs.len();
            outs.retain_mut(|o| pump_mirror_output(o, paused, primary_queued_us));
            if outs.len() != before {
                rebuild_mirror_handles(stop_event.0, &outs, &mut handles);
            }
        }
    }

    struct Wasapi {
        client: IAudioClient,
        render: IAudioRenderClient,
        clock: IAudioClock,
        clock_freq: u64,
        buffer_frames: u32,
        rate: u32,
        channels: u16,
        volume: f32,
        started: bool,
        paused: bool,
        /// Remaining anti-click fade-in frames after start, resume, seek, or device switch.
        fade_in_rem: usize,
        fade_in_total: usize,
        /// Atlamada temizlenen kuyruk saat konumunu geri götürmesin diye eklenen düzeltme.
        played_offset: u64,
        session_guid: Option<GUID>,
        display_name: Option<String>,
        primary_device_id: Option<String>,
        mirror_hub: Option<MirrorHub>,
        last_route_check: Instant,
    }

    // WASAPI nesneleri serbest iş parçacıklıdır (MTA); çıkış tek bir iş parçacığından sürülür.
    unsafe impl Send for Wasapi {}

    fn open_client(device_id: Option<&str>, session_guid: Option<&GUID>, display_name: Option<&str>) -> anyhow::Result<OpenClient> {
        ensure_com();
        // SAFETY: COM MTA is active via `ensure_com`; `mix` is freed with `CoTaskMemFree`.
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("MMDeviceEnumerator")?;
            let dev = match device_id.filter(|id| !id.trim().is_empty()) {
                Some(id) => {
                    let w = player_wide(id);
                    en.GetDevice(PCWSTR(w.as_ptr())).or_else(|_| en.GetDefaultAudioEndpoint(eRender, eConsole)).context("audio endpoint")?
                }
                None => en.GetDefaultAudioEndpoint(eRender, eConsole).context("default audio endpoint")?,
            };
            let actual_device_id = dev.GetId().ok().and_then(|pw| {
                let s = pw.to_string().ok();
                CoTaskMemFree(Some(pw.0 as *const _));
                s.filter(|id| !id.trim().is_empty())
            });
            let mut client: IAudioClient = dev.Activate(CLSCTX_ALL, None).context("IAudioClient")?;
            let mix = client.GetMixFormat()?;
            let wf = *mix;
            let rate = wf.nSamplesPerSec.clamp(8_000, 192_000);
            let mut channels = wf.nChannels.clamp(1, 8);
            let float_mix = wf.wBitsPerSample == 32
                && (wf.wFormatTag == WAVE_FORMAT_IEEE_FLOAT || (wf.wFormatTag == 0xFFFE && (*(mix as *const WAVEFORMATEXTENSIBLE)).SubFormat.data1 == 3));
            let plain = |ch: u16| WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: ch,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * u32::from(ch) * 4,
                nBlockAlign: ch * 4,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let convert = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            let guid_ptr = session_guid.map(|g| g as *const GUID);
            let mut result = if float_mix {
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER_HNS, 0, mix, guid_ptr)
            } else {
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, convert, BUFFER_HNS, 0, &plain(channels), guid_ptr)
            };
            if result.is_err() && float_mix {
                client = dev.Activate(CLSCTX_ALL, None).context("IAudioClient")?;
                result = client.Initialize(AUDCLNT_SHAREMODE_SHARED, convert, BUFFER_HNS, 0, &plain(channels), guid_ptr);
            }
            if result.is_err() && channels > 2 {
                client = dev.Activate(CLSCTX_ALL, None).context("IAudioClient")?;
                channels = 2;
                result = client.Initialize(AUDCLNT_SHAREMODE_SHARED, convert, BUFFER_HNS, 0, &plain(2), guid_ptr);
            }
            CoTaskMemFree(Some(mix as *const _));
            result?;
            if let Ok(ctrl) = client.GetService::<IAudioSessionControl>() {
                if let Some(name) = display_name.filter(|s| !s.trim().is_empty()) {
                    let w = player_wide(name);
                    let _ = ctrl.SetDisplayName(PCWSTR(w.as_ptr()), std::ptr::null());
                }
                if let Some(g) = session_guid {
                    let _ = ctrl.SetGroupingParam(g, std::ptr::null());
                }
            }
            let buffer_frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let clock_freq = clock.GetFrequency()?;
            Ok(OpenClient { client, render, clock, clock_freq, buffer_frames, rate, channels, actual_device_id })
        }
    }

    /// Varsayılan hoparlöre paylaşımlı modda açılan çıkış (aygıtın örnekleme hızı ve kanal sayısıyla, 32 bit kayan nokta).
    pub fn wasapi_sink() -> anyhow::Result<Box<dyn AudioSink>> {
        wasapi_sink_named(None, None)
    }

    /// Opens a shared-mode WASAPI render sink with an optional per-playback display name and
    /// explicit output device id. Each named sink gets a unique session GUID so the dock mixer can
    /// control volume and live-switch output peripherals independently per open media file.
    pub fn wasapi_sink_named(display_name: Option<&str>, device_id: Option<&str>) -> anyhow::Result<Box<dyn AudioSink>> {
        let session_guid = display_name.filter(|s| !s.trim().is_empty()).map(|_| next_session_guid());
        let open = open_client(device_id, session_guid.as_ref(), display_name)?;
        let fade = fade_frames_for(open.rate);
        Ok(Box::new(Wasapi {
            client: open.client,
            render: open.render,
            clock: open.clock,
            clock_freq: open.clock_freq,
            buffer_frames: open.buffer_frames,
            rate: open.rate,
            channels: open.channels,
            volume: 1.0,
            started: false,
            paused: true,
            fade_in_rem: fade,
            fade_in_total: fade,
            played_offset: 0,
            session_guid,
            display_name: display_name.map(str::to_owned),
            primary_device_id: open.actual_device_id.or_else(|| device_id.map(str::to_owned)),
            mirror_hub: None,
            last_route_check: Instant::now(),
        }))
    }

    impl Wasapi {
        fn device_played(&self) -> u64 {
            let mut pos = 0u64;
            // SAFETY: Owned `IAudioClock` queried on audio thread.
            if unsafe { self.clock.GetPosition(&mut pos, None) }.is_err() || self.clock_freq == 0 {
                return 0;
            }
            (pos as u128 * self.rate as u128 / self.clock_freq as u128) as u64
        }

        fn arm_fade_in(&mut self) {
            self.fade_in_total = fade_frames_for(self.rate);
            self.fade_in_rem = self.fade_in_total;
        }
    }

    impl AudioSink for Wasapi {
        fn sample_rate(&self) -> u32 {
            self.rate
        }
        fn channels(&self) -> u16 {
            self.channels
        }
        fn write(&mut self, interleaved: &[f32]) -> usize {
            let ch = self.channels as usize;
            // SAFETY: Owned `IAudioClient` queried on audio thread.
            let padding = unsafe { self.client.GetCurrentPadding() }.unwrap_or(self.buffer_frames);
            // When simultaneous mirrors are active, cap primary queue depth to ~30 ms (out of 80 ms)
            // so both peripherals stay tightly phase-locked and responsive without risking underruns.
            let effective_cap = if self.mirror_hub.is_some() {
                let sync_frames = ((u64::from(self.rate) * u64::from(PRIMARY_SYNC_QUEUE_MS)) / 1000).max(512) as u32;
                self.buffer_frames.min(sync_frames)
            } else {
                self.buffer_frames
            };
            let room = effective_cap.saturating_sub(padding) as usize;
            let n = (interleaved.len() / ch).min(room);
            if n == 0 {
                return 0;
            }
            let Some(samples) = n.checked_mul(ch).filter(|&s| s <= isize::MAX as usize / std::mem::size_of::<f32>()) else {
                return 0;
            };
            // SAFETY: `GetBuffer`/`ReleaseBuffer` paired on owned `IAudioRenderClient`.
            unsafe {
                let Ok(ptr) = self.render.GetBuffer(n as u32) else { return 0 };
                let out = std::slice::from_raw_parts_mut(ptr as *mut f32, samples);
                scale_f32_into(&interleaved[..samples], out, self.volume);
                if self.fade_in_rem > 0 {
                    let apply = self.fade_in_rem.min(n);
                    let start_g = 1.0 - (self.fade_in_rem as f32 / self.fade_in_total.max(1) as f32);
                    let end_g = 1.0 - ((self.fade_in_rem - apply) as f32 / self.fade_in_total.max(1) as f32);
                    apply_ramp_interleaved(&mut out[..apply * ch], ch, start_g, end_g);
                    self.fade_in_rem -= apply;
                }
                let _ = self.render.ReleaseBuffer(n as u32, 0);
                if !self.started && !self.paused {
                    let _ = self.client.Start();
                    self.started = true;
                }
            }
            if let Some(hub) = self.mirror_hub.as_mut() {
                let queued_after = padding.saturating_add(n as u32);
                let queued_us = ((u64::from(queued_after) * 1_000_000) / u64::from(self.rate.max(8_000))) as u32;
                hub.push_frames(&interleaved[..samples], ch, self.volume, queued_us);
            }
            n
        }
        fn played_frames(&self) -> u64 {
            self.device_played() + self.played_offset
        }
        fn pause(&mut self, on: bool) {
            self.paused = on;
            if let Some(hub) = self.mirror_hub.as_ref() {
                hub.set_paused(on);
            }
            // SAFETY: Owned `IAudioClient` started/stopped cleanly on audio thread.
            unsafe {
                if on {
                    let _ = self.client.Stop();
                    self.started = false;
                } else {
                    self.arm_fade_in();
                    if !self.started {
                        let _ = self.client.Start();
                        self.started = true;
                    }
                }
            }
        }
        fn set_volume(&mut self, v: f32) {
            self.volume = v.clamp(0.0, 1.0);
        }
        fn flush(&mut self) {
            let before = self.played_frames();
            if let Some(hub) = self.mirror_hub.as_ref() {
                hub.request_flush();
            }
            // SAFETY: Stops and resets owned `IAudioClient` on seek.
            unsafe {
                let _ = self.client.Stop();
                let _ = self.client.Reset();
            }
            // Reset aygıt saatini sıfırlar: sayaç geri gitmesin.
            self.played_offset = before.saturating_sub(self.device_played());
            self.started = false;
            self.arm_fade_in();
            if !self.paused {
                // SAFETY: Starts owned `IAudioClient` cleanly after reset.
                unsafe {
                    let _ = self.client.Start();
                }
                self.started = true;
            }
        }
        fn poll_route(&mut self) -> bool {
            let Some(guid) = self.session_guid else { return false };
            if self.last_route_check.elapsed() < ROUTE_POLL_EVERY {
                return false;
            }
            self.last_route_check = Instant::now();

            let Some((primary_target, primary_level_override, extra_specs)) = take_route_spec(&guid) else { return false };

            let mut primary_changed = false;
            let mut rate_changed = false;
            let same_primary = self
                .primary_device_id
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(&primary_target));
            if !same_primary {
                let saved_session_vol = primary_level_override.or_else(|| {
                    // SAFETY: COM MTA is active; reads primary session level before switching device.
                    unsafe {
                        self.client.GetService::<ISimpleAudioVolume>().ok().and_then(|v| {
                            let vol = v.GetMasterVolume().ok()?;
                            let muted = v.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                            Some((vol, muted))
                        })
                    }
                });
                let before = self.played_frames();
                if let Ok(next) = open_client(Some(&primary_target), Some(&guid), self.display_name.as_deref()) {
                    if let Some((vol, muted)) = saved_session_vol {
                        // SAFETY: COM MTA is active; applies preserved or promoted mixer level/mute onto the new session.
                        unsafe {
                            if let Ok(v) = next.client.GetService::<ISimpleAudioVolume>() {
                                let _ = v.SetMasterVolume(vol, std::ptr::null());
                                let _ = v.SetMute(muted, std::ptr::null());
                            }
                        }
                    }
                    let prev_rate = self.rate.max(1);
                    // SAFETY: COM MTA is active on this thread; `Stop` on an owned `IAudioClient` is safe.
                    unsafe {
                        let _ = self.client.Stop();
                    }
                    self.client = next.client;
                    self.render = next.render;
                    self.clock = next.clock;
                    self.clock_freq = next.clock_freq;
                    self.buffer_frames = next.buffer_frames;
                    self.rate = next.rate;
                    self.channels = next.channels;
                    self.primary_device_id = next.actual_device_id.or(Some(primary_target));
                    rate_changed = prev_rate != self.rate;
                    self.played_offset = if !rate_changed {
                        before
                    } else {
                        (u128::from(before) * u128::from(self.rate) / u128::from(prev_rate)) as u64
                    };
                    self.started = false;
                    self.arm_fade_in();
                    if !self.paused {
                        // SAFETY: COM MTA is active; `next.client` is initialized and ready to start.
                        unsafe {
                            let _ = self.client.Start();
                        }
                        self.started = true;
                    }
                    primary_changed = true;
                }
            } else if let Some((vol, muted)) = primary_level_override {
                // SAFETY: COM MTA is active; applies explicit volume/mute without reopening the stream.
                unsafe {
                    if let Ok(v) = self.client.GetService::<ISimpleAudioVolume>() {
                        let _ = v.SetMasterVolume(vol, std::ptr::null());
                        let _ = v.SetMute(muted, std::ptr::null());
                    }
                }
            }

            // Reconcile simultaneous secondary mirror hub cleanly: update gains in-place when
            // devices/rate are unchanged, or rebuild the hub only when the device list changes.
            let desired_ids: Vec<&str> = extra_specs.iter().map(|(id, _, _)| id.as_str()).collect();
            let same_hub = self.mirror_hub.as_ref().is_some_and(|h| {
                !rate_changed
                    && h.src_rate == self.rate
                    && h.device_ids.len() == desired_ids.len()
                    && h.device_ids.iter().zip(desired_ids.iter()).all(|(a, b)| a == b)
            });
            if same_hub {
                if let Some(hub) = self.mirror_hub.as_ref() {
                    hub.update_levels(&extra_specs);
                }
            } else {
                self.mirror_hub = None;
                if !extra_specs.is_empty() {
                    self.mirror_hub = MirrorHub::open(extra_specs, guid, self.rate, self.paused);
                }
            }
            primary_changed
        }
    }

    impl Drop for Wasapi {
        fn drop(&mut self) {
            self.mirror_hub = None;
            // SAFETY: Owned `IAudioClient` stopped cleanly before drop.
            unsafe {
                let _ = self.client.Stop();
            }
            if let Some(guid) = self.session_guid {
                let _ = std::fs::remove_file(route_file(&guid));
            }
        }
    }
}

#[cfg(all(test, windows))]
mod device_tests {
    /// Manual, needs a sound device: the default output opens (issue 660: a multi-channel headset refused the plain format). Plays
    /// nothing. `cargo test -p rf-player --lib device_tests -- --ignored --nocapture`
    #[test]
    #[ignore = "requires an active Windows audio output device"]
    fn the_default_output_opens() {
        let sink = super::wasapi_sink().expect("the default output opens");
        assert!(sink.sample_rate() >= 8_000, "unexpected sample rate: {}", sink.sample_rate());
        assert!(sink.channels() >= 1, "unexpected channels: {}", sink.channels());
    }

    #[test]
    fn route_lines_parse_primary_override_and_mirror_levels() {
        assert_eq!(
            super::wasapi::parse_primary_route("{0.0.0.00000000}.{abc}"),
            ("{0.0.0.00000000}.{abc}".to_owned(), None)
        );
        assert_eq!(
            super::wasapi::parse_primary_route("{0.0.0.00000000}.{abc}|0.6500|1"),
            ("{0.0.0.00000000}.{abc}".to_owned(), Some((0.65, true)))
        );
        assert_eq!(
            super::wasapi::parse_route_extra("{0.0.0.00000000}.{def}|1.50|0"),
            ("{0.0.0.00000000}.{def}".to_owned(), 1.0, false)
        );
    }
}
