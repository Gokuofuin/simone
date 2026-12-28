//! A stock of card buffers for the host copies of title memory
//! (`crate::shadow`), made ahead of their first use, and what the copies a
//! thread makes cost it.
//!
//! The first pass over the buffer views of the title's heap after a load
//! (`crate::draw`'s `heap_buffers`) makes the host copy of every buffer the
//! views name: about 5,900 committed buffers of 64 KiB and more in one run,
//! one after another on the thread that records the frame. A committed
//! buffer is memory of its own: the call asks the kernel for it, maps it and
//! waits until it is there, and most of that time the thread does no work.
//!
//! With `SIMONE_COPY_STOCK=1` a service thread makes these buffers while the
//! world loads. A buffer of the stock is what the copy's making would have
//! made ([`crate::host::Host::uav_buffer`]: committed, zeroed, in the common
//! state, of the copy's size on 64 KiB) and nothing has used it. A copy
//! takes it in place of that one call and no other: when the copy is made,
//! what goes up to it, which views are made of it and who is told of it stay
//! as they are, so a draw reads what it reads without the stock. A size the
//! stock lacks is made as before.
//!
//! What to make is read from the title: each buffer view it writes while no
//! pass runs names a buffer ([`note`]), and the table of title buffers says
//! whether that buffer is to get such a copy (`crate::shadow::copies_wanted`).
//! A wrong guess costs a buffer made for nothing, which goes after the pass.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// The most the stock holds.
const MOST: u64 = 1 << 30;
/// How long after a pass the thread takes the title for past its load: the
/// passes come once a frame while the world is drawn.
const DRAWN_FOR: Duration = Duration::from_millis(500);
/// How often the thread looks.
const EVERY: Duration = Duration::from_millis(100);
/// Views noted between two looks of the thread at most.
const NOTES_MOST: usize = 1 << 18;
/// Views looked up under one hold of the table of title buffers.
const CHUNK: usize = 256;

/// The buffers made ahead and those wanted, by size. `B` is the buffer.
struct Stock<B> {
    /// The copies to be made: the title address each starts at, its size.
    wanted: crate::host::FastMap<u64, u64>,
    /// How many of [`Stock::wanted`] have each size.
    need: BTreeMap<u64, usize>,
    /// The buffers there are, by size.
    have: BTreeMap<u64, Vec<B>>,
    /// The bytes of [`Stock::have`].
    bytes: u64,
}

impl<B> Default for Stock<B> {
    fn default() -> Self {
        Self {
            wanted: Default::default(),
            need: BTreeMap::new(),
            have: BTreeMap::new(),
            bytes: 0,
        }
    }
}

impl<B> Stock<B> {
    /// The copy of the title memory at `start` is to be made, of `size`.
    fn want(&mut self, start: u64, size: u64) {
        match self.wanted.insert(start, size) {
            Some(old) if old == size => return,
            Some(old) => self.need_less(old),
            None => {}
        }
        *self.need.entry(size).or_default() += 1;
    }

    /// The copy at `start` is made, or never will be.
    fn unwant(&mut self, start: u64) {
        if let Some(size) = self.wanted.remove(&start) {
            self.need_less(size);
        }
    }

    fn need_less(&mut self, size: u64) {
        if let Some(n) = self.need.get_mut(&size) {
            *n -= 1;
            if *n == 0 {
                self.need.remove(&size);
            }
        }
    }

    /// The size to make next: one of which more are wanted than there are,
    /// with room for it under `most` bytes. Read anew before each making,
    /// so what was wanted, taken or given up since the last one counts.
    fn next(&self, most: u64) -> Option<u64> {
        self.need
            .iter()
            .find(|&(size, &n)| {
                self.bytes + size <= most && self.have.get(size).map_or(0, Vec::len) < n
            })
            .map(|(&size, _)| size)
    }

    fn put(&mut self, size: u64, buffer: B) {
        self.bytes += size;
        self.have.entry(size).or_default().push(buffer);
    }

    /// A buffer of exactly `size` for the copy at `start`, which is wanted
    /// no more, whether there is one or not.
    fn take(&mut self, start: u64, size: u64) -> Option<B> {
        self.unwant(start);
        let buffer = self.have.get_mut(&size)?.pop()?;
        self.bytes -= size;
        Some(buffer)
    }

    /// Ends it: what is left, for the caller to let go of.
    fn clear(&mut self) -> Vec<B> {
        self.wanted.clear();
        self.need.clear();
        self.bytes = 0;
        std::mem::take(&mut self.have)
            .into_values()
            .flatten()
            .collect()
    }
}

