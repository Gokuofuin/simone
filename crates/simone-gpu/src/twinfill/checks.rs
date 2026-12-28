//! `SIMONE_TWIN_FILL=check`: the proof on the card that no left out fill is
//! missed, in the run itself.
//!
//! In place of the fill the twin is given a pattern, a different value in each
//! texel, and behind the dispatch it is copied into a readback buffer: a texel
//! that still holds its pattern was not written. A texel written with the value
//! that the pattern has there looks the same, so the next check of the texture
//! uses the complement, and a texel counts as not written only when two checks
//! in a row found it so. The first check of each twin is a control: the pattern
//! is copied back with no dispatch between, and every texel must hold it, or
//! the check itself sees nothing.
//!
//! The list marks the buffer behind its copies (`WriteBufferImmediate`, behind
//! all work before it), and the processor compares some frames after it sees
//! the mark. One check of a texture is under way at a time.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

use crate::host::HostList;
use crate::resource::Twin;

const COPY_DEST: u32 = 0x400;
const COPY_SOURCE: u32 = 0x800;
const UNORDERED_ACCESS: u32 = 0x8;

/// Checks under way at a time, and the bytes of the largest texture checked.
const MOST: usize = 16;
const MOST_BYTES: u64 = 16 << 20;
/// Frames between the mark and the compare, and until a list whose mark never
/// comes (it was not submitted) is given up.
const SETTLED: u64 = 4;
const LOST: u64 = 600;
/// Faults written to the log one by one.
const SAID: u64 = 24;

/// What the pattern holds at 32-bit word `i` of the copy buffer, on pass
/// `complement` or not.
fn pattern(i: u64, complement: bool) -> u32 {
    // (A finalizer of a 64-bit hash: no two near words alike.)
    let mut x = i.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    let word = (x ^ (x >> 31)) as u32;
    if complement { !word } else { word }
}

/// Whether the `texel` bytes `at` of a copy buffer hold the pattern.
fn holds_pattern(bytes: &[u8], at: u64, complement: bool) -> bool {
    bytes
        .iter()
        .zip(at..)
        .all(|(&b, at)| b == pattern(at / 4, complement).to_le_bytes()[(at % 4) as usize])
}

/// How one subresource lies in a copy buffer.
#[derive(Clone, Copy, Debug)]
struct Row {
    at: u64,
    pitch: u64,
    bytes: u64,
    count: u64,
}

/// How the subresources a check copies lie in its buffer.
#[derive(Clone)]
struct Lies {
    places: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<Row>,
    texel: u64,
    bytes: u64,
}

/// How the first `count` subresources of a texture lie.
fn lies(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, count: u32) -> Option<Lies> {
    let n = count as usize;
    let mut places = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
    let (mut counts, mut sizes, mut bytes) = (vec![0u32; n], vec![0u64; n], 0u64);
    // SAFETY: a plain query that writes `count` elements of each.
    unsafe {
        device.GetCopyableFootprints(
            desc,
            0,
            count,
            0,
            Some(places.as_mut_ptr()),
            Some(counts.as_mut_ptr()),
            Some(sizes.as_mut_ptr()),
            Some(&mut bytes),
        );
    }
    let width = u64::from(places.first()?.Footprint.Width).max(1);
    if bytes == u64::MAX || sizes[0] == 0 || desc.SampleDesc.Count != 1 {
        return None;
    }
    let rows = places
        .iter()
        .zip(counts.iter().zip(&sizes))
        .map(|(p, (&count, &bytes))| Row {
            at: p.Offset,
            pitch: u64::from(p.Footprint.RowPitch),
            bytes,
            count: u64::from(count),
        })
        .collect();
    Some(Lies {
        places,
        rows,
        texel: sizes[0] / width,
        bytes,
    })
}

