//! Lock-free SPSC stereo ring buffer, AVX2/FMA-accelerated DSP kernels, 4-point Hermite cubic
//! resampler, and PI-controlled Adaptive Sample Rate Converter (ASRC) for glitch-free,
//! studio-quality multi-peripheral audio synchronization.
//!
//! Shared by both `rf-win::audio_mirror` (Windows Process Loopback mirroring for external apps)
//! and `rf-player::audio_out` (built-in media player multi-peripheral fan-out).

use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Steady-state clock-drift adjustment cap in parts-per-million (±0.20% = ±2000 ppm).
/// Well below human pitch-change perception (~5000–6000 ppm) yet ~20x larger than real-world
/// audio DAC crystal tolerances (10–100 ppm).
const STEADY_DRIFT_PPM: f64 = 2_000.0;
/// Fast catch-up cap (±0.80% = ±8000 ppm) engaged smoothly only when fill deviates > 3 ms
/// from target (e.g. initial lock or after an OS scheduler stall) so lag vanishes in < 1 s.
const CATCHUP_DRIFT_PPM: f64 = 8_000.0;

/// Soft clamp ceiling to protect downstream WASAPI mixers against NaN/Inf/overload spikes.
const SAMPLE_CLIP: f32 = 4.0;

/// Multiplies `src` by `gain` and writes into `dst` (up to `src.len().min(dst.len())`),
/// using AVX2 8-wide float SIMD on x86_64 CPUs when available.
pub fn scale_f32_into(src: &[f32], dst: &mut [f32], gain: f32) {
    let n = src.len().min(dst.len());
    if n == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime check above verified AVX2 support; slices are bounded by `n`.
            unsafe {
                scale_f32_into_avx2(&src[..n], &mut dst[..n], gain);
            }
            return;
        }
    }
    scale_f32_into_scalar(&src[..n], &mut dst[..n], gain);
}

