//! Ses çıkışı: WASAPI (paylaşımlı mod) ve testler için sessiz, gerçek zamanlı ilerleyen `NullSink`.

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
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient,
        IAudioClock, IAudioRenderClient, IAudioSessionControl, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
        WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
    use windows::core::{GUID, PCWSTR};

    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    /// Arabellek süresi (100 ns birimi): 100 ms.
    const BUFFER_HNS: i64 = 1_000_000;
    const ROUTE_POLL_EVERY: Duration = Duration::from_millis(200);

    static SESSION_SEQ: AtomicU32 = AtomicU32::new(1);

    fn wide(s: &str) -> Vec<u16> {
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

    struct OpenClient {
        client: IAudioClient,
        render: IAudioRenderClient,
        clock: IAudioClock,
        clock_freq: u64,
        buffer_frames: u32,
        rate: u32,
        channels: u16,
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
        /// Atlamada temizlenen kuyruk saat konumunu geri götürmesin diye eklenen düzeltme.
        played_offset: u64,
        session_guid: Option<GUID>,
        display_name: Option<String>,
        last_route_check: Instant,
    }

    // WASAPI nesneleri serbest iş parçacıklıdır (MTA); çıkış tek bir iş parçacığından sürülür.
    unsafe impl Send for Wasapi {}

    struct ComMta(bool);
    impl ComMta {
        fn enter() -> Self {
            // SAFETY: Initializes COM MTA once per thread, balanced by `CoUninitialize` on drop iff `is_ok()`.
            Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
        }
    }
    impl Drop for ComMta {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Matches successful `CoInitializeEx` on this thread.
                unsafe { windows::Win32::System::Com::CoUninitialize() };
            }
        }
    }

    fn ensure_com() {
        thread_local! {
            static COM_MTA: ComMta = ComMta::enter();
        }
        COM_MTA.with(|_| {});
    }

    fn open_client(device_id: Option<&str>, session_guid: Option<&GUID>, display_name: Option<&str>) -> anyhow::Result<OpenClient> {
        ensure_com();
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("MMDeviceEnumerator")?;
            let dev = match device_id.filter(|id| !id.trim().is_empty()) {
                Some(id) => {
                    let w = wide(id);
                    en.GetDevice(PCWSTR(w.as_ptr())).or_else(|_| en.GetDefaultAudioEndpoint(eRender, eConsole)).context("audio endpoint")?
                }
                None => en.GetDefaultAudioEndpoint(eRender, eConsole).context("default audio endpoint")?,
            };
            let mut client: IAudioClient = dev.Activate(CLSCTX_ALL, None).context("IAudioClient")?;
            let mix = client.GetMixFormat()?;
            let wf = *mix;
            let rate = wf.nSamplesPerSec;
            let mut channels = wf.nChannels;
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
            if let Some(name) = display_name.filter(|s| !s.trim().is_empty())
                && let Ok(ctrl) = client.GetService::<IAudioSessionControl>()
            {
                let w = wide(name);
                let _ = ctrl.SetDisplayName(PCWSTR(w.as_ptr()), std::ptr::null());
            }
            let buffer_frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            let clock_freq = clock.GetFrequency()?;
            Ok(OpenClient { client, render, clock, clock_freq, buffer_frames, rate, channels })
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
            played_offset: 0,
            session_guid,
            display_name: display_name.map(str::to_owned),
            last_route_check: Instant::now(),
        }))
    }

    impl Wasapi {
        fn device_played(&self) -> u64 {
            let mut pos = 0u64;
            if unsafe { self.clock.GetPosition(&mut pos, None) }.is_err() || self.clock_freq == 0 {
                return 0;
            }
            (pos as u128 * self.rate as u128 / self.clock_freq as u128) as u64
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
            let padding = unsafe { self.client.GetCurrentPadding() }.unwrap_or(self.buffer_frames);
            let room = self.buffer_frames.saturating_sub(padding) as usize;
            let n = (interleaved.len() / ch).min(room);
            if n == 0 {
                return 0;
            }
            unsafe {
                let Some(samples) = n.checked_mul(ch).filter(|&s| s <= isize::MAX as usize / std::mem::size_of::<f32>()) else { return 0 };
                let Ok(ptr) = self.render.GetBuffer(n as u32) else { return 0 };
                let out = std::slice::from_raw_parts_mut(ptr as *mut f32, samples);
                for (o, i) in out.iter_mut().zip(interleaved) {
                    *o = i * self.volume;
                }
                let _ = self.render.ReleaseBuffer(n as u32, 0);
                if !self.started && !self.paused {
                    let _ = self.client.Start();
                    self.started = true;
                }
            }
            n
        }
        fn played_frames(&self) -> u64 {
            self.device_played() + self.played_offset
        }
        fn pause(&mut self, on: bool) {
            self.paused = on;
            unsafe {
                if on {
                    let _ = self.client.Stop();
                    self.started = false;
                } else if !self.started {
                    let _ = self.client.Start();
                    self.started = true;
                }
            }
        }
        fn set_volume(&mut self, v: f32) {
            self.volume = v.clamp(0.0, 1.0);
        }
        fn flush(&mut self) {
            let before = self.played_frames();
            unsafe {
                let _ = self.client.Stop();
                let _ = self.client.Reset();
            }
            // Reset aygıt saatini sıfırlar: sayaç geri gitmesin.
            self.played_offset = before.saturating_sub(self.device_played());
            self.started = false;
            if !self.paused {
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
            let path = route_file(&guid);
            let Ok(target) = std::fs::read_to_string(&path) else { return false };
            let _ = std::fs::remove_file(&path);
            let target = target.trim();
            if target.is_empty() {
                return false;
            }
            let before = self.played_frames();
            // Preserve the per-session volume & mute set by the user in the mixer before moving devices.
            let saved_session_vol = {
                // SAFETY: COM MTA is active; `GetService` on owned `IAudioClient` reads session level safely.
                unsafe {
                    self.client.GetService::<ISimpleAudioVolume>().ok().and_then(|v| {
                        let vol = v.GetMasterVolume().ok()?;
                        let muted = v.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                        Some((vol, muted))
                    })
                }
            };
            let Ok(next) = open_client(Some(target), Some(&guid), self.display_name.as_deref()) else {
                return false;
            };
            if let Some((vol, muted)) = saved_session_vol {
                // SAFETY: COM MTA is active; applies preserved mixer level/mute onto the new session.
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
            self.played_offset = if prev_rate == self.rate {
                before
            } else {
                (u128::from(before) * u128::from(self.rate) / u128::from(prev_rate)) as u64
            };
            self.started = false;
            if !self.paused {
                // SAFETY: COM MTA is active; `next.client` is initialized and ready to start.
                unsafe {
                    let _ = self.client.Start();
                }
                self.started = true;
            }
            true
        }
    }

    impl Drop for Wasapi {
        fn drop(&mut self) {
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
    #[ignore]
    fn the_default_output_opens() {
        let sink = super::wasapi_sink().expect("the default output opens");
        println!("rate {} channels {}", sink.sample_rate(), sink.channels());
    }
}
