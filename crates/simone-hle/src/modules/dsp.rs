//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono 1024-sample convolution streams are computed on the CPU using
//! partitioned frequency-domain convolution with a 2048-point radix-2 FFT.
//! Unsupported stream kinds, channel counts, or block sizes output silence.
//!
//! The work runs on the title's own audio thread, inside its deadline of one
//! block. So the transform's points and the spectra are kept as separate
//! real and imaginary rows, which the compiler turns into wide instructions
//! (AVX2 where the processor has it) with the bits of the plain code,
//! denormal floats are flushed to zero for the length of a block, and the
//! block times and late submits are counted for the minute's audio line
//! (`super::audio::health`).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{Ordering, fence};
use std::sync::{Mutex, OnceLock};

use super::audio::health;
use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

const BLOCK_SIZE: usize = 1024;
const FFT_SIZE: usize = 2048;
const HALF_BINS: usize = 1024;
const FFT_LOG2: u32 = 11;
const IR_SENTINEL: u32 = 0xFFFF_ACE1;
const IFFT_SCALE: f32 = 2.0 / (FFT_SIZE as f32);

/// Whether mono convolutions are computed (`SIMONE_DSP_CONVOLVE=0`: their outputs are silence,
/// as before the DSP was computed; the speakers in the world, TVs and phone calls, go quiet).
/// A switch against crackling sound (credits in NOTICE).
fn convolve_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SIMONE_DSP_CONVOLVE").is_none_or(|v| v != "0"))
}

/// What the computed convolutions are scaled by on top of the title's own gains
/// (`SIMONE_DSP_GAIN`, 0 to 4; default 1): below 1 for loud TVs and phone calls that clip.
fn dsp_gain() -> f32 {
    static GAIN: OnceLock<f32> = OnceLock::new();
    *GAIN.get_or_init(|| {
        std::env::var("SIMONE_DSP_GAIN")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|g| g.is_finite())
            .map_or(1.0, |g| g.clamp(0.0, 4.0))
    })
}

/// The transform's bit-reversed order and its twiddles, each stage's after the one before
/// (`half` of them for the stage of that half), as rows of real and imaginary parts.
struct FftPlan {
    bit_rev: [u16; FFT_SIZE],
    fwd_re: Vec<f32>,
    fwd_im: Vec<f32>,
    inv_re: Vec<f32>,
    inv_im: Vec<f32>,
}

static FFT_PLAN: OnceLock<FftPlan> = OnceLock::new();

fn fft_plan() -> &'static FftPlan {
    FFT_PLAN.get_or_init(|| {
        let mut bit_rev = [0u16; FFT_SIZE];
        let shift = u16::BITS - FFT_LOG2;
        for i in 0..FFT_SIZE {
            bit_rev[i] = (i as u16).reverse_bits() >> shift;
        }
        let mut plan = FftPlan {
            bit_rev,
            fwd_re: Vec::with_capacity(FFT_SIZE - 1),
            fwd_im: Vec::with_capacity(FFT_SIZE - 1),
            inv_re: Vec::with_capacity(FFT_SIZE - 1),
            inv_im: Vec::with_capacity(FFT_SIZE - 1),
        };
        for stage in 0..FFT_LOG2 {
            let half = 1usize << stage;
            let len = (half << 1) as f64;
            for k in 0..half {
                let angle = 2.0 * std::f64::consts::PI * (k as f64) / len;
                let (sin, cos) = angle.sin_cos();
                plan.fwd_re.push(cos as f32);
                plan.fwd_im.push(-sin as f32);
                plan.inv_re.push(cos as f32);
                plan.inv_im.push(sin as f32);
            }
        }
        plan
    })
}

