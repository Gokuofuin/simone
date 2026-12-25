//! Every build: what the storage requests did, as one INFO line a minute
//! while requests run. The diagnostics counts ([`super::stats`]) say more
//! and cost more (a list of every wait, a clock at every phase boundary); a
//! release build has none of them, and a session's log then says nothing
//! about storage. These are sums in relaxed atomics: no lock, no list.
//!
//! The line is said by the worker that finishes the first request after the
//! minute is over ([`tick`]), so nothing is said while no request runs, and
//! a line after a quiet time covers that time too (it says how long).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use super::stats::Served;

/// The least time a line covers.
const EVERY: Duration = Duration::from_secs(60);

/// A sum of times with their count and the longest of them, in ns.
struct Times {
    sum: AtomicU64,
    count: AtomicU64,
    worst: AtomicU64,
}

impl Times {
    const fn new() -> Times {
        Times {
            sum: AtomicU64::new(0),
            count: AtomicU64::new(0),
            worst: AtomicU64::new(0),
        }
    }

    fn add(&self, time: Duration) {
        let ns = time.as_nanos().min(u128::from(u64::MAX)) as u64;
        self.sum.fetch_add(ns, Relaxed);
        self.count.fetch_add(1, Relaxed);
        self.worst.fetch_max(ns, Relaxed);
    }

    /// (mean, worst) in ms and the count; the sums start again.
    fn take(&self) -> TimesTaken {
        let (sum, count, worst) = (
            self.sum.swap(0, Relaxed),
            self.count.swap(0, Relaxed),
            self.worst.swap(0, Relaxed),
        );
        TimesTaken {
            mean_ms: sum as f64 / 1e6 / count.max(1) as f64,
            worst_ms: worst as f64 / 1e6,
            count,
        }
    }
}

/// What [`Times::take`] gives.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct TimesTaken {
    pub(super) mean_ms: f64,
    pub(super) worst_ms: f64,
    pub(super) count: u64,
}

/// Plain, decoded, from the store, failed ([`Served`]).
const KINDS: usize = 4;

struct Counts {
    /// Requests and destination bytes by [`Served`].
    requests: [AtomicU64; KINDS],
    bytes: [AtomicU64; KINDS],
    /// Requests with a memory source (the store never keeps those).
    memory: AtomicU64,
    /// Worker time from taking a request to its landing: of all requests,
    /// and of the decoded ones.
    busy_ns: AtomicU64,
    decoded_ns: AtomicU64,
    /// zlib inflate: time, output bytes.
    inflate_ns: AtomicU64,
    inflate_bytes: AtomicU64,
    /// BCPack: time, output bytes.
    unpack_ns: AtomicU64,
    unpack_bytes: AtomicU64,
    /// The decoded-result store: requests it could serve that it held and
    /// did not hold, and the bytes kept for it.
    store_hits: AtomicU64,
    store_misses: AtomicU64,
    store_put_bytes: AtomicU64,
    /// The most requests that waited for a worker after a Submit, and the
    /// most that ran at once.
    most_waiting: AtomicU64,
    most_running: AtomicU64,
    /// Starts that waited for staging room.
    refused: AtomicU64,
    /// Requests the helpers ran, and starts the world limit held back.
    by_helpers: AtomicU64,
    held_by_limit: AtomicU64,
    /// From the title's Submit to a worker taking the request, and to the
    /// status entry the title polls.
    queue: Times,
    status: Times,
}

impl Counts {
    const fn new() -> Counts {
        Counts {
            requests: [const { AtomicU64::new(0) }; KINDS],
            bytes: [const { AtomicU64::new(0) }; KINDS],
            memory: AtomicU64::new(0),
            busy_ns: AtomicU64::new(0),
            decoded_ns: AtomicU64::new(0),
            inflate_ns: AtomicU64::new(0),
            inflate_bytes: AtomicU64::new(0),
            unpack_ns: AtomicU64::new(0),
            unpack_bytes: AtomicU64::new(0),
            store_hits: AtomicU64::new(0),
            store_misses: AtomicU64::new(0),
            store_put_bytes: AtomicU64::new(0),
            most_waiting: AtomicU64::new(0),
            most_running: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            by_helpers: AtomicU64::new(0),
            held_by_limit: AtomicU64::new(0),
            queue: Times::new(),
            status: Times::new(),
        }
    }

