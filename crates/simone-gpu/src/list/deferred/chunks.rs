//! Where the stream of a list may be cut into chunks, and what a chunk starts
//! from (`SIMONE_DEFER_RECORD=chunks`, [`super`]).
//!
//! A chunk is a range of the stream that a pool thread makes on a host list
//! of its own, with a draw state of its own that holds nothing. That state
//! must be the one the title had at the start of the range, so the chunk
//! begins with commands that set it ([`Chunk::prefix`]): the last command of
//! each kind (and of each root parameter) among those before the range. Each
//! is made as the title's own call is made, so the host list is given what a
//! draw needs of it (the targets, the viewports) as it is when the title
//! sets it. [`Carry`] follows the stream from its start and keeps what the
//! state would hold. It follows the rules of the draw state's setters
//! (`crate::draw::State`):
//!
//! * the heaps, the pipeline, the topology, the targets, the viewports, the
//!   scissors, the blend factor, the stencil reference, the depth bounds, the
//!   index view: the last call. A viewport, scissor, or blend factor call
//!   with nothing leaves the state as a new one has it, so it is not carried;
//! * the quad sample mask: the last call since the last pipeline (a pipeline
//!   puts the mask back);
//! * the vertex views: the last view set in each of the 32 slots, until a
//!   call clears it;
//! * a root parameter: what binds it last. A table, what the title's fill of
//!   it said (the layout), with a repeat of the same table with no fill
//!   keeping the layout, as `set_table` keeps it. A view. Root constants: all
//!   the words set since the parameter was last given another kind of
//!   argument, as one call (the stream's arena takes the words). The table a
//!   parameter was last bound to stays known after a view or constants
//!   replace it, as the state keeps it, so a table is carried first and the
//!   argument after it;
//! * the upload blocks the list handed out: all of them;
//! * the scope and the render phase of the title.
//!
//! A chunk that starts from the pipeline the list started with (no call in
//! the commands before it) gets it from the list's state at the close.
//!
//! Where a cut may be: after a draw-type command (a draw, a dispatch, an
//! indirect execution), when the chunk has the size asked for and at least
//! half of that many such commands remain, and when no query is open (a begin
//! without its end: the query's host list goes on in the next part only for a
//! cut at a wait, `crate::query::hand_over`, and the commands that follow
//! cannot be made before the ones that came earlier). The title's own
//! barriers stay where they are: the host lists of the chunks are submitted
//! in order, so a chunk's first use of a texture takes the layout the chunks
//! before it left (`crate::barriers`, the module header).

use super::{Cmd, Stream};
use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use crate::object::This;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// A range of the stream, and the commands that make the state it starts
/// from (none for the first).
pub(in crate::list) struct Chunk {
    pub(in crate::list) from: usize,
    pub(in crate::list) to: usize,
    pub(in crate::list) prefix: Vec<Cmd>,
}

/// A command that draws or dispatches.
pub(super) fn is_draw(cmd: &Cmd) -> bool {
    matches!(
        cmd,
        Cmd::Draw { .. }
            | Cmd::DrawIndexed { .. }
            | Cmd::Dispatch { .. }
            | Cmd::DispatchMesh { .. }
            | Cmd::Indirect { .. }
    )
}

/// What binds one root parameter, as the state holds it.
#[derive(Default)]
enum Argument {
    #[default]
    None,
    Table,
    /// A root view: its address and the size the setter stored.
    View(u64, u64),
    /// Root constants: the words are the slot's [`Slot::words`].
    Constants,
}

/// A root parameter: the table last bound there, with the fill's layout (the
/// state's `SlotTable`), and the argument it holds now.
#[derive(Default)]
struct Slot {
    table: Option<(u64, u64)>,
    argument: Argument,
    /// The words of [`Argument::Constants`]. Read only while the argument is
    /// that, and emptied when it becomes that. The room is kept.
    words: Vec<u32>,
}

/// The targets set last: the handles, the depth handle and the views they
/// named when they were set (one for each handle, then the depth view's).
#[derive(Default)]
struct Targets {
    handles: Vec<u64>,
    depth: u64,
    records: Vec<Option<RtvRecord>>,
}

/// The upload blocks a carry keeps room for between recordings.
const KEEP_UPLOADS: usize = 1024;

/// What the state holds after the commands seen so far. It owns what it
/// keeps (no word of a stream's arena), so that it can start the next stream
/// of a list that is cut while the title records
/// (`SIMONE_DEFER_RECORD=stream`).
pub(super) struct Carry {
    scope: Option<Cmd>,
    phase: Option<Cmd>,
    /// The heaps, if `heaps_set` says that a call set them.
    heaps: Vec<usize>,
    heaps_set: bool,
    pipeline: Option<usize>,
    quad: Option<u64>,
    topology: Option<u32>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<(f32, f32)>,
    index: Option<IndexView>,
    /// The targets, if `targets_set` says that a call set them.
    targets: Targets,
    targets_set: bool,
    vertex: [Option<VertexView>; 32],
    /// Graphics, compute.
    slots: [Vec<Slot>; 2],
    /// The blocks the list handed out, each with a length: start, length.
    uploads: Vec<(u64, u64)>,
    /// Queries begun and not ended: heap, kind, index.
    open: Vec<(usize, u32, u32)>,
}