/// The texels of `read` that still hold the pattern: how many there are, how
/// many do, and how many of those did in `last` (the bits of the last check,
/// of the other pass), which then holds this check's.
fn unwritten(read: &[u8], lies: &Lies, complement: bool, last: &mut Option<Vec<u64>>) -> [u64; 3] {
    let texel = lies.texel.max(1);
    let all: u64 = lies.rows.iter().map(|r| r.count * r.bytes / texel).sum();
    let mut now = vec![0u64; all.div_ceil(64) as usize];
    let (mut n, mut alike, mut twice) = (0u64, 0, 0);
    for row in &lies.rows {
        for y in 0..row.count {
            let line = row.at + y * row.pitch;
            for at in (line..line + row.bytes).step_by(texel as usize) {
                let Some(bytes) = read.get(at as usize..(at + texel) as usize) else {
                    continue;
                };
                if holds_pattern(bytes, at, complement) {
                    let (word, bit) = ((n / 64) as usize, 1u64 << (n % 64));
                    now[word] |= bit;
                    alike += 1;
                    let before = last
                        .as_ref()
                        .filter(|l| l.len() == now.len())
                        .is_some_and(|l| l[word] & bit != 0);
                    twice += u64::from(before);
                }
                n += 1;
            }
        }
    }
    *last = Some(now);
    [n, alike, twice]
}

/// A mapped buffer in the readback or upload heap.
struct Mapped {
    buffer: ID3D12Resource,
    at: usize,
    bytes: u64,
}

impl Mapped {
    fn make(device: &ID3D12Device, bytes: u64, read: bool) -> Option<Mapped> {
        let (kind, state) = if read {
            (D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)
        } else {
            (D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: kind,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut at = std::ptr::null_mut();
        // SAFETY: plain creation of a buffer the processor sees, mapped as
        // long as it lives.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    state,
                    None,
                    &mut buffer,
                )
                .ok()?;
            buffer.as_ref()?.Map(0, None, Some(&mut at)).ok()?;
        }
        Some(Mapped {
            buffer: buffer?,
            at: at as usize,
            bytes,
        })
    }

    fn read(&self) -> &[u8] {
        // SAFETY: mapped for its size while the buffer lives.
        unsafe { std::slice::from_raw_parts(self.at as *const u8, self.bytes as usize) }
    }

    /// The word that the list writes behind its copies, the last eight bytes.
    fn mark(&self) -> *mut u32 {
        (self.at + self.bytes as usize - 8) as *mut u32
    }

    /// The same word as the card names it.
    fn mark_at(&self) -> u64 {
        // SAFETY: a live buffer.
        unsafe { self.buffer.GetGPUVirtualAddress() + self.bytes - 8 }
    }
}

/// An upload buffer of `bytes` bytes that holds the pattern.
fn pattern_buffer(device: &ID3D12Device, bytes: u64, complement: bool) -> Option<Mapped> {
    let made = Mapped::make(device, bytes, false)?;
    // SAFETY: mapped for its size, and no one else has it yet.
    let words =
        unsafe { std::slice::from_raw_parts_mut(made.at as *mut u32, (bytes / 4) as usize) };
    for (word, i) in words.iter_mut().zip(0..) {
        *word = pattern(i, complement);
    }
    Some(made)
}

/// Records the copy of the first subresources of `texture`, which is
/// in the copy state for it, out of `buffer` (`into` the texture) or into it.
fn copy(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    buffer: &ID3D12Resource,
    lies: &Lies,
    into: bool,
) {
    for (place, index) in lies.places.iter().zip(0..) {
        let whole = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: index,
            },
        };
        let placed = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: *place,
            },
        };
        let (to, from) = if into {
            (&whole, &placed)
        } else {
            (&placed, &whole)
        };
        // SAFETY: an open list and two live resources, the buffer large enough
        // (`lies`).
        unsafe { list.CopyTextureRegion(to, 0, 0, 0, from, None) };
    }
}