static STOCK: OnceLock<Mutex<Stock<ID3D12Resource>>> = OnceLock::new();

fn stock() -> std::sync::MutexGuard<'static, Stock<ID3D12Resource>> {
    STOCK
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The buffers of the buffer views written since the thread's last look:
/// address, bytes, and where what the view reads ends.
static NOTES: Mutex<Vec<(u64, u64, u64)>> = Mutex::new(Vec::new());
/// Whether views are noted: until a pass runs, and again once none has run
/// for [`DRAWN_FOR`].
static NOTING: AtomicBool = AtomicBool::new(true);
/// Passes running now, and how many have ended.
static PASSING: AtomicU64 = AtomicU64::new(0);
static PASSED: AtomicU64 = AtomicU64::new(0);

/// Whether the title's writes of buffer views are to be given to [`note`].
#[inline]
pub(crate) fn noting() -> bool {
    crate::perf_flags::copy_stock() && NOTING.load(Relaxed)
}

/// The title wrote a view of the buffer `named` (address, bytes, the end of
/// what the view reads: `crate::descriptor::host`'s `buffer_named`), whose
/// copy a pass is to make. Takes one lock that nothing holds over another.
pub(crate) fn note(named: (u64, u64, u64)) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(start);
    let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    if notes.len() < NOTES_MOST && notes.last() != Some(&named) {
        notes.push(named);
    }
}

/// A pass over the heap's buffer views, until it is dropped: the stock's
/// thread makes nothing beside it.
pub(crate) struct Pass(bool);

pub(crate) fn pass() -> Pass {
    let on = crate::perf_flags::copy_stock();
    if on {
        NOTING.store(false, Relaxed);
        PASSING.fetch_add(1, Relaxed);
    }
    Pass(on)
}

impl Drop for Pass {
    fn drop(&mut self) {
        if self.0 {
            PASSED.fetch_add(1, Relaxed);
            PASSING.fetch_sub(1, Relaxed);
        }
    }
}

/// A card buffer of `size` bytes (a multiple of 64 KiB) for the copy of
/// title memory at `start`: of the stock, else made now. Zeroed and in the
/// common state either way.
#[track_caller]
pub(crate) fn buffer(start: u64, size: u64) -> Option<ID3D12Resource> {
    if crate::perf_flags::copy_stock() {
        let found = stock().take(start, size);
        if found.is_some() {
            HERE.with(|here| {
                here.set(Here {
                    stocked: here.get().stocked + 1,
                    ..here.get()
                })
            });
            return found;
        }
    }
    crate::host::host()?.uav_buffer(crate::hostmem::Pool::Copies, size)
}

fn start() {
    let spawned = std::thread::Builder::new()
        .name("simone-copy-stock".into())
        .spawn(|| {
            crate::threadgroups::enter(crate::threadgroups::Group::Service);
            // Below the title's threads, which load the world meanwhile.
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::*;
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            run();
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "copy stock: no thread to make buffers ahead, copies are made as they are used");
    }
}

/// Whether the card has room for `bytes` more ahead of their use: with them
/// the use stays under seven tenths of the budget, below the four fifths up
/// to which `crate::cardmem::may_place` gives other copies the card's
/// memory. With no figures, no.
fn room(bytes: u64) -> bool {
    crate::cardmem::figures().is_some_and(|f| f.used + bytes <= f.budget / 10 * 7)
}

