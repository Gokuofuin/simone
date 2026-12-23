# Changelog

Changes of simone. `NOTICE.md` names the earlier software that simone is based on.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

Shader recompile: yes. Every translated shader is built again after this change (20 to 30
minutes at the next start). The shader fixes below cause it. The CVV option under Added needs no shader recompile.

### Added
- New cargo profile `fast` (`cargo build --profile fast -p simone`): the release profile with fat LTO
  and one codegen unit. The release profile does not change. Build it with
  `RUSTFLAGS="-C target-cpu=x86-64-v3"` for a CPU with AVX2. New cargo feature `mimalloc` (off by
  default) makes mimalloc the allocator of the Rust code. New cargo feature `pgo-dump` (only for an
  instrumented PGO build) writes the profile at the end of the process and every 60 seconds, because
  the title ends the process with `TerminateProcess`. The diagnostics build now sets its counting
  allocator in `apps/simone` (it wraps the system allocator or mimalloc). The steps are in
  `docs/build-options.md`. No shader recompile follows from this change.
- New switch: `SIMONE_FEED_CVV=1` (off by default, read once). With NVIDIA CPU-visible card memory
  (`SIMONE_CVV=1`), the card buffer of the title's graphics heap lies in that memory, and each
  announcement of the title writes its bytes into it from the CPU. Before, each announcement made a
  copy on the copy queue (about 9,400 copies in 13 sends a frame), and the graphics queue waited for
  the copy fence. Now the heap uses no copy and no wait. The announcing thread ends with an `sfence`,
  and each submission does one before its lists are sent. The fed copy keeps `data` null, and nothing
  reads the write-combined memory. Where CVV is not there, or its heap cannot be made, the heap goes
  up through the copy queue as before. The line "the fed graphics heap's copies by where they lie"
  (`SIMONE_CARD_TIMES`) shows the direct writes a frame. No shader recompile follows from this change.
  With `SIMONE_HEAP_FEED=blocks` too, the direct write wins when it is in effect, and the blocks
  are not used. If the direct write cannot be used, the blocks stay in effect. The log says which one
  is in effect when the heap is fed.
- `SIMONE_HEAP_PASS_FED=1`, second part: a slot whose view is a raw or structured shader view wholly
  in the fed heap leaves the bookkeeping of the pass. It has no entry, no span and no watch, and the
  pass does not look up its copy. The pass holds the copy of the fed heap once in its list. The host
  view of the slot is made as before. No shader recompile follows from this change.
- New switch: `SIMONE_HEAP_PASS_BATCH=1` gives the refreshes of the pass over the buffer views of
  the descriptor heap to the command list as one step. The step holds the cached list of spans.
  Before, the pass pushed one step for each span, about 4,100 in each frame. The step stands in the
  same place in the order of the list. The submission reads each entry as the separate refresh that
  it stands for. The gate for memory that is not write-watched (one whole refresh of a copy in a
  frame) is now a value on the copy. It was a map under a global lock. The switch is off by default.
  The picture must not change. No shader recompile follows from this change.
- New switch: `SIMONE_HEAP_PASS_FED=1` makes the pass over the buffer views of the descriptor heap
  cheaper. It is off by default. A host slot that keeps the same host buffer does not take a new
  reference and does not retire the old one. The pass uses the host copy that the making of the view
  found, and it does not look the copy up again. The picture must not change. No shader recompile
  follows from this change.
- New counts for `SIMONE_CARD_TIMES=1`. The log has a second line for the pass over the buffer views
  of the descriptor heap. The line starts with "the heap's buffer-view pass by the kind of view". It
  lists the slots that the pass looks at in each frame, by the kind of their view. The kinds are: a
  raw or structured view in the fed heap, a typed view, an unordered view, a view outside the fed
  heap, a view of a buffer object, and the rest. For each kind it gives how many slots the title
  made again, how many of those kept the same host buffer, how many slots `Picks::replace` left as
  they were, and the time of the mirror calls and of `Picks::replace`. The line also gives the
  number of passes that made the list of spans again, and the spans by the kind of their copy (held
  by the layer, not write-watched, write-watched). Without the switch the cost is one cached check.
  No shader recompile follows from this change.