impl Carry {
    pub(super) fn new() -> Self {
        Carry {
            scope: None,
            phase: None,
            heaps: Vec::new(),
            heaps_set: false,
            pipeline: None,
            quad: None,
            topology: None,
            viewports: Vec::new(),
            scissors: Vec::new(),
            blend: None,
            stencil: None,
            depth_bounds: None,
            index: None,
            targets: Targets::default(),
            targets_set: false,
            vertex: [None; 32],
            slots: [Vec::new(), Vec::new()],
            uploads: Vec::new(),
            open: Vec::new(),
        }
    }

    /// Makes it give what a new one gives, with the room of its vectors kept
    /// (`SIMONE_CARRY_KEPT`). (Named field by field, so that a new field
    /// cannot be forgotten.)
    pub(super) fn clear(&mut self) {
        let Carry {
            scope,
            phase,
            heaps,
            heaps_set,
            pipeline,
            quad,
            topology,
            viewports,
            scissors,
            blend,
            stencil,
            depth_bounds,
            index,
            targets,
            targets_set,
            vertex,
            slots,
            uploads,
            open,
        } = self;
        (*scope, *phase, *pipeline, *quad) = (None, None, None, None);
        (*topology, *blend, *stencil, *depth_bounds, *index) = (None, None, None, None, None);
        (*heaps_set, *targets_set) = (false, false);
        heaps.clear();
        viewports.clear();
        scissors.clear();
        targets.handles.clear();
        targets.records.clear();
        targets.depth = 0;
        *vertex = [None; 32];
        // (A slot with no table and no argument puts nothing in a prefix, as
        // a slot that is not there.)
        for slot in slots.iter_mut().flatten() {
            slot.table = None;
            slot.argument = Argument::None;
        }
        uploads.clear();
        uploads.shrink_to(KEEP_UPLOADS);
        open.clear();
    }

    /// Whether a query is begun and not ended.
    pub(super) fn query_open(&self) -> bool {
        !self.open.is_empty()
    }

    fn slot(&mut self, compute: bool, slot: u32) -> &mut Slot {
        let slots = &mut self.slots[usize::from(compute)];
        if slots.len() <= slot as usize {
            slots.resize_with(slot as usize + 1, Slot::default);
        }
        &mut slots[slot as usize]
    }

    /// The command `cmd` of `stream` was made.
    pub(super) fn note(&mut self, stream: &Stream, cmd: Cmd) {
        match cmd {
            Cmd::Scope(_) => self.scope = Some(cmd),
            Cmd::Phase(_) => self.phase = Some(cmd),
            Cmd::Heaps { n, at } => {
                self.heaps.clear();
                self.heaps
                    .extend_from_slice(stream.get::<usize>(at, n as usize));
                self.heaps_set = true;
            }
            Cmd::Pipeline(pipeline) => {
                self.pipeline = Some(pipeline);
                self.quad = None;
            }
            Cmd::QuadMask(mask) => self.quad = Some(mask),
            Cmd::Topology(topology) => self.topology = Some(topology),
            Cmd::Viewports { n, at } => {
                self.viewports.clear();
                self.viewports
                    .extend_from_slice(stream.get::<D3D12_VIEWPORT>(at, n as usize));
            }
            Cmd::Scissors { n, at } => {
                self.scissors.clear();
                self.scissors
                    .extend_from_slice(stream.get::<RECT>(at, n as usize));
            }
            Cmd::BlendFactor { at } => {
                self.blend = at.map(|at| stream.get::<[f32; 4]>(at, 1)[0]);
            }
            Cmd::StencilRef(reference) => self.stencil = Some(reference),
            Cmd::DepthBounds { min, max } => self.depth_bounds = Some((min, max)),
            Cmd::IndexBuffer { at } => {
                self.index = at.map(|at| stream.get::<IndexView>(at, 1)[0]);
            }
            Cmd::Targets {
                n,
                at,
                depth,
                records,
            } => {
                let records = &stream.records[records as usize..=records as usize + n as usize];
                self.targets.handles.clear();
                self.targets
                    .handles
                    .extend_from_slice(stream.get::<u64>(at, n as usize));
                self.targets.depth = depth;
                self.targets.records.clear();
                self.targets.records.extend_from_slice(records);
                self.targets_set = true;
            }
            Cmd::VertexBuffers { start, n, at } => {
                let views = stream.get::<VertexView>(at, n as usize);
                for (i, view) in views.iter().enumerate() {
                    if let Some(slot) = self.vertex.get_mut(start as usize + i) {
                        *slot = Some(*view);
                    }
                }
            }
            Cmd::ClearVertexBuffers { start, n } => {
                for slot in self.vertex.iter_mut().skip(start as usize).take(n as usize) {
                    *slot = None;
                }
            }
            Cmd::Table {
                compute,
                slot,
                handle,
                layout,
            } => {
                let at = self.slot(compute, slot);
                // As `State::set_table`: a table with a fill is new; the one
                // the slot had, with no fill, is what it was; another has
                // no fill's layout.
                if layout != 0 || at.table.map(|(h, _)| h) != Some(handle) {
                    at.table = Some((handle, layout));
                }
                at.argument = Argument::Table;
            }
            Cmd::View {
                compute,
                slot,
                address,
                size,
            } => self.slot(compute, slot).argument = Argument::View(address, size),
            Cmd::Constants {
                compute,
                slot,
                offset,
                n,
                at,
            } => {
                let values = stream.get::<u32>(at, n as usize);
                let at = self.slot(compute, slot);
                if !matches!(at.argument, Argument::Constants) {
                    at.words.clear();
                    at.argument = Argument::Constants;
                }
                let end = offset as usize + values.len();
                if at.words.len() < end {
                    at.words.resize(end, 0);
                }
                at.words[offset as usize..end].copy_from_slice(values);
            }
            Cmd::UploadBlock { at, len } => {
                if len > 0 {
                    self.uploads.push((at, len));
                }
            }
            Cmd::BeginQuery { heap, kind, index } => self.open.push((heap, kind, index)),
            Cmd::EndQuery { heap, kind, index } => {
                if let Some(at) = self.open.iter().position(|&q| q == (heap, kind, index)) {
                    self.open.remove(at);
                }
            }
            _ => {}
        }
    }