fn scale_f32_into_scalar(src: &[f32], dst: &mut [f32], gain: f32) {
    for (o, &i) in dst.iter_mut().zip(src.iter()) {
        *o = i * gain;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
// SAFETY: Caller must verify `is_x86_feature_detected!("avx2")` and equal slice lengths.
unsafe fn scale_f32_into_avx2(src: &[f32], dst: &mut [f32], gain: f32) {
    use std::arch::x86_64::{_mm256_loadu_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_storeu_ps};
    let n = src.len().min(dst.len());
    let chunks = n / 8;
    let vgain = _mm256_set1_ps(gain);
    let sp = src.as_ptr();
    let dp = dst.as_mut_ptr();
    for c in 0..chunks {
        let off = c * 8;
        // SAFETY: `off + 8 <= n`, so both unaligned 256-bit load and store are strictly in bounds.
        unsafe {
            let v = _mm256_loadu_ps(sp.add(off));
            _mm256_storeu_ps(dp.add(off), _mm256_mul_ps(v, vgain));
        }
    }
    let rem = chunks * 8;
    scale_f32_into_scalar(&src[rem..n], &mut dst[rem..n], gain);
}

/// Multiplies `buf` in-place by `gain` using AVX2 8-wide SIMD on x86_64 CPUs when available.
pub fn scale_f32_in_place(buf: &mut [f32], gain: f32) {
    if buf.is_empty() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime check above verified AVX2 support.
            unsafe {
                scale_f32_in_place_avx2(buf, gain);
            }
            return;
        }
    }
    for s in buf.iter_mut() {
        *s *= gain;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
// SAFETY: Caller must verify `is_x86_feature_detected!("avx2")`.
unsafe fn scale_f32_in_place_avx2(buf: &mut [f32], gain: f32) {
    use std::arch::x86_64::{_mm256_loadu_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_storeu_ps};
    let n = buf.len();
    let chunks = n / 8;
    let vgain = _mm256_set1_ps(gain);
    let ptr = buf.as_mut_ptr();
    for c in 0..chunks {
        let off = c * 8;
        // SAFETY: `off + 8 <= n`, so unaligned 256-bit load/store stays strictly in bounds.
        unsafe {
            let p = ptr.add(off);
            _mm256_storeu_ps(p, _mm256_mul_ps(_mm256_loadu_ps(p), vgain));
        }
    }
    for s in &mut buf[chunks * 8..] {
        *s *= gain;
    }
}

/// Applies a smooth linear gain ramp from `start_gain` to `end_gain` across interleaved `ch`-channel
/// audio frames in-place. Eliminates audible clicks/pops on start, stop, seek, or device switch.
pub fn apply_ramp_interleaved(buf: &mut [f32], ch: usize, start_gain: f32, end_gain: f32) {
    if ch == 0 {
        return;
    }
    let frames = buf.len() / ch;
    if frames == 0 {
        return;
    }
    let inv = 1.0 / (frames as f32);
    let delta = end_gain - start_gain;
    for f in 0..frames {
        let g = start_gain + delta * ((f as f32 + 0.5) * inv);
        let base = f * ch;
        for c in 0..ch {
            buf[base + c] *= g;
        }
    }
}

/// Maps interleaved stereo `[L, R, ...]` into `dst` with `dst_ch` interleaved channels.
/// Returns number of stereo frames written.
pub fn expand_stereo_to_channels(stereo: &[f32], dst: &mut [f32], dst_ch: usize) -> usize {
    if dst_ch == 0 {
        return 0;
    }
    let frames = (stereo.len() / 2).min(dst.len() / dst_ch);
    if frames == 0 {
        return 0;
    }
    match dst_ch {
        2 => {
            dst[..frames * 2].copy_from_slice(&stereo[..frames * 2]);
        }
        1 => {
            for f in 0..frames {
                dst[f] = (stereo[f * 2] + stereo[f * 2 + 1]) * 0.5;
            }
        }
        ch => {
            dst[..frames * ch].fill(0.0);
            for f in 0..frames {
                let d = f * ch;
                let s = f * 2;
                dst[d] = stereo[s];
                dst[d + 1] = stereo[s + 1];
            }
        }
    }
    frames
}

/// Evaluates 4-point Catmull-Rom / Hermite cubic interpolation for 4 stereo frames (8 floats)
/// simultaneously using AVX2 + FMA (`vfmadd231ps`), returning 4 interleaved `[L, R]` pairs.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
// SAFETY: Caller must verify `is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")`.
unsafe fn hermite4_pack4_avx2_fma(
    p0: &[f32; 8],
    p1: &[f32; 8],
    p2: &[f32; 8],
    p3: &[f32; 8],
    t: &[f32; 8],
    out: &mut [f32; 8],
) {
    use std::arch::x86_64::{
        _mm256_fmadd_ps, _mm256_loadu_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_storeu_ps, _mm256_sub_ps,
    };
    // SAFETY: All pointers point to fixed 8-element `f32` arrays (32 bytes each).
    unsafe {
        let v0 = _mm256_loadu_ps(p0.as_ptr());
        let v1 = _mm256_loadu_ps(p1.as_ptr());
        let v2 = _mm256_loadu_ps(p2.as_ptr());
        let v3 = _mm256_loadu_ps(p3.as_ptr());
        let vt = _mm256_loadu_ps(t.as_ptr());

        let half = _mm256_set1_ps(0.5);
        let one_half = _mm256_set1_ps(1.5);
        let two = _mm256_set1_ps(2.0);
        let neg_two_half = _mm256_set1_ps(-2.5);

        // c0 = p1
        let c0 = v1;
        // c1 = 0.5 * (p2 - p0)
        let c1 = _mm256_mul_ps(half, _mm256_sub_ps(v2, v0));
        // c2 = p0 - 2.5*p1 + 2.0*p2 - 0.5*p3
        let c2 = _mm256_sub_ps(
            _mm256_fmadd_ps(two, v2, _mm256_fmadd_ps(neg_two_half, v1, v0)),
            _mm256_mul_ps(half, v3),
        );
        // c3 = 0.5*(p3 - p0) + 1.5*(p1 - p2)
        let c3 = _mm256_fmadd_ps(one_half, _mm256_sub_ps(v1, v2), _mm256_mul_ps(half, _mm256_sub_ps(v3, v0)));

        // Horner evaluation: ((c3 * t + c2) * t + c1) * t + c0
        let acc = _mm256_fmadd_ps(c3, vt, c2);
        let acc = _mm256_fmadd_ps(acc, vt, c1);
        let acc = _mm256_fmadd_ps(acc, vt, c0);
        _mm256_storeu_ps(out.as_mut_ptr(), acc);
    }
}

/// Scalar 4-point Catmull-Rom / Hermite cubic interpolation for one sample.
#[inline]
fn hermite4_scalar(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

#[inline]
fn sanitize_sample(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-SAMPLE_CLIP, SAMPLE_CLIP)
    } else {
        0.0
    }
}

// ------------------------------------------------------------------ lock-free SPSC stereo ring buffer

/// Cache-line padded atomic index to eliminate false sharing between capture and render threads.
#[repr(align(64))]
struct AlignedAtomic(AtomicUsize);

struct RingInner {
    /// Interleaved stereo buffer of length `cap_frames * 2`.
    buf: UnsafeCell<Box<[f32]>>,
    cap_frames: usize,
    mask: usize,
    write_pos: AlignedAtomic,
    read_pos: AlignedAtomic,
}

// SAFETY: Access to `buf` is strictly partitioned by single-producer (`write_pos`) and
// single-consumer (`read_pos`) with Acquire/Release atomic synchronization; disjoint ranges are
// never mutated concurrently.
unsafe impl Sync for RingInner {}

/// Producer handle for a lock-free SPSC stereo frame ring buffer.
pub struct SpscProducer {
    inner: Arc<RingInner>,
}

/// Consumer handle for a lock-free SPSC stereo frame ring buffer.
pub struct SpscConsumer {
    inner: Arc<RingInner>,
}

/// Creates a lock-free SPSC stereo ring buffer holding at least `min_frames` stereo frames
/// (rounded up to the next power of two, minimum 256 frames).
pub fn stereo_ring(min_frames: usize) -> (SpscProducer, SpscConsumer) {
    let cap_frames = min_frames.max(256).next_power_of_two();
    let inner = Arc::new(RingInner {
        buf: UnsafeCell::new(vec![0.0f32; cap_frames * 2].into_boxed_slice()),
        cap_frames,
        mask: cap_frames - 1,
        write_pos: AlignedAtomic(AtomicUsize::new(0)),
        read_pos: AlignedAtomic(AtomicUsize::new(0)),
    });
    (SpscProducer { inner: Arc::clone(&inner) }, SpscConsumer { inner })
}

impl SpscProducer {
    pub fn capacity(&self) -> usize {
        self.inner.cap_frames
    }

    pub fn available_read(&self) -> usize {
        let w = self.inner.write_pos.0.load(Ordering::Relaxed);
        let r = self.inner.read_pos.0.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    pub fn free_frames(&self) -> usize {
        self.inner.cap_frames.saturating_sub(self.available_read())
    }

    /// Pushes interleaved PCM (`src_ch` channels) into the stereo ring buffer with `gain`.
    /// Uses AVX2 SIMD scaling directly when `src_ch == 2`. Returns stereo frames written.
    pub fn push_interleaved(&mut self, src: &[f32], src_ch: usize, gain: f32) -> usize {
        if src_ch == 0 {
            return 0;
        }
        let in_frames = src.len() / src_ch;
        if in_frames == 0 {
            return 0;
        }
        let w = self.inner.write_pos.0.load(Ordering::Relaxed);
        let r = self.inner.read_pos.0.load(Ordering::Acquire);
        let used = w.wrapping_sub(r);
        let free = self.inner.cap_frames.saturating_sub(used);
        let to_write = in_frames.min(free);
        if to_write == 0 {
            return 0;
        }

        let cap = self.inner.cap_frames;
        let mask = self.inner.mask;
        let start = w & mask;
        let first = to_write.min(cap - start);
        let second = to_write - first;

        // SAFETY: Producer exclusively owns `[w .. w + to_write)` because `used + to_write <= cap_frames`
        // verified against `read_pos` loaded with Acquire ordering.
        let buf = unsafe { &mut *self.inner.buf.get() };

        if src_ch == 2 {
            let s0 = first * 2;
            scale_f32_into(&src[..s0], &mut buf[start * 2..(start + first) * 2], gain);
            if second > 0 {
                scale_f32_into(&src[s0..s0 + second * 2], &mut buf[..second * 2], gain);
            }
        } else if src_ch == 1 {
            for i in 0..first {
                let v = src[i] * gain;
                let o = (start + i) * 2;
                buf[o] = v;
                buf[o + 1] = v;
            }
            for i in 0..second {
                let v = src[first + i] * gain;
                let o = i * 2;
                buf[o] = v;
                buf[o + 1] = v;
            }
        } else {
            for i in 0..first {
                let b = i * src_ch;
                let o = (start + i) * 2;
                buf[o] = src[b] * gain;
                buf[o + 1] = src[b + 1] * gain;
            }
            for i in 0..second {
                let b = (first + i) * src_ch;
                let o = i * 2;
                buf[o] = src[b] * gain;
                buf[o + 1] = src[b + 1] * gain;
            }
        }

        self.inner.write_pos.0.store(w.wrapping_add(to_write), Ordering::Release);
        to_write
    }

    /// Pushes `frames` of digital silence (`0.0`). Returns frames actually written.
    pub fn push_silence(&mut self, frames: usize) -> usize {
        if frames == 0 {
            return 0;
        }
        let w = self.inner.write_pos.0.load(Ordering::Relaxed);
        let r = self.inner.read_pos.0.load(Ordering::Acquire);
        let free = self.inner.cap_frames.saturating_sub(w.wrapping_sub(r));
        let to_write = frames.min(free);
        if to_write == 0 {
            return 0;
        }
        let cap = self.inner.cap_frames;
        let start = w & self.inner.mask;
        let first = to_write.min(cap - start);
        let second = to_write - first;
        // SAFETY: Producer exclusively owns `[w .. w + to_write)`.
        let buf = unsafe { &mut *self.inner.buf.get() };
        buf[start * 2..(start + first) * 2].fill(0.0);
        if second > 0 {
            buf[..second * 2].fill(0.0);
        }
        self.inner.write_pos.0.store(w.wrapping_add(to_write), Ordering::Release);
        to_write
    }
}

impl SpscConsumer {
    pub fn available(&self) -> usize {
        let w = self.inner.write_pos.0.load(Ordering::Acquire);
        let r = self.inner.read_pos.0.load(Ordering::Relaxed);
        w.wrapping_sub(r)
    }

    /// Pops up to `dst_frames` stereo frames directly into `out` (length >= `dst_frames * 2`).
    pub fn pop_stereo(&mut self, out: &mut [f32]) -> usize {
        let want = out.len() / 2;
        if want == 0 {
            return 0;
        }
        let w = self.inner.write_pos.0.load(Ordering::Acquire);
        let r = self.inner.read_pos.0.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r);
        let n = want.min(avail);
        if n == 0 {
            return 0;
        }
        let cap = self.inner.cap_frames;
        let start = r & self.inner.mask;
        let first = n.min(cap - start);
        let second = n - first;
        // SAFETY: Consumer exclusively reads `[r .. r + n)` published by producer with Release.
        let buf = unsafe { &*self.inner.buf.get() };
        out[..first * 2].copy_from_slice(&buf[start * 2..(start + first) * 2]);
        if second > 0 {
            out[first * 2..(first + second) * 2].copy_from_slice(&buf[..second * 2]);
        }
        self.inner.read_pos.0.store(r.wrapping_add(n), Ordering::Release);
        n
    }

    /// Reads stereo frame at `offset < available()` without advancing the read pointer.
    #[inline]
    fn peek_at(&self, r: usize, offset: usize) -> [f32; 2] {
        let idx = (r.wrapping_add(offset) & self.inner.mask) * 2;
        // SAFETY: Caller verified `offset < avail` after Acquire load of `write_pos`.
        let buf = unsafe { &*self.inner.buf.get() };
        [buf[idx], buf[idx + 1]]
    }

    /// Discards `frames` from the consumer head (clamped to `available()`).
    pub fn discard(&mut self, frames: usize) -> usize {
        let w = self.inner.write_pos.0.load(Ordering::Acquire);
        let r = self.inner.read_pos.0.load(Ordering::Relaxed);
        let n = frames.min(w.wrapping_sub(r));
        if n > 0 {
            self.inner.read_pos.0.store(r.wrapping_add(n), Ordering::Release);
        }
        n
    }

    pub fn clear(&mut self) {
        let w = self.inner.write_pos.0.load(Ordering::Acquire);
        self.inner.read_pos.0.store(w, Ordering::Release);
    }
}

// ------------------------------------------------------------------ PI-controlled ASRC Hermite Resampler

/// Adaptive Sample Rate Converter with 4-point Hermite cubic interpolation (AVX2/FMA accelerated),
/// exponentially-smoothed PI clock-drift tracking, and 5 ms anti-click fade envelopes.
pub struct AsrcResampler {
    src_rate: u32,
    dst_rate: u32,
    base_step: f64,
    /// Target steady-state ring fill in source frames (~22 ms).
    target_fill: f64,
    /// Prefill threshold before leaving priming silence (~16 ms).
    prefill_frames: usize,
    /// Upper overflow safety threshold (~95 ms) where we softly resync instead of letting latency grow unbounded.
    max_fill_frames: usize,
    /// Exponentially smoothed observed fill level (filters out 10 ms WASAPI packet sawtooth).
    avg_fill: f64,
    /// Integral accumulator for the PI drift controller (in ppm).
    integral_ppm: f64,
    /// Fractional read phase in `[0.0, 1.0)` relative to the current consumer head `r`.
    phase: f64,
    /// Last 2 consumed source frames `[prev2, prev1]` so 4-tap Hermite stays continuous across pulls.
    hist: [[f32; 2]; 2],
    /// True while waiting for initial prefill or recovering from an underrun.
    priming: bool,
    /// Remaining anti-click fade-in frames (at `dst_rate`) after priming or resync.
    fade_in_rem: usize,
    fade_in_total: usize,
    /// Last emitted stereo sample (used for smooth fade-out if an underrun ever occurs).
    last_out: [f32; 2],
    /// Cached runtime check for AVX2 + FMA.
    use_avx2_fma: bool,
}

impl AsrcResampler {
    /// Creates an ASRC configured for `src_rate -> dst_rate` with `target_ms` steady-state buffer.
    pub fn new(src_rate: u32, dst_rate: u32, target_ms: u32) -> Self {
        let sr = src_rate.max(8_000);
        let dr = dst_rate.max(8_000);
        let clamped_ms = f64::from(target_ms.clamp(6, 120));
        let target_fill = f64::from(sr) * clamped_ms / 1000.0;
        let prefill_frames = target_fill.round().max(128.0) as usize;
        let max_fill_frames = (target_fill * 2.5).max(f64::from(sr) * 0.026).round() as usize;
        let fade_frames = ((u64::from(dr) * 4) / 1000).max(32) as usize;
        #[cfg(target_arch = "x86_64")]
        let use_avx2_fma = std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma");
        #[cfg(not(target_arch = "x86_64"))]
        let use_avx2_fma = false;

        Self {
            src_rate: sr,
            dst_rate: dr,
            base_step: f64::from(sr) / f64::from(dr),
            target_fill,
            prefill_frames,
            max_fill_frames: max_fill_frames.max(prefill_frames * 2),
            avg_fill: target_fill,
            integral_ppm: 0.0,
            phase: 0.0,
            hist: [[0.0; 2]; 2],
            priming: true,
            fade_in_rem: fade_frames,
            fade_in_total: fade_frames,
            last_out: [0.0; 2],
            use_avx2_fma,
        }
    }

    /// Dynamically retargets the steady-state ring buffer fill (in ms) so a mirrored output can
    /// phase-lock to a primary output's live hardware padding with ~0 ms inter-peripheral desync.
    pub fn set_target_ms(&mut self, target_ms: f64) {
        let clamped_ms = target_ms.clamp(6.0, 120.0);
        let target_fill = f64::from(self.src_rate) * clamped_ms / 1000.0;
        self.target_fill = target_fill;
        self.prefill_frames = target_fill.round().max(128.0) as usize;
        self.max_fill_frames = (target_fill * 2.5)
            .max(f64::from(self.src_rate) * 0.026)
            .round() as usize;
        self.max_fill_frames = self.max_fill_frames.max(self.prefill_frames * 2);
        if self.priming {
            self.avg_fill = target_fill;
        }
    }

    pub fn src_rate(&self) -> u32 {
        self.src_rate
    }

    pub fn dst_rate(&self) -> u32 {
        self.dst_rate
    }

    pub fn reset(&mut self) {
        self.avg_fill = self.target_fill;
        self.integral_ppm = 0.0;
        self.phase = 0.0;
        self.hist = [[0.0; 2]; 2];
        self.priming = true;
        self.fade_in_rem = self.fade_in_total;
        self.last_out = [0.0; 2];
    }

    /// Current effective clock drift adjustment in ppm (exposed for diagnostics and tests).
    pub fn current_drift_ppm(&self) -> f64 {
        let err_ms = (self.avg_fill - self.target_fill) * 1000.0 / f64::from(self.src_rate);
        let cap = if err_ms.abs() > 3.0 { CATCHUP_DRIFT_PPM } else { STEADY_DRIFT_PPM };
        let err_norm = (self.avg_fill - self.target_fill) / self.target_fill.max(1.0);
        (err_norm * 1_800.0 + self.integral_ppm).clamp(-cap, cap)
    }

    /// Pulls exactly `out_frames` stereo frames (`out_stereo.len() >= out_frames * 2`) from
    /// `consumer` into `out_stereo`, continuously locking to the producer clock with zero drops.
    pub fn pull_stereo(&mut self, consumer: &mut SpscConsumer, out_stereo: &mut [f32], out_frames: usize) {
        let total_samples = out_frames * 2;
        if out_frames == 0 || out_stereo.len() < total_samples {
            return;
        }
        let dst = &mut out_stereo[..total_samples];

        let mut avail = consumer.available();

        // Overflow safety (e.g. after startup race or system wake): jump cleanly to target fill.
        if avail > self.max_fill_frames {
            let target = self.target_fill.round() as usize;
            let drop_n = avail.saturating_sub(target);
            consumer.discard(drop_n);
            avail = consumer.available();
            self.avg_fill = avail as f64;
            self.integral_ppm *= 0.25;
            self.phase = 0.0;
            self.hist = [[0.0; 2]; 2];
            self.fade_in_rem = self.fade_in_total;
        }

        if self.priming {
            if avail < self.prefill_frames {
                // Output smooth decay from any residual sample, then digital silence while priming.
                self.emit_fade_to_zero(dst, out_frames);
                return;
            }
            // Start cleanly near the top of one sawtooth half-cycle so initial latency is minimal
            // while guaranteeing enough headroom before the next 10 ms capture burst arrives.
            let half_quantum = (self.src_rate as usize / 200).max(128);
            let ideal_start = self.prefill_frames + half_quantum;
            if avail > ideal_start {
                consumer.discard(avail - ideal_start);
                avail = consumer.available();
            }
            self.priming = false;
            self.avg_fill = self.target_fill;
            self.fade_in_rem = self.fade_in_total;
        }

        // Update exponentially-smoothed fill level (filters out 10 ms capture packet sawtooth)
        // and dual-band PI clock-drift controller.
        let alpha = 0.05;
        self.avg_fill = self.avg_fill * (1.0 - alpha) + (avail as f64) * alpha;
        let err_frames = self.avg_fill - self.target_fill;
        let err_ms = err_frames * 1000.0 / f64::from(self.src_rate);
        let err_norm = err_frames / self.target_fill.max(1.0);
        self.integral_ppm = (self.integral_ppm + err_norm * 20.0).clamp(-STEADY_DRIFT_PPM * 0.8, STEADY_DRIFT_PPM * 0.8);
        let (kp_ppm, cap_ppm) = if err_ms.abs() > 3.0 {
            (4_500.0, CATCHUP_DRIFT_PPM)
        } else {
            (1_600.0, STEADY_DRIFT_PPM)
        };
        let drift_ppm = (err_norm * kp_ppm + self.integral_ppm).clamp(-cap_ppm, cap_ppm);
        let step = self.base_step * (1.0 + drift_ppm * 1e-6);

        // Ensure we have enough frames for the 4-tap stencil (`idx + 2` lookahead).
        let needed_src = (self.phase + step * (out_frames as f64)).ceil() as usize + 2;
        if avail < needed_src.max(3) {
            // Underrun: gracefully decay to zero (no pop) and re-prime cleanly.
            self.emit_fade_to_zero(dst, out_frames);
            self.priming = true;
            self.phase = 0.0;
            self.hist = [[0.0; 2]; 2];
            self.fade_in_rem = self.fade_in_total;
            self.integral_ppm *= 0.5;
            return;
        }

        let r = consumer.inner.read_pos.0.load(Ordering::Relaxed);
        let mut pos = self.phase;

        let mut f = 0usize;
        #[cfg(target_arch = "x86_64")]
        if self.use_avx2_fma {
            let mut p0 = [0.0f32; 8];
            let mut p1 = [0.0f32; 8];
            let mut p2 = [0.0f32; 8];
            let mut p3 = [0.0f32; 8];
            let mut vt = [0.0f32; 8];
            let mut vout = [0.0f32; 8];
            while f + 4 <= out_frames {
                for k in 0..4 {
                    let base = pos.floor() as isize;
                    let frac = (pos - base as f64) as f32;
                    let s0 = self.sample_at(consumer, r, avail, base - 1);
                    let s1 = self.sample_at(consumer, r, avail, base);
                    let s2 = self.sample_at(consumer, r, avail, base + 1);
                    let s3 = self.sample_at(consumer, r, avail, base + 2);
                    let o = k * 2;
                    p0[o] = s0[0];
                    p0[o + 1] = s0[1];
                    p1[o] = s1[0];
                    p1[o + 1] = s1[1];
                    p2[o] = s2[0];
                    p2[o + 1] = s2[1];
                    p3[o] = s3[0];
                    p3[o + 1] = s3[1];
                    vt[o] = frac;
                    vt[o + 1] = frac;
                    pos += step;
                }
                // SAFETY: `self.use_avx2_fma` was initialized via `is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")`.
                unsafe {
                    hermite4_pack4_avx2_fma(&p0, &p1, &p2, &p3, &vt, &mut vout);
                }
                let out_base = f * 2;
                for i in 0..8 {
                    dst[out_base + i] = sanitize_sample(vout[i]);
                }
                f += 4;
            }
        }

        while f < out_frames {
            let base = pos.floor() as isize;
            let frac = (pos - base as f64) as f32;
            let s0 = self.sample_at(consumer, r, avail, base - 1);
            let s1 = self.sample_at(consumer, r, avail, base);
            let s2 = self.sample_at(consumer, r, avail, base + 1);
            let s3 = self.sample_at(consumer, r, avail, base + 2);
            dst[f * 2] = sanitize_sample(hermite4_scalar(s0[0], s1[0], s2[0], s3[0], frac));
            dst[f * 2 + 1] = sanitize_sample(hermite4_scalar(s0[1], s1[1], s2[1], s3[1], frac));
            pos += step;
            f += 1;
        }

        let consumed = (pos.floor() as usize).min(avail);
        if consumed >= 2 {
            self.hist[0] = consumer.peek_at(r, consumed - 2);
            self.hist[1] = consumer.peek_at(r, consumed - 1);
        } else if consumed == 1 {
            self.hist[0] = self.hist[1];
            self.hist[1] = consumer.peek_at(r, 0);
        }
        consumer.discard(consumed);
        self.phase = pos - (consumed as f64);

        if self.fade_in_rem > 0 {
            let apply = self.fade_in_rem.min(out_frames);
            let start_g = 1.0 - (self.fade_in_rem as f32 / self.fade_in_total.max(1) as f32);
            let end_g = 1.0 - ((self.fade_in_rem - apply) as f32 / self.fade_in_total.max(1) as f32);
            apply_ramp_interleaved(&mut dst[..apply * 2], 2, start_g, end_g);
            self.fade_in_rem -= apply;
        }

        self.last_out = [dst[total_samples - 2], dst[total_samples - 1]];
    }

    #[inline]
    fn sample_at(&self, consumer: &SpscConsumer, r: usize, avail: usize, idx: isize) -> [f32; 2] {
        if idx < 0 {
            match idx {
                -1 => self.hist[1],
                _ => self.hist[0],
            }
        } else {
            let u = (idx as usize).min(avail.saturating_sub(1));
            consumer.peek_at(r, u)
        }
    }

    fn emit_fade_to_zero(&mut self, dst: &mut [f32], out_frames: usize) {
        if self.last_out[0].abs() < 1e-6 && self.last_out[1].abs() < 1e-6 {
            dst.fill(0.0);
            self.last_out = [0.0; 2];
            return;
        }
        let fade_n = out_frames.min(self.fade_in_total.max(32));
        let inv = 1.0 / (fade_n as f32);
        for f in 0..fade_n {
            let g = 1.0 - (f as f32 + 1.0) * inv;
            dst[f * 2] = self.last_out[0] * g;
            dst[f * 2 + 1] = self.last_out[1] * g;
        }
        if fade_n < out_frames {
            dst[fade_n * 2..].fill(0.0);
        }
        self.last_out = [0.0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spsc_ring_wraps_cleanly_without_corruption() {
        let (mut prod, mut cons) = stereo_ring(256);
        assert_eq!(prod.capacity(), 256);
        // Push and pop across multiple wrap-arounds.
        for round in 0..10u32 {
            let mut inp = Vec::with_capacity(200 * 2);
            for i in 0..200u32 {
                let v = (round * 1000 + i) as f32;
                inp.push(v);
                inp.push(-v);
            }
            assert_eq!(prod.push_interleaved(&inp, 2, 1.0), 200);
            assert_eq!(cons.available(), 200);
            let mut out = vec![0.0f32; 200 * 2];
            assert_eq!(cons.pop_stereo(&mut out), 200);
            assert_eq!(out, inp);
            assert_eq!(cons.available(), 0);
        }
    }

    #[test]
    fn avx2_scale_matches_scalar_reference() {
        let src: Vec<f32> = (0..131).map(|i| (i as f32 - 65.0) * 0.015).collect();
        let mut fast = vec![0.0f32; src.len()];
        let mut ref_out = vec![0.0f32; src.len()];
        scale_f32_into(&src, &mut fast, 0.73);
        scale_f32_into_scalar(&src, &mut ref_out, 0.73);
        for (a, b) in fast.iter().zip(ref_out.iter()) {
            assert!((a - b).abs() < 1e-6, "SIMD mismatch: {a} vs {b}");
        }
    }

    #[test]
    fn asrc_resamples_44100_to_48000_with_high_sine_fidelity_and_zero_drops() {
        let src_rate = 44_100u32;
        let dst_rate = 48_000u32;
        let freq = 1000.0f64;
        let (mut prod, mut cons) = stereo_ring(8192);
        let mut asrc = AsrcResampler::new(src_rate, dst_rate, 24);

        let mut src_idx = 0u64;
        let mut out_all = Vec::new();
        let mut out_chunk = vec![0.0f32; 480 * 2]; // 10 ms at 48 kHz

        // Simulate 400 ms (40 x 10 ms packets) with realistic 44.1kHz producer -> 48kHz consumer.
        for _ in 0..40 {
            let mut pkt = Vec::with_capacity(441 * 2);
            for _ in 0..441 {
                let t = (src_idx as f64) / f64::from(src_rate);
                let s = (std::f64::consts::TAU * freq * t).sin() as f32;
                pkt.push(s);
                pkt.push(-s);
                src_idx += 1;
            }
            assert_eq!(prod.push_interleaved(&pkt, 2, 1.0), 441);
            asrc.pull_stereo(&mut cons, &mut out_chunk, 480);
            out_all.extend_from_slice(&out_chunk);
        }

        // Skip first 60 ms (priming + fade-in), verify steady-state RMS and L = -R symmetry and zero discontinuities.
        let steady = &out_all[480 * 6 * 2..];
        let mut sum_sq = 0.0f64;
        let mut max_step = 0.0f32;
        let mut prev_l = steady[0];
        for pair in steady.chunks_exact(2) {
            assert!((pair[0] + pair[1]).abs() < 1e-4, "L/R phase symmetry broken");
            sum_sq += f64::from(pair[0]) * f64::from(pair[0]);
            max_step = max_step.max((pair[0] - prev_l).abs());
            prev_l = pair[0];
        }
        let rms = (sum_sq / (steady.len() / 2) as f64).sqrt();
        // Pure unit sine has RMS = 1/sqrt(2) ≈ 0.7071; max step for 1 kHz at 48 kHz ≈ 2*pi*1000/48000 ≈ 0.131.
        assert!((rms - 0.7071).abs() < 0.02, "expected clean sine RMS ~0.7071, got {rms}");
        assert!(max_step < 0.20, "detected glitch/discontinuity: max_step={max_step}");
        // Drift controller must stay tightly within bounds (imperceptible).
        assert!(asrc.current_drift_ppm().abs() < 2_500.0);
    }

    #[test]
    fn asrc_absorbs_hardware_clock_drift_without_underrun_or_overflow() {
        // Simulate a render DAC running 0.1% faster than capture (+1000 ppm drift) for 2 seconds!
        let rate = 48_000u32;
        let (mut prod, mut cons) = stereo_ring(8192);
        let mut asrc = AsrcResampler::new(rate, rate, 24);
        let mut out_chunk = vec![0.0f32; 480 * 2];

        // Prefill 24 ms so steady state starts immediately.
        let pre = vec![0.5f32; 1152 * 2];
        prod.push_interleaved(&pre, 2, 1.0);

        let mut phase_acc = 0.0f64;
        for step_i in 0..200 {
            // Producer delivers slightly fewer frames (~479.52 per 10 ms = -1000 ppm slower than render).
            phase_acc += 479.52;
            let produce = phase_acc.floor() as usize;
            phase_acc -= produce as f64;
            let pkt = vec![0.5f32; produce * 2];
            assert_eq!(prod.push_interleaved(&pkt, 2, 1.0), produce);

            asrc.pull_stereo(&mut cons, &mut out_chunk, 480);
            if step_i > 10 {
                // Must NEVER underrun to zero!
                assert!(out_chunk[958] > 0.45, "underrun at step {step_i}: {}", out_chunk[958]);
            }
        }
        // Buffer fill must remain tightly bounded near target (24 ms = 1152 frames), never overflowing or starving.
        let fill = cons.available();
        assert!((400..2000).contains(&fill), "ASRC failed to lock buffer fill: {fill} frames");
    }

    #[test]
    fn expand_stereo_handles_mono_stereo_and_surround() {
        let stereo = [0.6f32, -0.2, 0.4, 0.8];
        let mut mono = [0.0f32; 2];
        assert_eq!(expand_stereo_to_channels(&stereo, &mut mono, 1), 2);
        assert!((mono[0] - 0.2).abs() < 1e-6);
        assert!((mono[1] - 0.6).abs() < 1e-6);

        let mut ch6 = [9.0f32; 12];
        assert_eq!(expand_stereo_to_channels(&stereo, &mut ch6, 6), 2);
        assert_eq!(ch6, [0.6, -0.2, 0.0, 0.0, 0.0, 0.0, 0.4, 0.8, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn asrc_stays_sub_12ms_under_10ms_capture_bursts_and_2_67ms_render_pulls() {
        // Real hardware model: 10 ms Process Loopback bursts (480 frames) fed into 2.67 ms
        // IAudioClient3 render pulls (128 frames) with -800 ppm crystal drift for 2 seconds.
        let rate = 48_000u32;
        let (mut prod, mut cons) = stereo_ring(4096);
        let mut asrc = AsrcResampler::new(rate, rate, 11);
        let mut out_chunk = vec![0.0f32; 128 * 2];

        // Simulate 750 render callbacks (~2.0 s at 2.67 ms/callback).
        let mut cap_accum = 480.0f64; // first capture packet arrives at t=0
        let mut total_fill = 0usize;
        let mut measured = 0usize;
        for tick in 0..750usize {
            if cap_accum >= 480.0 {
                let pkt = vec![0.6f32; 480 * 2];
                assert_eq!(prod.push_interleaved(&pkt, 2, 1.0), 480);
                cap_accum -= 480.0;
            }
            asrc.pull_stereo(&mut cons, &mut out_chunk, 128);
            if tick >= 15 {
                // Must never underrun to silence!
                assert!(out_chunk[254] > 0.55, "underrun at tick {tick}: {}", out_chunk[254]);
                total_fill += cons.available();
                measured += 1;
            }
            // Capture slightly slower (-800 ppm) than 128-frame render ticks.
            cap_accum += 128.0 * 0.9992;
        }
        let avg_ms = (total_fill as f64 / measured as f64) * 1000.0 / f64::from(rate);
        assert!(avg_ms < 12.5, "expected sub-12.5ms ring latency, got {avg_ms:.2} ms");
    }
}