- New switches: `SIMONE_HEAP_FEED=lock|blocks` (default `lock`) and `SIMONE_HEAP_BLOCK_GAP=<bytes>`
  (default 4096, up to 1048576). With `blocks`, a title thread that announces a range of the fed
  graphics heap does not read the bytes, does not take the lock of the feed and does not read the
  clock. It notes the range (offset, length, number) on a list of its own. At each send to the copy
  queue (the early send and the late send of a submission), the layer takes the notes of all threads
  that were numbered before the send. It joins the notes that lie `SIMONE_HEAP_BLOCK_GAP` bytes apart
  or nearer into blocks, and the bytes between them go up with the block. It never joins over a
  range that the card alone writes (the frame heaps 4 and 5, in the set now and in the set before
  the last flip). It reads each block from title memory at the send and queues one copy for it,
  after the copies that the lock of the feed made. The bytes of a block are as new as the send. In
  the measured runs the old path sent about 5,800 copies a frame, and about 160 blocks are expected.
  The switches are read once. `blocks` is off with `SIMONE_HEAP_CHECK=1`. An unknown value gives a
  warning in the log, and `lock` is used. The first fill of the heap, and an announcement that a
  thread makes while it ends, still take the lock of the feed. No shader recompile follows from this change.
- New switch: `SIMONE_LAZY_ENTRIES=1` (default off). The build of the list of a descriptor table no
  longer takes the entries that the binding stage does not read. The list has the null slot for such
  an entry, and the entry is marked as unbuilt. The first draw or dispatch with a stage that reads
  the entry takes it, writes the list again and makes its memory readable. In a test run the
  builds found about 47,800 entries a frame anew, and the stage of the draw read only a part of
  them. The work for the others is saved. An entry that is named by the place of its bytes is
  always taken at the build. So is an entry that the list before held with a word of its own. An
  entry of a deferred recording (`SIMONE_DEFER_RECORD`) works the same way, because each chunk has
  its own list state. The report of `SIMONE_CARD_TIMES` has new counts: entries found anew, not
  read by the stage, left unbuilt, built at their first read, and lists put again for them. Unset,
  `0` or `off`: nothing changes. Another value: a warning in the log, and the switch stays off. The
  switch is read once. The code here is written for this tree. No shader
  recompile follows from this change.
- Fence wait of the title: a hook for the function at title offset `+0x4FB0AD0` (the one build in the
  table, BLAKE3 `b99f876b...9e93`). The title spun on a core in this function until a GPU fence
  reached its value. On a CPU-bound frame this took a core, and an SMT sibling, from the recording
  threads. The hook now spins 64 times and then blocks with `WaitOnAddress` (timeout 25 ms), and
  `fence::set` wakes it with `WakeByAddressAll`. The hook checks the bytes of the function before it
  patches it, and it gives unusual waits (a context, another comparison helper, no fence address) to
  the original function. The new switch `SIMONE_OPT_FENCE_WAIT=0` (or `off`) leaves the title's code
  as it was. Unset: on. The switch is read once. The log has the line "hook: title fence wait
  counters". Ported from the previous code base. No shader recompile follows
  from this change.
- New switch: `SIMONE_RAY_TRACING=off` (or `0`) turns host ray tracing off. The layer then takes the
  same path as a card below ray-tracing tier 1.1. The title's build, rehydrate and copy calls make no
  host structures. The dispatches of the programs that trace host structures are dropped. The
  overlay row RT shows `off`. Unset, `1` or `on`: nothing changes. Another value: a warning in the
  log, and ray tracing stays on. The switch is read once. No shader recompile follows from this
  change.
- New measurement step: `SIMONE_DEFER_RECORD=close`. The title's calls on a command list no longer
  translate and record at once. Each call copies what it needs (arrays, view records, the note of the
  last descriptor table fill, the size of a root view, a reference to each pipeline and descriptor
  heap) into a stream of commands on the list. The `Close` call makes the commands in order, on the
  same thread, with the same functions. The host command stream is the same as before. This is the
  first step to record the title's lists on more threads. Unset or `off`: nothing changes, and the
  cost is one cached check where a list is made. No shader recompile follows from this change.
- New measurement step: `SIMONE_DEFER_RECORD=worker`, with `SIMONE_DEFER_WORKERS` (default 6). The `Close`
  call hands the stream of the list to a pool of replay threads and returns at once. A pool thread
  makes the commands on the host list and closes it. `Reset`, `Release`, the hooks and the title's
  `ExecuteCommandLists` wait until the pool has finished the list. A waiting thread makes a queued job
  itself and does not spin. The scope and the render phase of the title go with the stream, so the
  `SIMONE_CARD_TIMES` sums name the right phase. A wait for a memory value is now noted at the call,
  also with `close`. The late note made a write of another list miss the wait in `close` mode. The
  log of a game test then showed two queue warnings. With the debug log, a line `replay pool a frame`
  gives the jobs and the waits. No shader recompile follows from this change.