/// In-place radix-2 DIT FFT (unnormalized for both forward and inverse), the points as a row
/// of real parts and a row of imaginary parts. Each butterfly is computed with the operations
/// and in the order of the transform over complex points that this replaces (kept in the
/// tests, which compare the two), so every point has its bits; in rows the compiler computes
/// 4 or 8 butterflies of a stage with one instruction.
#[inline(always)]
fn fft_rows(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE], inverse: bool) {
    let plan = fft_plan();
    for i in 0..FFT_SIZE {
        let j = plan.bit_rev[i] as usize;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let (twiddles_re, twiddles_im) = if inverse {
        (&plan.inv_re, &plan.inv_im)
    } else {
        (&plan.fwd_re, &plan.fwd_im)
    };
    for stage in 0..FFT_LOG2 {
        let half = 1usize << stage;
        let step = half << 1;
        let w_re = &twiddles_re[(half - 1)..(half - 1 + half)];
        let w_im = &twiddles_im[(half - 1)..(half - 1 + half)];
        for (block_re, block_im) in re.chunks_exact_mut(step).zip(im.chunks_exact_mut(step)) {
            let (lower_re, upper_re) = block_re.split_at_mut(half);
            let (lower_im, upper_im) = block_im.split_at_mut(half);
            let lower = lower_re.iter_mut().zip(lower_im);
            let upper = upper_re.iter_mut().zip(upper_im);
            let twiddles = w_re.iter().zip(w_im);
            for (((u_re, u_im), (v_re, v_im)), (w_re, w_im)) in lower.zip(upper).zip(twiddles) {
                let t_re = *v_re * *w_re - *v_im * *w_im;
                let t_im = *v_re * *w_im + *v_im * *w_re;
                let (a_re, a_im) = (*u_re, *u_im);
                *u_re = a_re + t_re;
                *u_im = a_im + t_im;
                *v_re = a_re - t_re;
                *v_im = a_im - t_im;
            }
        }
    }
}

/// [`fft_rows`] compiled for AVX2 (8 butterflies an instruction). FMA is not enabled: a fused
/// multiply-add rounds once where the plain code rounds twice, and the points must keep
/// their bits.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn fft_rows_avx2(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE], inverse: bool) {
    fft_rows(re, im, inverse);
}

/// `acc += x * h` for each bin, the spectra as separate real and imaginary rows. Each bin is
/// computed with the operations and in the order of one complex multiply-add a bin (the code
/// before, kept in the tests), so the sums have its bits; in rows the compiler computes 4 or
/// 8 bins with one instruction.
#[inline(always)]
#[allow(clippy::needless_range_loop)]
fn mul_add_rows(
    acc_re: &mut [f32; HALF_BINS],
    acc_im: &mut [f32; HALF_BINS],
    x_re: &[f32; HALF_BINS],
    x_im: &[f32; HALF_BINS],
    h_re: &[f32; HALF_BINS],
    h_im: &[f32; HALF_BINS],
) {
    for b in 0..HALF_BINS {
        acc_re[b] += x_re[b] * h_re[b] - x_im[b] * h_im[b];
        acc_im[b] += x_re[b] * h_im[b] + x_im[b] * h_re[b];
    }
}

/// [`mul_add_rows`] compiled for AVX2 (8 bins an instruction), without FMA like
/// [`fft_rows_avx2`].
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn mul_add_rows_avx2(
    acc_re: &mut [f32; HALF_BINS],
    acc_im: &mut [f32; HALF_BINS],
    x_re: &[f32; HALF_BINS],
    x_im: &[f32; HALF_BINS],
    h_re: &[f32; HALF_BINS],
    h_im: &[f32; HALF_BINS],
) {
    mul_add_rows(acc_re, acc_im, x_re, x_im, h_re, h_im);
}

/// Whether the AVX2 forms can run here.
fn has_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// The `row`th row of `HALF_BINS` values in `rows`.
#[inline(always)]
fn row(rows: &[f32], row: usize) -> &[f32; HALF_BINS] {
    rows[row * HALF_BINS..(row + 1) * HALF_BINS]
        .try_into()
        .expect("a row of HALF_BINS values")
}