    /// The sums so far; they start again.
    fn take(&self) -> Minute {
        let take = |a: &AtomicU64| a.swap(0, Relaxed);
        Minute {
            requests: self.requests.each_ref().map(take),
            bytes: self.bytes.each_ref().map(take),
            memory: take(&self.memory),
            busy_ns: take(&self.busy_ns),
            decoded_ns: take(&self.decoded_ns),
            inflate_ns: take(&self.inflate_ns),
            inflate_bytes: take(&self.inflate_bytes),
            unpack_ns: take(&self.unpack_ns),
            unpack_bytes: take(&self.unpack_bytes),
            store_hits: take(&self.store_hits),
            store_misses: take(&self.store_misses),
            store_put_bytes: take(&self.store_put_bytes),
            most_waiting: take(&self.most_waiting),
            most_running: take(&self.most_running),
            refused: take(&self.refused),
            by_helpers: take(&self.by_helpers),
            held_by_limit: take(&self.held_by_limit),
            queue: self.queue.take(),
            status: self.status.take(),
        }
    }
}

static COUNTS: Counts = Counts::new();

fn ns(time: Duration) -> u64 {
    time.as_nanos().min(u128::from(u64::MAX)) as u64
}

/// A worker takes a request that waited `queued` since its Submit; `helper`
/// if it is one of the helpers, `running` requests run with it.
pub(super) fn started(queued: Duration, helper: bool, running: usize) {
    COUNTS.queue.add(queued);
    COUNTS.most_running.fetch_max(running as u64, Relaxed);
    {
        // (The frame trace, `SIMONE_FRAME_TRACE`: how long the requests waited.)
        use simone_gpu::frametrace::{Count, add, most};
        let us = queued.as_micros() as u64;
        add(Count::StorageStarts, 1);
        add(Count::StorageWaitUs, us);
        most(Count::StorageWaitMostUs, us);
    }
    if helper {
        COUNTS.by_helpers.fetch_add(1, Relaxed);
    }
}

/// A worker has run a request of `bytes` of destination in `busy`.
pub(super) fn finished(served: Served, bytes: u32, memory_source: bool, busy: Duration) {
    let kind = match served {
        Served::Plain => 0,
        Served::Decoded => 1,
        Served::Stored => 2,
        Served::Failed => 3,
    };
    COUNTS.requests[kind].fetch_add(1, Relaxed);
    COUNTS.bytes[kind].fetch_add(u64::from(bytes), Relaxed);
    COUNTS.busy_ns.fetch_add(ns(busy), Relaxed);
    {
        // (The frame trace, `SIMONE_FRAME_TRACE`: the requests by frame.)
        use simone_gpu::frametrace::{Count, add};
        add(Count::StorageRequests, 1);
        add(Count::StorageBytes, u64::from(bytes));
        add(Count::StorageBusyUs, busy.as_micros() as u64);
    }
    if kind == 1 {
        COUNTS.decoded_ns.fetch_add(ns(busy), Relaxed);
    }
    if memory_source {
        COUNTS.memory.fetch_add(1, Relaxed);
    }
}

/// An inflate wrote `bytes` in `time`.
pub(super) fn inflated(time: Duration, bytes: usize) {
    COUNTS.inflate_ns.fetch_add(ns(time), Relaxed);
    COUNTS.inflate_bytes.fetch_add(bytes as u64, Relaxed);
}

/// A BCPack decode wrote `bytes` in `time`.
pub(super) fn unpacked(time: Duration, bytes: usize) {
    COUNTS.unpack_ns.fetch_add(ns(time), Relaxed);
    COUNTS.unpack_bytes.fetch_add(bytes as u64, Relaxed);
}

/// A request the store could serve: whether it held it.
pub(super) fn store_asked(hit: bool) {
    if hit {
        &COUNTS.store_hits
    } else {
        &COUNTS.store_misses
    }
    .fetch_add(1, Relaxed);
}