- New measurement step: `SIMONE_DEFER_RECORD=chunks`, with `SIMONE_DEFER_CHUNK` (default 200 draw-type
  commands). The `Close` call cuts a long list into chunks and gives each chunk to the replay pool as
  a job. Several pool threads then make one list at once. A cut is made only after a draw, a dispatch
  or an indirect call, and never while a query is open. A chunk after the first has a new draw state
  and a new host command list. It starts with the commands that set again what the title had set at
  the cut: the last heaps, pipeline, topology, targets, viewports, scissors, blend factor, stencil
  reference, depth bounds, index and vertex views, the root arguments of each root parameter (tables
  with the layout of their fill, views, root constants) and the upload blocks. When the last chunk is
  done, its host lists are joined, in order, into the parts of the list, as the parts of a list cut
  at a wait are. The descriptor tables of each chunk are built again. A list that a hook made in part
  before its `Close` call is not cut. A test compares the draw state after a full replay with the
  state after the start commands of each chunk. With the debug log, a line `replay chunks a frame`
  gives the lists cut and the chunks made. No shader recompile follows from this change.
- New measurement step: `SIMONE_DEFER_RECORD=stream`. The chunks of `chunks` are now given to the pool
  while the title still records the list. When the current chunk has `SIMONE_DEFER_CHUNK` draw-type
  commands and a cut is allowed (no open query, no call made before `Close`), the chunk goes to the
  pool at once. The start commands of the next chunk are taken at that point, while the title
  records. The `Close` call hands the last chunk to the pool. A hook that needs the host list in the
  middle of the recording waits for the chunks made so far, joins them, and the rest of the list is
  made on the same thread. `Reset`, `Release` and `ExecuteCommandLists` wait for all chunks and the
  join. The title thread does more work at each call of a list. `SIMONE_DEFER_RECORD=chunks` is
  unchanged. No shader recompile follows from this change.
- New measurement switch: `SIMONE_DEFER_HOOKS=1`, for `SIMONE_DEFER_RECORD=chunks` and `stream`. The
  DLSS dispatch, the FSR dispatch, and the ray tracing builds, rehydrates and copies no longer make
  their list finish its noted calls first. Each of them records its host work at its call, on the
  title thread, into a host list of its own, and reads the title memory and the layer maps at the
  call, as before. The stream of the list gets one command at that place. The replay of this command
  closes the host list so far, puts the host list of the hook after it as a part of the title list,
  and starts a new host list with the draw state set again, as after a cut at a wait for a memory
  value. The list is then cut into chunks as any other list. The line `replay chunks a frame` has a
  new field: the hook calls that did this. Unset, `0` or `off`: nothing changes. Another value: a
  warning in the log, and off. No shader recompile follows from this change.
- The report lines `replay chunks a frame` and `replay pool a frame` are now at the info level with
  `SIMONE_CARD_TIMES=1`, so that a release build prints them. They have new fields: the lists that are
  not cut because the title's hooks made calls before `Close`, the draw-type commands and chunks of
  the largest list, the longest job, the longest list (from the start of its first job to its
  joining), and the time that `ExecuteCommandLists` waited for replays. The backtrace of the first
  three such early settles is written to the log at the same level. The replay pool threads now
  join the sampler (`SIMONE_SAMPLE`) with the kind `replay`. No shader recompile follows from this
  change.
- New measurement switches for the sampling profiler. `SIMONE_SAMPLE_ALL=1` (with `SIMONE_SAMPLE=1`)
  makes it sample every thread of the process, not only the threads that record the frame. Each
  thread is named by its description or its start address. The report has a new scope `all threads`
  and the lines `threads by cpu`. They give the CPU time of each thread (`GetThreadTimes`), its share
  of samples that are not in a wait, its leaf functions and its modules. A renamed `simone.exe` finds
  the `.pdb` with its own name. `SIMONE_SAMPLE_PHASES=<id>,<id>` adds the scope `in phase <id>` for each
  listed render phase, with 30 functions in each list. No shader recompile follows from this change.
- The hook of the title's global descriptor tables now has one lock for each block. Before, one lock
  covered all 62 blocks. A thread that bound block B for the first time in a frame waited while
  another thread rewrote block A. The sampling profiler showed that these waits were about 60% of
  the time that the recording threads wait for a lock (about 9% of all samples in the recording
  phases). Now only threads that bind the same block wait for each other. A bind that a block's
  setter makes for another block (a nested bind) takes the lock of that block, unless the thread
  holds it already. A nested bind waits at most 20 ms. After that it writes a warning into the log
  and binds without the lock. This ends a wait between two threads that nest two blocks in
  opposite orders. `SIMONE_GLOBAL_TABLE_LOCK=one` brings back the single lock for A/B tests. With
  `SIMONE_CARD_TIMES=1` the log has a line `global tables (...)` with the counts, at most every 10
  seconds. No shader recompile follows from this change.
