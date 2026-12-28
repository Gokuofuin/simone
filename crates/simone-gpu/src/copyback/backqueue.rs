//! The copies of textures back to the CPU on a copy queue of their own
//! (`SIMONE_READBACK_QUEUE`, off by default).
//!
//! A copy into a texture's readback buffer (`super::buffers`) crosses the
//! PCIe bus. In the list behind a submission it holds the graphics queue for
//! its bytes at the speed of the bus (0.38 ms a frame at the measured night
//! street). With this the list behind copies each texture into a buffer in
//! the card's memory in place of that, which costs next to nothing, and a
//! copy queue that waits for the submission's fence takes the bytes from
//! there to the readback buffer while the graphics queue does the next work.
//!
//! What must hold, and where it is kept:
//! - **The title sees no submission finished before its bytes are there.**
//!   The flight carries the value of this queue's fence behind its copies
//!   (`crate::host` `Flight::copies_back`), and the relay lands no flight
//!   before that value is reached ([`held`]). Values, fences, `FINISHED` and
//!   with it every retired object come after the landing, as before.
//! - **An older copy never lands over a newer one.** A texture whose last
//!   copy on this queue has not run stays on this queue, also when the mode
//!   is off by then ([`goes`]). This queue runs in order, and the submissions
//!   send to it in order (under the submission lock).
//! - **The next submission may write the texture at once**: the bytes were
//!   taken in the submission's own list.
//! - **This is not the copy queue of the uploads** (`Host::copy_send`): the
//!   host queues wait for that one, and this one waits for them.
//!
//! Only submissions that are not waited for use it. The readback objects
//! (`super::readbacks`) stay in the list behind: many small ranges.
//!
//! `turns` uses the queue in every second window of `SIMONE_GPU_PASSES` and
//! says so in the log: old and new in one run.

use std::sync::atomic::{AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::buffers::Kept;
use crate::host::{Host, fail};
use crate::resource::HostTexture;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    On,
    Turns,
}

fn mode_of(value: Option<&str>) -> Mode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Mode::On,
        Some("turns") => Mode::Turns,
        _ => Mode::Off,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_of(std::env::var("SIMONE_READBACK_QUEUE").ok().as_deref());
        if mode != Mode::Off {
            tracing::info!(
                ?mode,
                "textures the CPU reads: copied back on a copy queue of their own (SIMONE_READBACK_QUEUE)"
            );
        }
        mode
    })
}

/// Windows of the pass report so far.
static WINDOWS: AtomicU64 = AtomicU64::new(0);

fn uses(mode: Mode, window: u64) -> bool {
    match mode {
        Mode::Off => false,
        Mode::On => true,
        Mode::Turns => window % 2 == 1,
    }
}

// ----- Which copies go -----

/// The least bytes of a submission's textures the queue is used for: a
/// signal and a wait cost more than a few small copies.
const LEAST: u64 = 64 * 1024;

/// Whether a texture's copy goes on the queue. `whole`: its rows fill their
/// pitch (the copy of the buffer writes every byte, a texture's copy leaves
/// what is between two rows). `pending`: its last copy on the queue has not
/// run. `now`: the queue is used now. `bytes`: of the submission's textures
/// with `whole`.
fn goes(whole: bool, pending: bool, now: bool, bytes: u64) -> bool {
    whole && (pending || (now && bytes >= LEAST))
}

/// Where each copy of `sizes` begins in the buffer on the card, and the
/// bytes in all: a texture's copy begins on 512 bytes.
fn places(sizes: impl Iterator<Item = u64>) -> (Vec<u64>, u64) {
    let mut end = 0u64;
    let at = sizes
        .map(|size| {
            let at = end;
            end = (at + size).next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT));
            at
        })
        .collect();
    (at, end)
}

/// Of flights the card has run, in order, each with the value of this
/// queue's fence behind its copies (0: none): the first whose copies have
/// not run when the fence is at `completed`. It and all behind it wait.
pub(crate) fn held(mut flights: impl Iterator<Item = u64>, completed: u64) -> Option<usize> {
    flights.position(|value| value > completed)
}

// ----- The buffers on the card -----

