//! Which of the layer's memory the system moves off the card first: a
//! residency priority for the layer's heaps and committed resources
//! (`ID3D12Device1::SetResidencyPriority`).
//!
//! The system accounts a budget of the card's own memory to the process
//! (`crate::cardmem`) and refuses nothing past it: it moves memory of the
//! process to the PC's, and the card then reads and writes it over the bus.
//! Which memory goes is the system's choice. Every heap and committed
//! resource starts at one priority, so a render target is as likely to go
//! as a texture streamed in for a far building. A priority is a hint for
//! that choice: memory of a lower one goes first. It changes nothing while
//! the card has room, and no picture at any time.
//!
//! **The tiers** ([`Tier`]), by the pool the memory is counted in
//! (`crate::hostmem`), for memory on the card ([`tier`]):
//! - **high** (`D3D12_RESIDENCY_PRIORITY_HIGH`): what every frame writes, or
//!   reads whole. The title's texture objects the card writes (render
//!   targets, depth textures, textures of unordered access, the depth
//!   twins), the alias pool's heaps (the title's targets and pass textures
//!   where they share memory), the heaps of targets among the placed
//!   textures (`d3d12ma/shim.cpp`), frame generation's and the sharpening
//!   pass's textures, the fed graphics heap, the host copies of title memory,
//!   what binding takes, ray tracing's structures, upload memory on the card,
//!   and the card's heaps of placed buffers (`crate::heaps`) with all that
//!   lies in them: a priority is a heap's, and what binding takes there
//!   shares its heaps with ray tracing's memory and the mapped chunks of
//!   streamed geometry (`crate::sparse`).
//! - **normal** (nothing is set: the system's default): what the title
//!   streams, bounded by its own budgets. The placed textures that are no
//!   targets, a geometry buffer made committed (where no chunks are mapped,
//!   `crate::pieces`), and a texture object the card does not write.
//! - **low** (`D3D12_RESIDENCY_PRIORITY_LOW`): what no frame needs.
//!   Diagnostics' memory on the card, and an empty heap of placed buffers
//!   kept past its kind's spare for the next buffers (`crate::heaps`,
//!   [`pieces_tier`]): it is high again when a piece is taken from it.
//!
//! The kept mip textures (`crate::mips`) are a cache too, but they lie in
//! the same heaps as the textures the title shows, and a priority is a
//! heap's, not a placed texture's: they stay normal with their heaps.
//!
//! Memory in the PC's (upload, read-back, shared heaps) is left as it is:
//! it is not on the card, so no priority of it makes room there.
//!
//! Only the three values named are used, each one of the system's own
//! (`MAXIMUM` is not: the system does not promise it).
//!
//! **Where it is set.** The call takes a heap or a committed resource, never
//! a resource placed in a heap (its heap's priority is its own). So it is
//! made where `crate::hostmem` counts a committed resource or a heap used
//! whole ([`committed`], [`heap`]: one place for every maker), where
//! `crate::heaps` makes, keeps and takes again a heap ([`pieces_heap`]), and
//! by D3D12 Memory Allocator for its pool of targets (told by [`start`]).
//! One call for an object at its making; nothing a frame.
//!
//! `SIMONE_RESIDENCY_PRIORITY=0` (or `off`, `false`, `no`): no priority is
//! set, as before. Read once, when the device is made ([`start`]).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESIDENCY_PRIORITY, D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_LOW,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAGS, ID3D12Device,
    ID3D12Device1, ID3D12Heap, ID3D12Pageable, ID3D12Resource,
};
use windows::core::Interface;

use crate::hostmem::{Place, Pool};

unsafe extern "C" {
    /// `d3d12ma/shim.cpp`: the priority of the heaps of targets among the
    /// placed textures (`crate::texheap`), for the allocator made later.
    fn simone_d3d12ma_targets_priority(priority: i32);
}

/// How long memory stays on the card when the use is past the budget
/// (module comment).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tier {
    /// Every frame writes it, or reads it whole: it goes last.
    High,
    /// The system's default: no priority is set.
    Normal,
    /// No frame needs it: it goes first.
    Low,
}

impl Tier {
    /// The priority set for it; `None`: none is set.
    fn priority(self) -> Option<D3D12_RESIDENCY_PRIORITY> {
        match self {
            Tier::High => Some(D3D12_RESIDENCY_PRIORITY_HIGH),
            Tier::Normal => None,
            Tier::Low => Some(D3D12_RESIDENCY_PRIORITY_LOW),
        }
    }
}