struct ConvolutionState {
    /// The impulse response's partitions: real and imaginary rows of `HALF_BINS`.
    ir_re: Vec<f32>,
    ir_im: Vec<f32>,
    num_partitions: usize,
    /// The spectra of the last `num_partitions` input blocks, in rows like the response's.
    ring_re: Vec<f32>,
    ring_im: Vec<f32>,
    ring_head: usize,
    /// The transform's points for the block in work.
    fft_re: Box<[f32; FFT_SIZE]>,
    fft_im: Box<[f32; FFT_SIZE]>,
    /// The processor has AVX2 ([`has_avx2`]).
    avx2: bool,
}

impl ConvolutionState {
    /// Parses a partitioned frequency-domain IR for mono 1024-sample convolution.
    fn from_desc(desc: &StreamDesc) -> Option<Self> {
        let (kind, frames, channels, ir_floats, ir) =
            (desc.kind, desc.frames, desc.channels, desc.ir_floats, desc.ir);
        if kind != CONVOLUTION || channels != 1 || frames != BLOCK_SIZE as u32 || ir.is_null() {
            return None;
        }
        let mut num_partitions = (ir_floats as usize) / FFT_SIZE;
        if num_partitions == 0 {
            return None;
        }
        // SAFETY: `ir` is non-null and the title provides at least `ir_floats` f32 values.
        let ir_slice = unsafe { std::slice::from_raw_parts(ir, num_partitions * FFT_SIZE) };
        if ir_slice[(num_partitions - 1) * FFT_SIZE].to_bits() == IR_SENTINEL {
            num_partitions -= 1;
        }
        if num_partitions == 0 {
            return None;
        }
        let mut ir_re = Vec::with_capacity(num_partitions * HALF_BINS);
        let mut ir_im = Vec::with_capacity(num_partitions * HALF_BINS);
        for p in 0..num_partitions {
            let part = &ir_slice[p * FFT_SIZE..(p + 1) * FFT_SIZE];
            for b in 0..HALF_BINS {
                ir_re.push(part[2 * b]);
                ir_im.push(part[2 * b + 1]);
            }
        }
        Some(Self {
            ir_re,
            ir_im,
            num_partitions,
            ring_re: vec![0.0; num_partitions * HALF_BINS],
            ring_im: vec![0.0; num_partitions * HALF_BINS],
            ring_head: 0,
            fft_re: Box::new([0.0; FFT_SIZE]),
            fft_im: Box::new([0.0; FFT_SIZE]),
            avx2: has_avx2(),
        })
    }

    fn fft(&mut self, inverse: bool) {
        #[cfg(target_arch = "x86_64")]
        if self.avx2 {
            // SAFETY: `avx2` is set only where the processor has AVX2 (`has_avx2`).
            unsafe { fft_rows_avx2(&mut self.fft_re, &mut self.fft_im, inverse) };
            return;
        }
        fft_rows(&mut self.fft_re, &mut self.fft_im, inverse);
    }