/// A buffer the lists behind copy into: free once the queue's fence has
/// reached `until` ([`TAKEN`]: a submission is being made with it).
struct Stage<B> {
    buffer: B,
    size: u64,
    until: u64,
}

const TAKEN: u64 = u64::MAX;

/// The smallest free one of `stages` that holds `size` bytes.
fn free<B>(stages: &[Stage<B>], size: u64, completed: u64) -> Option<usize> {
    stages
        .iter()
        .enumerate()
        .filter(|(_, s)| s.until != TAKEN && s.until <= completed && s.size >= size)
        .min_by_key(|(_, s)| s.size)
        .map(|(i, _)| i)
}

/// The size a new one is made with.
fn stage_size(size: u64) -> u64 {
    size.max(1 << 20).next_power_of_two()
}

static STAGES: Mutex<Vec<Stage<ID3D12Resource>>> = Mutex::new(Vec::new());

fn stages() -> std::sync::MutexGuard<'static, Vec<Stage<ID3D12Resource>>> {
    STAGES.lock().unwrap_or_else(|e| e.into_inner())
}

// ----- The queue -----

struct Queue {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
}

static QUEUE: OnceLock<Option<Queue>> = OnceLock::new();
/// The last value signalled on the queue's fence (under the submission
/// lock).
static SENT: AtomicU64 = AtomicU64::new(0);

fn queue(host: &Host) -> Option<&'static Queue> {
    QUEUE
        .get_or_init(|| {
            // SAFETY: plain creation on the host's device.
            let made = unsafe {
                (|| -> windows::core::Result<Queue> {
                    Ok(Queue {
                        queue: host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_COPY,
                            ..Default::default()
                        })?,
                        fence: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                    })
                })()
            };
            made.inspect_err(|e| {
                tracing::warn!(error = %e, "copies back: no copy queue of their own, they stay on the graphics queue");
            })
            .ok()
        })
        .as_ref()
}

/// The value the queue's fence has reached.
pub(crate) fn completed() -> u64 {
    match QUEUE.get() {
        // SAFETY: a plain query.
        Some(Some(q)) => unsafe { q.fence.GetCompletedValue() },
        _ => 0,
    }
}

/// `event` is set once the queue's fence has reached `value`; without an
/// event the call comes back then.
pub(crate) fn when(value: u64, event: HANDLE) -> windows::core::Result<()> {
    match QUEUE.get() {
        // SAFETY: our fence and the caller's event, or none.
        Some(Some(q)) => unsafe { q.fence.SetEventOnCompletion(value, event) },
        _ => Err(windows::core::Error::empty()),
    }
}

/// The copies of one submission that go on the queue.
pub(crate) struct Plan {
    /// The place in [`STAGES`], and its buffer.
    stage: usize,
    buffer: ID3D12Resource,
    copies: Vec<(Arc<Kept>, u64)>,
}

impl Plan {
    /// Where `k`'s texture is copied to in the list behind, if on the queue.
    pub(super) fn place(&self, k: &Arc<Kept>) -> Option<(&ID3D12Resource, u64)> {
        self.copies
            .iter()
            .find(|(c, _)| Arc::ptr_eq(c, k))
            .map(|(_, at)| (&self.buffer, *at))
    }

    /// The list behind was not recorded.
    pub(super) fn drop_unsent(self) {
        stages()[self.stage].until = 0;
    }
}

/// Of `kept`, the textures a submission's list behind copies back: those
/// that go on the queue, with a buffer on the card for them.
pub(super) fn plan(host: &Host, kept: &[(Arc<Kept>, Arc<HostTexture>)]) -> Option<Plan> {
    let mode = mode();
    if mode == Mode::Off || kept.is_empty() {
        return None;
    }
    let done = completed();
    let now = uses(mode, WINDOWS.load(Relaxed));
    let bytes = kept
        .iter()
        .filter(|(k, _)| k.whole())
        .map(|(k, _)| k.size())
        .sum();
    let going: Vec<&Arc<Kept>> = kept
        .iter()
        .map(|(k, _)| k)
        .filter(|k| goes(k.whole(), k.queued.load(Relaxed) > done, now, bytes))
        .collect();
    let direct = kept
        .iter()
        .filter(|(k, _)| !going.iter().any(|g| Arc::ptr_eq(g, k)));
    let made = (!going.is_empty())
        .then(|| stage(host, &going, done))
        .flatten();
    if made.is_none() {
        // Back on the graphics queue: behind what is still on this one.
        for k in &going {
            let value = k.queued.load(Relaxed);
            if value > completed() && when(value, HANDLE::default()).is_err() {
                fail(format_args!(
                    "a copy back could not be waited for on its queue"
                ));
            }
        }
        add(N::Direct, kept.len() as u64);
        add(N::DirectBytes, kept.iter().map(|(k, _)| k.size()).sum());
        return None;
    }
    for (k, _) in direct {
        add(N::Direct, 1);
        add(N::DirectBytes, k.size());
    }
    made
}