- New measurement tool: `SIMONE_SAMPLE=1` is a sampling profiler for the threads that record the
  title's frame. It runs in the process and needs no administrator rights. A thread joins at the
  first time it enters a render phase of the title or calls `ExecuteCommandLists` or the present.
  A sampler thread then suspends each of these threads every `SIMONE_SAMPLE_US` microseconds (the
  default is 1000), reads its stack, and resumes it. Every 20 seconds the log has a report. Each
  line begins with `sampler:`. The report counts the samples by thread, by render phase and by
  module of the leaf (the title's image, simone, the video driver, ntdll). It lists the 40 functions
  with the most exclusive samples and the 40 with the most inclusive samples, for all phases and
  for phase 1 (lighting). Names come from `simone.pdb` beside `simone.exe`. Each sample stops a
  thread for tens of microseconds, so frame times of a run with it are longer. Without
  `SIMONE_SAMPLE` the cost is one cached check where a phase starts and at each
  `ExecuteCommandLists` and present. The hook that names the render phases is now also placed
  when `SIMONE_SAMPLE` is on. The report also has the two lists "in phases". They count only the
  samples that are in a render phase, so the idle waits outside the phases do not fill them. It
  has call paths too, made from the unique stacks of the samples in phases. For the waits
  (`Mutex::lock_contended`, `RwLock::read_contended`, `RwLock::write_contended`,
  `Condvar::wait`, `ZwWaitForSingleObject`, `NtWaitForAlertByThreadId`, `SwitchToThread` and
  `Sleep`) it lists the 15 most common paths of five caller frames. For `State::bind`,
  `stage_lists`, `execute_indirect`, `dispatch`, `prepare_for` and `list_entry` it lists the 25
  most common direct callees. The call paths are given for all phases together and for phase 1.
  The report also gives the parts of the time that a sample holds a thread suspended (the stop,
  the stack walk and the resume).
- `SIMONE_CARD_TIMES` has a new report line, "the title's recording phases". It times each run of a
  render phase of the title (lighting, scene, shadows and so on) on the thread that records it.
  The line lists the eight heaviest phases. For each phase it gives the milliseconds in a frame,
  the runs in a frame, the longest run, and the `ExecuteIndirect`, draw and dispatch calls in a
  frame. It also gives the time in `State::stand` (the build of the table lists), with the part of
  it for the calls that built a list. The line ends with the phase that ended last before the last
  `ExecuteCommandLists` of the frame, counted in frames, with the mean length of its runs. The
  phase at the top is on the critical path of the frame. The hook that names the phases is now
  also placed when `SIMONE_CARD_TIMES` is on in a build that is not a profiler client. The zones of
  the card's time are not changed by it. Without `SIMONE_CARD_TIMES` nothing is added.
- The `SIMONE_CARD_TIMES` line "descriptor tables from the title's fills" has new counts. They show
  how often a build of a table list repeats an earlier build. Each build gets a hash of its
  count, its entries and the 32 bytes of each record, and a second hash without the constant
  views. The line counts the builds equal to an earlier build of the same command list state
  (same live serial), and to a build of the same thread in the two frames before. It counts them
  for all builds and for those not made from the list of the fill before. It also counts the
  entries of the built lists by what their word is. These counts decide if a content cache of
  table lists is worth its risk. Behaviour does not change. The hashes are made only when
  `SIMONE_CARD_TIMES` is on or in a diagnostics build.
- A measurement probe for the CPU floor of the title's frame: `SIMONE_PROBE_SKIP_DRAWS=N`. From
  frame N on, the title's draw calls (instanced, indexed, mesh), dispatches (also `DispatchX`) and
  `ExecuteIndirect` calls return at once. They do no bind, no staging, no descriptor work and no
  host D3D12 call. State setters, barriers, copies, clears, resolves, queries, submission and the
  present still run. The picture is wrong. Use the probe to see how fast the frame is when simone
  records almost no draw work. It is not for play. It is off when it is unset or `0`, and then
  nothing changes. The log has one line "draw probe: draws, dispatches and indirect executes
  skipped from frame N on" when skipping starts. No shader recompile follows from this change.
- A measurement probe for the pass over the buffer views of the descriptor heap:
  `SIMONE_PROBE_SKIP_HEAP_PASS=N`. After the first N passes (about N frames), the pass does nothing.
  The list still gets its strides table, but the memory of the buffer views is not brought up to
  date, so the picture can be wrong. Use the probe to see what the pass costs the frame. It is
  not for play. It is off when it is unset or `0`, and then nothing changes. The log has one line
  "heap buffer views pass: skipped from frame N on" when skipping starts.
- The `SIMONE_CARD_TIMES` line "the heap's buffer-view pass" now splits the time of the pass. It
  gives the milliseconds in a frame for the setup (with the wait for the lock), the slot loop
  (with the mirror calls, `picks.replace` and the rest of the loop), the list of spans, the
  refresh of the spans and the rest. It counts the mirror calls that made a slot and those that
  did not, and the `picks.replace` calls that left the slot and those that took it and put it
  again. It also gives the number of threads that ran a pass and the mean time from the title's
  present to the start of the pass. With the split on, a pass takes about four clock reads for
  each slot more than before. Without `SIMONE_CARD_TIMES` nothing is added to the pass.
- NVIDIA cards: an opt-in setting for CPU-visible video memory (CVV) through NVAPI. It is off by
  default. Turn it on with `SIMONE_CVV=1` or with `nvapi_cvv = on` in `settings.ini` (also in the
  F10 menu, picture page). It takes effect at the next start. The layer then keeps the buffers
  that the shaders read in card memory that the CPU maps, and not in system memory that the card
  reads over PCIe. This helps a card that has Resizable BAR (a BAR1 larger than 256 MiB) but no
  D3D12 GPU upload heaps. D3D12 GPU upload heaps need Windows 11 24H2 for RTX 30, 40 and 50
  cards, and an RTX 20 card never reports them. When the setting is off, `nvapi64.dll` is not
  loaded and nothing changes. The startup log has a line "card memory the CPU maps" with
  `way="NVAPI CVV"` when it is active.
- `SIMONE_CARD_TIMES` has a new report line, "the submit path by stage". It shows where the CPU
  time of a title call to `ExecuteCommandLists` goes. For each stage of a submission it gives
  the milliseconds and the count in a frame. The stages are the wait for the submission lock,
  `plan_card_order`, `late_blocked`, `sweep`, the write-watch asking, `stale_under_flights`, the
  steps of the lists, the flush of the refreshes, `take_snapshots`, the sends, `card_before`,
  `Touch::of`, `send_groups`, `declared_writes`, the join to the line of flights, the wait for
  the line lock, `in_air_changed`, the wait under `LATE_MOST` lists in the air, and
  `release_held`. A stage does not include the stages that run inside it. The line also gives the
  lists and the steps of the submissions in a frame, and the time the submission lock is held.
  Without `SIMONE_CARD_TIMES` the cost is one read of a cached flag at each stage.

### Changed
- **The BCPack decode tables are no longer in the repository or in the exe.** simone reads them at
  run time from the file `bcpack-tables.bin`. The release package ships this file in its `bin\`
  folder, beside `simone.exe`. A self-built exe needs the file beside it. The new switch
  `SIMONE_BCPACK_TABLES` (a file path) names another place. If the file is missing or not valid, the
  log has one error line that names the file and the path that was tried, and only the BCPack
  requests of the title fail. The decoded-result store of DirectStorage (the `dstorage` folder of
  the cache) is emptied once at the next start, because its identity now hashes the bytes of the
  file and the changed decoder source. It then fills again as before. If the file is missing, the
  store is not opened and its files stay as they are. No shader recompile follows from this change.
- Player text no longer names other software. The F10 label of the mouse and keyboard setting, its help
  text and the log lines about the key bindings use neutral words. The setting keys and the
  switch names do not change. No shader recompile follows from this change.
- **The window of the title shows the name `simone`.** The calls `CreateWindowExW` and
  `CreateWindowExA` of the title give the name of the title to a top-level window. The layer now
  gives the name `simone` instead. The class name stays. A child window and a window with no name
  keep what the title passes. The window text with the frame rate is now
  `simone 60 fps 16.7 ms/frame 11 draws/frame`. It was the name of the title, then ` | simone `, then
  the rates. The rates keep their form, so a script that reads them still works.
- The feed of the graphics heap read the clock at each announcement, for the report value "the
  feed's lock held by announcements". The clock is now read only with `SIMONE_CARD_TIMES=1`. Without
  it, the value is 0. The clock was one of the main callers of the performance counter. No shader
  recompile follows from this change.
- A present now waits up to 5 ms for the memory value that a queue stands at. The title's CPU gate
  word is stored by a write-back job, and no call of the layer is behind the store. Before, a present
  that came first passed the wait unmet, and the log said "a wait for a memory value was not met at a
  present". This happened more often with `SIMONE_DEFER_RECORD=worker`, because the CPU frame of the
  title is shorter then. The wait only starts when a queue stands at a value that is not met. The
  watcher thread releases the queue when the value comes. With the debug log, a line says how often
  the present waited and how often the value came in time. The cause is a race in the title, so a
  wait that never ends still costs 5 ms at most. No shader recompile follows from this change.
- The CPU work of each draw and execute-indirect bind is smaller. Three changes. First, a bind no
  longer allocates memory for the table entries that a stage reads as a slot alone, or for the kinds
  of its twins. It uses the buffers that the draw state keeps. The sampling profiler showed this
  allocation in each bind. Second, a refresh of a host copy that overlaps or touches one of the last
  four refresh steps of the same copy now joins that step. Before, each execute-indirect made its own
  step (about 14,000 steps a frame). The ranges that are brought up to date are the same. Third, the
  sets of objects that a list keeps, of textures that it names and of pipelines that it notes now
  have a small memory of the last keys in front of them. A key that was put in lately is found with
  one compare, without a hash. No shader recompile follows.
- The reader of the descriptor records now yields the processor up to 256 times before it sleeps.
  Before, it slept 1 ms after 32 spins, and a sleep of 1 ms on Windows often lasts 2 ms. The
  sampling profiler showed these sleeps in the recording phases. No shader recompile follows.
- The host descriptor heap now has 1024 stripe locks for the slots that it makes, not 64. Before,
  threads that made slots with the same low six bits of the index waited for each other. The
  sampling profiler showed these waits in `make_from`, mostly for `CopyDescriptorsSimple`. No
  shader recompile follows.
- A command list now notes each host pipeline that it binds by the address of the pipeline object.
  Before, each change of pipeline hashed the whole name string. The sampling profiler put this at
  about 5.6% of `State::bind` in the lighting phase. The report of slow submissions and the
  device-removal report list the same pipeline names as before. No shader recompile follows.
- The build of the list of a transient descriptor table reads the 32 bytes of each entry's record
  once. Before, `State::stand` read them, and then `bytes_word` and `list_entry` read them again
  with the seqlock reader, up to three more times for each entry. Now the build decodes the record
  from the bytes that it read first and passes it down. Persistent tables still use the seqlock,
  because the title's descriptor copies can write their records. The words of the lists do not
  change. The new switch `SIMONE_OPT_STAND_ONE_READ=0` restores the old reads. One read of a record
  in cache takes about 1 ns, so the saving is small. No shader recompile follows.
- Faster frames: the pass over the buffer views of the descriptor heap (for shaders that pick
  buffers by index) no longer feeds itself. When the pass makes a slot again, it used to put the
  slot back into the set of the slots that the title wrote, so the next frame looked at the same
  slot a second time. Now only a write of the title puts a slot into that set. A freed slot that
  holds no buffer view is also skipped with no lock. The `SIMONE_CARD_TIMES` report has a new line,
  "the heap's buffer-view pass". It gives the passes, the milliseconds, the slots taken out of the
  set of the written slots, and the slots looked at, all in a frame. Based on the previous
  code base (only its slot-feedback part, written again for the pass of this fork).
- Faster frames: a submission now sends the copy-queue work that is already queued at its start
  (pieces, taken buffers, buffer objects, the fed heap) and signals the copy fence at once. Before,
  all of it went after the steps of the lists, so the graphics queue often waited for the copy
  queue. Work that is queued later goes with the late send, as before. The graphics queue waits
  for the last signal, so it waits for both sends. The readback objects' uploads stay in the late
  send. The new switch `SIMONE_OPT_EARLY_COPIES=0` restores the old order. The `SIMONE_CARD_TIMES` line
  "the submit path by stage" shows the new stage "the early copy send" and the number of sends to
  the copy queue in a frame, early and late. The change needs a run on the real title to measure
  the effect.
- Faster frames: the copy queue now gets its fence signal right after the uploads of a submission.
  Before, the signal came late, at the first wait of a graphics queue. The copy queue now runs the
  uploads while the CPU prepares the rest of the submission, so the graphics queue waits less
  behind the copy queue.
- Faster frames: the questions about the ranges that the GPU owns, the execute-read ranges and
  the graphics heap (`regions::owned`, `touches_taken`, `in_execute_read`, `in_graphics_heap`
  and others) no longer take a global lock in the common cases. They read a small snapshot that
  the writers publish with a sequence counter. They use the exact path under the lock when the
  snapshot cannot answer.
- Faster frames: the buffer object table (`bufobj`) keeps the live bounds of each heap in a small
  snapshot that the writers publish with a sequence counter. A question about an address outside
  these bounds no longer takes the global lock. The release of a buffer and the check for an
  overlap now read first and take the write lock only when they must change the table. `in_one`
  no longer copies the `Arc` of an object.
- Faster frames: the buffer object table reuses the scratch list for the ranges that it
  collects, so the hot paths do not allocate a new list each time.
- Faster frames: the table of final ranges (`finals`) keeps the live bounds of each class
  (streaming arena and write-combined heap) in a snapshot that the writers publish with a
  sequence counter. Before, one span stretched over the gap between the two heaps, so most
  questions took the lock. The probes no longer allocate a list, and `Held::mark` merges the
  ranges in place.
- Faster frames: the fed heap (`heapfeed`) merges copy-queue uploads that touch each other in the
  staging buffer and in the card buffer. It keeps the exact count of staging pieces. The
  `outside()` check keeps its pieces on the stack. `holding()` and `card_buffer()` no longer take
  the mutex of the feed. `send()` hands the staging buffers to the copy queue without a copy of
  the COM reference.

### Fixed
- NVIDIA and other 32-lane cards: sun shadows and reflections no longer show as coarse square
  blocks (stair-step shadow edges where a whole 16 x 16 pixel square was fully lit or fully
  shadowed). Nine compute shaders fell back to approximate translations that treat each half of
  a 64-lane console wave alone (an 8 x 8 tile split into two 8 x 4 halves). They now have exact
  wave64-to-wave32 rules: CS_GenerateShadowMasks and CS_GenerateShadowMasks_Raytraced,
  CS_DeferredFallback_Fallback, _BVH and _Voxels, CS_Gather and CS_Gather_Reference,
  CS_ResolveVBuffer_Voxels and CS_ClusterLightsWorldSpaceIntensityBased.
- CS_IrradianceCache_Shade and CS_IrradianceCache_ShadeSecondary translate in full and no
  longer fall back to approximate half-waves. The search for branches that the whole wave must
  take now follows a branch on a scalar back to the places where the scalar is made (a read of
  the first lane behind a lane-mask branch).
- CS_TV_Tiled and TV_Tiled_LocalLights: inactive lanes no longer read the tile words from the
  LDS with the bits of a texel as the address.
- Tests: maker-aware widening, and a guard that each shader hash is in each rule table once.
- NVIDIA on Windows: shadows and other sampled effects could be wrong in some runs (blocky
  shadows, dark skin) with the same exe. The driver numbers the static samplers in the order in
  which the root signatures are made. A cached pipeline blob keeps these numbers. The pipeline
  workers made the root signatures in a different order in each run, so a blob that a later run
  loaded could sample through the wrong samplers, with no error. The 25 static samplers of the
  title are now made right after the device, in a fixed order. The places of the samplers are
  part of the name of each pipeline blob. The first start after this update does not read the old
  blobs and makes all pipelines again. This needs no shader translation, and the shader cache
  stays valid. On other cards and under Wine nothing changes.

### Notes
- The other three shadow fixes of the previous code base were already in this tree: the R32_UINT
  access of the shadow classifiers (526e909), the constraint to the fixed table entry (63ccea5)
  and the UINT tile views of both raster classifiers (83b28ca).
- The lane-pair rule for CS_ShadowRenderTiledMiscCB (hash 0x804b342cb4b9d1e9) was already in this tree, so it is not ported again.
- Not ported: one change of the previous code base (for 64-lane host waves).

## [2026.12.06-amd-4.3-test1] – 2026-12-06 (pre-release)

Test build for AMD Radeon RX 6000 (RDNA 2), on top of 2026.12.05-amd-4.2. Shader recompile: yes.

### Fixed
- RX 6000: the AMD crash fix (`heap_first_lane`) only in pixel shaders; in compute shaders the first
  thread's texture index went to every thread (crashes with damage effects and in cutscenes, #13;
  probably the green water and lights) (5d7f95f).
- RX 6000: compute 3e28ebd6128bd351 (first-cutscene crash) has its heap indices marked non-uniform,
  on by default on RX 6000; `SIMONE_HEAP_NONUNIFORM` / `heap_nonuniform` to change the list (39da78c).
- A second descriptor heap keeps its table until the GPU has run the list (22dd01b).
- Unfilled indirect draw and mesh records run empty; direct mesh dispatches are capped (e670613).
- Boat mission: no hang after the binoculars scene (a128ae1).
- Pipeline wait no longer drops one-time colour-table and skin draws (fea84bb).
- The device-removed data is logged before a crash stops the game (464871e).

### Added
- First-person view: F7 or the F10 menu (1337ebc).
- F10 menu: mouse and keyboard on and off (464871e).
- Frame generation without the HUD in the generated frames (d2a20de); off by default in the package (`fg_hudless`) after a crash report (#56).
- `SIMONE_DSP_GAIN` and `SIMONE_DSP_CONVOLVE=0` against crackling sound (e49298a).
- Package: launcher options Pipeline wait, CPU cores, Shader compile threads; `options.ini` keys
  `pipeline_wait`, `cpu_cores`, `compile_threads`, `heap_nonuniform`, `fg_hudless`, `leave_out`.

## [2026.12.05-amd-4.2] – 2026-12-05

Back to the base that worked: **2026.12.05-amd-3 with the RX 6000 fix of test build 3**. amd-4 and
amd-4.1 left characters drawn as their hair alone for some players and are
withdrawn; their changes come back one at a time once that is found.

### Fixed
- **AMD Radeon RX 6000 (RDNA 2) crash** ("device removed", exit -2005270523) a few seconds after
  entering the world: descriptor heap indices are read as one value for the wave before their handle
  is made (`heap_first_lane`, `SIMONE_HEAP_FIRST_LANE`). On by default on RX 6000 (AMD cards without
  byte offset views); `on` in `options.ini` (or the launcher) also on other AMD cards, which helped an
  RX 9000 that crashed at the gun shop. Found and measured on an RX 6750 XT by a tester.

### Added
- **Launcher** (`launcher.cmd`): a window to pick the console, frame rate, the AMD crash fix, mouse and
  keyboard, shader wave width, FSR frame generation version and GPU crash data, then start the game;
  it can also zip the logs for a bug report. Everything is kept in `options.ini`.
- `logs\system.log` at each start: graphics card and driver, CPU, RAM, Windows (no user names).
- `mesh_counts = exact` (`SIMONE_MESH_COUNTS`), a test switch; off, it did not fix
  the RX 6000 crash.

## [2026.12.05-amd-3] – 2026-12-05

Same `simone.exe` as 2026.12.05-amd-2; the package changes.

### Added
- **`gpu_debug = on`** in `options.ini` (`SIMONE_D3D12_DRED=1`): for each list of commands the runtime
  keeps how far the card came and the shader programs it ran, so a crash ("device removed",
  "device hung") names them in `logs\play.log` instead of "no breadcrumbs". Costs some speed;
  turn it on only to send a log of a crash. Off by default.

## [2026.12.05-amd-2] – 2026-12-05

Based on an earlier code base up to its version 1.0.10.

### Added
- **Mouse and keyboard with a 1:1 mouse camera** as an option (`SIMONE_MNK=1`):
  the mouse turns the camera 1:1 instead of emulating the right stick; mouse buttons follow the seat
  (on foot, driving, flying). Click into the window to capture the mouse, **F6** lets it go and takes it
  back, **[** and **]** change the sensitivity. Off by default; when on, the built-in mouse and keyboard
  is not used. Port by IndianStalker (GPL-3.0, see `NOTICE.md`).
- **`bindings.ini`** beside `series-x.cmd` is read for the keys without a switch
  (`SIMONE_MNK_BINDINGS` still wins). The package ships one with the default keys.
- **Borderless fullscreen** in the F10 menu (on/off, takes effect at once, `SIMONE_BORDERLESS`).
  Alt+Enter still switches.
- **FSR frame generation version** can be pinned: `fsr_fg_version = 3.1 | 4.0` in `options.ini`
  (`SIMONE_FSR_FG_VERSION`). A pin the runtime refuses falls back to its own pick.
- **`SIMONE_FSR_VERSION=3`** pins the FSR upscaler to 3.1.6 (from an earlier test build).
- `options.ini`: `wave_lanes`, mouse and keyboard, `fsr_fg_version`.
- The pipeline progress panel says that you can continue once the pipelines are compiled.

### Changed
- **English is the default language.** The OS language only when asked for (`SIMONE_LANGUAGE=auto`);
  any language can still be picked in F10.
- Merged the previous code base, versions 1.0.7 to 1.0.10: water surface mosaic fix, letterbox/pillarbox on
  16:10, 21:9 and 32:9 monitors, faster pipeline prewarm, indexed DirectStorage checks, phone call
  audio, custom resolution fix, 7 UI languages, smoother built-in mouse look, stable shader cache keys
  across line endings.

### Fixed (AMD Radeon)
- **Faces and water:** compute programs that a card with 64-lane waves refused to translate (they were
  dropped, 14 dispatches per frame) are now tried without their early-outs and skips, and, if still
  refused, translated with the forms for 32-lane waves that are tested on NVIDIA. Every program that
  translated before stays as it was.
- Four replacement shaders made for 32-lane waves declare `WaveSize(32)`, so an AMD card runs them as
  NVIDIA does.
- **BVH builder atomic UAV fences** on AMD (`SIMONE_BVH_FENCES=0|1` overrides; from an earlier test build).

### Notes
- Use the **complete ZIP**: `bin\simone.exe` belongs to the `bin\shader-replace` of the same package.
- The first start translates every shader once (20 to 30 minutes).
- Known: with frame generation on as a Series X, the HUD wobbles (it goes through the interpolation);
  as a Series S it does not.
- Tested on an AMD Radeon RX 7800 XT (RDNA 3) with ray tracing on.

## [2026.12.05-amd-fix] – 2026-12-05

Based on an earlier code base (commit `1c2a608`) with its changes up to `d5656ef3`.

### Fixed (AMD Radeon)
- **Black picture:** the descriptor heap is 1,000,000 views on every card, as on NVIDIA. On AMD it was
  2,097,152, while the replacement shaders have the slots of a 1,000,000-view heap built in (the null
  slots 606,782 and 999,999 and the heap view at 606,783): lighting and ray-traced shadows read other
  views and the picture came out black. `SIMONE_VIEW_HEAP=uncapped` keeps the larger heap.

### Added
- `SIMONE_HOST_MAX_WAVE` (32 or 64): the wave width the shader translator assumes; the card's widest by
  default.

### Notes
- The first start translates every shader once.
- Tested on an AMD Radeon RX 7800 XT (RDNA 3) with ray tracing on.