    fn process(&mut self, input: &[f32], output: &mut [f32], gains: [f32; 2]) {
        self.fft_re[..BLOCK_SIZE].copy_from_slice(&input[..BLOCK_SIZE]);
        self.fft_re[BLOCK_SIZE..].fill(0.0);
        self.fft_im.fill(0.0);

        self.fft(false);

        let head_offset = self.ring_head * HALF_BINS;
        self.ring_re[head_offset..head_offset + HALF_BINS]
            .copy_from_slice(&self.fft_re[..HALF_BINS]);
        self.ring_im[head_offset..head_offset + HALF_BINS]
            .copy_from_slice(&self.fft_im[..HALF_BINS]);

        // The sum of the partitions' products, in the lower half of the transform's points.
        let (acc_re, _) = self
            .fft_re
            .split_first_chunk_mut::<HALF_BINS>()
            .expect("the lower half");
        let (acc_im, _) = self
            .fft_im
            .split_first_chunk_mut::<HALF_BINS>()
            .expect("the lower half");
        acc_re.fill(0.0);
        acc_im.fill(0.0);
        for k in 0..self.num_partitions {
            let slot = (self.ring_head + self.num_partitions - k) % self.num_partitions;
            let (x_re, x_im) = (row(&self.ring_re, slot), row(&self.ring_im, slot));
            let (h_re, h_im) = (row(&self.ir_re, k), row(&self.ir_im, k));
            #[cfg(target_arch = "x86_64")]
            if self.avx2 {
                // SAFETY: `avx2` is set only where the processor has AVX2 (`has_avx2`).
                unsafe { mul_add_rows_avx2(acc_re, acc_im, x_re, x_im, h_re, h_im) };
                continue;
            }
            mul_add_rows(acc_re, acc_im, x_re, x_im, h_re, h_im);
        }

        self.ring_head = (self.ring_head + 1) % self.num_partitions;

        // The upper half is the lower half's conjugate, mirrored: the output is real.
        self.fft_re[HALF_BINS] = 0.0;
        self.fft_im[HALF_BINS] = 0.0;
        for b in 1..HALF_BINS {
            self.fft_re[FFT_SIZE - b] = self.fft_re[b];
            self.fft_im[FFT_SIZE - b] = -self.fft_im[b];
        }

        self.fft(true);

        let gain_start = gains[0];
        let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
        for i in 0..BLOCK_SIZE {
            let gain = gain_start + gain_step * (i as f32);
            output[i] = self.fft_re[BLOCK_SIZE + i] * IFFT_SCALE * gain;
        }
    }
}

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<Status>,
    convolution: Option<ConvolutionState>,
    /// When the block before was submitted ([`health::now_us`]); 0: none yet.
    submitted_at: u64,
}

/// The sample rate the title's mixer runs at: a block of `frames` lasts `frames / 48000` s.
const SAMPLE_RATE: u64 = 48_000;

/// Whether a submit `gap_us` after the stream's one before is late: over a block and a half.
/// A gap of 8 blocks or more is a stream that had nothing to play (or a paused title), not a
/// late mixer.
fn late_submit(frames: u32, gap_us: u64) -> bool {
    let block_us = u64::from(frames) * 1_000_000 / SAMPLE_RATE;
    gap_us > block_us * 3 / 2 && gap_us < block_us * 8
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected
    // once, after its streams.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
        health::DSP_STREAMS.store(u64::from(*active), Ordering::Relaxed);
    }
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        }),
        convolution: ConvolutionState::from_desc(desc),
        submitted_at: 0,
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(&*new.status);
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
    *active -= 1;
    health::DSP_STREAMS.store(u64::from(*active), Ordering::Relaxed);
    S_OK
}