fn stage(host: &Host, going: &[&Arc<Kept>], done: u64) -> Option<Plan> {
    queue(host)?;
    let (at, size) = places(going.iter().map(|k| k.size()));
    let mut stages = stages();
    let i = match free(&stages, size, done) {
        Some(i) => i,
        None => {
            let size = stage_size(size);
            let buffer = host.uav_buffer(crate::hostmem::Pool::ReadBack, size)?;
            stages.push(Stage {
                buffer,
                size,
                until: 0,
            });
            stages.len() - 1
        }
    };
    stages[i].until = TAKEN;
    let buffer = stages[i].buffer.clone();
    let copies = going.iter().map(|&k| k.clone()).zip(at).collect();
    Some(Plan {
        stage: i,
        buffer,
        copies,
    })
}

/// The copies of `plan` go on the queue, behind value `after` of host fence
/// `fence`, which is signalled behind submission `number`: the value of the
/// queue's fence behind them. Under the submission lock.
pub(crate) fn send(host: &Host, number: u64, fence: &ID3D12Fence, after: u64, plan: Plan) -> u64 {
    let value = SENT.load(Acquire) + 1;
    let Some(q) = queue(host) else {
        fail(format_args!("the queue of the copies back is gone"));
    };
    let Some(small) = host.copy_list() else {
        fail(format_args!("no list for the copies back"));
    };
    let mut bytes = 0;
    // SAFETY: an open copy list of the host's; the buffers live until
    // submission `number` has landed, which is after these copies ran (a
    // released readback buffer is retired past it, a stage is kept).
    let sent = unsafe {
        crate::submitzones::host(|| -> windows::core::Result<()> {
            let list = &small.1;
            for (k, at) in &plan.copies {
                list.CopyBufferRegion(k.buffer(), 0, &plan.buffer, *at, k.size());
                bytes += k.size();
            }
            list.Close()?;
            q.queue.Wait(fence, after)?;
            q.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            q.queue.Signal(&q.fence, value)
        })
    };
    if let Err(e) = sent {
        fail(format_args!(
            "copies back could not be sent on their queue ({e})"
        ));
    }
    crate::host::keep_copy(number, small);
    SENT.store(value, Release);
    for (k, _) in &plan.copies {
        k.queued.store(value, Relaxed);
    }
    stages()[plan.stage].until = value;
    add(N::Batches, 1);
    add(N::Queued, plan.copies.len() as u64);
    add(N::QueuedBytes, bytes);
    value
}

// ----- Counts -----

#[derive(Clone, Copy)]
#[repr(usize)]
enum N {
    /// Submissions with copies on the queue, their copies and bytes.
    Batches,
    Queued,
    QueuedBytes,
    /// Textures copied in the list behind, and their bytes.
    Direct,
    DirectBytes,
    /// Times the relay had a flight the card had run and whose copies had
    /// not, and how long it waited for them.
    Waits,
    WaitUs,
}
const COUNTS: usize = N::WaitUs as usize + 1;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

fn add(n: N, by: u64) {
    COUNT[n as usize].fetch_add(by, Relaxed);
}

/// The relay waited `us` for the copies of a flight the card had run.
pub(crate) fn waited(us: u64) {
    add(N::Waits, 1);
    add(N::WaitUs, us);
}