    /// The commands that set the state a chunk starts from, with what they
    /// name in the arena of `stream` (a stream of its own or the one the
    /// commands came from). With `pin`, a heap and a pipeline are held by the
    /// stream ([`Stream::pin`]) until it is cleared: a stream of its own may
    /// be made after the stream that first held them is. (The stream the
    /// commands came from holds them.)
    pub(super) fn prefix(&self, stream: &mut Stream, pin: bool) -> Vec<Cmd> {
        let mut out: Vec<Cmd> = Vec::new();
        self.prefix_into(stream, pin, &mut out);
        out
    }

    /// [`Carry::prefix`], the commands added to `out`.
    pub(super) fn prefix_into(&self, stream: &mut Stream, pin: bool, out: &mut Vec<Cmd>) {
        out.extend(self.scope);
        out.extend(self.phase);
        if self.heaps_set {
            let at = stream.put(&self.heaps);
            for &heap in self.heaps.iter().filter(|_| pin) {
                stream.pin(heap as This);
            }
            out.push(Cmd::Heaps {
                n: self.heaps.len() as u32,
                at,
            });
        }
        if let Some(pipeline) = self.pipeline {
            if pin {
                stream.pin(pipeline as This);
            }
            out.push(Cmd::Pipeline(pipeline));
        }
        out.extend(self.quad.map(Cmd::QuadMask));
        for compute in [false, true] {
            for (slot, at) in self.slots[usize::from(compute)].iter().enumerate() {
                let slot = slot as u32;
                if let Some((handle, layout)) = at.table {
                    out.push(Cmd::Table {
                        compute,
                        slot,
                        handle,
                        layout,
                    });
                }
                match &at.argument {
                    Argument::View(address, size) => out.push(Cmd::View {
                        compute,
                        slot,
                        address: *address,
                        size: *size,
                    }),
                    Argument::Constants => {
                        let n = at.words.len() as u32;
                        let at = stream.put(&at.words);
                        out.push(Cmd::Constants {
                            compute,
                            slot,
                            offset: 0,
                            n,
                            at,
                        });
                    }
                    Argument::None | Argument::Table => {}
                }
            }
        }
        if let Some(view) = self.index {
            let at = stream.put_one(view);
            out.push(Cmd::IndexBuffer { at: Some(at) });
        }
        // Runs of views set in neighbouring slots, one call each.
        let mut start = 0;
        while start < self.vertex.len() {
            if self.vertex[start].is_none() {
                start += 1;
                continue;
            }
            let end = (start..self.vertex.len())
                .find(|&i| self.vertex[i].is_none())
                .unwrap_or(self.vertex.len());
            // (All slots of the run hold a view.)
            let mut views = [VertexView::default(); 32];
            let n = end - start;
            for (to, view) in views
                .iter_mut()
                .zip(self.vertex[start..end].iter().flatten())
            {
                *to = *view;
            }
            let at = stream.put(&views[..n]);
            out.push(Cmd::VertexBuffers {
                start: start as u32,
                n: n as u32,
                at,
            });
            start = end;
        }
        out.extend(
            self.uploads
                .iter()
                .map(|&(at, len)| Cmd::UploadBlock { at, len }),
        );
        out.extend(self.topology.map(Cmd::Topology));
        if self.targets_set {
            let targets = &self.targets;
            let at = stream.put(&targets.handles);
            let records = stream.records.len() as u32;
            stream.records.extend_from_slice(&targets.records);
            out.push(Cmd::Targets {
                n: targets.handles.len() as u32,
                at,
                depth: targets.depth,
                records,
            });
        }
        if !self.viewports.is_empty() {
            let at = stream.put(&self.viewports);
            out.push(Cmd::Viewports {
                n: self.viewports.len() as u32,
                at,
            });
        }
        if !self.scissors.is_empty() {
            let at = stream.put(&self.scissors);
            out.push(Cmd::Scissors {
                n: self.scissors.len() as u32,
                at,
            });
        }
        if let Some(factor) = self.blend {
            let at = stream.put_one(factor);
            out.push(Cmd::BlendFactor { at: Some(at) });
        }
        out.extend(self.stencil.map(Cmd::StencilRef));
        out.extend(
            self.depth_bounds
                .map(|(min, max)| Cmd::DepthBounds { min, max }),
        );
    }
}