/// The tier of memory counted in `pool` at `place` (module comment).
/// `written`: the card may write the resource (a target, a depth texture,
/// unordered access); a heap used whole counts as written. It is asked for
/// the title's texture objects only: one the card only reads is as a
/// streamed texture.
pub(crate) fn tier(pool: Pool, place: Place, written: bool) -> Tier {
    if place == Place::Pc {
        return Tier::Normal;
    }
    match pool {
        Pool::Textures => {
            if written {
                Tier::High
            } else {
                Tier::Normal
            }
        }
        Pool::AliasPool
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::FedHeap
        | Pool::Copies
        | Pool::Bind
        | Pool::RayTracing
        | Pool::Upload => Tier::High,
        Pool::Streamed | Pool::Geometry | Pool::ReadBack => Tier::Normal,
        Pool::Diagnostics => Tier::Low,
    }
}

/// The tier of a heap of placed buffers (`crate::heaps`) at `place`:
/// `kept_empty`, it is empty and kept past its kind's spare, a cache of
/// nothing.
pub(crate) fn pieces_tier(place: Place, kept_empty: bool) -> Tier {
    match (place, kept_empty) {
        (Place::Pc, _) => Tier::Normal,
        (Place::Card, false) => Tier::High,
        (Place::Card, true) => Tier::Low,
    }
}

/// Whether the card may write a resource of `flags`.
fn written(flags: D3D12_RESOURCE_FLAGS) -> bool {
    let writes = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
        | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
        | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    (flags & writes).0 != 0
}

/// What `SIMONE_RESIDENCY_PRIORITY` says: on, unless it is `0`, `off`,
/// `false` or `no`.
fn asked(value: Option<&str>) -> bool {
    let Some(value) = value.map(str::trim) else { return true };
    !["0", "off", "false", "no"].iter().any(|off| value.eq_ignore_ascii_case(off))
}

/// The device's interface with the call, from [`start`]; `None` in it:
/// switched off, or the host has no such interface. Not set: no device was
/// made yet, and nothing is set.
static DEVICE: OnceLock<Option<ID3D12Device1>> = OnceLock::new();

/// The host said it has not the call: none is made any more.
static REFUSED: AtomicBool = AtomicBool::new(false);

/// Priorities set since the start: high, low; calls that failed.
static COUNT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const HIGH: usize = 0;
const LOW: usize = 1;
const FAILED: usize = 2;

/// The host device is made (`crate::host` `create`), before anything is
/// made on it: reads the switch, says what holds, and tells D3D12 Memory
/// Allocator's shim the priority of its heaps of targets (the allocator is
/// made later, at the first texture the title places).
pub(crate) fn start(device: &ID3D12Device) {
    let _ = DEVICE.get_or_init(|| {
        if !asked(std::env::var("SIMONE_RESIDENCY_PRIORITY").ok().as_deref()) {
            tracing::info!(
                "residency priorities: off (SIMONE_RESIDENCY_PRIORITY): the system chooses what \
                 leaves a full card"
            );
            return None;
        }
        let Ok(device1) = device.cast::<ID3D12Device1>() else {
            tracing::info!(
                "residency priorities: the host device has no call for them: none is set"
            );
            return None;
        };
        // SAFETY: a plain call that stores the number for the allocator
        // made later; nothing reads it before the device is made.
        unsafe { simone_d3d12ma_targets_priority(D3D12_RESIDENCY_PRIORITY_HIGH.0) };
        tracing::info!(
            "residency priorities: on. High: targets, depth, the alias pool, frame generation, \
             the fed heap, title memory copies, bind memory, ray tracing, the card's heaps of \
             placed buffers (with the geometry chunks in them). Default: streamed textures. \
             Low: diagnostics, kept empty heaps (SIMONE_RESIDENCY_PRIORITY=0: none is set)"
        );
        Some(device1)
    });
}

/// Whether priorities are set in this run.
pub(crate) fn on() -> bool {
    matches!(DEVICE.get(), Some(Some(_))) && !REFUSED.load(Relaxed)
}

/// `resource`, made committed and counted in `pool` at `place`
/// (`crate::hostmem::committed`), of `flags`, gets its tier's priority.
/// Never for a resource placed in a heap.
pub(crate) fn committed(
    pool: Pool,
    place: Place,
    resource: &ID3D12Resource,
    flags: D3D12_RESOURCE_FLAGS,
) {
    set(resource, tier(pool, place, written(flags)));
}

/// `heap`, used whole by `pool` at `place` (`crate::hostmem::heap`), gets
/// its tier's priority, and with it everything placed in it.
pub(crate) fn heap(pool: Pool, place: Place, heap: &ID3D12Heap) {
    set(heap, tier(pool, place, true));
}