/// Records the mark `ticket` behind all that the list has so far.
fn mark(list: &ID3D12GraphicsCommandList, at: u64, ticket: u32) {
    let write = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
        Dest: at,
        Value: ticket,
    };
    // (Without the interface no mark comes, and the check counts as lost.)
    if let Ok(list) = list.cast::<ID3D12GraphicsCommandList2>() {
        // SAFETY: an open list and the mark's place in a live buffer in the copy
        // destination state, as its heap has it for good.
        unsafe {
            list.WriteBufferImmediate(1, &write, Some(&D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT))
        };
    }
}

/// What a check compares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// The pattern copied straight back.
    Control,
    /// The pattern behind the dispatch.
    Written,
}

/// A check under way.
struct Under {
    twin: usize,
    kind: Kind,
    complement: bool,
    buffer: Mapped,
    lies: Lies,
    ticket: u32,
    /// The frame it was recorded in, and the one its mark was first seen in.
    made: u64,
    seen: Option<u64>,
}

/// What is known of one twin's checks.
#[derive(Default)]
struct Known {
    busy: bool,
    control: bool,
    complement: bool,
    last: Option<Vec<u64>>,
    /// Passes that compared it.
    passes: u64,
}

/// All that was compared since the start.
#[derive(Default)]
struct Sums {
    controls: u64,
    controls_bad: u64,
    written: u64,
    texels: u64,
    alike: u64,
    not_written: u64,
    skipped: u64,
    lost: u64,
    said: u64,
}

#[derive(Default)]
struct Checks {
    frame: u64,
    ticket: u32,
    under: Vec<Under>,
    free: Vec<Mapped>,
    known: HashMap<usize, Known>,
    sums: Sums,
}

fn state() -> MutexGuard<'static, Checks> {
    static CHECKS: OnceLock<Mutex<Checks>> = OnceLock::new();
    CHECKS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The two pattern buffers.
fn patterns(device: &ID3D12Device) -> Option<&'static [Mapped; 2]> {
    static MADE: OnceLock<Option<[Mapped; 2]>> = OnceLock::new();
    MADE.get_or_init(|| {
        Some([
            pattern_buffer(device, MOST_BYTES, false)?,
            pattern_buffer(device, MOST_BYTES, true)?,
        ])
    })
    .as_ref()
}

impl Checks {
    /// A free readback buffer of at least `bytes` bytes and the mark, unmarked.
    fn buffer(&mut self, device: &ID3D12Device, bytes: u64) -> Option<Mapped> {
        let bytes = bytes.next_multiple_of(256) + 256;
        let buffer = match self.free.iter().position(|b| b.bytes >= bytes) {
            Some(at) => self.free.swap_remove(at),
            None => Mapped::make(device, bytes, true)?,
        };
        // SAFETY: inside the mapping; the card's last write to it was seen.
        unsafe { buffer.mark().write_volatile(0) };
        Some(buffer)
    }

    /// A check of `twin` begins, if there is room and none of it is under way.
    fn begin(&mut self, device: &ID3D12Device, twin: usize, bytes: u64) -> Option<Mapped> {
        let busy = self.known.entry(twin).or_default().busy;
        if busy || self.under.len() >= MOST || bytes > MOST_BYTES {
            self.sums.skipped += 1;
            return None;
        }
        self.buffer(device, bytes)
    }

    fn under_way(
        &mut self,
        twin: usize,
        kind: Kind,
        complement: bool,
        buffer: Mapped,
        lies: Lies,
    ) -> u32 {
        self.ticket = self.ticket.wrapping_add(1).max(1);
        let (ticket, made) = (self.ticket, self.frame);
        self.known.entry(twin).or_default().busy = true;
        self.under.push(Under {
            twin,
            kind,
            complement,
            buffer,
            lies,
            ticket,
            made,
            seen: None,
        });
        ticket
    }