/// Behind each report of `SIMONE_GPU_PASSES`: what was counted in its
/// window, and in turns the other side begins.
pub(crate) fn window() {
    let mode = mode();
    if mode == Mode::Off {
        return;
    }
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(FRAME.swap(frame, Relaxed)).max(1);
    let n: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let each = |k: N| n[k as usize] as f64 / frames as f64;
    let (made, bytes) = {
        let stages = stages();
        (stages.len(), stages.iter().map(|s| s.size).sum::<u64>())
    };
    tracing::info!(
        "readback queue: this window {} ({frames} frames), a frame: {:.2} textures ({:.3} MB) on the copy queue in \
         {:.2} submissions, {:.2} textures ({:.3} MB) on the graphics queue; the relay waited {:.2} times, {:.3} ms, \
         for copies behind work that had run; {made} buffers on the card ({:.1} MB)",
        if uses(mode, WINDOWS.load(Relaxed)) {
            "USES the queue"
        } else {
            "copies in the list"
        },
        each(N::Queued),
        each(N::QueuedBytes) / 1e6,
        each(N::Batches),
        each(N::Direct),
        each(N::DirectBytes) / 1e6,
        each(N::Waits),
        each(N::WaitUs) / 1e3,
        bytes as f64 / 1e6,
    );
    WINDOWS.fetch_add(1, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_is_off_unless_asked_for() {
        for value in [None, Some(""), Some("0"), Some("off"), Some("2")] {
            assert_eq!(mode_of(value), Mode::Off, "{value:?}");
        }
        assert_eq!(mode_of(Some("1")), Mode::On);
        assert_eq!(mode_of(Some(" On ")), Mode::On);
        assert_eq!(mode_of(Some("TURNS")), Mode::Turns);
    }

    #[test]
    fn turns_begin_with_the_old_way() {
        let windows = |mode| (0..4).map(|w| uses(mode, w)).collect::<Vec<_>>();
        assert_eq!(windows(Mode::Turns), [false, true, false, true]);
        assert_eq!(windows(Mode::On), [true; 4]);
        assert_eq!(windows(Mode::Off), [false; 4]);
    }

    #[test]
    fn small_submissions_and_padded_rows_stay_in_the_list() {
        assert!(goes(true, false, true, LEAST));
        assert!(!goes(true, false, true, LEAST - 1));
        assert!(!goes(true, false, false, LEAST));
        assert!(!goes(false, false, true, 1 << 20));
    }

    /// Turned off with a copy still on the queue: a copy on the graphics
    /// queue could run before it, and the older bytes would stay.
    #[test]
    fn a_texture_stays_on_the_queue_while_its_last_copy_is_there() {
        assert!(goes(true, true, false, 256));
        assert!(goes(true, true, true, 256));
    }

    #[test]
    fn copies_begin_on_512_bytes_and_do_not_meet() {
        let sizes = [262_144, 256, 700, 512];
        let (at, end) = places(sizes.into_iter());
        assert_eq!(at, [0, 262_144, 262_656, 263_680]);
        assert_eq!(end, 264_192);
        assert_eq!(places(std::iter::empty()), (vec![], 0));
    }

    #[test]
    fn a_flight_waits_for_its_copies_and_holds_those_behind_it() {
        // (0: a flight with no copies on the queue, or a write behind one.)
        assert_eq!(held([0, 3, 0, 4].into_iter(), 2), Some(1));
        assert_eq!(held([0, 3, 0, 4].into_iter(), 3), Some(3));
        assert_eq!(held([0, 3, 0, 4].into_iter(), 4), None);
        assert_eq!(held([5, 0].into_iter(), 4), Some(0));
        assert_eq!(held(std::iter::empty(), 0), None);
    }

    #[test]
    fn a_buffer_on_the_card_is_used_again_only_behind_its_copies() {
        let stage = |size, until| Stage {
            buffer: (),
            size,
            until,
        };
        let stages = [stage(4 << 20, 1), stage(1 << 20, 2), stage(1 << 20, TAKEN)];
        // The smaller is not free yet, then it is.
        assert_eq!(free(&stages, 1000, 1), Some(0));
        assert_eq!(free(&stages, 1000, 2), Some(1));
        assert_eq!(free(&stages, 2 << 20, 2), Some(0));
        assert_eq!(free(&stages, 8 << 20, 2), None);
        assert_eq!(free(&stages, 1000, 0), None);
        // A removed device's fence reads as the highest value: a buffer that
        // is taken stays taken.
        assert_eq!(free(&stages[2..], 1000, u64::MAX), None);
        assert_eq!(stage_size(1000), 1 << 20);
        assert_eq!(stage_size((1 << 20) + 1), 2 << 20);
    }

    const SIDE: u32 = 256;
    const TEXTURES: u32 = 14;

    /// A texture of the title's kind: 256 x 256 of one float.
    fn texture(host: &Host) -> Arc<HostTexture> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(SIDE),
            Height: SIDE,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_FLOAT,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture.
        unsafe {
            host.device
                .cast::<ID3D12Device10>()
                .unwrap()
                .CreateCommittedResource3(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
                    None,
                    None::<&ID3D12ProtectedResourceSession>,
                    None,
                    &mut texture,
                )
                .unwrap();
        }
        Arc::new(HostTexture::for_test(texture.unwrap()))
    }

    /// Fourteen textures of 256 KiB (about the bytes of a frame of the
    /// title) copied back both ways. First with other bytes each time:
    /// every byte must be there once the queue's fence says so. Then with
    /// the card kept busy (at rest its clocks and its bus are slow): the
    /// time of the list on the graphics queue is printed.
    #[test]
    #[ignore = "requires a hardware D3D12 adapter with enhanced barriers"]
    fn bytes_and_card_time_of_both_ways_on_hardware() {
        use super::super::buffers;
        use super::super::readbacks::tests::{
            HARDWARE, adapter_and_queue, gpu_finished, hardware_host, upload,
        };
        let _one = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
        let host = hardware_host();
        let queue = adapter_and_queue(host);
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_FLOAT,
                Width: SIDE,
                Height: SIDE,
                Depth: 1,
                RowPitch: SIDE * 4,
            },
        };
        let bytes = (SIDE * SIDE * 4) as usize;
        let mut work = Vec::new();
        let mut data = Vec::new();
        for _ in 0..TEXTURES {
            let (k, at) = Kept::for_test(footprint);
            work.push((Arc::new(k), texture(host)));
            data.push(at);
        }
        let going: Vec<&Arc<Kept>> = work.iter().map(|(k, _)| k).collect();
        // SAFETY: plain creation, and maps of buffers of this test's.
        let (fence, heap, ticks, tick) = unsafe {
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut heap: Option<ID3D12QueryHeap> = None;
            let desc = D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                Count: 2,
                NodeMask: 0,
            };
            host.device.CreateQueryHeap(&desc, &mut heap).unwrap();
            let ticks = host
                .read_back_buffer(crate::hostmem::Pool::Diagnostics, 16)
                .unwrap();
            (
                fence,
                heap.unwrap(),
                ticks,
                1e3 / queue.GetTimestampFrequency().unwrap() as f64,
            )
        };
        let mut times: [Vec<f64>; 2] = [Vec::new(), Vec::new()];
        // (What the debug layer said of the making of these objects.)
        let _ = host.take_messages_for_test();
        let mut landed = Vec::new();
        const CHECKED: u32 = 40;
        const TIMED: u32 = 80;
        let mut filled = None;
        for turn in 0..CHECKED + TIMED {
            let on_queue = turn % 2 == 1;
            let bracket = |access| {
                let (there, back): (Vec<_>, Vec<_>) = work
                    .iter()
                    .map(|(_, t)| crate::barriers::bracket(t, access))
                    .unzip();
                (there.concat(), back.concat())
            };
            if turn < CHECKED {
                // Other bytes in each texture in each turn.
                let word = |t: u32, i: u32| (turn << 24 | t << 16).wrapping_add(i).to_le_bytes();
                let source: Vec<u8> = (0..TEXTURES)
                    .flat_map(|t| (0..SIDE * SIDE).flat_map(move |i| word(t, i)))
                    .collect();
                let up = upload(host, &source);
                let fill = host.new_list().unwrap();
                let (there, back) = bracket(crate::barriers::ACCESS_COPY_DEST);
                crate::barriers::record_textures(&fill.list, &there);
                for (t, (_, to)) in (0..20).flat_map(|_| work.iter().enumerate()) {
                    // SAFETY: an open list, live objects.
                    unsafe {
                        let from = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&up),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                    Offset: (t * bytes) as u64,
                                    ..footprint
                                },
                            },
                        };
                        let to = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(&to.texture),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                SubresourceIndex: 0,
                            },
                        };
                        fill.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                    }
                }
                crate::barriers::record_textures(&fill.list, &back);
                fill.close();
                filled = Some((fill, source, up));
            }
            let (fill, source, _up) = filled.as_ref().unwrap();
            let fill = || gpu_finished(host, &queue, &[Some(fill.list.cast().unwrap())]);
            fill();
            if turn == CHECKED {
                times = [Vec::new(), Vec::new()];
                landed.clear();
                let from = std::time::Instant::now();
                while from.elapsed().as_secs() < 3 {
                    fill();
                }
            }

            let plan =
                on_queue.then(|| stage(host, &going, completed()).expect("a buffer on the card"));
            let last = host.new_list().unwrap();
            last.close();
            let (there, back) = bracket(crate::barriers::ACCESS_COPY_SOURCE);
            let behind = last
                .record_behind(|list| {
                    crate::barriers::record_textures(list, &there);
                    // SAFETY: an open list, live objects.
                    unsafe {
                        list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                        buffers::record(list, &work, plan.as_ref());
                        crate::barriers::record_textures(list, &back);
                        list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                        list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ticks, 0);
                    }
                })
                .expect("the list behind");
            let value = u64::from(turn) + 1;
            let started = std::time::Instant::now();
            // SAFETY: closed lists and this test's queue and fence.
            unsafe {
                queue.ExecuteCommandLists(&[Some(last.list.cast().unwrap()), Some(behind)]);
                queue.Signal(&fence, value).unwrap();
            }
            if let Some(plan) = plan {
                let back = send(host, 1, &fence, value, plan);
                when(back, HANDLE::default()).unwrap();
                assert!(completed() >= back);
                assert!(going.iter().all(|k| k.queued.load(Relaxed) == back));
                landed.push(started.elapsed().as_secs_f64() * 1e3);
            }
            // SAFETY: our fence; a call with no event waits.
            unsafe {
                fence
                    .SetEventOnCompletion(value, HANDLE::default())
                    .unwrap()
            };
            for (t, at) in data.iter().enumerate() {
                // SAFETY: the mapping of a buffer no copy is running into.
                let got = unsafe { std::slice::from_raw_parts(*at, bytes) };
                assert!(
                    turn >= CHECKED || got == &source[t * bytes..(t + 1) * bytes],
                    "turn {turn}, texture {t}"
                );
            }
            let mut read = std::ptr::null_mut();
            // SAFETY: the time stamps of the list that has run.
            let took = unsafe {
                ticks.Map(0, None, Some(&mut read)).unwrap();
                let [from, to] = read.cast::<[u64; 2]>().read_unaligned();
                ticks.Unmap(0, None);
                to.saturating_sub(from) as f64 * tick
            };
            times[usize::from(on_queue)].push(took);
        }
        // SAFETY: a plain query.
        unsafe { host.device.GetDeviceRemovedReason().unwrap() };
        for list in times.iter_mut().chain([&mut landed]) {
            list.sort_by(f64::total_cmp);
        }
        eprintln!(
            "{TEXTURES} textures, {:.2} MB: on the graphics queue {:.3} ms in the list, on the copy queue {:.3} ms in \
             the list (medians of {} turns each); send to landed on the copy queue {:.3} ms; {} buffers on the card",
            f64::from(TEXTURES) * bytes as f64 / 1e6,
            times[0][times[0].len() / 2],
            times[1][times[1].len() / 2],
            times[0].len(),
            landed[landed.len() / 2],
            stages().len(),
        );
        if let Some(faults) = host.take_messages_for_test() {
            let mut by_id = std::collections::BTreeMap::new();
            for (id, text) in faults {
                by_id.entry(id).or_insert((0, text)).0 += 1;
            }
            assert!(by_id.is_empty(), "debug layer: {by_id:#?}");
        }
    }
}