/// `bytes` decoded were kept for the store.
pub(super) fn store_put(bytes: usize) {
    COUNTS.store_put_bytes.fetch_add(bytes as u64, Relaxed);
}

/// `waiting` requests wait for a worker after a Submit.
pub(super) fn waiting(waiting: usize) {
    COUNTS.most_waiting.fetch_max(waiting as u64, Relaxed);
    simone_gpu::frametrace::most(simone_gpu::frametrace::Count::StorageWaiting, waiting as u64);
}

/// A start waited for staging room.
pub(super) fn refused() {
    COUNTS.refused.fetch_add(1, Relaxed);
}

/// The world limit held a start back.
pub(super) fn held_by_limit() {
    COUNTS.held_by_limit.fetch_add(1, Relaxed);
}

/// A status entry was written `after` its Submit.
pub(super) fn status_written(after: Duration) {
    COUNTS.status.add(after);
}

/// The sums of one line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Minute {
    pub(super) requests: [u64; KINDS],
    pub(super) bytes: [u64; KINDS],
    pub(super) memory: u64,
    pub(super) busy_ns: u64,
    pub(super) decoded_ns: u64,
    pub(super) inflate_ns: u64,
    pub(super) inflate_bytes: u64,
    pub(super) unpack_ns: u64,
    pub(super) unpack_bytes: u64,
    pub(super) store_hits: u64,
    pub(super) store_misses: u64,
    pub(super) store_put_bytes: u64,
    pub(super) most_waiting: u64,
    pub(super) most_running: u64,
    pub(super) refused: u64,
    pub(super) by_helpers: u64,
    pub(super) held_by_limit: u64,
    pub(super) queue: TimesTaken,
    pub(super) status: TimesTaken,
}

impl Minute {
    /// The line for these sums over `seconds`.
    pub(super) fn text(&self, seconds: f64) -> String {
        let mb = |bytes: u64| bytes as f64 / 1e6;
        let s = |ns: u64| ns as f64 / 1e9;
        let [plain, decoded, stored, failed] = self.requests;
        format!(
            "dstorage, last {seconds:.0} s: {} requests ({:.1} MB): plain {plain} ({:.1} MB), decoded {decoded} \
             ({:.1} MB, {:.2} s of worker time), from the store {stored} ({:.1} MB), failed {failed}, memory \
             sources {}; inflate {:.1} MB in {:.2} s, BCPack {:.1} MB in {:.2} s; store hits {}, misses {}, put \
             {:.1} MB; workers busy {:.2} s ({:.2} on average), most running {}, by helpers {}, starts held by \
             the world limit {}; most waiting {}, staging refusals {}; Submit to a worker mean {:.2} ms, worst \
             {:.1} ms ({}); Submit to status mean {:.2} ms, worst {:.1} ms ({})",
            self.requests.iter().sum::<u64>(),
            mb(self.bytes.iter().sum()),
            mb(self.bytes[0]),
            mb(self.bytes[1]),
            s(self.decoded_ns),
            mb(self.bytes[2]),
            self.memory,
            mb(self.inflate_bytes),
            s(self.inflate_ns),
            mb(self.unpack_bytes),
            s(self.unpack_ns),
            self.store_hits,
            self.store_misses,
            mb(self.store_put_bytes),
            s(self.busy_ns),
            s(self.busy_ns) / seconds.max(1e-3),
            self.most_running,
            self.by_helpers,
            self.held_by_limit,
            self.most_waiting,
            self.refused,
            self.queue.mean_ms,
            self.queue.worst_ms,
            self.queue.count,
            self.status.mean_ms,
            self.status.worst_ms,
            self.status.count,
        )
    }
}

/// When the sums were last said, in ms of [`clock`] (0: no request yet).
static SAID_AT: AtomicU64 = AtomicU64::new(0);

/// `at` in ms of a clock of this module's own, never 0.
fn clock(at: Instant) -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    1 + at
        .saturating_duration_since(*START.get_or_init(Instant::now))
        .as_millis() as u64
}