    /// Compares `u`, whose copies are there.
    fn compare(&mut self, u: &Under) {
        let known = self.known.entry(u.twin).or_default();
        known.busy = false;
        let sums = &mut self.sums;
        let read = u.buffer.read();
        let fault = match u.kind {
            Kind::Control => {
                let [all, alike, _] = unwritten(read, &u.lies, u.complement, &mut None);
                known.control = true;
                sums.controls += 1;
                sums.controls_bad += u64::from(alike != all);
                (alike != all).then_some((
                    "the control does not hold the pattern",
                    all - alike,
                    all,
                ))
            }
            Kind::Written => {
                let [all, alike, twice] = unwritten(read, &u.lies, u.complement, &mut known.last);
                known.complement = !u.complement;
                known.passes += 1;
                sums.written += 1;
                sums.texels += all;
                sums.alike += alike;
                sums.not_written += twice;
                (twice > 0).then_some(("texels that the program did not write", twice, all))
            }
        };
        if let Some((what, bad, all)) = fault
            && sums.said < SAID
        {
            sums.said += 1;
            let of = u
                .lies
                .places
                .first()
                .map(|p| [p.Footprint.Width, p.Footprint.Height]);
            tracing::warn!(
                bad,
                texels = all,
                size = ?of.unwrap_or_default(),
                parts = u.lies.places.len(),
                "twin fill check: {what}"
            );
        }
    }
}

/// A check that waits for its dispatch.
pub(super) struct Ticket {
    buffer: Mapped,
    lies: Lies,
    complement: bool,
}

/// How a twin's one plane lies in a copy buffer.
fn lies_of(device: &ID3D12Device, twin: &Twin) -> Option<Lies> {
    let [mips, slices, _] = twin.colour.shape();
    // SAFETY: a live texture.
    lies(
        device,
        &unsafe { twin.colour.texture.GetDesc() },
        mips * slices,
    )
}

/// Ahead of the dispatch that writes all of `twin`: it is given the pattern.
/// Nothing for the first check of a twin, which is the control.
pub(super) fn ahead(list: &HostList, twin: &Arc<Twin>) -> Option<Ticket> {
    let device = &crate::host::host()?.device;
    let lies = lies_of(device, twin)?;
    let patterns = patterns(device)?;
    let key = Arc::as_ptr(twin) as usize;
    let (buffer, control, complement) = {
        let mut state = state();
        let buffer = state.begin(device, key, lies.bytes)?;
        let known = state.known.entry(key).or_default();
        let (control, complement) = (!known.control, known.complement);
        if !control {
            // (Taken until `behind` says so, or the dispatch is not recorded.)
            known.busy = true;
        }
        (buffer, control, complement)
    };
    let pattern = &patterns[usize::from(complement)];
    crate::cardzones::own(list, "layer: check of the twins");
    list.own_use(&twin.colour, COPY_DEST);
    copy(
        &list.list,
        &twin.colour.texture,
        &pattern.buffer,
        &lies,
        true,
    );
    let ticket = Ticket {
        buffer,
        lies,
        complement,
    };
    if control {
        end(list, twin, ticket, Kind::Control);
        return None;
    }
    list.own_use(&twin.colour, UNORDERED_ACCESS);
    Some(ticket)
}

/// Behind that dispatch: the twin is copied back.
pub(super) fn behind(list: &HostList, twin: &Arc<Twin>, ticket: Ticket) {
    crate::cardzones::own(list, "layer: check of the twins");
    end(list, twin, ticket, Kind::Written);
}

/// That dispatch was not recorded: `twin` can be checked again, with its next.
pub(super) fn given_up(twin: &Arc<Twin>, ticket: Ticket) {
    let mut state = state();
    state.free.push(ticket.buffer);
    state
        .known
        .entry(Arc::as_ptr(twin) as usize)
        .or_default()
        .busy = false;
}