/// `heap`, a heap of placed buffers (`crate::heaps`) at `place`, gets its
/// tier's priority ([`pieces_tier`]): at its making, when it is kept empty
/// past the spare, and when it is the spare or taken again.
pub(crate) fn pieces_heap(heap: &ID3D12Heap, place: Place, kept_empty: bool) {
    set(heap, pieces_tier(place, kept_empty));
}

/// Sets `tier`'s priority for `object`, a heap or a committed resource.
fn set(object: &ID3D12Pageable, tier: Tier) {
    let Some(priority) = tier.priority() else { return };
    let Some(Some(device)) = DEVICE.get() else { return };
    if REFUSED.load(Relaxed) {
        return;
    }
    let objects = [Some(object.clone())];
    let priorities = [priority];
    // SAFETY: one live object and one priority, as the count says.
    match unsafe { device.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) } {
        Ok(()) => {
            COUNT[if tier == Tier::High { HIGH } else { LOW }].fetch_add(1, Relaxed);
        }
        Err(e) => {
            COUNT[FAILED].fetch_add(1, Relaxed);
            if e.code() == E_NOTIMPL || e.code() == E_NOINTERFACE {
                if !REFUSED.swap(true, Relaxed) {
                    tracing::info!(
                        error = %e,
                        "residency priorities: the host has not the call: none is set from now on"
                    );
                }
            } else {
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        error = %e,
                        ?tier,
                        "residency priorities: the host refused one (said once; counted): the \
                         object keeps the priority it had"
                    );
                });
            }
        }
    }
}

/// For the minute line of `crate::heaps`: what was set since the start.
pub(crate) fn text() -> String {
    let c: [u64; 3] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    said(matches!(DEVICE.get(), Some(Some(_))), REFUSED.load(Relaxed), c)
}