/// The ms a line covers if one is due at `now`, the last one said at `said`
/// (0: none yet, and then none is due: the first minute starts).
fn due(said: u64, now: u64) -> Option<u64> {
    (said != 0 && now.saturating_sub(said) >= EVERY.as_millis() as u64).then(|| now - said)
}

/// Says the line if a minute is over. Called by a worker after each
/// request, outside the scheduler's lock.
pub(super) fn tick() {
    let now = clock(Instant::now());
    let said = SAID_AT.load(Relaxed);
    if said == 0 {
        let _ = SAID_AT.compare_exchange(0, now, Relaxed, Relaxed);
        return;
    }
    let Some(ms) = due(said, now) else { return };
    // One worker says it.
    if SAID_AT
        .compare_exchange(said, now, Relaxed, Relaxed)
        .is_err()
    {
        return;
    }
    tracing::info!("{}", COUNTS.take().text(ms as f64 / 1e3));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_give_mean_worst_and_count_and_start_again() {
        let times = Times::new();
        assert_eq!(times.take(), TimesTaken::default());
        times.add(Duration::from_millis(2));
        times.add(Duration::from_millis(4));
        let taken = times.take();
        assert_eq!((taken.count, taken.worst_ms), (2, 4.0));
        assert!((taken.mean_ms - 3.0).abs() < 1e-9);
        assert_eq!(times.take(), TimesTaken::default());
    }

    #[test]
    fn a_line_is_due_a_minute_after_the_last_and_never_before_the_first() {
        assert_eq!(due(0, 1), None);
        assert_eq!(due(0, 500_000), None);
        assert_eq!(due(1, 60_000), None);
        assert_eq!(due(1, 60_001), Some(60_000));
        assert_eq!(due(1000, 601_000), Some(600_000));
    }

    #[test]
    fn the_line_names_every_sum() {
        let minute = Minute {
            requests: [10, 20, 30, 1],
            bytes: [1_000_000, 4_000_000, 6_000_000, 0],
            memory: 3,
            busy_ns: 6_000_000_000,
            decoded_ns: 2_500_000_000,
            inflate_ns: 500_000_000,
            inflate_bytes: 2_000_000,
            unpack_ns: 1_500_000_000,
            unpack_bytes: 3_000_000,
            store_hits: 30,
            store_misses: 12,
            store_put_bytes: 3_000_000,
            most_waiting: 400,
            most_running: 5,
            refused: 2,
            by_helpers: 7,
            held_by_limit: 9,
            queue: TimesTaken {
                mean_ms: 1.5,
                worst_ms: 30.0,
                count: 61,
            },
            status: TimesTaken {
                mean_ms: 12.25,
                worst_ms: 180.0,
                count: 8,
            },
        };
        let text = minute.text(60.0);
        for part in [
            "last 60 s: 61 requests (11.0 MB)",
            "plain 10 (1.0 MB)",
            "decoded 20 (4.0 MB, 2.50 s of worker time)",
            "from the store 30 (6.0 MB)",
            "failed 1",
            "memory sources 3",
            "inflate 2.0 MB in 0.50 s",
            "BCPack 3.0 MB in 1.50 s",
            "store hits 30, misses 12, put 3.0 MB",
            "workers busy 6.00 s (0.10 on average)",
            "most running 5, by helpers 7",
            "held by the world limit 9",
            "most waiting 400, staging refusals 2",
            "Submit to a worker mean 1.50 ms, worst 30.0 ms (61)",
            "Submit to status mean 12.25 ms, worst 180.0 ms (8)",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn counts_add_up_and_take_starts_them_again() {
        let counts = Counts::new();
        counts.requests[1].fetch_add(2, Relaxed);
        counts.bytes[1].fetch_add(4096, Relaxed);
        counts.most_waiting.fetch_max(9, Relaxed);
        counts.most_waiting.fetch_max(3, Relaxed);
        counts.status.add(Duration::from_millis(5));
        let taken = counts.take();
        assert_eq!(
            (taken.requests, taken.bytes[1], taken.most_waiting),
            ([0, 2, 0, 0], 4096, 9)
        );
        assert_eq!(taken.status.count, 1);
        assert_eq!(counts.take(), Minute::default());
    }
}
