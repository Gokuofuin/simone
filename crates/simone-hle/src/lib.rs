//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

/// Asserts a struct's size and field offsets against the Xbox console ABI.
#[cfg(test)]
macro_rules! assert_layout {
    ($t:ty, $size:expr, { $($field:ident: $offset:expr),* $(,)? }) => {{
        assert_eq!(::core::mem::size_of::<$t>(), $size, "size of {}", stringify!($t));
        $(
            assert_eq!(
                ::core::mem::offset_of!($t, $field),
                $offset,
                "{}.{}",
                stringify!($t),
                stringify!($field)
            );
        )*
    }};
}

pub mod detail;
pub mod farlod;
pub mod firstperson;
mod host;
pub mod modules;
pub mod mousehook;
mod registry;
pub mod rainrange;
pub mod runtime;
pub mod settings;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use simone_gpu::bvh;
pub use simone_gpu::cardmem;
pub use simone_gpu::cardzones;
pub use simone_gpu::dlss;
pub use simone_gpu::dlssfg;
pub use simone_gpu::ffx;
pub use simone_gpu::fsr;
pub use simone_gpu::sharpen;
pub use simone_gpu::console;
pub use simone_gpu::copyback;
pub use simone_gpu::descriptor::translate_as_host;
pub use simone_gpu::reflex;
pub use simone_gpu::{fence::wait_on_address, opt_fence_wait};
pub use simone_gpu::antilag;
pub use modules::xmem::alias_pool_pages;
pub use simone_gpu::title_wc_heap;
pub use simone_gpu::wcdemand;
pub use simone_gpu::descriptor::view_slot_freed;
pub use simone_gpu::descriptor::view_slot_freeing;
pub use simone_gpu::heapfeed;
pub use simone_gpu::mips;
pub use simone_gpu::slotfree;
#[cfg(feature = "diagnostics")]
pub use simone_gpu::tableslots;
pub use simone_gpu::rootsize;
pub use simone_gpu::pager;
pub use simone_gpu::pieces;
pub use simone_gpu::streamed;
pub use simone_gpu::tablefill;
pub use simone_gpu::texevents;
pub use simone_gpu::wcheap;

use simone_loader::{ImportResolver, Provenance, Resolution};
use simone_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}
