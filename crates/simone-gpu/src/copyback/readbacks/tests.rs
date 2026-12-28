use super::*;
use crate::{barriers, copyback, hostmem::Pool, regions, shadow, wcheap};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1,
    IDXGIFactory4,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

const SIZE: usize = 64 * 1024;
const TAIL: usize = SIZE - 4;
const HEADWORD: [u8; 4] = 0x1122_3344u32.to_le_bytes();
const TAILWORD: [u8; 4] = 0x5566_7788u32.to_le_bytes();

struct Guest(*mut [u8]);

impl Guest {
    fn new() -> Self {
        let guest = Self(Box::into_raw(vec![0; SIZE].into_boxed_slice()));
        // Model the coherent heap's reservation without marking the simulated
        // heap as permanently committed memory in the process-wide copier.
        regions::reserved(guest.address(), SIZE, 0x2000, 0x183, 0x22004, false);
        guest
    }

    fn pointer(&self) -> *mut u8 {
        self.0.cast()
    }

    fn address(&self) -> usize {
        self.pointer() as usize
    }

    fn fill(&mut self, range: std::ops::Range<usize>, value: u8) {
        assert!(range.start <= range.end && range.end <= SIZE);
        // SAFETY: this fixture owns SIZE bytes and all guest access is
        // performed on this thread through the original pointer.
        unsafe {
            self.pointer()
                .add(range.start)
                .write_bytes(value, range.len())
        };
    }

    fn create(&self) -> Arc<Shadow> {
        let address = self.address();
        wcheap::creating(0x80, 0x10, true, false);
        shadow::register(1, address as u64, SIZE as u64);
        wcheap::create_ended(true);
        let shadow =
            shadow::find(address as u64, SIZE as u64).expect("GPU copy of the guest object");
        assert!(
            shadow.readback().is_some(),
            "guest buffer must be a readback object"
        );
        shadow
    }

    fn release(&self) {
        wcheap::released(self.address(), 2);
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.release();
        // SAFETY: self owns the original Box allocation until drop.
        drop(unsafe { Box::from_raw(self.0) });
    }
}

pub(in crate::copyback) fn adapter_and_queue(host: &Host) -> ID3D12CommandQueue {
    // SAFETY: plain queries and creation on the live D3D12 device.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByLuid(host.device.GetAdapterLuid())
            .unwrap();
        let desc = adapter.GetDesc1().unwrap();
        assert_eq!(
            desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,
            0,
            "the D3D12 adapter must be hardware"
        );
        let name = String::from_utf16_lossy(&desc.Description);
        eprintln!("D3D12 adapter: {}", name.trim_end_matches('\0'));
        host.device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .unwrap()
    }
}

pub(in crate::copyback) fn upload(host: &Host, bytes: &[u8]) -> ID3D12Resource {
    let (buffer, data) = host
        .upload_buffer(Pool::Upload, bytes.len() as u64)
        .expect("upload buffer");
    // SAFETY: the upload buffer is mapped and has bytes.len() bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        buffer.Unmap(0, None);
    }
    buffer
}

pub(in crate::copyback) fn gpu_finished(
    host: &Host,
    queue: &ID3D12CommandQueue,
    lists: &[Option<ID3D12CommandList>],
) {
    // SAFETY: all lists are closed; the caller holds the lists and their
    // resources through the wait. The fence and event stay live for the wait.
    unsafe {
        let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        queue.ExecuteCommandLists(lists);
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, event).unwrap();
        let result = WaitForSingleObject(event, 10_000);
        CloseHandle(event).unwrap();
        assert_eq!(result, WAIT_OBJECT_0, "GPU readback fence wait");
        assert_eq!(fence.GetCompletedValue(), 1);
        host.device.GetDeviceRemovedReason().unwrap();
    }
}

/// The debug layer's id of a resource used in a state that does not hold
/// the use.
const STATE_FAULT: i32 = 538;