/// The thread: looks each [`EVERY`] at what was noted and makes what lacks.
fn run() {
    let (mut passed, mut last_pass) = (0, None::<Instant>);
    let mut later = Vec::new();
    let (mut made, mut bytes, mut spent, mut full) = (0u64, 0u64, Duration::ZERO, false);
    loop {
        std::thread::sleep(EVERY);
        if PASSING.load(Relaxed) != 0 {
            continue;
        }
        let ended = PASSED.load(Relaxed);
        if ended != passed {
            passed = ended;
            last_pass = Some(Instant::now());
        }
        if last_pass.is_some_and(|at| at.elapsed() < DRAWN_FOR) {
            // The world is drawn: what the passes did not take goes. No list
            // and no view ever named it.
            later.clear();
            NOTES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let left = stock().clear();
            if made != 0 {
                tracing::info!(
                    "copy stock: {made} card buffers of {} MB were made ahead of the pass in {} ms, {} of them were not \
                     taken and go{}",
                    bytes >> 20,
                    spent.as_millis(),
                    left.len(),
                    if full {
                        " (the card or the stock had no room for more)"
                    } else {
                        ""
                    }
                );
            }
            (made, bytes, spent, full) = (0, 0, Duration::ZERO, false);
            drop(left);
            continue;
        }
        NOTING.store(true, Relaxed);
        // With those of the looks before that could not be told yet.
        let mut notes = std::mem::take(&mut later);
        let named = std::mem::take(&mut *NOTES.lock().unwrap_or_else(|e| e.into_inner()));
        // The extent the copy will be looked up by (`buffer_extent`).
        notes.extend(named.into_iter().map(|(address, len, read_end)| {
            (address, crate::shadow::view_extent(address, len, read_end))
        }));
        notes.sort_unstable();
        notes.dedup();
        for chunk in notes.chunks(CHUNK) {
            let wanted = crate::shadow::copies_wanted(chunk, &mut later);
            if !wanted.is_empty() {
                let mut stock = stock();
                for (start, size) in wanted {
                    stock.want(start, size);
                }
            }
        }
        while PASSING.load(Relaxed) == 0 {
            // The lock is let go for the making: a copy made meanwhile takes
            // what there is.
            let next = stock().next(MOST);
            let Some(size) = next else {
                full |= stock().next(u64::MAX).is_some();
                break;
            };
            if !room(size) {
                full = true;
                break;
            }
            let from = Instant::now();
            let Some(buffer) =
                crate::host::host().and_then(|h| h.uav_buffer(crate::hostmem::Pool::Copies, size))
            else {
                break;
            };
            spent += from.elapsed();
            made += 1;
            bytes += size;
            stock().put(size, buffer);
        }
    }
}

/// What the makings of host copies cost the calling thread so far.
#[derive(Clone, Copy, Default)]
pub(crate) struct Here {
    /// Copies made, and their bytes.
    pub(crate) copies: u64,
    pub(crate) bytes: u64,
    /// Those whose buffer the stock had.
    pub(crate) stocked: u64,
    /// Nanoseconds in the makings of the copies (nearly all of it their
    /// buffers' creation), and from there until each was in the table with
    /// its first upload queued.
    pub(crate) make_ns: u64,
    pub(crate) store_ns: u64,
}

thread_local! {
    static HERE: Cell<Here> = const {
        Cell::new(Here { copies: 0, bytes: 0, stocked: 0, make_ns: 0, store_ns: 0 })
    };
}

/// A copy of `bytes` was made by the calling thread in `making`.
pub(crate) fn made_here(bytes: u64, making: Duration) {
    HERE.with(|here| {
        let h = here.get();
        let make_ns = h.make_ns + making.as_nanos() as u64;
        here.set(Here {
            copies: h.copies + 1,
            bytes: h.bytes + bytes,
            make_ns,
            ..h
        });
    });
}

/// The copy the calling thread made last took `storing` more to be stored.
pub(crate) fn stored_here(storing: Duration) {
    HERE.with(|here| {
        let h = here.get();
        here.set(Here {
            store_ns: h.store_ns + storing.as_nanos() as u64,
            ..h
        });
    });
}

/// The calling thread's counts.
pub(crate) fn here() -> Here {
    HERE.get()
}