/// The twin into the readback buffer, the mark, and the twin back.
fn end(list: &HostList, twin: &Arc<Twin>, ticket: Ticket, kind: Kind) {
    let Ticket {
        buffer,
        lies,
        complement,
    } = ticket;
    list.own_use(&twin.colour, COPY_SOURCE);
    copy(
        &list.list,
        &twin.colour.texture,
        &buffer.buffer,
        &lies,
        false,
    );
    list.own_use(&twin.colour, UNORDERED_ACCESS);
    list.keep(&buffer.buffer);
    let at = buffer.mark_at();
    let number = state().under_way(Arc::as_ptr(twin) as usize, kind, complement, buffer, lies);
    mark(&list.list, at, number);
}

/// At each frame presented: the first check whose copies are there is compared,
/// and those that will never be are given up.
pub(super) fn frame() {
    let mut state = state();
    state.frame += 1;
    let frame = state.frame;
    let mut ready = None;
    let mut lost = Vec::new();
    for (i, u) in state.under.iter_mut().enumerate() {
        // SAFETY: inside the mapping of a live buffer.
        if u.seen.is_none() && unsafe { u.buffer.mark().read_volatile() } == u.ticket {
            u.seen = Some(frame);
        }
        match u.seen {
            Some(seen) if frame >= seen + SETTLED => ready = ready.or(Some(i)),
            None if frame >= u.made + LOST => lost.push(i),
            _ => {}
        }
    }
    if let Some(i) = ready {
        let u = state.under.remove(i);
        state.compare(&u);
        state.free.push(u.buffer);
        return;
    }
    // (Their buffers are not used again: the list may still run.)
    for i in lost.into_iter().rev() {
        let u = state.under.remove(i);
        state.known.entry(u.twin).or_default().busy = false;
        state.sums.lost += 1;
    }
}