/// One hardware test at a time: they share the device and its messages.
pub(in crate::copyback) static HARDWARE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The version of the D3D12 runtime in `D3D12\` beside `simone.exe`
/// (`apps/simone/src/agility.rs`).
const RUNTIME: u32 = 620;

/// The host device of a hardware test. A test program has not the two
/// exports of `simone.exe` that name the D3D12 runtime in `D3D12\`, so
/// Windows' own runtime makes its device, and the one of Windows 10 has no
/// enhanced barriers: no host. With a `D3D12\D3D12Core.dll` beside the test
/// program (and `d3d12SDKLayers.dll` for the debug layer) the loader is
/// told to take that runtime, which needs Windows' developer mode.
pub(in crate::copyback) fn hardware_host() -> &'static Host {
    static SET: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let runtime = SET.get_or_init(|| {
        let file = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join("D3D12").join("D3D12Core.dll")))
            .filter(|file| file.is_file());
        let Some(file) = file else {
            return "Windows' own, no D3D12\\D3D12Core.dll is beside the test program".to_owned();
        };
        let mut config: Option<ID3D12SDKConfiguration> = None;
        // SAFETY: plain D3D12 calls before a device is made; the path is a
        // constant, relative to the program as the loader wants it.
        let set = unsafe {
            D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut config)
                .and_then(|()| config.ok_or_else(windows::core::Error::empty))
                .and_then(|c| c.SetSDKVersion(RUNTIME, windows::core::s!(".\\D3D12\\")))
        };
        match set {
            Ok(()) => format!("version {RUNTIME} of {}", file.display()),
            Err(e) => format!("Windows' own, {} was refused: {e}", file.display()),
        }
    });
    eprintln!("D3D12 runtime: {runtime}");
    crate::host::host().unwrap_or_else(|| {
        panic!(
            "no SIMONE D3D12 host: {}. D3D12 runtime: {runtime}",
            crate::host::no_device_reason_for_test()
        )
    })
}

/// Each list of `writes` copies its ranges into the card copy, and the
/// list behind them copies them back, all in one `ExecuteCommandLists`
/// call. With `copied` the lists note their copies as the title's copies
/// on the card do (`crate::list` `copy_owned`). With the debug layer on
/// (`SIMONE_D3D12_DEBUG`): the state faults it found in that call.
fn run_writes(
    host: &Host,
    queue: &ID3D12CommandQueue,
    shadow: &Arc<Shadow>,
    writes: &[&[(usize, usize)]],
    copied: bool,
    number: u64,
    after_gpu: impl FnOnce(),
) -> Option<Vec<String>> {
    // The test fixture initializes the GPU gap but declares only the
    // subsequent GPU writes as part of the production readback submission.
    let seed = upload(host, &[0x11; SIZE]);
    let init = host.new_list().unwrap();
    // SAFETY: the open list and both buffers are live and hold SIZE bytes.
    unsafe {
        init.list
            .CopyBufferRegion(&shadow.buffer, 0, &seed, 0, SIZE as u64)
    };
    init.close();
    gpu_finished(host, queue, &[Some(init.list.cast().unwrap())]);

    let mut payload = [0x42; SIZE];
    payload[..4].copy_from_slice(&HEADWORD);
    payload[TAIL..].copy_from_slice(&TAILWORD);
    let source = upload(host, &payload);
    let start = shadow.span().0;
    let lists: Vec<HostList> = writes
        .iter()
        .map(|ranges| {
            let list = host.new_list().unwrap();
            for &(offset, len) in *ranges {
                // SAFETY: the list is open, both buffers live through the
                // submission, and the ranges lie inside the buffers.
                unsafe {
                    list.list.CopyBufferRegion(
                        &shadow.buffer,
                        offset as u64,
                        &source,
                        offset as u64,
                        len as u64,
                    )
                };
                shadow.gpu_writes(&list, start + offset as u64, len as u64);
                if copied {
                    list.readback_copied(shadow);
                }
                barriers::wait(&list, barriers::Wait::CopyAfter);
            }
            list.close();
            list
        })
        .collect();
    let runs: Vec<_> = lists.iter().collect();
    // Every list goes in the call of the list behind them.
    let behind =
        copyback::behind(host, &runs, 0, number, &mut Vec::new(), None).expect("readback commands");
    let mut commands: Vec<_> = lists.iter().map(|l| Some(l.list.cast().unwrap())).collect();
    commands.push(Some(behind));
    // What the debug layer stored so far is not of the call below.
    let _ = host.take_messages_for_test();
    gpu_finished(host, queue, &commands);
    let faults = host.take_messages_for_test().map(|messages| {
        for (id, text) in messages.iter().filter(|(id, _)| *id != STATE_FAULT) {
            eprintln!("debug layer, id {id}: {text}");
        }
        messages
            .into_iter()
            .filter(|(id, _)| *id == STATE_FAULT)
            .map(|(_, text)| text)
            .collect()
    });
    after_gpu();
    lists.last().unwrap().land_readbacks_for_test();
    faults
}

const COUNTERS: [usize; 6] = [COPY_BYTES, LANDED_BYTES, BUFFERS, COPIES, LANDED, GONE];

fn counts() -> [u64; 6] {
    COUNTERS.map(|i| EVER[i].load(Relaxed))
}

fn check(
    case: &str,
    ptr: *const u8,
    want: &[u8],
    before: [u64; 6],
    expected_delta: [u64; 6],
    errors: &mut Vec<String>,
) {
    // SAFETY: ptr is the original guest pointer, whose allocation still
    // holds SIZE bytes, and delivery has finished on this thread.
    let got = unsafe { std::slice::from_raw_parts(ptr, SIZE) };
    let mismatch = got.iter().zip(want).position(|(got, want)| got != want);
    let after = counts();
    let actual_delta: [u64; 6] = std::array::from_fn(|i| after[i] - before[i]);
    eprintln!(
        "{case}: COPY_BYTES={}, LANDED_BYTES={}, BUFFERS={}, COPIES={}, LANDED={}, GONE={}, first differing byte={:?}",
        actual_delta[0],
        actual_delta[1],
        actual_delta[2],
        actual_delta[3],
        actual_delta[4],
        actual_delta[5],
        mismatch.map(|i| (i, got[i], want[i])),
    );
    if mismatch.is_some() || actual_delta != expected_delta {
        errors.push(format!(
            "{case}: first differing byte {:?}; counters {:?}, expected {:?}",
            mismatch.map(|i| (i, got[i], want[i])),
            actual_delta,
            expected_delta
        ));
    }
}

#[cfg(feature = "diagnostics")]
fn compare_full_object(
    host: &Host,
    queue: &ID3D12CommandQueue,
    rb: &Readback,
    ptr: *const u8,
    number: u64,
    equal: bool,
) {
    // SAFETY: the live guest object holds SIZE bytes and delivery happens on
    // this thread. Save its contents before recording the diagnostic work.
    let before = unsafe { std::slice::from_raw_parts(ptr, SIZE) }.to_vec();
    let counters = [
        VERIFY_COPIES,
        VERIFY_EQUAL,
        VERIFY_DIFFERENT,
        COPY_BYTES,
        LANDED_BYTES,
    ];
    let start = counters.map(|i| EVER[i].load(Relaxed));
    locked(rb, true);
    let list = host.new_list().unwrap();
    list.close();
    let behind = copyback::behind(host, &[&list], 0, number, &mut Vec::new(), None)
        .expect("full-object diagnostic compare");
    gpu_finished(
        host,
        queue,
        &[Some(list.list.cast().unwrap()), Some(behind)],
    );
    list.land_readbacks_for_test();
    // SAFETY: as above, now after delivery, through the same guest pointer.
    assert_eq!(unsafe { std::slice::from_raw_parts(ptr, SIZE) }, before);
    let end = counters.map(|i| EVER[i].load(Relaxed));
    let delta: [u64; 5] = std::array::from_fn(|i| end[i] - start[i]);
    eprintln!(
        "full-object diagnostic compare: equal={}, different={}, COPY_BYTES={}, LANDED_BYTES={}",
        delta[1], delta[2], delta[3], delta[4]
    );
    assert_eq!(delta, [1, u64::from(equal), u64::from(!equal), 0, 0]);
}

#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers"]
fn readback_write_ranges_on_hardware() {
    let _one = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
    let host = hardware_host();
    let queue = adapter_and_queue(host);
    let mut guest = Guest::new();
    let ptr = guest.pointer().cast_const();
    let mut errors = Vec::new();
    let gap_expected = {
        let mut bytes = vec![0x7e; SIZE];
        bytes[..4].copy_from_slice(&HEADWORD);
        bytes[TAIL..].copy_from_slice(&TAILWORD);
        bytes
    };

    const HEAD: (usize, usize) = (0, 4);
    const LAST: (usize, usize) = (TAIL, 4);
    let same_list = &[&[LAST, HEAD][..]][..];
    let two_lists = &[&[HEAD][..], &[LAST][..]][..];
    let joined = &[&[(4, 8), (0, 8)][..], &[(12, 4)][..]][..];
    let mut joined_expected = vec![0x7e; SIZE];
    joined_expected[..16].fill(0x42);
    joined_expected[..4].copy_from_slice(&HEADWORD);

    for (i, (name, writes, wanted, cpu_range, bytes)) in [
        (
            "disjoint writes in one list",
            same_list,
            &gap_expected,
            4..TAIL,
            8,
        ),
        (
            "disjoint writes across two lists",
            two_lists,
            &gap_expected,
            4..TAIL,
            8,
        ),
        (
            "overlapping and adjacent writes",
            joined,
            &joined_expected,
            16..SIZE,
            16,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        guest.fill(0..SIZE, 0);
        let shadow = guest.create();
        let rb = shadow.readback().unwrap();
        let seq = rb.seq.load(Relaxed);
        let before = counts();
        let number = 2 * i as u64 + 1;
        let faults = run_writes(host, &queue, &shadow, writes, true, number, || {
            assert_eq!(rb.in_air.lock().unwrap().len(), 1);
            guest.fill(cpu_range, 0x7e)
        });
        // With the debug layer on: no state fault in the submission.
        if let Some(faults) = faults.filter(|f| !f.is_empty()) {
            errors.push(format!(
                "{name}: state faults of the debug layer: {faults:?}"
            ));
        }
        check(
            name,
            ptr,
            wanted,
            before,
            [bytes, bytes, 1, 1, 1, 0],
            &mut errors,
        );
        assert!(rb.in_air.lock().unwrap().is_empty());
        assert_eq!(rb.sent.load(Relaxed), 1);
        assert_eq!(rb.seq.load(Relaxed), seq + 2);
        // SAFETY: delivery has ended and ptr still owns SIZE guest bytes.
        let landed = unsafe { std::slice::from_raw_parts(ptr, SIZE) };
        assert_eq!(
            *rb.hash.lock().unwrap(),
            Some(*blake3::hash(landed).as_bytes())
        );
        assert_eq!(rb.landed_sent.load(Relaxed), crate::frame::current() + 1);
        #[cfg(feature = "diagnostics")]
        if i < 2 {
            guest.fill(4..TAIL, 0x11);
            let equal = i == 0;
            if !equal {
                guest.fill(SIZE / 2..SIZE / 2 + 1, 0x7e);
            }
            compare_full_object(host, &queue, rb, ptr, number + 1, equal);
        }
        guest.release();
    }

    guest.fill(0..SIZE, 0);
    let old = guest.create();
    let old_rb = old.readback().unwrap();
    let before = counts();
    let seq = old_rb.seq.load(Relaxed);
    let mut new = None;
    let faults = run_writes(host, &queue, &old, same_list, true, 7, || {
        assert_eq!(old_rb.in_air.lock().unwrap().len(), 1);
        guest.release();
        guest.fill(0..SIZE, 0xa5);
        new = Some(guest.create());
    });
    let new = new.unwrap();
    let new_rb = new.readback().unwrap();
    assert_eq!(new_rb.start, old_rb.start);
    assert!(!Arc::ptr_eq(new_rb, old_rb));
    assert_eq!(new_rb.sent.load(Relaxed), 0);
    assert_eq!(new_rb.landed_sent.load(Relaxed), 0);
    assert!(old_rb.in_air.lock().unwrap().is_empty());
    assert_eq!(old_rb.sent.load(Relaxed), 1);
    assert_eq!(old_rb.landed_sent.load(Relaxed), 0);
    assert_eq!(old_rb.seq.load(Relaxed), seq);
    check(
        "delayed delivery after reuse of the same guest address",
        ptr,
        &[0xa5; SIZE],
        before,
        [8, 0, 1, 1, 0, 1],
        &mut errors,
    );
    if let Some(faults) = faults.filter(|f| !f.is_empty()) {
        errors.push(format!(
            "reuse: state faults of the debug layer: {faults:?}"
        ));
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

/// The rule of the copy behind a submission, judged by the debug layer
/// (`SIMONE_D3D12_DEBUG=1`; not judged without it). Copies into the card
/// copy, from one list and from two, and the copy back in one
/// `ExecuteCommandLists` call: with no note of the copies the layer finds
/// the buffer in the copy-destination state at the read (its id 538), and
/// with the note it finds no state fault.
#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers"]
fn copy_destination_state_on_hardware() {
    let _one = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
    let host = hardware_host();
    let queue = adapter_and_queue(host);
    let mut guest = Guest::new();
    let one_list = &[&[(0, 4), (TAIL, 4)][..]][..];
    let two_lists = &[&[(0, 4)][..], &[(TAIL, 4)][..]][..];
    let mut number = 101;
    let mut judged = Vec::new();
    for (name, writes) in [("one list", one_list), ("two lists", two_lists)] {
        for copied in [false, true] {
            guest.fill(0..SIZE, 0);
            let shadow = guest.create();
            let faults = run_writes(host, &queue, &shadow, writes, copied, number, || {});
            number += 2;
            guest.release();
            judged.push((name, copied, faults));
        }
    }
    for (name, copied, faults) in judged {
        let Some(faults) = faults else {
            eprintln!("copy-destination state: not judged, the debug layer is off");
            return;
        };
        eprintln!(
            "copy-destination state, {name}, note of the copy {copied}: {} state faults",
            faults.len()
        );
        for text in &faults {
            eprintln!("  {text}");
        }
        if copied {
            assert!(
                faults.is_empty(),
                "{name}: state faults with the transition: {faults:?}"
            );
        } else {
            assert!(
                faults.iter().any(|text| text.contains("COPY_DEST")),
                "{name}: the debug layer found no copy-destination state at the read: {faults:?}"
            );
        }
    }
}

#[test]
fn runs_in_the_call_of_the_list_behind_them() {
    // No group closed: every run's list goes in the call.
    assert_eq!(first_with_behind(&[0, 0, 0], 0), 0);
    assert_eq!(first_with_behind(&[], 0), 0);
    // The first run ended at a write and closed its group.
    assert_eq!(first_with_behind(&[0, 1, 1], 1), 1);
    assert_eq!(first_with_behind(&[0, 0, 1, 2], 2), 3);
    // The last run closed its group too: the list behind them goes alone.
    assert_eq!(first_with_behind(&[0, 1, 1], 2), 3);
    assert_eq!(first_with_behind(&[0], 1), 1);
}

#[test]
fn copy_of_the_same_call_leaves_a_copy_destination() {
    assert!(left_as_destination(0, 0, true));
    assert!(left_as_destination(2, 1, true));
    assert!(left_as_destination(1, 1, true));
    // A copy of an earlier call: the buffer is in the common state again.
    assert!(!left_as_destination(0, 1, true));
    assert!(!left_as_destination(1, 2, true));
    // Shader writes only.
    assert!(!left_as_destination(0, 0, false));
    assert!(!left_as_destination(3, 1, false));
}

#[test]
fn one_transition_for_each_copy_destination() {
    assert_eq!(to_source::<u8>(&[]), Vec::<usize>::new());
    // Shader writes only, and the check's compares: the wait alone.
    assert_eq!(to_source(&[(7, false), (8, false)]), Vec::<usize>::new());
    // One entry for each buffer a copy wrote, in the one call.
    assert_eq!(to_source(&[(7, true), (8, false), (9, true)]), vec![0, 2]);
    // A buffer is named once in a call.
    assert_eq!(to_source(&[(7, true), (7, true), (8, true)]), vec![0, 2]);
    assert_eq!(to_source(&[(7, false), (7, true)]), vec![1]);
}