/// The chunks `stream` is cut into for chunks of `size` draw-type commands,
/// when it is cut at least once.
pub(super) fn plan(stream: &mut Stream, size: usize) -> Option<Vec<Chunk>> {
    let total = stream.cmds.iter().filter(|c| is_draw(c)).count();
    // A last chunk of less than half the size is not worth a job.
    let least = size.div_ceil(2);
    if total < size + least {
        return None;
    }
    let mut carry = Carry::new();
    let mut chunks: Vec<Chunk> = Vec::new();
    let (mut from, mut prefix) = (0, Vec::new());
    let (mut since, mut seen) = (0, 0);
    for i in 0..stream.cmds.len() {
        let cmd = stream.cmds[i];
        carry.note(stream, cmd);
        if !is_draw(&cmd) {
            continue;
        }
        since += 1;
        seen += 1;
        if since >= size && total - seen >= least && !carry.query_open() {
            chunks.push(Chunk {
                from,
                to: i + 1,
                prefix: std::mem::take(&mut prefix),
            });
            from = i + 1;
            prefix = carry.prefix(stream, false);
            since = 0;
        }
    }
    if chunks.is_empty() {
        return None;
    }
    chunks.push(Chunk {
        from,
        to: stream.cmds.len(),
        prefix,
    });
    Some(chunks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::{IndexView, State};
    use crate::object::This;

    const DRAW: Cmd = Cmd::Draw {
        vertices: 3,
        instances: 1,
        first: 0,
        first_instance: 0,
    };

    /// The calls of the title that the state keeps without a host list,
    /// made on `state` as the replay makes them.
    fn make(state: &mut State, s: &Stream, cmd: Cmd) {
        match cmd {
            Cmd::Pipeline(p) => state.set_pipeline(p as This),
            Cmd::QuadMask(mask) => state.set_quad_mask(mask),
            Cmd::Heaps { .. } => state.set_heaps(&[]),
            Cmd::Table {
                compute,
                slot,
                handle,
                layout,
            } => {
                crate::tablefill::put_note(if layout != 0 {
                    (handle, layout)
                } else {
                    (0, 0)
                });
                state.set_table(compute, slot, handle);
                crate::tablefill::put_note((0, 0));
            }
            Cmd::Constants {
                compute,
                slot,
                offset,
                n,
                at,
            } => state.set_constants(compute, slot, s.get::<u32>(at, n as usize), offset),
            Cmd::View {
                compute,
                slot,
                address,
                size,
            } => state.set_view(compute, slot, address, size),
            Cmd::IndexBuffer { at } => {
                state.set_index_buffer(at.map(|at| &s.get::<IndexView>(at, 1)[0]))
            }
            Cmd::VertexBuffers { start, n, at } => {
                state.set_vertex_buffers(start, s.get::<VertexView>(at, n as usize))
            }
            Cmd::ClearVertexBuffers { start, n } => state.clear_vertex_buffers(start, n),
            Cmd::UploadBlock { at, len } => state.upload_block(at, len),
            _ => {}
        }
    }

    /// A recording that sets all the kinds of state, over and over, with
    /// draws between.
    fn recording() -> Stream {
        let mut s = Stream::default();
        recording_into(&mut s, [0x10, 0x20, 0x30], &mut |s, cmd| s.cmds.push(cmd));
        s
    }

    /// [`recording`], each command given to `push` with the stream it names
    /// its arrays in, as a title that calls and a stream that notes them.
    fn recording_into(
        s: &mut Stream,
        pipelines: [usize; 3],
        push: &mut dyn FnMut(&mut Stream, Cmd),
    ) {
        let table = |s: &mut Stream,
                     push: &mut dyn FnMut(&mut Stream, Cmd),
                     compute,
                     slot,
                     handle,
                     layout| {
            push(
                s,
                Cmd::Table {
                    compute,
                    slot,
                    handle,
                    layout,
                },
            )
        };
        push(s, Cmd::Scope(Some("lights")));
        push(s, Cmd::Heaps { n: 0, at: 0 });
        push(s, Cmd::Pipeline(pipelines[0]));
        push(s, Cmd::QuadMask(5));
        table(s, push, false, 0, 0x1000, 0x77);
        table(s, push, false, 1, 0x2000, 0);
        let at = s.put(&[1u32, 2]);
        push(
            s,
            Cmd::Constants {
                compute: false,
                slot: 2,
                offset: 0,
                n: 2,
                at,
            },
        );
        let at = s.put(&[9u32]);
        push(
            s,
            Cmd::Constants {
                compute: false,
                slot: 2,
                offset: 3,
                n: 1,
                at,
            },
        );
        push(
            s,
            Cmd::View {
                compute: false,
                slot: 3,
                address: 0xabc,
                size: 16,
            },
        );
        push(s, DRAW);
        push(s, DRAW);
        // The same table with no fill keeps what it had; a view replaces the
        // table at slot 1 and the state keeps the table known.
        table(s, push, false, 0, 0x1000, 0);
        push(
            s,
            Cmd::View {
                compute: false,
                slot: 1,
                address: 0x500,
                size: 0,
            },
        );
        let at = s.put(&[7u32; 4]);
        push(
            s,
            Cmd::Constants {
                compute: true,
                slot: 0,
                offset: 0,
                n: 4,
                at,
            },
        );
        table(s, push, true, 2, 0x3000, 0);
        let views = [
            VertexView::test(0x100, 64, 16),
            VertexView::test(0x200, 32, 8),
        ];
        let at = s.put(&views);
        push(s, Cmd::VertexBuffers { start: 0, n: 2, at });
        let at = s.put(&[VertexView::test(0x300, 8, 4)]);
        push(s, Cmd::VertexBuffers { start: 5, n: 1, at });
        push(s, Cmd::ClearVertexBuffers { start: 1, n: 1 });
        let at = s.put(&[IndexView::test(0x400, 128, 57)]);
        push(s, Cmd::IndexBuffer { at: Some(at) });
        push(
            s,
            Cmd::UploadBlock {
                at: 0x9000,
                len: 64,
            },
        );
        push(s, Cmd::UploadBlock { at: 0x9100, len: 0 });
        push(
            s,
            Cmd::UploadBlock {
                at: 0xa000,
                len: 32,
            },
        );
        push(s, Cmd::Topology(4));
        push(s, DRAW);
        push(s, DRAW);
        // A pipeline puts the quad mask back.
        push(s, Cmd::Pipeline(pipelines[1]));
        push(s, DRAW);
        push(s, Cmd::QuadMask(9));
        push(s, Cmd::Phase(Some(3)));
        push(s, DRAW);
        push(s, Cmd::Pipeline(pipelines[2]));
        push(s, Cmd::Topology(5));
        push(s, Cmd::Viewports { n: 1, at: 0 });
        push(s, Cmd::Scissors { n: 0, at: 0 });
        push(s, Cmd::StencilRef(2));
        // Slot 0 is bound to another table with a fill, and slot 2 to a
        // table with none.
        table(s, push, false, 0, 0x4000, 0x88);
        let at = s.put(&[3u32; 2]);
        push(
            s,
            Cmd::Constants {
                compute: false,
                slot: 3,
                offset: 1,
                n: 2,
                at,
            },
        );
        for _ in 0..5 {
            push(s, DRAW);
        }
    }

    static COUNTED: crate::object::Table<24> = {
        let mut f = crate::object::missing_table::<{ crate::object::LIST }, 24>();
        f[1] = crate::object::add_ref as *const ();
        f[2] = crate::object::release as *const ();
        crate::object::Table(f)
    };

    #[test]
    fn a_stream_cut_as_it_is_recorded_starts_from_the_state_so_far() {
        use super::super::Flow;
        // Pipelines that can be held, as the title's are.
        let pipelines = [0; 3].map(|_| crate::object::Object::new(&COUNTED));
        let at = pipelines.each_ref().map(|o| std::ptr::from_ref(o) as usize);
        let mut flow = Flow::default();
        let mut live = Stream::default();
        let mut reference = State::default();
        reference.set_pipeline(0 as This);
        let mut sealed: Vec<Stream> = Vec::new();
        recording_into(&mut live, at, &mut |s, cmd| {
            // The call is noted, then shown to the flow, as `Cap::push`.
            let before = s.cmds.len();
            s.cmds.push(cmd);
            make(&mut reference, s, cmd);
            if let Some(old) = flow.observe(s, before, 3) {
                // `s` is the stream that takes the old one's place: it starts
                // with the commands that set the state, which makes the state
                // that the commands before it made.
                let mut state = State::default();
                state.set_pipeline(0 as This);
                for &cmd in &s.cmds[..flow.prefix_len] {
                    make(&mut state, s, cmd);
                }
                assert_eq!(
                    state.true_state(),
                    reference.true_state(),
                    "cut {}",
                    sealed.len()
                );
                assert_eq!(s.cmds.len(), flow.prefix_len);
                sealed.push(old);
            }
        });
        // Eleven draws in chunks of three: three cuts, as the plan makes them.
        assert_eq!(sealed.len(), 3);
        for old in &sealed {
            assert_eq!(old.cmds.iter().filter(|c| is_draw(c)).count(), 3);
        }
        // The first chunk has no commands that set a state again (it ends in a
        // draw), the pipelines are held by the stream that names them in its
        // prefix, and the title's own pipelines are let go when they are.
        drop(sealed);
        drop(live);
        for object in &pipelines {
            assert_eq!(crate::object::add_ref(object), 1);
            crate::object::release(object);
        }
    }

    #[test]
    fn a_stream_is_not_cut_while_a_query_is_open() {
        use super::super::Flow;
        let mut flow = Flow::default();
        let mut s = Stream::default();
        let push = |s: &mut Stream, flow: &mut Flow, cmd: Cmd| {
            let before = s.cmds.len();
            s.cmds.push(cmd);
            flow.observe(s, before, 2).is_some()
        };
        assert!(!push(
            &mut s,
            &mut flow,
            Cmd::BeginQuery {
                heap: 8,
                kind: 0,
                index: 0
            }
        ));
        assert!(!push(&mut s, &mut flow, DRAW));
        // The chunk is full, the query is open.
        assert!(!push(&mut s, &mut flow, DRAW));
        assert!(!push(&mut s, &mut flow, DRAW));
        assert!(!push(
            &mut s,
            &mut flow,
            Cmd::EndQuery {
                heap: 8,
                kind: 0,
                index: 0
            }
        ));
        // The next draw-type command cuts.
        assert!(push(&mut s, &mut flow, DRAW));
        assert_eq!(flow.since, 0);
    }

    #[test]
    fn a_chunk_starts_from_the_state_the_commands_before_it_made() {
        for size in [1, 2, 3, 5] {
            let mut s = recording();
            let all = s.cmds.clone();
            let chunks = plan(&mut s, size).expect("cut");
            assert!(chunks.len() >= 2, "size {size}");
            for chunk in &chunks {
                let mut before = State::default();
                before.set_pipeline(0 as This);
                for &cmd in &all[..chunk.from] {
                    make(&mut before, &s, cmd);
                }
                let mut after = State::default();
                after.set_pipeline(0 as This);
                for &cmd in &chunk.prefix {
                    make(&mut after, &s, cmd);
                }
                assert_eq!(
                    after.true_state(),
                    before.true_state(),
                    "size {size}, chunk from {}",
                    chunk.from
                );
            }
        }
    }

    #[test]
    fn the_prefix_holds_the_last_command_of_each_kind() {
        // The carry at the end of the recording.
        let mut s = recording();
        let mut carry = Carry::new();
        for cmd in s.cmds.clone() {
            carry.note(&s, cmd);
        }
        let prefix = carry.prefix(&mut s, false);
        let count = |f: fn(&Cmd) -> bool| prefix.iter().filter(|c| f(c)).count();
        assert_eq!(count(|c| matches!(c, Cmd::Pipeline(0x30))), 1);
        assert_eq!(count(|c| matches!(c, Cmd::Pipeline(_))), 1);
        // The mask was put back by the pipeline after it.
        assert_eq!(count(|c| matches!(c, Cmd::QuadMask(_))), 0);
        assert_eq!(count(|c| matches!(c, Cmd::Topology(5))), 1);
        assert_eq!(count(|c| matches!(c, Cmd::Topology(_))), 1);
        assert_eq!(count(|c| matches!(c, Cmd::Viewports { .. })), 1);
        // No scissors were set (a call of none is the state's start).
        assert_eq!(count(|c| matches!(c, Cmd::Scissors { .. })), 0);
        assert_eq!(count(|c| matches!(c, Cmd::StencilRef(2))), 1);
        assert_eq!(count(|c| matches!(c, Cmd::Phase(Some(3)))), 1);
        assert_eq!(count(|c| matches!(c, Cmd::Scope(Some("lights")))), 1);
        // The blocks of the list, all with a length.
        assert_eq!(count(|c| matches!(c, Cmd::UploadBlock { .. })), 2);
        // Root constants of one slot are one call: the words of both.
        let constants: Vec<_> = prefix
            .iter()
            .filter_map(|c| match *c {
                Cmd::Constants {
                    compute: false,
                    slot: 2,
                    offset,
                    n,
                    at,
                } => Some((offset, s.get::<u32>(at, n as usize).to_vec())),
                _ => None,
            })
            .collect();
        assert_eq!(constants, [(0, vec![1, 2, 0, 9])]);
    }

    #[test]
    fn a_hook_does_not_change_the_state_a_chunk_starts_from_and_is_cut_around_like_any_command() {
        assert!(!is_draw(&Cmd::Hook(0)));
        // The carry after the recording, with and without hooks in it.
        let carried = |hooks: bool| {
            let mut s = recording();
            if hooks {
                // (A hook between every two commands.)
                s.cmds = s.cmds.iter().flat_map(|&c| [c, Cmd::Hook(0)]).collect();
            }
            let mut carry = Carry::new();
            for cmd in s.cmds.clone() {
                carry.note(&s, cmd);
            }
            let prefix = carry.prefix(&mut s, false);
            format!("{prefix:?}")
        };
        assert_eq!(carried(true), carried(false));
        // The plan cuts after the same draws, with the hooks inside the chunks.
        let mut plain = recording();
        let mut hooked = recording();
        hooked.cmds = hooked
            .cmds
            .iter()
            .flat_map(|&c| [c, Cmd::Hook(0)])
            .collect();
        let draws = |s: &Stream, chunks: &[Chunk]| -> Vec<usize> {
            chunks
                .iter()
                .map(|c| s.cmds[c.from..c.to].iter().filter(|c| is_draw(c)).count())
                .collect()
        };
        let (a, b) = (
            plan(&mut plain, 3).expect("cut"),
            plan(&mut hooked, 3).expect("cut"),
        );
        assert_eq!(draws(&plain, &a), draws(&hooked, &b));
        for pair in b.windows(2) {
            assert!(is_draw(&hooked.cmds[pair[0].to - 1]));
        }
    }

    /// A recording with the kinds of state that [`recording`] does not set:
    /// heaps, targets, a blend factor, depth bounds and an open query.
    fn more_state() -> Stream {
        let mut s = recording();
        let at = s.put(&[0x11usize, 0x22]);
        s.cmds.push(Cmd::Heaps { n: 2, at });
        let at = s.put(&[0x61u64, 0x62]);
        let records = s.records.len() as u32;
        s.records.extend([None; 3]);
        s.cmds.push(Cmd::Targets {
            n: 2,
            at,
            depth: 0x63,
            records,
        });
        let at = s.put_one([1.0f32, 2.0, 3.0, 4.0]);
        s.cmds.push(Cmd::BlendFactor { at: Some(at) });
        s.cmds.push(Cmd::DepthBounds {
            min: 0.25,
            max: 0.75,
        });
        s.cmds.push(Cmd::BeginQuery {
            heap: 8,
            kind: 0,
            index: 0,
        });
        s
    }

    /// A short recording over slots that [`more_state`] used, with other
    /// kinds of argument.
    fn other_state() -> Stream {
        let mut s = Stream::default();
        let at = s.put(&[5u32]);
        s.cmds.push(Cmd::Constants {
            compute: false,
            slot: 2,
            offset: 1,
            n: 1,
            at,
        });
        s.cmds.push(Cmd::View {
            compute: false,
            slot: 0,
            address: 0x900,
            size: 8,
        });
        s.cmds.push(Cmd::Table {
            compute: false,
            slot: 3,
            handle: 0x5000,
            layout: 0,
        });
        s
    }

    /// What `carry` sets a chunk up with.
    fn set_up(carry: &Carry) -> (String, Vec<u64>, usize, bool) {
        let mut s = Stream::default();
        let cmds = carry.prefix(&mut s, false);
        (
            format!("{cmds:?}"),
            s.words.clone(),
            s.records.len(),
            carry.query_open(),
        )
    }

    #[test]
    fn a_cleared_carry_gives_what_a_new_one_gives() {
        let note_all = |carry: &mut Carry, s: &Stream| {
            for &cmd in &s.cmds {
                carry.note(s, cmd);
            }
        };
        let mut used = Carry::new();
        note_all(&mut used, &more_state());
        assert_ne!(set_up(&used), set_up(&Carry::new()));
        used.clear();
        assert_eq!(set_up(&used), set_up(&Carry::new()));
        // The next recordings give the same as on a new one, each after the
        // other.
        for s in [other_state(), more_state(), recording(), other_state()] {
            let mut new = Carry::new();
            note_all(&mut new, &s);
            note_all(&mut used, &s);
            assert_eq!(set_up(&used), set_up(&new));
            used.clear();
        }
    }

    /// A measurement, not a check: the time to note one recording, with a new
    /// carry for it and with a cleared one. Run by hand:
    /// `cargo test --profile fast -p simone-gpu --lib -- --ignored --nocapture measure_the_carry`.
    #[test]
    #[ignore = "a measurement: run by hand with --ignored --nocapture"]
    fn measure_the_carry_of_a_recording() {
        const TIMES: u32 = 100_000;
        let s = recording();
        let time = |kept: bool| {
            let mut one: Option<Box<Carry>> = None;
            let began = std::time::Instant::now();
            for _ in 0..TIMES {
                if !kept {
                    one = None;
                }
                let one = one.get_or_insert_with(|| Box::new(Carry::new()));
                if kept {
                    one.clear();
                }
                for &cmd in &s.cmds {
                    one.note(std::hint::black_box(&s), cmd);
                }
            }
            began.elapsed().as_nanos() as f64 / f64::from(TIMES)
        };
        println!(
            "carry: one recording of {} commands: {:.0} ns with a new carry (SIMONE_CARRY_KEPT=0), {:.0} ns with a kept one",
            s.cmds.len(),
            time(false),
            time(true)
        );
    }

    #[test]
    fn a_flow_that_is_reset_starts_from_nothing() {
        use super::super::Flow;
        let mut flow = Flow::default();
        let mut s = more_state();
        flow.observe(&mut s, 0, 1_000);
        flow.reset();
        assert_eq!(
            (flow.since, flow.all, flow.prefix_len, flow.chunks),
            (0, 0, 0, 0)
        );
        assert!(flow.group.is_none());
        assert_eq!(flow.carry.is_some(), crate::perf_flags::carry_kept());
        if let Some(carry) = &flow.carry {
            assert_eq!(set_up(carry), set_up(&Carry::new()));
        }
    }

    #[test]
    fn the_first_chunk_starts_from_nothing() {
        let mut s = recording();
        let chunks = plan(&mut s, 3).expect("cut");
        assert!(chunks[0].prefix.is_empty());
        assert!(!chunks[1].prefix.is_empty());
    }

    #[test]
    fn the_chunks_cover_the_stream_and_are_cut_after_a_draw() {
        let mut s = recording();
        let len = s.cmds.len();
        let all = s.cmds.clone();
        let chunks = plan(&mut s, 3).expect("cut");
        assert_eq!(chunks[0].from, 0);
        assert_eq!(chunks.last().unwrap().to, len);
        for pair in chunks.windows(2) {
            assert_eq!(pair[0].to, pair[1].from);
            assert!(is_draw(&all[pair[0].to - 1]));
        }
        // Chunks of the size asked for, and a last one of at least half.
        let draws: Vec<usize> = chunks
            .iter()
            .map(|c| all[c.from..c.to].iter().filter(|c| is_draw(c)).count())
            .collect();
        assert!(
            draws[..draws.len() - 1].iter().all(|&n| n == 3),
            "{draws:?}"
        );
        assert!(*draws.last().unwrap() >= 2, "{draws:?}");
    }

    #[test]
    fn a_stream_with_too_few_draws_is_not_cut() {
        let mut s = Stream::default();
        for _ in 0..5 {
            s.cmds.push(DRAW);
        }
        assert!(plan(&mut s, 10).is_none());
        // Enough for a chunk, but the rest is less than half of one.
        assert!(plan(&mut s, 4).is_none());
        assert!(plan(&mut s, 3).is_some());
    }

    #[test]
    fn no_cut_is_made_while_a_query_is_open() {
        let mut s = Stream::default();
        let query = |kind| Cmd::BeginQuery {
            heap: 0x50,
            kind,
            index: 1,
        };
        for i in 0..12 {
            if i == 1 {
                s.cmds.push(query(0));
            }
            if i == 9 {
                s.cmds.push(Cmd::EndQuery {
                    heap: 0x50,
                    kind: 0,
                    index: 1,
                });
            }
            s.cmds.push(DRAW);
        }
        let all = s.cmds.clone();
        let chunks = plan(&mut s, 2).expect("cut");
        for pair in chunks.windows(2) {
            let mut open = 0i32;
            for cmd in &all[..pair[0].to] {
                match cmd {
                    Cmd::BeginQuery { .. } => open += 1,
                    Cmd::EndQuery { .. } => open -= 1,
                    _ => {}
                }
            }
            assert_eq!(open, 0, "a cut at {} is inside the query", pair[0].to);
        }
        // The first cut is after the end of the query, at the draw after it.
        assert!(chunks[0].to > 10, "{}", chunks[0].to);
    }

    #[test]
    fn the_host_lists_of_the_chunks_join_in_order_with_their_waits() {
        // Chunk 0 was cut once: part `a` (waits w1), then its last list `b`
        // after waits w2. Chunk 1 has the one list `c` with no wait. Chunk 2
        // was cut at a wait: `d`, then `e` after w3.
        let first = super::super::Pieces {
            earlier: vec![(vec!["w1"], "a")],
            gate: vec!["w2"],
            host: "b",
        };
        let second = super::super::Pieces {
            earlier: vec![],
            gate: vec![],
            host: "c",
        };
        let third = super::super::Pieces {
            earlier: vec![(vec![], "d")],
            gate: vec!["w3"],
            host: "e",
        };
        let joined = super::super::join(first, [second, third]);
        assert_eq!(
            joined.earlier,
            [
                (vec!["w1"], "a"),
                (vec!["w2"], "b"),
                (vec![], "c"),
                (vec![], "d")
            ]
        );
        assert_eq!((joined.gate, joined.host), (vec!["w3"], "e"));
    }
}