/// [`text`]'s words: `on` as the switch and the device say, `refused` by the
/// host later, and the counts (high, low, failed).
fn said(on: bool, refused: bool, count: [u64; 3]) -> String {
    if !on {
        return "residency priorities off".to_owned();
    }
    format!(
        "residency priorities set since the start: high {}, low {}, refused by the host {}{}",
        count[HIGH],
        count[LOW],
        count[FAILED],
        if refused { " (the host has not the call: none is set any more)" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESIDENCY_PRIORITY_MAXIMUM, D3D12_RESIDENCY_PRIORITY_MINIMUM,
        D3D12_RESIDENCY_PRIORITY_NORMAL, D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE,
        D3D12_RESOURCE_FLAG_NONE,
    };

    use super::*;
    use crate::hostmem::POOLS;

    #[test]
    fn the_switch_is_on_unless_it_says_off() {
        assert!(asked(None));
        for on in ["", "1", "on", "true", "yes", "2"] {
            assert!(asked(Some(on)), "{on:?} leaves the priorities on");
        }
        for off in ["0", "off", "OFF", "false", "False", "no", "NO", " 0 ", "off\r\n"] {
            assert!(!asked(Some(off)), "{off:?} turns the priorities off");
        }
    }

    #[test]
    fn the_priorities_are_the_systems_own_and_in_order() {
        let value = |p: D3D12_RESIDENCY_PRIORITY| p.0 as u32;
        let low = value(Tier::Low.priority().unwrap());
        let high = value(Tier::High.priority().unwrap());
        assert_eq!(low, 0x5000_0000);
        assert_eq!(high, 0xa001_0000);
        // Normal sets nothing: the default lies between the two.
        assert_eq!(Tier::Normal.priority(), None);
        assert!(value(D3D12_RESIDENCY_PRIORITY_MINIMUM) < low);
        assert!(low < value(D3D12_RESIDENCY_PRIORITY_NORMAL));
        assert!(value(D3D12_RESIDENCY_PRIORITY_NORMAL) < high);
        // Never the one the system does not promise.
        assert!(high < value(D3D12_RESIDENCY_PRIORITY_MAXIMUM));
    }

    #[test]
    fn memory_in_the_pcs_is_left_alone_whatever_its_pool() {
        for pool in POOLS {
            assert_eq!(tier(pool, Place::Pc, true), Tier::Normal, "{pool:?}");
            assert_eq!(tier(pool, Place::Pc, false), Tier::Normal, "{pool:?}");
        }
    }

    #[test]
    fn on_the_card_the_frames_memory_is_high_streamed_normal_and_diagnostics_low() {
        let high = [
            Pool::AliasPool,
            Pool::FrameGen,
            Pool::Sharpen,
            Pool::FedHeap,
            Pool::Copies,
            Pool::Bind,
            Pool::RayTracing,
            Pool::Upload,
        ];
        let normal = [Pool::Streamed, Pool::Geometry, Pool::ReadBack];
        for pool in high {
            assert_eq!(tier(pool, Place::Card, true), Tier::High, "{pool:?}");
            // Whether the card writes it is asked for the texture objects only.
            assert_eq!(tier(pool, Place::Card, false), Tier::High, "{pool:?}");
        }
        for pool in normal {
            assert_eq!(tier(pool, Place::Card, true), Tier::Normal, "{pool:?}");
            assert_eq!(tier(pool, Place::Card, false), Tier::Normal, "{pool:?}");
        }
        assert_eq!(tier(Pool::Diagnostics, Place::Card, true), Tier::Low);
        // A texture object: high where the card writes it, as a streamed
        // texture where it only reads it.
        assert_eq!(tier(Pool::Textures, Place::Card, true), Tier::High);
        assert_eq!(tier(Pool::Textures, Place::Card, false), Tier::Normal);
        // Every pool has a tier here (a new pool does not compile without one).
        assert_eq!(high.len() + normal.len() + 2, POOLS.len());
    }

    #[test]
    fn a_resource_the_card_writes_is_a_target_a_depth_texture_or_of_unordered_access() {
        assert!(!written(D3D12_RESOURCE_FLAG_NONE));
        assert!(!written(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE));
        assert!(written(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET));
        assert!(written(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL));
        assert!(written(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
        assert!(written(
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE
        ));
    }

    #[test]
    fn a_card_heap_of_placed_buffers_is_high_and_low_while_kept_empty() {
        assert_eq!(pieces_tier(Place::Card, false), Tier::High);
        assert_eq!(pieces_tier(Place::Card, true), Tier::Low);
        assert_eq!(pieces_tier(Place::Pc, false), Tier::Normal);
        assert_eq!(pieces_tier(Place::Pc, true), Tier::Normal);
    }

    #[test]
    fn the_line_says_off_or_the_counts() {
        assert_eq!(said(false, false, [3, 1, 0]), "residency priorities off");
        assert_eq!(
            said(true, false, [412, 3, 0]),
            "residency priorities set since the start: high 412, low 3, refused by the host 0"
        );
        let refused = said(true, true, [0, 0, 1]);
        assert!(refused.ends_with("(the host has not the call: none is set any more)"));
    }

    /// On the PC's own card: the host takes the high and the low priority
    /// for a heap and for a committed buffer. Not run with the others (it
    /// makes a device): `cargo test -p simone-gpu residency -- --ignored`.
    #[test]
    #[ignore = "needs a D3D12 device"]
    fn the_host_takes_both_priorities_for_a_heap_and_a_committed_resource() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_FLAG_NONE,
            D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
            D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_COMMON,
            D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12CreateDevice,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain creation of a device on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("a D3D12 device");
        let device = device.expect("a D3D12 device");
        start(&device);
        assert!(on(), "SIMONE_RESIDENCY_PRIORITY is off, or the device has no ID3D12Device1");
        let before: [u64; 3] = std::array::from_fn(|i| COUNT[i].load(Relaxed));

        let card = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let heap_desc = D3D12_HEAP_DESC {
            SizeInBytes: 64 << 10,
            Properties: card,
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut made: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        unsafe { device.CreateHeap(&heap_desc, &mut made) }.expect("a heap");
        let made = made.expect("a heap");
        // High, then low as a kept empty heap, then high again.
        pieces_heap(&made, Place::Card, false);
        pieces_heap(&made, Place::Card, true);
        pieces_heap(&made, Place::Card, false);

        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 64 << 10,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a committed buffer.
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
        .expect("a committed buffer");
        let buffer = buffer.expect("a committed buffer");
        committed(Pool::Copies, Place::Card, &buffer, desc.Flags);
        committed(Pool::Diagnostics, Place::Card, &buffer, desc.Flags);
        // (A streamed pool's: nothing is set, nothing counted.)
        committed(Pool::Geometry, Place::Card, &buffer, desc.Flags);

        let after: [u64; 3] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
        assert_eq!(after[HIGH] - before[HIGH], 3, "two for the heap, one for the buffer");
        assert_eq!(after[LOW] - before[LOW], 2, "one for the heap, one for the buffer");
        assert_eq!(after[FAILED] - before[FAILED], 0, "the host refused a priority");
    }
}