/// The line of the checks behind each window's.
pub(super) fn line() {
    let state = state();
    let s = &state.sums;
    let compared: Vec<u64> = state
        .known
        .values()
        .map(|k| k.passes)
        .filter(|&p| p > 0)
        .collect();
    let good = s.controls_bad == 0 && s.not_written == 0;
    tracing::info!(
        "twin fill check, since the start: {}; {} textures checked, the least {} times; written whole: {} checks, {} texels, \
         {} looked unwritten once, {} NOT WRITTEN; {} controls, {} bad; \
         {} checks skipped, {} lost, {} under way",
        if good { "no fault" } else { "FAULTS" },
        compared.len(),
        compared.iter().min().copied().unwrap_or(0),
        s.written,
        s.texels,
        s.alike,
        s.not_written,
        s.controls,
        s.controls_bad,
        s.skipped,
        s.lost,
        state.under.len(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R32_TYPELESS,
    };

    /// A copy buffer of two slices of 5 x 3 texels of 2 bytes, rows 16 bytes
    /// apart.
    fn small() -> Lies {
        let row = |at| Row {
            at,
            pitch: 16,
            bytes: 10,
            count: 3,
        };
        Lies {
            places: Vec::new(),
            rows: vec![row(0), row(48)],
            texel: 2,
            bytes: 96,
        }
    }

    fn filled(bytes: usize, complement: bool) -> Vec<u8> {
        (0..bytes as u64 / 4)
            .flat_map(|i| pattern(i, complement).to_le_bytes())
            .collect()
    }

    #[test]
    fn a_pattern_copied_straight_back_is_all_unwritten() {
        for complement in [false, true] {
            let mut last = None;
            let read = filled(96, complement);
            assert_eq!(
                unwritten(&read, &small(), complement, &mut last),
                [30, 30, 0]
            );
            // The other pass does not see this one's.
            assert_eq!(unwritten(&read, &small(), !complement, &mut last)[1], 0);
        }
    }

    #[test]
    fn a_hole_is_found_by_two_checks_and_a_chance_value_is_not() {
        let lies = small();
        let mut last = None;
        // The program writes 0x1234 everywhere but texel (2, 1) of slice 1.
        let hole = 48 + 16 + 4;
        // The first pattern's value at texel (0, 0) of slice 0 by chance.
        let chance = [0, 1].map(|i| pattern(0, false).to_le_bytes()[i]);
        let mut found = Vec::new();
        for complement in [false, true, false] {
            let mut read = 0x1234u16.to_le_bytes().repeat(48);
            read[..2].copy_from_slice(&chance);
            read[hole..hole + 2].copy_from_slice(&filled(96, complement)[hole..hole + 2]);
            found.push(unwritten(&read, &lies, complement, &mut last));
        }
        assert_eq!(found, [[30, 2, 0], [30, 1, 1], [30, 2, 1]]);
    }

    /// The whole way on the card: the pattern into a texture array, a write of
    /// all of it or of all but one block, back, the mark, the compare.
    #[test]
    fn the_card_shows_what_was_not_written() {
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain creation of a device.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
            return;
        }
        let device = device.unwrap();
        for format in [DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R32_TYPELESS] {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 100,
                Height: 64,
                DepthOrArraySize: 3,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            // SAFETY: plain creation and recording on a device of our own, each
            // object alive until the fence is reached.
            unsafe {
                let mut texture: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut texture,
                    )
                    .expect("a texture");
                let texture = texture.unwrap();
                let lies = lies(&device, &desc, 3).expect("a layout");
                assert_eq!(lies.rows.len(), 3);
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
                    .expect("a queue");
                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .expect("an allocator");
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .expect("a list");
                let written = Mapped::make(&device, lies.bytes, false).expect("an upload buffer");
                std::ptr::write_bytes(written.at as *mut u8, 0x5a, written.bytes as usize);
                let bytes = lies.bytes.next_multiple_of(256) + 256;
                let mut kept = Vec::new();
                // (complement, slices written): the control, all, all, then two
                // checks with the last slice left out.
                let rounds = [(false, 0), (false, 3), (true, 3), (false, 2), (true, 2)];
                for (ticket, &(complement, slices)) in (1..).zip(&rounds) {
                    let from = pattern_buffer(&device, bytes, complement).expect("a pattern");
                    let back = Mapped::make(&device, bytes, true).expect("a readback buffer");
                    copy(&list, &texture, &from.buffer, &lies, true);
                    let mut some = lies.clone();
                    some.places.truncate(slices);
                    copy(&list, &texture, &written.buffer, &some, true);
                    let to = |a, b| crate::host::transition(&texture, a, b);
                    list.ResourceBarrier(&[to(
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    copy(&list, &texture, &back.buffer, &lies, false);
                    list.ResourceBarrier(&[to(
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                    mark(&list, back.mark_at(), ticket);
                    kept.push((from, back));
                }
                list.Close().expect("a closed list");
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                let fence: ID3D12Fence = device
                    .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                    .expect("a fence");
                queue.Signal(&fence, 1).expect("a signal");
                let event: HANDLE = CreateEventW(None, false, false, None).expect("an event");
                fence.SetEventOnCompletion(1, event).expect("a wait");
                WaitForSingleObject(event, 20_000);
                assert_eq!(fence.GetCompletedValue(), 1);
                let all = 100 * 64 * 3;
                let mut last = None;
                let mut found = Vec::new();
                for (ticket, (&(complement, slices), (_, back))) in
                    (1..).zip(rounds.iter().zip(&kept))
                {
                    assert_eq!(back.mark().read_volatile(), ticket);
                    let mut none = None;
                    let last = if slices == 0 { &mut none } else { &mut last };
                    found.push(unwritten(back.read(), &lies, complement, last));
                }
                let slice = 100 * 64;
                assert_eq!(found[0], [all, all, 0], "the control");
                assert!(found[1][1] < 20 && found[1][2] == 0, "{found:?}");
                assert!(found[2][1] < 20 && found[2][2] == 0, "{found:?}");
                assert!(
                    (slice..slice + 20).contains(&found[3][1]) && found[3][2] < 20,
                    "{found:?}"
                );
                assert_eq!(found[4][2], slice, "{found:?}");
            }
        }
    }
}