/// Processes one block and publishes completion: mono 1024-sample convolution
/// runs on the CPU; unsupported modes write silence.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    super::audio::mark_audio_thread(super::audio::AudioWork::Reverb);
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (stream, command) = unsafe { (&mut *stream, &*command) };
    let now = health::now_us();
    let gap = now.saturating_sub(stream.submitted_at);
    if stream.submitted_at != 0 && late_submit(stream.frames, gap) {
        health::DSP_LATE.add(1);
        health::DSP_GAP_MAX_US.note(gap);
    }
    stream.submitted_at = now;
    if !command.output.is_null() {
        if let Some(conv) = stream.convolution.as_mut()
            && !command.input.is_null()
            && convolve_on()
        {
            // SAFETY: mono 1024-sample convolution stream; title provides one
            // `BLOCK_SIZE` input block and one `BLOCK_SIZE` output block.
            let (input, output) = unsafe {
                (
                    std::slice::from_raw_parts(command.input, BLOCK_SIZE),
                    std::slice::from_raw_parts_mut(command.output, BLOCK_SIZE),
                )
            };
            let gain = dsp_gain();
            {
                // A reverb's tail decays into denormal floats, which cost many times a
                // normal one: flushed to zero for this block, and the thread's own
                // setting is back before the title's code runs again.
                let _flushed = super::audio::flush_denormals_here();
                conv.process(input, output, command.gains.map(|g| g * gain));
            }
            let took = health::now_us().saturating_sub(now);
            health::DSP_BLOCKS.add(1);
            health::DSP_BUSY_US.add(took);
            health::DSP_MAX_US.note(took);
            health::DSP_SLOW.add(u64::from(took >= 10_000));
            health::DSP_PARTITIONS_MAX.note(conv.num_partitions as u64);
        } else {
            let samples = (stream.frames * stream.channels) as usize;
            // SAFETY: the title's output buffer holds one block of the stream.
            unsafe { std::ptr::write_bytes(command.output, 0, samples) };
        }
    }
    let status = &mut *stream.status;
    let next = status.submitted.wrapping_add(1);
    // SAFETY: the status block is read by title code on other threads; the
    // release fence ensures output samples are visible before `completed`.
    unsafe {
        std::ptr::write_volatile(&mut status.submitted, next);
        std::ptr::write_volatile(&mut status.result, S_OK);
        fence(Ordering::Release);
        std::ptr::write_volatile(&mut status.completed, next);
    }
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    health::tick_on_title_thread();
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_desc(kind: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
        StreamDesc {
            kind,
            options: 0,
            frames,
            channels,
            ir_floats: ir.len() as u32,
            ir: if ir.is_empty() {
                std::ptr::null()
            } else {
                ir.as_ptr()
            },
        }
    }

    #[test]
    fn convolution_bin_scale_and_gain_ramp() {
        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("mono 1024 convolution");

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&input, &mut output, [0.25, 0.75]);

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
            let expected =
                2.0 * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                    * IFFT_SCALE
                    * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: got {sample}, expected {expected}"
            );
        }
    }

    /// A complex point, as the transform and the convolution held them before they were
    /// kept in rows.
    #[derive(Clone, Copy, Default)]
    struct Complex {
        re: f32,
        im: f32,
    }

    impl Complex {
        const ZERO: Self = Self { re: 0.0, im: 0.0 };

        fn conj(self) -> Self {
            Self {
                re: self.re,
                im: -self.im,
            }
        }

        fn mul(self, rhs: Self) -> Self {
            Self {
                re: self.re * rhs.re - self.im * rhs.im,
                im: self.re * rhs.im + self.im * rhs.re,
            }
        }

        fn mul_add_to(&self, rhs: Self, acc: &mut Self) {
            acc.re += self.re * rhs.re - self.im * rhs.im;
            acc.im += self.re * rhs.im + self.im * rhs.re;
        }
    }

    /// The transform as it was before its points were kept in rows: what `fft_rows` must
    /// give, bit for bit.
    fn fft_complex(buf: &mut [Complex; FFT_SIZE], inverse: bool) {
        let plan = fft_plan();
        for i in 0..FFT_SIZE {
            let j = plan.bit_rev[i] as usize;
            if i < j {
                buf.swap(i, j);
            }
        }
        let (twiddles_re, twiddles_im) = if inverse {
            (&plan.inv_re, &plan.inv_im)
        } else {
            (&plan.fwd_re, &plan.fwd_im)
        };
        for stage in 0..FFT_LOG2 {
            let half = 1usize << stage;
            let step = half << 1;
            for block_start in (0..FFT_SIZE).step_by(step) {
                for k in 0..half {
                    let i0 = block_start + k;
                    let i1 = i0 + half;
                    let twiddle = Complex {
                        re: twiddles_re[half - 1 + k],
                        im: twiddles_im[half - 1 + k],
                    };
                    let t = buf[i1].mul(twiddle);
                    let u = buf[i0];
                    buf[i0] = Complex {
                        re: u.re + t.re,
                        im: u.im + t.im,
                    };
                    buf[i1] = Complex {
                        re: u.re - t.re,
                        im: u.im - t.im,
                    };
                }
            }
        }
    }

    /// The convolution as it was before the spectra were kept in rows: one `Complex` a bin
    /// and [`Complex::mul_add_to`] a bin and partition. What `process` must give, bit for bit.
    struct Reference {
        ir: Vec<Complex>,
        partitions: usize,
        ring: Vec<Complex>,
        head: usize,
        buf: Box<[Complex; FFT_SIZE]>,
    }

    impl Reference {
        fn new(ir: &[f32]) -> Self {
            // A partition is `HALF_BINS` bins, each a real and an imaginary float.
            let partitions = ir.len() / FFT_SIZE;
            let bins = ir[..partitions * FFT_SIZE].as_chunks::<2>().0;
            Reference {
                ir: bins.iter().map(|&[re, im]| Complex { re, im }).collect(),
                partitions,
                ring: vec![Complex::ZERO; partitions * HALF_BINS],
                head: 0,
                buf: Box::new([Complex::ZERO; FFT_SIZE]),
            }
        }

        fn process(&mut self, input: &[f32], output: &mut [f32], gains: [f32; 2]) {
            for i in 0..BLOCK_SIZE {
                self.buf[i] = Complex {
                    re: input[i],
                    im: 0.0,
                };
            }
            self.buf[BLOCK_SIZE..FFT_SIZE].fill(Complex::ZERO);
            fft_complex(&mut self.buf, false);
            let head = self.head * HALF_BINS;
            self.ring[head..head + HALF_BINS].copy_from_slice(&self.buf[..HALF_BINS]);
            self.buf[..HALF_BINS].fill(Complex::ZERO);
            for k in 0..self.partitions {
                let slot = (self.head + self.partitions - k) % self.partitions;
                let x_part = &self.ring[slot * HALF_BINS..(slot + 1) * HALF_BINS];
                let ir_part = &self.ir[k * HALF_BINS..(k + 1) * HALF_BINS];
                for b in 0..HALF_BINS {
                    x_part[b].mul_add_to(ir_part[b], &mut self.buf[b]);
                }
            }
            self.head = (self.head + 1) % self.partitions;
            self.buf[HALF_BINS] = Complex::ZERO;
            for b in 1..HALF_BINS {
                self.buf[FFT_SIZE - b] = self.buf[b].conj();
            }
            fft_complex(&mut self.buf, true);
            let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
            for i in 0..BLOCK_SIZE {
                let gain = gains[0] + gain_step * (i as f32);
                output[i] = self.buf[BLOCK_SIZE + i].re * IFFT_SCALE * gain;
            }
        }
    }

    /// The transform in rows gives the bits of the transform over complex points, forward
    /// and inverse, with the plain loop and with the AVX2 one, also for denormal, infinite
    /// and not-a-number points.
    #[test]
    fn the_transform_in_rows_has_the_bits_of_the_complex_one() {
        let special = [
            0.0,
            -0.0,
            f32::from_bits(1),
            1e-39,
            f32::INFINITY,
            f32::NAN,
            f32::MAX,
        ];
        let mut seed = 11;
        for round in 0..6 {
            let mut points = Box::new([Complex::ZERO; FFT_SIZE]);
            for (i, point) in points.iter_mut().enumerate() {
                let scale = [1.0, 1e-3, 1e-37][round % 3];
                *point = Complex {
                    re: noise(&mut seed) * scale,
                    im: noise(&mut seed) * scale,
                };
                if round >= 3 && i % 97 == 0 {
                    point.re = special[(i / 97) % special.len()];
                }
            }
            for inverse in [false, true] {
                let mut want = points.clone();
                fft_complex(&mut want, inverse);
                let want: Vec<(u32, u32)> = want
                    .iter()
                    .map(|p| (p.re.to_bits(), p.im.to_bits()))
                    .collect();
                for avx2 in [false, true] {
                    if avx2 && !has_avx2() {
                        continue;
                    }
                    let mut re = Box::new([0.0f32; FFT_SIZE]);
                    let mut im = Box::new([0.0f32; FFT_SIZE]);
                    for (i, point) in points.iter().enumerate() {
                        (re[i], im[i]) = (point.re, point.im);
                    }
                    if avx2 {
                        // SAFETY: the processor has AVX2 (checked above).
                        #[cfg(target_arch = "x86_64")]
                        unsafe {
                            fft_rows_avx2(&mut re, &mut im, inverse)
                        };
                    } else {
                        fft_rows(&mut re, &mut im, inverse);
                    }
                    let got: Vec<(u32, u32)> = re
                        .iter()
                        .zip(im.iter())
                        .map(|(r, i)| (r.to_bits(), i.to_bits()))
                        .collect();
                    // A not-a-number's payload can differ by the order of an add's operands,
                    // which a compiler may choose: every other value must have its bits.
                    let same = got.iter().zip(&want).all(|(g, w)| {
                        let same = |a: u32, b: u32| {
                            a == b || (f32::from_bits(a).is_nan() && f32::from_bits(b).is_nan())
                        };
                        same(g.0, w.0) && same(g.1, w.1)
                    });
                    assert!(same, "round {round}, inverse {inverse}, AVX2 {avx2}");
                }
            }
        }
    }

    /// A stream of numbers that is the same at each run.
    fn noise(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*seed >> 8) as f32 / (1 << 23) as f32 - 1.0
    }

    /// A response of `partitions` partitions that decays, as a reverb's does.
    fn response(partitions: usize, seed: &mut u32) -> Vec<f32> {
        (0..partitions * FFT_SIZE)
            .map(|i| noise(seed) * 0.5f32.powi((i / FFT_SIZE) as i32 / 4))
            .collect()
    }

    /// Runs `blocks` blocks through `process` and through the reference; both outputs' bits.
    fn both(conv: &mut ConvolutionState, ir: &[f32], blocks: usize) -> (Vec<u32>, Vec<u32>) {
        let mut reference = Reference::new(ir);
        let mut seed = 7;
        let (mut got, mut want) = (Vec::new(), Vec::new());
        let (mut out, mut out_reference) = (vec![0.0f32; BLOCK_SIZE], vec![0.0f32; BLOCK_SIZE]);
        for block in 0..blocks {
            // Loud blocks, a quiet one, silence, and values near and below the smallest
            // normal float, as a tail that dies away gives.
            let scale = match block % 6 {
                0..=2 => 1.0,
                3 => 1e-3,
                4 => 0.0,
                _ => 1e-37,
            };
            let input: Vec<f32> = (0..BLOCK_SIZE).map(|_| noise(&mut seed) * scale).collect();
            let gains = [0.25 + block as f32 * 0.01, 0.75];
            conv.process(&input, &mut out, gains);
            reference.process(&input, &mut out_reference, gains);
            got.extend(out.iter().map(|v| v.to_bits()));
            want.extend(out_reference.iter().map(|v| v.to_bits()));
        }
        (got, want)
    }

    /// The rows give the bits of the complex sums they replace, with the plain loop and with
    /// the AVX2 one, for responses of one partition and of many.
    #[test]
    fn rows_convolve_bit_for_bit_as_the_complex_sums() {
        for partitions in [1, 2, 7, 24] {
            let mut seed = 99 + partitions as u32;
            let ir = response(partitions, &mut seed);
            let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            for avx2 in [false, true] {
                if avx2 && !has_avx2() {
                    continue;
                }
                let mut conv = ConvolutionState::from_desc(&desc).expect("a mono convolution");
                assert_eq!(conv.num_partitions, partitions);
                conv.avx2 = avx2;
                let (got, want) = both(&mut conv, &ir, 3 * partitions + 8);
                assert!(
                    got.iter().any(|&bits| bits != 0),
                    "the test convolves something"
                );
                assert!(
                    got == want,
                    "partitions {partitions}, AVX2 {avx2}: not the same bits"
                );
            }
        }
    }

    /// As on the title's thread, where a block is computed with denormals flushed
    /// (`super::super::audio::flush_denormals_here`): the rows and the complex sums still
    /// agree bit for bit.
    #[test]
    fn rows_convolve_as_the_complex_sums_with_denormals_flushed() {
        std::thread::spawn(|| {
            let _flushed = super::super::audio::flush_denormals_here();
            let mut seed = 5;
            let ir = response(6, &mut seed);
            let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut conv = ConvolutionState::from_desc(&desc).expect("a mono convolution");
            let (got, want) = both(&mut conv, &ir, 30);
            assert!(got == want, "not the same bits with denormals flushed");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_submit_is_late_past_a_block_and_a_half_and_not_after_a_pause() {
        // A block of 1024 frames lasts 21.3 ms.
        assert!(!late_submit(1024, 21_333));
        assert!(!late_submit(1024, 31_000));
        assert!(late_submit(1024, 33_000));
        assert!(late_submit(1024, 100_000));
        // 8 blocks or more: the stream had nothing to play.
        assert!(!late_submit(1024, 171_000));
        assert!(!late_submit(1024, 5_000_000));
        // A block of 512 frames lasts 10.7 ms.
        assert!(late_submit(512, 17_000));
        assert!(!late_submit(512, 15_000));
    }

    /// How long one block takes here, with the rows and with the complex sums they replace,
    /// for the report (run with `--ignored --nocapture` in an optimised profile).
    #[test]
    #[ignore = "a measurement, not a check"]
    fn time_one_block() {
        for partitions in [8, 32, 94] {
            let mut seed = 3;
            let ir = response(partitions, &mut seed);
            let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let input: Vec<f32> = (0..BLOCK_SIZE).map(|_| noise(&mut seed)).collect();
            let mut output = vec![0.0f32; BLOCK_SIZE];
            let rounds = 2_000;
            let mut time = |run: &mut dyn FnMut(&[f32], &mut [f32])| {
                let started = std::time::Instant::now();
                for _ in 0..rounds {
                    run(std::hint::black_box(&input), &mut output);
                }
                started.elapsed().as_secs_f64() * 1e6 / f64::from(rounds)
            };
            let mut reference = Reference::new(&ir);
            let complex = time(&mut |i, o| reference.process(i, o, [1.0, 1.0]));
            let _ = Complex::ZERO.conj();
            let mut conv = ConvolutionState::from_desc(&desc).unwrap();
            conv.avx2 = false;
            let plain = time(&mut |i, o| conv.process(i, o, [1.0, 1.0]));
            conv.avx2 = has_avx2();
            let wide = time(&mut |i, o| conv.process(i, o, [1.0, 1.0]));
            println!(
                "one reverb block, {partitions} partitions: complex sums {complex:.1} us, \
                 rows {plain:.1} us, rows with AVX2 ({}) {wide:.1} us",
                has_avx2()
            );
        }
    }

    #[test]
    fn ir_sentinel_skips_final_partition() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[FFT_SIZE] = f32::from_bits(IR_SENTINEL);
        ir[FFT_SIZE + 2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("1 valid partition remains");
        assert_eq!(conv.num_partitions, 1);

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![1.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        let mut only_sentinel = vec![0.0f32; FFT_SIZE];
        only_sentinel[0] = f32::from_bits(IR_SENTINEL);
        let empty_desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &only_sentinel);
        assert!(ConvolutionState::from_desc(&empty_desc).is_none());
    }

    #[test]
    fn spectrum_ring_delays_by_partition() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[FFT_SIZE + 2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("2-partition convolution");

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let expected =
                2.0 * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos() * IFFT_SCALE;
            assert!(
                (sample - expected).abs() < 1e-5,
                "delayed sample {i}: got {sample}, expected {expected}"
            );
        }

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));
    }

    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        assert!(!dsp.is_null());

        for (kind, channels) in [(CONVOLUTION, 2), (2, 1)] {
            let desc = make_desc(kind, BLOCK_SIZE as u32, channels, &[]);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                XDspActivate(dsp, &desc, &mut status_ptr, &mut stream),
                S_OK
            );
            assert!(!status_ptr.is_null());
            assert!(!stream.is_null());

            let samples = BLOCK_SIZE * channels as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples];
            let cmd = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            assert!(output.iter().all(|&s| s == 0.0));

            // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
            let status = unsafe { &*status_ptr };
            assert_eq!(status.submitted, 1);
            assert_eq!(status.completed, 1);
            assert_eq!(status.result, S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }
}