impl Here {
    /// What was added since `before`.
    pub(crate) fn since(self, before: Here) -> Here {
        Here {
            copies: self.copies - before.copies,
            bytes: self.bytes - before.bytes,
            stocked: self.stocked - before.stocked,
            make_ns: self.make_ns - before.make_ns,
            store_ns: self.store_ns - before.store_ns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K64: u64 = 1 << 16;

    /// Makes what `stock` lacks, one buffer a step, each named by a number.
    fn fill(stock: &mut Stock<u32>, most: u64) -> usize {
        let mut steps = 0;
        while let Some(size) = stock.next(most) {
            stock.put(size, steps as u32);
            steps += 1;
        }
        steps
    }

    #[test]
    fn makes_one_buffer_for_each_copy_wanted() {
        let mut stock = Stock::default();
        assert_eq!(stock.next(MOST), None);
        stock.want(0x10000, K64);
        stock.want(0x30000, K64);
        stock.want(0x50000, 3 * K64);
        // Another view of the same buffer wants nothing more.
        stock.want(0x30000, K64);
        assert_eq!(fill(&mut stock, MOST), 3);
        assert_eq!(stock.bytes, 5 * K64);
        // Nothing lacks: a further step makes nothing.
        assert_eq!(stock.next(MOST), None);
    }

    #[test]
    fn a_copy_takes_a_buffer_of_its_exact_size_only() {
        let mut stock = Stock::default();
        stock.want(0x10000, K64);
        stock.want(0x50000, 3 * K64);
        fill(&mut stock, MOST);
        assert_eq!(stock.take(0x90000, 2 * K64), None);
        assert!(stock.take(0x50000, 3 * K64).is_some());
        assert_eq!(stock.take(0x50000, 3 * K64), None);
        assert_eq!(stock.bytes, K64);
        // Taken and wanted no more: it is not made again.
        assert_eq!(stock.next(MOST), None);
    }

    #[test]
    fn what_changes_between_two_steps_counts_at_the_next() {
        let mut stock = Stock::default();
        stock.want(0x10000, K64);
        stock.want(0x30000, 2 * K64);
        // The first step is for 64 KiB; before it is done the copy it is for
        // is made elsewhere with no buffer of the stock.
        assert_eq!(stock.next(MOST), Some(K64));
        assert_eq!(stock.take(0x10000, K64), None);
        stock.put(K64, 1);
        // Its buffer stays, and the next step is the other size.
        assert_eq!(stock.next(MOST), Some(2 * K64));
        // The title makes the other buffer anew, larger, at its address.
        stock.want(0x30000, 4 * K64);
        assert_eq!(stock.next(MOST), Some(4 * K64));
        stock.put(4 * K64, 2);
        assert_eq!(stock.next(MOST), None);
        // A copy wanted now finds the buffer that was left over.
        stock.want(0x70000, K64);
        assert_eq!(stock.next(MOST), None);
        assert_eq!(stock.take(0x70000, K64), Some(1));
    }

    #[test]
    fn stays_under_its_limit_and_fills_up_again() {
        let mut stock = Stock::default();
        for i in 0..8 {
            stock.want(i << 20, K64);
        }
        stock.want(1 << 30, 16 * K64);
        assert_eq!(fill(&mut stock, 4 * K64), 4);
        assert!(stock.bytes <= 4 * K64);
        assert!(stock.take(0, K64).is_some());
        assert_eq!(fill(&mut stock, 4 * K64), 1);
        assert_eq!(stock.bytes, 4 * K64);
    }

    #[test]
    fn gives_back_all_that_is_left_and_wants_nothing_after() {
        let mut stock = Stock::default();
        stock.want(0x10000, K64);
        stock.want(0x30000, 2 * K64);
        fill(&mut stock, MOST);
        assert_eq!(stock.clear().len(), 2);
        assert_eq!(stock.bytes, 0);
        assert_eq!(stock.next(MOST), None);
        assert_eq!(stock.take(0x10000, K64), None);
    }

    #[test]
    fn counts_what_one_thread_made() {
        let before = here();
        made_here(K64, Duration::from_micros(5));
        stored_here(Duration::from_micros(2));
        made_here(2 * K64, Duration::from_micros(1));
        std::thread::spawn(|| made_here(K64, Duration::from_secs(1)))
            .join()
            .unwrap();
        let did = here().since(before);
        assert_eq!((did.copies, did.bytes, did.stocked), (2, 3 * K64, 0));
        assert_eq!((did.make_ns, did.store_ns), (6_000, 2_000));
    }

    /// The time of 6,000 committed buffers as the first pass after a load
    /// makes them, beside the time the thread ran in it.
    #[test]
    #[ignore = "a measurement on a D3D12 device: run by hand with --ignored --nocapture"]
    fn measure_the_making_of_card_buffers() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON, D3D12CreateDevice, ID3D12Device,
        };
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain creation of a device on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("a D3D12 device");
        let device = device.expect("a D3D12 device");
        let card = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        // As `Host::uav_buffer` makes one.
        let make = |size: u64| {
            let desc = crate::poolheap::buffer_desc(size);
            let mut buffer: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a device-local buffer.
            unsafe {
                device.CreateCommittedResource(
                    &card,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
            }
            .expect("a card buffer");
            buffer.expect("a card buffer")
        };
        for (name, sizes) in [("64 KiB", [1, 1, 1, 1]), ("64 to 256 KiB", [1, 1, 2, 4])] {
            let ticks = crate::replaycost::ticks();
            let ran = crate::replaycost::thread_ticks();
            let from = Instant::now();
            let made: Vec<_> = (0..6_000).map(|i| make(sizes[i % 4] * K64)).collect();
            let wall = from.elapsed();
            let ran = (crate::replaycost::thread_ticks() - ran) as f64
                / (crate::replaycost::ticks() - ticks) as f64;
            println!(
                "{name}: {} buffers in {:.0} ms, the thread ran {:.0} % of it",
                made.len(),
                wall.as_secs_f64() * 1e3,
                ran * 100.0
            );
        }
    }
}
