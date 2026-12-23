use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

#[derive(Debug, PartialEq)]
enum Step {
    Slept {
        spins: u32,
        yields: u32,
        duration: Duration,
    },
    Copied,
}

// The tests that hold a write open for a while (stripes are by address, so
// another test's slot can share the stripe) run one at a time.
static HOLDS_A_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

thread_local! {
    static SPINS: Cell<u32> = const { Cell::new(0) };
    static YIELDS: Cell<u32> = const { Cell::new(0) };
    static SLEEPS: Cell<u32> = const { Cell::new(0) };
    // Called after each yield of this thread, with the count of yields so far.
    static ON_YIELD: RefCell<Option<Box<dyn FnMut(u32)>>> = const { RefCell::new(None) };
    static STEPS: RefCell<Option<Sender<(Step, Sender<()>)>>> = const { RefCell::new(None) };
}

// Only the instrumented reader pauses. Dropping the reply lets it continue.
fn pause_at(step: Step) {
    STEPS.with_borrow(|steps| {
        if let Some(steps) = steps {
            let (resume, wait) = channel();
            if steps.send((step, resume)).is_ok() {
                let _ = wait.recv();
            }
        }
    });
}

pub(super) fn spin_loop() {
    std::hint::spin_loop();
    SPINS.set(SPINS.get().saturating_add(1));
}

pub(super) fn yield_now() {
    std::thread::yield_now();
    let count = YIELDS.get().saturating_add(1);
    YIELDS.set(count);
    ON_YIELD.with_borrow_mut(|hook| {
        if let Some(hook) = hook {
            hook(count);
        }
    });
}

pub(super) fn sleep(duration: Duration) {
    std::thread::sleep(duration);
    SLEEPS.set(SLEEPS.get().saturating_add(1));
    pause_at(Step::Slept {
        spins: SPINS.replace(0),
        yields: YIELDS.replace(0),
        duration,
    });
}

pub(super) fn read_words<const N: usize>(handle: u64) -> [u32; N] {
    let words = super::read_words(handle);
    pause_at(Step::Copied);
    words
}

#[test]
fn contended_reader_retries_until_the_record_is_published() {
    let _one_at_a_time = HOLDS_A_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let handle = record as u64;
    let first = [1; 8];
    let last = [2; 8];

    std::thread::scope(|scope| {
        let (steps, events) = channel();
        let next = || {
            events
                .recv_timeout(Duration::from_secs(10))
                .expect("reader did not reach checkpoint")
        };
        let writer = super::writing(handle);
        // SAFETY: this aligned slot outlives the reader; it has not started yet.
        unsafe { (*record)[0] = first[0] };
        let reader = scope.spawn(move || {
            STEPS.set(Some(steps));
            super::read_record::<8>(handle)
        });

        let (step, resume) = next();
        assert_eq!(
            step,
            Step::Slept {
                spins: 32,
                yields: 256,
                duration: Duration::from_millis(1)
            }
        );
        // SAFETY: the reader is paused after sleeping. Finish the partial record.
        unsafe { record.write(first) };
        drop(writer);
        drop(resume);

        // Other tests may briefly write a different slot in the same stripe.
        let resume = loop {
            let (step, resume) = next();
            if step == Step::Copied {
                break resume;
            }
        };
        let writer = super::writing(handle);
        // SAFETY: the reader copied the first record and is paused before validation.
        unsafe { record.write(last) };
        drop(writer);
        drop(events);
        drop(resume);
        assert_eq!(reader.join().unwrap(), last);
    });
}

/// A write that ends while the reader yields is seen with no sleep: the reader
/// spins 32 times, yields until the write is done, and reads the record.
#[test]
fn a_write_that_ends_during_the_yields_is_read_with_no_sleep() {
    let _one_at_a_time = HOLDS_A_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let mut slot = Slot([0; 8]);
    let record = &raw mut slot.0;
    let handle = record as u64;
    let done = [7; 8];

    let mut writer = Some(super::writing(handle));
    // SAFETY: this aligned slot is alive, and only this thread reads or writes it.
    unsafe { (*record)[0] = done[0] };
    ON_YIELD.set(Some(Box::new(move |count| {
        if count == 3 {
            // SAFETY: as above. The write is finished, then it counts done.
            unsafe { record.write(done) };
            writer.take();
        }
    })));
    let words = super::read_record::<8>(handle);
    ON_YIELD.set(None);

    assert_eq!(words, done);
    assert_eq!(SLEEPS.get(), 0, "the reader slept");
    assert_eq!(SPINS.get(), 32);
    // Another test may write a record of the same stripe for a moment, so the
    // count of yields is a bound, not an exact value.
    assert!((3..256).contains(&YIELDS.get()), "yields: {}", YIELDS.get());
}

/// What a build that read an entry's 32 bytes once decodes from them is what
/// a read of the record at its handle gives (`SIMONE_OPT_STAND_ONE_READ`).
#[test]
fn a_record_decoded_from_the_words_of_a_plain_read_is_what_the_record_read_gives() {
    #[repr(align(32))]
    struct Slot([u32; 8]);
    let tag = super::VIEW_TAG;
    let table = |i, generation| [tag, i, generation, 0x11, 0x2222_2222, 0, 0xFFFF_FFFF, 0x8000_0001];
    let constant = 1 << super::KIND_SHIFT | 0x1234;
    let cases: [[u32; 8]; 9] = [
        // A view of a table's entry, with carried words and without them.
        table(5, 0x12),
        [tag, 5, 0x12, 0, 0, 0, 0, 0],
        table(u32::MAX, (1 << super::KIND_SHIFT) - 1),
        // A constant buffer view is no staged record, but it names a view.
        table(7, constant),
        // A placed view and a mip handle (a shape number no test makes).
        table(7, super::PLACED << super::KIND_SHIFT | 0x3FFF_FFFF),
        table(7, super::MIP << super::KIND_SHIFT | 0x3FFF_FFFF),
        // Not a view's record: another tag, the pool's free link, zeros.
        [0x1234_5678, 5, 0x12, 1, 2, 3, 4, 5],
        [u32::from_le_bytes(*b"free"), 0, 0, 0, 0, 0, 0, 0],
        [0; 8],
    ];
    for words in cases {
        let slot = Slot(words);
        let handle = slot.0.as_ptr() as u64;
        // SAFETY: the slot's 32 bytes, as the build's loop reads an entry.
        let plain = unsafe { (handle as *const [u64; 4]).read_unaligned() };
        let key = |r: Option<super::Record>| r.map(|r| (r.i, r.generation, r.carried));
        assert_eq!(key(super::Record::from_words(&plain)), key(super::staged_record(handle)), "{words:x?}");
        assert_eq!(
            format!("{:?}", super::view_in(&plain)),
            format!("{:?}", super::view(handle)),
            "{words:x?}"
        );
    }
}
