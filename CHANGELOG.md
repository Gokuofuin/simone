# Changelog

Changes of simone. `NOTICE.md` names the earlier software that simone is based on.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

Shader recompile: yes. Every translated shader is built again after this change (20 to 30
minutes at the next start). The shader fixes below cause it. The CVV option under Added needs no shader recompile.

### Added
- A switch that leaves out copies of depth textures that no program reads (`SIMONE_TWIN_FILL`, off
  by default). The title writes the shadow maps of the local lights from a compute program. For this,
  simone keeps a colour twin of each map, and it gave the twin the content of the map before each
  program. But the program of the title writes each texel of the map, so nothing sees that content.
  With `SIMONE_TWIN_FILL=1` the copy waits until the next program is known, and it is left out if that
  program writes all of the map. The copies from the twins to the maps stay. Two game runs with
  `check`, in a room and at a street at night, compared 9.2 billion texels and found no texel that
  the program did not write. Measured on an RTX 4060 in turns: 0.04 ms less card time in each frame by
  day, and 0.08 ms less at a street at night. No shader recompile.
- A switch that removes one copy of the full picture from each frame with DLSS (`SIMONE_NIS_DIRECT`,
  off by default). DLSS has no sharpness control, so simone sharpens its picture with NVIDIA Image
  Scaling. Without the switch, simone first copies the picture of DLSS into a texture of its own.
  With `SIMONE_NIS_DIRECT=1`, DLSS writes into that texture, and the sharpen pass writes the output
  of the title from it. If the sharpen pass cannot use the direct way, simone copies as before.
  `turns` compares both ways in one run. Measured on an RTX 4060 in turns: the pass takes 0.14 ms in
  place of 0.22 ms. No shader recompile.
- Two switches for the two long frames after a load (both off by default). Measured in 8 loads: the
  longest frame at the start of the world is 0.8 to 1.3 s in place of 2.3 s. The first long frame
  (about 1.9 s) holds the first pass over the buffer views of the descriptor heap. The pass makes
  about 5,900 card buffers one after another, and most of the time the thread waits for them. With
  `SIMONE_COPY_STOCK=1` a service thread makes these buffers while the world loads, and the pass
  takes them. The buffers have the same description and hold zeros, as before. The second long frame
  (0.24 to 0.48 s, about 10 s later) is one more pass over all views. The title made more than 4,096
  changes of host copies between two frames, and the log of the changes lost some.
  `SIMONE_HEAP_CHANGE_LOG=65536` makes the log longer, so the pass looks only at the views that
  something named. No shader recompile.
- A line in the log for each pass over the buffer views that takes 50 ms or more ("heap buffer views:
  a long pass over"). It gives the cause (the first pass, or the log that was too short, with its
  count and its limit), the views, the host copies, their MB and the time. It is always on.
- A shorter hold at the menu while simone prepares the pipelines. Three changes, each with its own
  switch. An index file names the blob of each listed pipeline (`SIMONE_PIPELINE_INDEX`, on by
  default). simone does not read the shaders of a pipeline that has its blob on the drive. Before,
  it read them for about 98,000 of 102,865 pipelines only to find the name of the blob. One worker
  at the lowest priority reads them after the hold and checks the index. A missing, damaged or old
  index gives the start as it was before. The first start of a new build has no index and writes
  it. The work on the list starts when the graphics device is made, about 2.7 s earlier
  (`SIMONE_PIPELINE_EARLY`, on by default). The wait on the empty queue at the end is 250 ms in
  place of 3 s if the list names each pipeline of the title (`SIMONE_PIPELINE_HOLD_EMPTY_MS`). The
  new log line `pipelines: the hold in parts` gives the counts and the seconds of each part. Measured
  with warm files: 8 to 11.5 s in place of 22.6 s. No shader recompile.
- A switch that takes the copies of textures for the processor off the graphics queue
  (`SIMONE_READBACK_QUEUE`, off by default). The processor of the title reads the height fields of the
  water that the card computes. simone copied them across the PCIe bus on the graphics queue, which
  took 0.38 ms of each frame at a street at night. With `SIMONE_READBACK_QUEUE=1` the graphics queue
  makes a fast copy in the card's memory, and a copy queue does the slow part beside the next work.
  The title still gets no fence value before its bytes are there. In a test on the card, 3.67 MB held
  the graphics queue for 0.275 ms before and for 0.039 ms with the switch, with the same bytes. In
  the game at a street at night, the switch took 0.28 ms of card time off each frame. The frame rate
  did not change. `turns` compares both ways in one run. No shader recompile.
- A switch for the values between the shader stages (`SIMONE_PACKED_OUTPUTS`, off by default). The
  title packs two 16-bit values in one 32-bit output of its mesh and vertex programs. The translator
  gave each of them a 32-bit float of its own. The outputs of one mesh group were then too large for
  the output memory of the card, and the groups waited for each other. With the switch the translator
  keeps the packed form. The pixel program reads the packed values of the three vertices and weighs
  them with the barycentrics. The values of the vertices are the same bits. An interpolated value can
  differ by one step of a 16-bit float. A test in the lab, with changed programs and without this
  switch, made the mesh passes of a heavy stand 31 % shorter (7.29 ms to 5.06 ms on an RTX 4060 8 GB).
  In the game, the
  switch made the main mesh pass 17 % shorter beside a parked car (2.96 ms to 2.45 ms, one run each).
  The pictures were correct. The frame rate did not change there. At a
  street at night, this switch and `SIMONE_FAR_LOD=40:4` together made the card time of a frame 9 %
  shorter (33.9 ms to 30.9 ms, one run each). The switch also uses a shorter round to 16-bit floats with the same results. A card without barycentrics keeps
  the old form. A replacement shader with 16-bit inputs or outputs between the stages is not used
  with the switch on. The change builds all shaders again once, also with the switch off. A change of
  the switch does so too, and the shaders of both forms stay in the cache.
- A test switch for simpler models far from the camera (`SIMONE_FAR_LOD=<start m>:<factor>`, off by
  default). Up to the start the title chooses the detail level of a model as before. Past the start,
  each metre counts `factor` times. The near objects keep their detail, which `SIMONE_LOD_SCALE` and
  a `vehicle_lod_bias` below 0 do not do. With `vehicle_lod_bias` at 0 or higher, the near cars get
  their full detail back. Three more switches help a test: `SIMONE_FAR_LOD_TURNS` (on and off in
  turns), `SIMONE_FAR_LOD_COUNT` (the chosen levels by distance, once a minute) and
  `SIMONE_FAR_LOD_SHADOW` (one level simpler in the shadows). At a heavy stand the card time of a
  frame was 0.55 ms shorter with `40:2`. The pictures showed no difference with `40:4`. Game build
  1.0.2.1 only. No shader recompile.
- A test switch for the job threads of the title (`SIMONE_JOB_PRIORITY=normal`, off by default). The
  title asks the highest priority for 14 threads (13 of them are its job workers), and the cap of
  simone holds them at above normal. With the switch they run at normal, beside the record threads
  of the title and below the replay pool. The audio threads and the threads that record or submit
  command lists keep their priority. The three states of a test took turns in one run. At a stand
  the mean frame was 1.2 ms shorter with the switch (36.8 against 38.0 ms). In a drive no gain was
  shown: all processors stay busy, and then the job threads wait in place of the record threads. No
  shader recompile.
- A switch that draws half of the shadow maps of the local lights each frame
  (`SIMONE_SHADOW_HALF`, off by default). The title draws the things that move into the map of each
  light in each frame. With `SIMONE_SHADOW_HALF=1`, simone leaves out these draws for each map in
  every second frame and puts back the last ones. A light that moves is drawn at once. Measured on
  an RTX 4060 at a street by day: 0.39 ms less card time and 386 fewer host draws a frame. The
  shadow of a moving thing near a lamp is one frame late in every second frame. At a street
  at night the switch holds no map. The shadow maps there have one slice and a different view. A hold
  of these maps would save about 0.03 ms a frame, thus simone draws them in each frame. This
  switch does not need a shader recompile.
- The INFO line `ordering points a frame` now ends with the time a frame in which the graphics queue
  stands at a wait for the copy queue. The number is an upper bound. The adaptive frame cap does not
  use it.
- A count of the graphics pipelines in use, and a release of unused pipelines
  (`SIMONE_PIPELINE_RELEASE`, off by default). The driver has a fixed space for shader code
  (1,024 MiB with the profile of `simone.exe`). When it is full, the device is removed
  (`0x887A0005`) and Windows writes no event. A probe outside the build showed this at 3,072
  drawn pipelines and 512 MiB. A session of 5 h 14 min ended with this code with 3,831 graphics
  pipelines drawn and none released. That the space was the cause in the session is likely, not
  proved. In a long session the card memory that no pool
  names grows (1,162 MB to 1,858 MB in 5 hours in one session), and the streamed textures lose
  this memory. A probe outside the build showed the cause and the limit of a fix. The driver
  takes card memory at the first draw with a graphics pipeline. It gives nothing back when the
  pipeline is released. But a new pipeline uses the memory of a released pipeline. Thus a release
  cannot lower the memory, but it can stop the growth.
  The count is in each run: simone notes the second of the world in which a list last changed to
  each graphics pipeline. The INFO line `card memory, pipelines in use, last minute` gives the
  graphics pipelines alive and the number that a draw used in the last 10, 30 and 60 minutes of
  the world (the time in a pause does not count). A thread of its own makes the count. The cost
  at a change of pipeline of a list is one read, and one write in the first change of each
  second. A draw without a change of pipeline has no cost.
  The count rule: with `SIMONE_PIPELINE_RELEASE=count` (3,000) or `count:<n>` (1,000 to
  20,000), simone releases nothing until more than n graphics pipelines that draws used have a
  host object. Then the same thread releases the ones with no use for the longest time, until n
  minus 100 are left. It does not release a pipeline that a draw used in the last 10 minutes of
  the world, unless more than n plus 400 stay. In that case it releases the oldest of them down
  to n plus 300, but never one that a draw used in the last 60 seconds.
  The age rule: with `SIMONE_PIPELINE_RELEASE=1` (60 minutes) or
  `SIMONE_PIPELINE_RELEASE=<minutes>` (5 to 240), the thread releases the graphics pipelines
  that no draw used in the last N minutes of the world. It does this also when the space has
  room. In one session with 30, simone released 2,350 pipelines and made 1,490 of them again.
  This took 25 s of the thread of the game in 3 h 35 min, one time 1.3 s.
  For both rules: the thread releases 8 objects each 25 ms, one time each minute. The next draw
  with a released pipeline makes it again from its blob on the thread of the game, before the
  draw. The age rule also keeps such a pipeline for 2 hours of the world. simone does not
  release compute pipelines, pipelines whose draw must not be lost, and pipelines that no draw
  used in this run. The minute line gives the drawn graphics and compute pipelines with a host
  object. It also splits the time of the pipelines made again into the read of the blobs and
  the creation in the driver. Each one that takes 40 ms or more has an INFO line (the first 256).
  A list keeps its own reference to the pipeline object that it set, so a release
  cannot remove an object that the card still needs. Lists and the draw state now name a host
  pipeline by a number of its own, not by the address of the host object. The INFO line
  `card memory, pipeline release` gives the released pipelines and the card memory before and
  after. With the switch on, each draw has two more reads, and a change of pipeline takes a read
  lock. One run of the count rule with `count:1000` in the game released 106 pipelines, with no
  error and correct pictures. No released pipeline was asked for again in that run. Thus the split
  of the time is not tested in a game.
  `docs/environment-variables.md` describes the switch. No shader recompile follows from this
  change.
- An adaptive frame cap: `SIMONE_FRAME_CAP=<low>-<high>`, for example `25-30`. simone starts at
  the low number. It takes the high number when the frames of play have clear room for it, and
  the low number again when they do not. A single number works as before. It is off by default.
  Two runs in the game on the test route (2026-12-26) gave these results. With `18-22`, the cap
  took the high number in the first stand and the low number at the drive. It took the high number
  again 52 s after that and held it to the end, with no error. With `25-30`, the cap did not take
  the high number. The work of a frame was 35 to 41 ms, and a step up needs 29.0 ms. In a room
  with a light view, the step up came but often did not hold. Runs with a fixed 30 showed that
  such a view holds 29 to 30 frames a second, also with stretches of late frames. After one long
  frame the queue of frames of the title is empty, and each flip is a little late. Thus late
  frames are no longer a reason for a step down. At the high number, a late flip now starts a
  refill of the queue: each tick comes 2.7 ms later, for 20 frames at the most. In a run of 22
  minutes, most of it in a room, the cap held 30 for 893 s. The rule before held it for 44 s in
  the same run.
  The frame rate cannot show the room, because the cap holds it. Thus simone measures the work of
  each frame: the larger of the time from one present to the next without the sleep of the cap,
  and the busy time of the card in the same time. With 30 as the high number, a step up looks at
  the last 10 seconds of play. The mean work of these frames must be 30.7 ms or less, and at most
  5 % of them may need more than 34.0 ms. Before, 95 % of the frames had to need 29.0 ms or less.
  Views with a card time of 30 ms thus stayed at 25, although such views hold 29 to 30 frames a
  second.
  A step down does not count the ticks of a refill. A frame that waited for its tick counts with
  33.3 ms at the most. Before, the refill ticks of 36.0 ms brought step downs by themselves: in one
  case 32 of the last 45 frames were such ticks and 5 were late. A step down also comes when the
  last 300 frames of play (10 seconds) took more than 34.5 ms each on average. This count takes
  every frame as it is. Thus a load that is too slow for 30 does not stay there because of the
  refill ticks. A refill now rests for 150 flips after each run. Before, one refill came after
  the next in one view, and that view ran at 28 frames a second although its frames needed 25 to
  29 ms.
  A step down comes when the last 45
  frames of play, or fewer, took 100 ms more than 33.3 ms for each of them (less than 28 frames a
  second). A load of 40 ms a frame steps down after 0.6 seconds. One long frame, or a few, do not
  cause it. After a step down,
  simone waits 30 seconds or more before the next step up, and the wait doubles when a step up
  fails. The wait does not double for a step up that fails in the first 30 seconds after a
  pause, the map or a load. Loads and menus cause no step.
  The log has one line for each step and one line each minute with the time at each rate, the
  late frames and the refills. This change needs no shader recompile.
- The upload by block leaves out the read of the blocks that the title did not write
  (`SIMONE_UPLOAD_WATCH`, on by default, `0` or `off` turns it off). `SIMONE_UPLOAD_BLOCKS` sends
  only the changed blocks of a buffer, but it must find them first. With the switch on, the layer
  asks the write watch of Windows for the pages that the title wrote. Then it reads and compares
  only the blocks in those pages. If a buffer has no write watch, or if Windows refuses a query,
  the layer reads the whole buffer, as with the switch off.
  In one run each, the read, the compare and the queries used 74 to 81 ms of processor time in
  each second with the switch on (387 to 396 MiB compared). They used 157 ms with the switch off
  (343 MiB compared). These are full minutes. No gain in the frame time was shown.
  The layer sends only bytes that it read. If the card gets the right to write a copy while the
  layer reads the buffer, the layer drops the sums and reads the whole buffer again. A unit test
  with real watched memory forces this case. A file that Windows reads directly into title memory
  is noted as a write after its bytes are in, because Windows can report the page too early.
  Taken buffers and readback buffers go up whole, as before.
  `SIMONE_UPLOAD_WATCH=check` also reads the blocks that it can leave out and compares them with
  their sums. An ERROR line that starts with `SIMONE_UPLOAD_WATCH=check` reports a block that
  changed with no write reported. The minute line of the uploads gives the counts of the last
  minute and the counts since the start. `docs/environment-variables.md` describes the switch.
  A check run of 3 minutes with a drive in a car found 0 blocks that changed with no write
  reported, and 11 blocks that changed in a write that raced with the read. That run and two runs
  with the switch at `1` (the save page and a drive in a car) gave no error line. The pictures of
  the two runs with `1` were correct. No shader recompile.
- The sampler (`SIMONE_SAMPLE`) also lists, for the replay threads, the callers of the functions
  that allocate and copy memory.
- A measurement tool that compares the old path and the new path of a cut of the replay in one
  run (`SIMONE_CUT_AB`, off by default). The paths change in turns of some frames. One time each
  minute a line gives the processor time for each draw of both arms and their difference. Two runs
  cannot show a gain of some percent, because the place and the load differ between them. The
  value `each` measures each cut by itself.
  `docs/environment-variables.md` describes the switch. No shader recompile follows from this
  change.
- Fewer bytes go to the card for buffers that the title writes and the card only reads
  (`SIMONE_UPLOAD_BLOCKS`, on by default, `0` or `off` turns it off). At each close of a write
  lock on such a buffer, the layer sent the whole buffer to its copy on the card. Now the layer
  reads the buffer one time, makes a sum of each block of 4 KiB, and sends only the blocks whose
  sum is not the sum of the last upload. Changed blocks that are neighbours go up as one copy.
  The whole buffer goes up at the first compared upload, when more than half of it changed, and
  at each 64th compared upload. A buffer that changes always stops the compare for 16 to 256
  uploads and then tries again. Buffers below 64 KiB and above 4 MiB go up whole, as before. The
  compare stops for a buffer when the card can write its copy. Buffers that the card writes (the
  taken buffers of the write-combined heap and the readback buffers) are not compared, because
  their copies do not hold the bytes of the last upload. The sum is a universal hash with a
  random key and 128 bits. Two different blocks get the same sum with a chance of at most 1 in
  2^64. The sums use 16 bytes for each 4 KiB of a compared buffer, and each thread that uploads
  keeps a copy of the largest buffer that it compared (4 MiB at most). `SIMONE_UPLOAD_BLOCKS=check`
  compares each upload with the whole buffer, reads a copy back from the card at most one time
  in 50 ms, and writes an error line when the copy is not the whole buffer. The check mode is
  not for play, because each read waits for the card. One log line a minute gives the bytes
  asked, the bytes compared, the bytes uploaded and the time in the compare. Not tested in a
  game. No shader recompile follows from this change.
- New measurement tools for the replay threads (`SIMONE_DEFER_RECORD`). `SIMONE_REPLAY_COST=1`
  puts up to four lines into the 5 second report. Line 1 gives the processor time of the replay
  jobs for each draw or dispatch (the processor time of the thread, without the time that the
  thread waits for a processor). Line 2 gives the reads of title memory in place by size, and the
  reads of more than 64 KiB by their maker. Line 3 gives the closes of write locks on buffers and
  the uploads that follow. Line 4 compares each upload with the last upload of the same buffer in
  blocks of 4 KiB. The tool names a buffer by a number that no other buffer gets. Thus a new
  buffer at the address of a released buffer counts as a first upload. For line 4 the tool reads
  each buffer a second time, so the switch is not for play. `SIMONE_SAMPLE=1` has a new scope
  `replay threads` in its report: the samples at work by leaf, by function in the stack, and by
  the module outside `simone.exe` with the function of `simone.exe` that called into it. Without
  the switches nothing changes. No shader recompile follows from this change.
- The replay of a barrier call with up to 8 groups builds the groups on the stack. Before, each
  such call made a vector on the heap. The calls to the host are the same, also with
  `SIMONE_BARRIER_DEDUP`: a unit test compares the groups of the two forms. A run of calls that
  `SIMONE_BARRIER_JOIN` joins keeps the vectors. The gain is small and was not measured alone. No
  shader recompile follows from this change.
- Less processor time in the replay threads (`SIMONE_DEFER_RECORD`): the name of a pipeline is a
  shared text now. A list keeps the names of the pipelines that it binds, for the reports of a slow
  submission and of a device removal. The first bind of a pipeline in a list made a copy of the
  name on the heap and compared it with the names that the list had, and a frame has many lists.
  In a sampled stand in the world this was 2.0 % of the processor time of the replay threads
  (about 0.04 processor). Now the list keeps a second reference to the same text, and the sampler
  finds no time there. The reports show the same text. The picture does not change. No shader
  recompile follows from this change.
- A pause page that stays blank while the stream memory pool is at a limit of simone: a warning,
  three remedies and counters. No shader recompile follows. Lab runs of the game
  showed the three remedies and correct menu pages. A session of some hours is not tested. The
  unit tests replay the owner session of 2026-12-25 and runs of 2026-12-26.
  - `SIMONE_STREAM_PAUSE_RAISE` (on by default, `0` turns it off): simone looks at the pool one
    time each second. When 5 looks of a pause in a row had a refusal for the budget and the pool's
    use was less than 64 MiB below the limit of the pause loan, the log has one WARN line for that
    pause (`the title is paused for ... and stands at the pause's limit`). The line gives the
    pool's use, the limit, the refusals, the loans, the hand-outs and the releases. From that look
    simone raises the limit by 64 MiB at each second with a refusal, up to the title's own budget,
    for that pause only. simone does not raise the limit above the title's own budget. The pool of
    the title has that size on its console. simone does not know the behaviour of the title with a
    larger pool budget. The card has no memory for more. With the default loan the limit is the
    title's own budget already, so the raise applies only when `SIMONE_STREAM_PAUSE_LOAN_MB` names
    a smaller loan. With `0` the WARN line comes also.
  - `SIMONE_STREAM_PAUSE_COVER` (on by default, `0` turns it off, needs
    `SIMONE_STREAM_BUDGET_STARVE`): the end of a pause. Before, the title saw the lowered budget
    again, and a pool above its budget got no hand-out until the title gave back all that the
    pause lent. In one session the title gave back 140 MB in less than 6 seconds, down to a
    budget that starved it. In one run with a fixed budget, a minute of the world after a load
    had no hand-out and 63 million refusals. Now the first request or release after each pause
    raises the pool budget to the first step of 64 MiB at or above the pool's use, also when the
    world before the pause was not starved. The limit is the room of the card, or 320 MiB above
    the start value without room. Above this limit the rule before applies: the title gives
    memory back, and simone raises the budget to the use when the use does not go down for 6
    seconds, or after 30 seconds. The budget comes down again only in steps, when the card is
    over its target and the title leaves a step unused. The rule does not apply with a fixed
    `--stream-budget`. The log has an INFO line
    (`pool budget put up from ... at the end of a pause`).
  - `SIMONE_STREAM_BUDGET_STARVE` has a second measure for a starved title. One run stayed at
    2,587 MB of a pool budget of 2,588 MB for two minutes. It had 7,449 refusals each second,
    below the 20,000 of the first measure, and it got no step. It had 218,969 hand-outs
    (22,187 MB) in one minute and gave back as much. Now the title is starved also when the last
    20 seconds had 10,000 hand-outs or more, the pool was less than 128 MiB below its budget in
    15 of the seconds, and 3 or more of those seconds had a refusal. A stand with room has 400 to
    900 hand-outs in 20 seconds. A drive with room in the pool is not near its budget. The limits
    of the step do not change: room on the card, or 320 MiB above the start value, and no step
    back for 900 seconds. The two log lines of a starved title give the hand-outs and the measure
    that applied. The minute line `streamed memory, last minute` gives the figures of this
    measure after `turn-over:`: the seconds that counted, the seconds with the pool near its
    budget, how many of those had a refusal, and the largest number of hand-outs in 20 seconds.
  - The line at 10 seconds into a pause and the line at the end of a pause now give the
    hand-outs and the releases of the pause (count and MB) and the MB of a raise of the limit.
  - A diagnostics build adds the counts of the title's fit of mip level caps to the minute line
    `streamed memory, last minute` and to the lines of a pause: the calls, the calls with a
    shortfall, the MB of the shortfall for each such call, the MB that the lowered caps save, and
    the calls with a shortfall that lowered nothing. A release build has no hook on this function.
  - The line `the card is over its target with no kept textures` came each 5 seconds in a loaded
    scene. It now comes when the state starts, then one time each 60 seconds at the most with the
    number of back-offs that had no line, and one time when 60 seconds had no back-off. The count
    of back-offs in the minute line does not change.
- Less work for the card from ordering points (barrier calls and starts of host command lists).
  A study counted about 700 of them in a frame. No shader recompile follows.
  - `SIMONE_BARRIER_DEDUP` (on by default, `0` turns it off): a global barrier that has the four
    values of an earlier global barrier of the same host `Barrier` call is not given to the host.
    Two equal entries of one call state the same order, so the effect is the same. In one capture
    of 2.5 frames, 1,249 of 3,086 global barriers were repeats.
  - `SIMONE_BARRIER_JOIN=1` (off by default): barrier calls of the title that follow each other
    with no command between them go to the host as one call. This works with `defer_record` only.
    simone does not join calls with a depth twin, calls that name the same texture, or calls with
    more than 256 groups together.
  - `SIMONE_SKIP_IDLE_LISTS=1` (off by default, a test switch): a host list with no work is not
    given to `ExecuteCommandLists`. With this switch the pause menu does not show, so do
    not use it for play. The gain is about 0.1 ms of card time a frame.
  - `SIMONE_SYNC_PROBE=<draw phase>:<dispatch phase>` (off by default, needs `SIMONE_GPU_PASSES`):
    a probe that measures in one run the card time of one more global barrier before a draw,
    before a dispatch, and of one more host list. The run goes through four arms in turn, and a
    log line each minute gives the costs in microseconds.
  - Each minute the log line `ordering points a frame` gives the host lists, the
    `ExecuteCommandLists` calls, the barrier calls and the barriers of a frame, and how many each
    of these switches removed.
  - Lab runs of the game used these changes with no error. `docs/environment-variables.md` has the details.
- simone gives the card buffers of each life their own heaps (`SIMONE_HEAP_LIFE`, on by default,
  `0` gives one pool as before). Tested in lab runs of up to 24 minutes, not in a long session. A heap goes back to the system only when it
  holds no buffer, and simone never moves a buffer. Before, the placed card buffers were in one
  pool of heaps of 128 MiB, and each heap came to hold buffers of all lives. In two sessions of 5.4
  and 7.4 hours on a card of 8 GB, the heaps of the peaks stayed for the last 4 hours (10 and 12
  heaps), with 401 and 572 MB of free space in them in the mean of that time. The card was over its
  target for most of that time. Now the card kind has four pools. `card frame` holds the buffers
  that live for a few frames (the scratch, the decoded inputs and the instance arrays of ray
  tracing) in heaps of 64 MiB. `card stays` holds the buffers that live as long as the run (the
  indirect arguments of a command list, the empty top level structure) in heaps of 32 MiB. `card
  geometry` holds the chunks of streamed geometry in heaps of 32 MiB. `card ray tracing` holds the
  structure memory, the prebuilt structures and the positions of ray tracing in heaps of 32 MiB.
  The upload, read-back and shared kinds do not change. The smaller heap gives the gain: a heap of
  8 geometry chunks becomes empty where a heap of 32 chunks does not, and a buffer that stays holds
  32 MiB and not 128 MiB. The split makes the smaller heap possible: the frame buffers have their
  own heaps and their own spare, so the work of a frame makes no heap. Only `card frame` keeps a
  spare. The four card pools share the bound of `SIMONE_HEAP_KEEP_MB`, a quarter each. Each of the
  three pools with no spare keeps at least one empty heap for `SIMONE_HEAP_KEEP_SECONDS` (20 s)
  after the heap became empty, also while the card is over its target, where the bound is 0.
  Without this rule, a pool that needed one chunk more than its heaps hold made a heap and
  released it again each time that the chunk came and went. In the model of the unit tests, a
  chunk that comes and goes 10 times made 12 heaps without the rule and makes 2 with it.
  `SIMONE_HEAP_KEEP_MB=0` turns this rule off too. The rules for the release of a heap are the same
  code for each pool. At the worst the card pools hold 224 MiB in four almost empty heaps and one
  spare, where the one pool held 256 MiB. On a card over its target the three kept heaps add at
  most 96 MiB (3 x 32 MiB) to this, each for 20 s. The price is more heaps made, each a driver call
  on the thread that needs the buffer. A model of a session of 4 hours with invented lives held 199
  to 337 MB less than the one pool and made 58 to 68 heaps against 11 (1 of them for frame
  buffers). Without the kept heap of the three pools, the same model held the same memory and made
  58 to 75 heaps. The model has steps of one minute and the kept heap stays for 20 s, so the model
  shows only a part of the effect of this rule. `SIMONE_HEAP_LIFE_MB` (four sizes in MiB,
  `frame,stays,geometry,ray tracing`, default `64,32,32,32`) sets other heap sizes for a trial. With the switch on, the two minute
  lines of the buffer heaps start with `placed-buffer heaps by life` and give each count for each
  pool, with the heap size of the pool. With `0`, the lines and the behaviour are as before. No
  shader recompile follows from this change.
- simone moves shown textures out of nearly empty texture heaps, so that these heaps go back to
  the system (`SIMONE_HEAP_MOVE`, on by default, `0` turns it off, `mip` moves only the textures of
  mip handles). A heap goes back to the system only when it is empty. In a session of 5 hours on a
  card of 8 GB the free space in the heaps of simone grew from 181 MB to 1155 MB (732 MB of it in
  the texture heaps), with 547 MB of streamed textures alive and the card over its target. The
  rule by heap (`SIMONE_KEPT_BY_HEAP`) can only empty a heap that holds kept textures alone. Now,
  while the card is over its target and that rule did not give sufficient heaps back, a thread
  (`simone-heap-mover`) selects the heaps that hold the fewest shown bytes. For each texture in
  them simone makes a texture of the same shape in a different heap that exists, copies each level
  on the card and shows the copy. The slots keep the old texture until the copy runs, as for a
  change of a mip handle. The thread moves at most 16 textures and 8 MiB each 50 ms. The textures
  of loaded handles are moved too. simone does not move a texture of a view that the title placed,
  a texture that the title reads, a texture with a change on its way, a texture that two handles
  show, a 1D texture, a multisample texture, or a texture of a loaded handle that has or had a
  resource object. The old texture of a loaded handle stays in its usual state during the copy. A
  texture that finds no place in a heap that stays is not moved in this step (at most 4 such
  textures in a step). When simone moved no texture out of a selected heap for 2 seconds and two
  passes over the handles, it leaves this heap alone for 60 seconds and selects a different one.
  Two rules stop heaps that go back and are made again at once. A test of an earlier mover made
  85 heaps in 5 minutes
  (the longest call 37 ms, on the thread that needed the texture), because it made a pool full and
  each texture that found no room then made a heap, which went back when its textures were
  released. Rule 1: simone clears a heap only while the other heaps of the same pool keep the
  size of one heap free after the move. simone drops the kept textures of a heap only while the
  other heaps of the same pool have at least the free space of this heap. Thus a heap with 60 MiB
  of kept textures goes back when the other heaps have 4 MiB free, and a heap that is almost all
  free space stays while it is the room of its pool. Rule 2: simone holds a heap that it
  made while the card was over its target for a texture that found no room. The next such
  textures go into it. The hold ends 20 seconds after the last texture went into the heap, or
  60 seconds after it when the other heaps of the pool have less than the size of one heap free.
  A texture that the mover puts into the heap does not make the hold longer.
  New log line `heap mover, last minute` (INFO, once a minute, after `texture heaps, last
  minute`): the textures and MB moved, the textures that found no place, the heaps cleared, left
  alone and made, the heaps held, the steps of the thread with the longest step, the heaps that
  the budget asks back, and the free MB of each pool. With `SIMONE_HEAP_MOVE=0` no texture is
  moved and the two rules do not apply.
  Cost: at most one heap (64 MiB) for each pool stays longer than it would stay without the
  rules. A moved texture costs one placement on the thread of the mover and one copy on the card
  in the next drain. Limits: the mover handles the texture heaps only. In the session above,
  423 MB of the 1155 MB of free space were in the heaps of buffers, geometry and ray tracing
  structures, which the mover does not handle. Each heap that goes back lowers the free space
  that the rule of the free space counts, so the store of kept textures can become smaller while
  the card is over its target. Not measured: this change had no game run. Runs of the earlier
  mover (without the two rules, without the textures of loaded handles) moved 717 textures with
  correct pictures. No shader recompile follows from this change.
- The heaps of the streamed textures give memory back when the card is over its target
  (`SIMONE_KEPT_BY_HEAP`, on by default, `0` gives the rule before). Before, simone dropped the
  oldest kept textures until the heaps had the free space that the budget asks for. The kept textures
  lie between the shown textures, so no heap became empty and no memory went back to the system. A
  session of 2 h 48 min on a card of 8 GB ended 516 MB over the target, with 861 MB of free space in
  the heaps and with no kept texture. Now a look at the card's memory has two aims. With the use above
  the target, simone drops the kept textures of the heaps that hold only kept textures, the heap with
  the fewest kept bytes first, until the use is one heap below the target. An empty heap goes back to
  the system. Then simone holds the free space in the heaps as before, but never more than the
  reserve of the budget. New log line `texture heaps, last minute` (INFO, once a minute): for each
  pool the heaps, how full they are, what the heaps under half full hold, and the time of the
  placements with and without a new heap. The line `mip textures, last minute` shows the heaps that a
  drop emptied. New switch `SIMONE_TEXTURE_HEAP_MB=<8..256>` for the size of a heap (default 64, as
  before). Cost: each texture that simone makes, drops or keeps does one more operation on a map of
  the heaps below a lock of its own. This time was not measured apart. The placement of a texture in
  a heap takes 20 to 35 microseconds. A look that asks for a heap back reads that map once (tens of
  heaps). A look with the card below its target costs the same as before. Measured with this change
  alone on an RTX 4060 with 8 GB (a stand in the world, a test ballast of 1700 MB for 200 seconds,
  one run for each rule): 1 heap of 13 went back, and 312 to 381 MB stayed free in the heaps (no heap
  and 316 to 480 MB with the rule before). The nearly empty heaps hold textures that the title shows,
  and a drop of kept textures cannot empty them. In a walk of 22 minutes with a test ballast of
  1450 MB (one run for each rule, the same exe), in the minutes of the world with the card over
  its target: with the new rule simone held 7 to 125 MB of kept textures, the title read 372 MB in
  a minute as a mean of 5 minutes, and the card was 625 to 670 MB over its target. With the rule
  before, simone held 0 to 5 MB, the title read 2305 MB in a minute as a mean of 8 minutes (2018
  MB in the 5 minutes in the same room), and the card was 761 to 829 MB over its target. No heap
  was made in the ballast of either run. Limits: the two runs started equal (6071 and 6157 MB in
  use, 611 and 608 MB kept, 25 heaps), but they did not take the same way. With the new rule a
  menu stayed open for the first four minutes of the ballast. With the rule before, the player
  left the house in the last three minutes of the ballast, and the stream budget went 5 steps down
  (2 steps with the new rule), which makes more reads too. The run with the rule before ended with
  a device removal (0x887A0005) five minutes after the ballast was given back, with the card below
  its target. The cause is not known. With both rules the card stays over its target in this test.
  No shader recompile follows from this change.
- Card memory in a long session: a new log line each minute, and a trim in a pause. In a session of
  5 hours on a card with 8 GB, the card memory that no pool of simone names grew from 1,162 MB to
  1,858 MB. The streamed textures lost this memory. The release log did not show the owner. The
  possible owners are the pipelines, the command allocators and the host command lists: simone
  kept each of them until the end of the run, and a command allocator keeps the memory of the
  largest command lists that it held.
  The new INFO line `card memory, owners outside the pools` gives, for each minute: the number of
  live graphics and compute pipelines and of pipelines made in the minute, the command allocators
  (alive, free, and not used in the last 5 minutes of the world), the host lists (alive, idle, and
  not used), the card memory that no pool names, and the shared memory of the PC in use.
  The trim: when the game is paused for 5 seconds, simone releases the free command allocators and
  the idle host lists that the world did not use in its last 5 minutes. simone keeps all that the
  world used at the same time in these 5 minutes, and 16 direct allocators, 4 copy allocators and
  32 lists more. Thus the first frames after the pause do not make these objects again. A thread
  of its own releases 8 objects each 25 ms, only while the game is paused, and only objects whose
  work on the card is finished. Two frames after the last release, the INFO line `card memory,
  pause trim` gives the number of released objects and the card memory in use before and after.
  With this line, a session shows if the allocators and the lists hold much card memory. The
  quantity of memory that the trim gives back is not measured yet. simone does not release
  pipelines. `SIMONE_PAUSE_TRIM=0` turns the trim off. `SIMONE_PAUSE_TRIM=all` is a measurement:
  it releases each free allocator and each idle list in a pause, and short stops are possible
  after the pause. `docs/environment-variables.md` describes the switch. No shader recompile
  follows from this change.
- Card memory: simone tells Windows which memory must stay on the card. When the process uses
  more card memory than its budget, Windows moves a part of that memory to the memory of the PC.
  The card then works slowly with that part. Before, each heap and each resource of simone had the
  same priority, so Windows could move a render target as easily as a texture of a far object.
  Now simone calls `ID3D12Device1::SetResidencyPriority` one time for each heap and each
  committed resource that it makes on the card. The high priority goes to the memory that each
  frame needs: render targets, depth textures, textures with unordered access, the heaps of the
  alias pool, the heaps of targets among the placed textures, the textures of frame generation
  and of the sharpening pass, the fed graphics heap, the host copies of title memory, the memory
  for binding, the ray tracing memory, upload memory on the card and the card heaps of placed
  buffers.
  The chunks of streamed geometry are in these buffer heaps, and a priority applies to a whole
  heap, so they have the high priority too. Streamed textures and kept mip textures keep the
  default priority. Diagnostics memory and a kept empty heap of placed buffers get the low
  priority. Memory in the PC gets no priority. The priority is a hint for Windows. It does not
  change the picture, and it changes nothing while the card has free memory. The effect on a
  full card is not measured yet. `SIMONE_RESIDENCY_PRIORITY=0` gives the old behaviour. No shader
  recompile follows from this change.
- Card memory: the heaps of placed buffers have two new log lines, and an empty heap can stay for
  a short time. simone cuts small host buffers from heaps of 128 MiB. An empty heap was released
  at once, except one spare of each kind. When the need for buffers moved by more than one heap,
  simone released a heap and made a heap again a short time later. Each make call is a driver
  call on the thread that needs the buffer. Now a kind keeps at most `SIMONE_HEAP_KEEP_MB` (256)
  of empty heaps past the spare, each heap for `SIMONE_HEAP_KEEP_SECONDS` (20) after it became
  empty, and simone takes a kept heap before it makes a heap. While the card memory in use is
  above the target of simone, the card kind keeps `SIMONE_HEAP_KEEP_FULL_MB` (0, thus no heap):
  simone releases the kept card heaps at the next look, at most 1 second later. Thus the free
  space in these heaps on a full card is not larger than before. `SIMONE_HEAP_KEEP_MB=0` gives the
  old behaviour. Each minute the log has the line `placed-buffer heaps of 128 MB, last minute`.
  It gives for each kind the heaps held, the empty heaps, the heaps made with the time of the
  make calls and the longest call, the heaps released, the heaps made at most 60 s after a release
  of the same kind, and for the kept heaps the number used again and the number released without
  use. The line `placed-buffer heaps of 128 MB, their fill` gives for each kind the number of
  heaps, the MB taken, the MB free and the number of heaps that are less than 25 % full. It gives
  the same numbers for each class of use (buffers, geometry, ray tracing, others). The effect of
  the kept heaps is not measured yet. No shader recompile follows from this change.
- New switches for the processor time of the record threads of the title. All of them are off by
  default, because no game run has proved them yet. In a drive on a CPU with 6 cores, all
  processors that the title can use are busy, and the record threads of the title are ready without
  a processor for two thirds of the time that they can run.
  `SIMONE_CPU_SPLIT=<n>` (with `SIMONE_CPU_RESERVE`) keeps the reserved processors free with CPU
  sets and not with the affinity mask of the process. The threads of the title and the threads of
  simone that a frame or the sound waits for stay on the processors of the title. The audio decoder
  threads, the storage workers, the lander and the pipeline workers can also use `n` logical
  processors of the reserved cores. The background threads of the host D3D12 and the writers of
  simone run only there. With `1`, the last logical processor gets no thread of the process.
  `SIMONE_RECORD_PRIORITY=above` gives the record threads of the title one priority step more (above
  normal, the level of the job threads of the title and of the replay pool).
  `SIMONE_THREAD_STATS=1` writes log lines `threads, last minute:` with the processor time and the
  time ready without a processor for each group of threads.
  `SIMONE_SPLIT_ALTERNATE` and `SIMONE_RECORD_ALTERNATE` change between the two states in one run,
  as `SIMONE_REPLAY_ALTERNATE` does. The key `alt` of the `SIMONE_FRAME_TRACE` line now reports the
  alternation that runs. `docs/environment-variables.md` describes all five switches. Without the
  switches nothing changes. No shader recompile follows from this change.
- The XMA decoder of simone runs at the highest thread priority while the replay pool runs above
  normal. The default priority of the decoder thread is above normal. With the entry below the
  replay pool runs above normal too, and in a drive all usable processors are busy. The decoder
  then waited for a processor behind the pool threads: in a measured drive minute it started 166
  times more than 5 ms late (`xma_wake_late` in the log line "audio, last minute"). Now the
  decoder runs at the highest priority in this case, and in a drive with the same keys it started
  late 11 times. The mixer thread of the title stays above the decoder. A value of
  `SIMONE_XMA_PRIORITY` applies in each case, and `SIMONE_XMA_PRIORITY=1` gives the old behaviour.
  Without a replay pool, or with `SIMONE_REPLAY_PRIORITY=normal`, nothing changes. No shader
  recompile follows from this change.
- Long frames in a drive: the replay pool runs at the priority of the title's job threads. With
  `SIMONE_DEFER_RECORD` the title's `ExecuteCommandLists` waits for the replay pool of simone. The
  pool threads ran at the normal priority, below the title's job threads. In a drive all usable
  processors are busy, and a pool thread then lost its processor in the middle of a job. The frame
  trace showed this as the main part of the long frames of a drive: one `ExecuteCommandLists` call
  waited for one pool job that ran for 17 to 23 ms and used a processor for 4 to 5 ms of that time.
  Now the pool threads run above normal, as the title's job threads do. Two measured drives changed
  between the two states each 2 seconds. With the new priority a pool job used a processor for
  0.93 of the time that it ran (0.54 before), and `ExecuteCommandLists` waited 1.6 ms for the pool
  in each frame (9.0 ms before). 1 of 566 frames was longer than 75 ms (17 of 597 before), and the
  99th percentile of the frame time fell from 85.7 ms to 68.3 ms. The middle frame time and the
  frame rate did not change. The XMA decoder of simone has the same priority as the pool, and its
  late starts became more frequent in these drives (`xma_wake_late` in the log line "audio, last
  minute"). The entry above moves the decoder above the pool for this reason.
  `SIMONE_REPLAY_PRIORITY=normal` gives the old behaviour. `SIMONE_REPLAY_PRIORITY=highest` is
  possible, but it puts the pool above the audio decoder threads and it gave no more. New
  measurement switches, off by default: `SIMONE_REPLAY_BOOST`, `SIMONE_REPLAY_BOOST_SCOPE` and
  `SIMONE_REPLAY_ALTERNATE` (`docs/environment-variables.md` describes them). The
  `SIMONE_FRAME_TRACE` line has a new key `alt`. No shader recompile follows from this change.
- Streamed textures in a fast drive: the thread that submits the frame makes fewer host textures.
  When the title streams mip levels, simone makes a host texture for each set of levels. The thread
  that submits the frame made this texture when it sent the upload, and the frame waited for that.
  In a drive at speed the title asks for many sets at one time: 18 seconds of a measured drive made
  5,809 textures on that thread in 341 ms, and one frame took 15 ms for them. Now the thread that
  prepares the bytes of the read makes the texture (a DirectStorage worker, or the thread of the
  title that loads a texture whole), before it queues the upload. In the same drive the submit
  thread then made 78 textures in 4 ms. The texture and the upload are the same as before. The long
  frames of a drive do not go away with this change, because their main part is a different wait.
  `SIMONE_MIP_TEXTURE_EARLY=0` gives the old behaviour. No shader recompile follows from this
  change.
- New switch: `SIMONE_FRAME_TRACE=1` (or a least frame time in milliseconds, for example `75`). It is a
  measurement tool and it is off by default. The log gets one line for each frame of the title (or for
  each frame that is at least that long). The line gives the time between the two presents, the number of
  busy processors, the page faults, the draw calls, and the time that the layer spent in each part of the
  frame: the `ExecuteCommandLists` calls, the present, the wait for the frame event and the frame cap, the
  wait of the render thread for the card, the mip uploads and the texture drain on the submitting thread,
  the host textures made there, the level reads, the DirectStorage requests and the time that they waited
  for a worker, the hand-outs of streamed memory, the work of the replay pool with its processor time,
  and the position of the camera. The lines of five seconds give only averages, and one long frame does
  not show in them. With this line a script can put each long frame beside the work that fell into it.
  The draw count is the count of the draws that simone made on the host lists between the two presents.
  With `SIMONE_DEFER_RECORD=stream` a long frame thus has draws of the next frame in its count.
  `docs/environment-variables.md` lists the keys. Without the switch nothing changes. No shader recompile
  follows from this change.
- New switches for the world detail of the title: `SIMONE_LOD_SCALE=<0.25..4>`,
  `SIMONE_PED_DENSITY=<0..1>` and `SIMONE_VEHICLE_DENSITY=<0..1>`. They make the title do less world
  work in each frame. The frame rate is not the aim: the aim is a lower processor load at the frame cap.
  Without a switch nothing changes. `SIMONE_LOD_SCALE` sets the `lod_scale` option (the distance scale of
  object detail, also in `settings.ini` and in the `F10` menu). A value below 1 makes the title use the
  models with less detail nearer to the camera. `SIMONE_PED_DENSITY` and `SIMONE_VEHICLE_DENSITY` put a
  scale on the density of the people and of the vehicles that the title puts into the world by itself.
  `0` gives a world without such people or vehicles. The switches work with game build 1.0.2.1 only.
  Measured in the world on an RTX 4060 with a CPU of 6 cores at a cap of 20 frames a second, one run for
  each value, without the "D3D Background Thread" threads: the two densities at `0.5` saved nothing that
  the measurement shows, at `0.25` about 0.7 processor when the player stands and 1.0 when the player
  walks, at `0.1` about 0.8 and 1.4, and at `0` about 1.9 and 2.1 (from 7.8 and 8.6). `SIMONE_LOD_SCALE=0.5`
  saved about 0.7 processor when the player stands and nothing when the player walks. The load of the
  card stayed the same. With a density of `0.25` or less the parked cars near the player are gone. No
  shader recompile follows from this change.
- New log line "game save: update written and flushed" at INFO in every build, one for each save
  update of the title (`XGameSaveSubmitUpdateAsync`). It shows the container, the bytes written, the
  time of the write with its flush, the time that the update waited for an earlier save operation, and
  the id of the thread that did the write. If an update is not written, a warning shows the result that
  the title gets. Before, an update that was refused for its size, for the quota or for a name conflict
  left no line in the log. Measured in the world: the title saves its automatic save (about 310 KB) one
  time each minute, the write takes 10 to 76 ms, and the call comes on a thread that simone made, not
  on a job thread or a frame thread of the title. The times between presents show no longer gap at a
  save. The save data and the result for the title do not change. No shader recompile follows from this
  change.
- New switch: `SIMONE_D3D12_BACKGROUND=fast|off|noprofile`. It sets the background work of the
  Direct3D 12 runtime after simone makes the device (`ID3D12Device6::SetBackgroundProcessingMode`). In
  this work the graphics driver compiles the shaders of the pipelines again, on the threads with the name
  "D3D Background Thread". `fast` permits intrusive measurements and commits the results at high
  priority. `off` starts no background work. `noprofile` stops the profiling by the system. Windows
  accepts `off` and `noprofile` only in Developer Mode. If Windows refuses a mode, the log has a warning
  and the runtime stays as it is. Without the switch nothing changes. Measured in the world on an RTX 4060
  with a CPU of 6 cores: the background threads used 0.2 to 1.7 processors while the driver's shader
  store for the exe name was new, and 0.01 to 0.2 processor after about ten runs. With `off` or
  `noprofile` they used none, and the process held 0.9 GB less memory. But the driver then used 0.1 to
  0.3 processor more in the draw calls. Thus `off` helps only while the store is new, and it is not the
  default. `fast` did not end the work sooner. No shader recompile follows from this change.
- New switch: `SIMONE_DSTORAGE_WORLD_JOBS=<0..64>`. While the title runs its world, the DirectStorage
  workers run at most this many requests at one time. The default is a third of the usable processors, at
  least 2, for a process with 12 usable processors or fewer (3 for 10 usable processors). A process with
  more processors has no limit by default. On a pause menu, on the map, on a front-end screen and before
  the world (a load), all workers run. `0` sets no limit, as before. Before, a burst of texture requests
  in the world used all workers at the same time, and the frame and the sound lost processor time. With
  the limit on, the helpers take requests in the world only while a request waits 250 ms or longer. Thus a
  normal burst stays in the limit, and a backlog gets help. The urgent order starts small batches first,
  so the limit delays the batches that read ahead. The minute line of DirectStorage counts the starts that
  the limit held. Textures can arrive later in a burst. A load screen that the title shows while a player
  is in the world also gets the limit. The effect on frame times is not measured in a game run. No shader
  recompile follows from this change.
- New switches for DirectStorage: `SIMONE_DSTORAGE_ORDER=urgent|fifo` (default `urgent`) and
  `SIMONE_DSTORAGE_HELPERS=<0..16>` (default `2`). With `urgent`, among the queues of one priority, the
  queue that needs the fewest bytes for its next status entry starts first. Each fourth start takes the
  oldest request, so that a large batch continues. The title gives all its queues the same priority, so
  before, a batch of a few texture levels took turns with a batch of thousands of requests that reads ahead.
  `fifo` gives the order of before. Helpers are more threads that sleep while the workers keep up. A helper
  takes requests only while four or more requests wait for each worker, or while a request waits 8 ms or
  longer. The title's Submit and its status polls wake the helpers, because a worker that gets no
  processor cannot. `SIMONE_DSTORAGE_HELPERS=0` starts none, as before. No request is read later, smaller
  or less. The minute line of DirectStorage counts the requests that helpers ran. The effect on load times
  and on frame times is not measured in a game run. No shader recompile follows from this change.
- DirectStorage inflates zlib data with a decoder for whole buffers (the `libdeflater` crate, which builds
  the libdeflate C library with the host C compiler). The size of the output of each request is known, so
  each stream is inflated in one call. A stream that this decoder refuses goes to the streaming inflate of
  before. New switch: `SIMONE_DSTORAGE_INFLATE=whole|streaming|check` (`whole` by default, read once).
  `streaming` gives the inflate of before. `check` runs the two and compares the results, for tests. The
  unit tests compare the two decoders on 480 streams and on damaged streams. The gain is not measured in
  a game run: the `dstorage` line in the log gives the inflate time each minute. No shader recompile
  follows from this change.
- DirectStorage counts its requests in each build, and the log gets one INFO line a minute while requests
  run (`dstorage, last 60 s: ...`). Before, only a diagnostics build counted them, so the log of a play
  session said nothing about storage. The line gives: the requests and the MB by kind (plain, decoded,
  from the decoded-result store, failed), the requests with a memory source, the inflate and BCPack time,
  the hits, misses and MB put of the store, the busy time of the workers, the most requests that ran and
  that waited, the staging refusals, and the time from Submit to a worker and from Submit to the status
  entry (mean, worst, count). The counters are relaxed atomics with no lock and no list. The worker that
  completes the first request after the minute is over writes the line, so a line after a quiet time covers
  that time too and says its length. No switch is added. No shader recompile follows from this change.
- New switch: `SIMONE_TITLE_PRIORITY_CAP=0|1` (on by default when the process has 12 usable processors or
  fewer, read once at the first request). The title's `SetThreadPriority` calls now go through simone.
  With the cap on, a request above "above normal" and below "time critical" becomes "above normal". Time
  critical (the audio mixer of the title) and the lower levels stay as asked. The title asks for "highest"
  for job threads that the frame does not wait for. On the console these threads have their own cores. On
  a PC with few cores they take the processor from the threads that the frame waits for. `0` passes each
  request to Windows unchanged, as before. The log says the mode at the first request and the count of
  changed requests, at most one line a minute. The threads of simone that replay the command lists run at
  normal priority, below the capped threads of the title. The effect on frame times is not measured in a
  game run. No shader recompile follows from this change.
- Audio: the commands of the audio decoder (Opus packets) now run on decoder threads of simone
  (`simone-apu-0` and up). Before, the mixer thread of the title decoded each command when it queued the
  command. An earlier profile showed that thread at about 0.7 of a core, with about a quarter of a core in
  the decoder. A result is "pending" until its command ran. The results keep the order of the commands. All
  commands of one stream go to the same thread. Each thread keeps one decode buffer, so a packet makes no
  allocation (before, each packet made one of 23 or 46 KB). New switches:
  `SIMONE_AUDIO_DECODE_THREAD` (on by default, `0` gives the earlier path on the mixer thread),
  `SIMONE_AUDIO_DECODE_WORKERS` (1 to 8, by default 2 threads for 6 usable processors or fewer, 3 for 7 to
  12, and 4 for more) and `SIMONE_AUDIO_DECODE_PRIORITY` (-2 to 2, by default above normal for 12 usable
  processors or fewer, and highest for more). This is not tested with the title. A person must listen to
  the radio in a vehicle and to a busy street. No shader recompile follows from this change.
- New switch: `SIMONE_AUDIO_FTZ` (on by default, `0` turns it off). The audio threads of simone (the XMA
  decoder thread and the Opus decoder threads) set flush-to-zero and denormals-are-zero in their MXCSR
  register. The reverb sets the two bits for the time of one block on the thread of the title and then puts
  the value of that thread back. A sound tail that decays to very small numbers then costs no extra CPU
  time. A flushed value is below 1e-38 of full scale. No shader recompile follows from this change.
- New switch: `SIMONE_AUDIO_PRIORITY` (-2 to 2, by default 2, `0` turns it off). A thread of the title that
  does audio work with a deadline in simone (reverb blocks, decoder commands, coprocessor commands) at a
  lower priority gets this priority. simone never lowers a priority, so a mixer thread at time critical
  stays there. At most 4 threads are raised. One log line for each such thread and each kind of work shows
  the thread id and the priority. This is not tested with the title. No shader recompile follows from this
  change.
- New log line "audio, last minute" at INFO in every build, one each minute while audio work runs. It
  shows if audio was late. For the Opus decoder: the thread count (`opus_threads`, 0 means the thread of
  the title), commands, packets, decode time, the longest decode, the longest time from a queued command
  to its result (`opus_wait_max_us`), the most commands that waited (`opus_pending_max`), results that the
  title asked for before their command ran (`opus_late`), and commands refused for a full stream queue
  (`opus_queue_full`). For the XMA decoder: passes, time, passes of 4 ms or more, the longest pass, the most
  voices, wake-ups that the thread answered more than 5 ms late (`xma_wake_late`) and the longest such time,
  the reads of the title, and reads that left an output ring empty with input still there
  (`xma_rings_dry`). For the reverb: streams, blocks, time, the longest block, blocks of 10 ms or more,
  the most partitions, submits that came more than a block and a half after the one before
  (`reverb_late`) and the longest such gap. Last: coprocessor messages lost to a full queue. The counters
  are relaxed atomics and take no lock. No shader recompile follows from this change.
- New switch: `SIMONE_FRAME_CAP=<fps>` (a whole number from 15 to 60, not set by default, read once). It
  holds the frame clock to at most that many frames a second. The wait for a frame event sleeps until the
  next tick, with no spin, so the CPU and the card idle between frames. It works with values that the
  title's `frame_rate` setting does not offer, for example 20 or 24. A title that asks for a longer frame
  interval keeps it. No shader recompile follows from this change.
- New switch: `SIMONE_CPU_RESERVE=<n>` (0 to 64, `0` by default, read once at the start). It leaves the
  SMT siblings of the last `n` physical cores to Windows, with the process's affinity mask, so that the
  desktop stays usable. At least 4 physical cores stay for the title. The pools of simone and the processor
  count that the title reads (`GetSystemInfo`, `GetNativeSystemInfo`, `GetActiveProcessorCount`) follow
  the mask. Before, `std::thread::available_parallelism` counted all processors of the machine, also with
  a mask set. No shader recompile follows from this change.
- New switch: `SIMONE_KEEP_RESIDENT` (on by default, `0` turns it off, or a size in MB). It gives the
  process a hard minimum working set (a third of the physical memory), so that Windows does not empty the
  working set when the window loses the focus or is minimised. In two runs the resident memory fell from
  about 10,300 MB to about 2,100 MB, and the next frame took 36 to 53 s. `SIMONE_AUDIO_LOCK` keeps the
  flags when it grows the quota. This is not tested with the title. No shader recompile follows from this
  change.
- New switches: `SIMONE_STREAM_BUDGET_ADAPT` (on by default, `0` turns it off, read once) and
  `SIMONE_STREAM_BUDGET_MAX_MB=<MiB>` (not set by default: the title's own budget, read once). The stream
  budget now follows the free memory of the card. Before, simone set the title's pool budget one time at
  the start to one third of the card's budget (2396 MB on a card of 8 GB), and the value never changed.
  In a session of 5.5 hours the pool was full at this value almost all the time, and the kept textures
  (a cache) used the remaining card memory. Now the start value is the same, and simone raises the pool
  budget and the category budgets above 32 MiB in steps of 64 MiB. A step up needs 3 seconds in a row in
  which the title was refused for the budget, the pool is full, and the card has room for the step and a
  margin of 256 MiB below its target and reserve when the kept textures are dropped. No step is made in
  the first 30 seconds after a load, a menu or a pause. simone never lowers the budget while the world
  runs. If the card is over its target with no kept textures for 5 seconds, no step up is made for 60
  seconds, and one step is given back in the next pause. The budget stays between the start value and
  the title's own budget. An explicit `--stream-budget` stays fixed. Each change writes an INFO line
  ("streamed memory: pool budget raised from A MB to B MB"), and the line "streamed memory, last minute"
  shows the count of steps. The kept texture cache becomes smaller when the pool grows. This is not
  tested with the title. No shader recompile follows from this change.
- New log lines in every build, also in a release build: one time each minute, four lines at INFO show
  the streamed memory. No switch is necessary. The line "streamed memory, last minute" shows the pager of
  streamed memory: the memory in use, the budget, the title's own budget, the hand-outs, the memory given
  back, the refusals for the budget, the maps undone, the refusals for room, the loans in a pause and the
  seconds paused. The line "card memory, last minute" shows the system's budget, the memory in use, the
  target, the reserve, the bytes by class, the kept textures, the free space in the texture heaps and
  the seconds over the target. The line "mip textures, last minute" shows the reads, the reads not made,
  the changes answered from a kept texture or from a shown texture, the changes not found, the MB
  uploaded, the queued operations, the kept textures dropped, and the total time and the longest time
  of `mips_send` and of `texture_drain` on the thread that submits. A new line "working set" below the
  "memory:" line shows the working set, its peak and the page faults since the last line. Before, a
  release log had none of these figures, because their lines were DEBUG lines. The counters are atomics.
  The pager, the kept textures and the uploads work as before. No shader recompile follows from this
  change.
- New switch: `SIMONE_SET=key=value;key=value`. It gives values of options of the settings file (`settings.ini`) for one run.
  The file is not changed. Example: `SIMONE_SET=global_illumination_quality=low;rt_dynamic_shadows=off`. An option that the
  switch sets is fixed for the run, as an option that its own variable sets. The own variable of an option wins. A key or a
  value that the file does not take gives a warning in the log, and that part is not used. Without the switch nothing changes.
  Measured with `SIMONE_GPU_PASSES` in the world on an RTX 4060 at 1920x1080 with DLSS performance and a cap of 20 frames a
  second, one run for each value: `global_illumination_quality=low` lowers the work of the card from 29.6 ms to 28.7 ms a
  frame. The other quality options at their lowest values give no change, because the title already uses low values.
  No shader recompile follows from this change.
- The documents now list `SIMONE_DLSS_PRESET` (the model preset of DLSS upscaling, `M` by default). The switch is not new.
  Measured as above, one run: preset `F` lowers the DLSS pass from 1.55 ms to 0.52 ms a frame.
- New switch: `SIMONE_GPU_PASSES=1` (off by default, read once, a number of seconds is also valid). It is a measurement tool for the GPU time of the title's frame.
  The host command lists take one timestamp at each pass boundary. A pass is a run of draws with the same render targets and depth texture in one render phase of the title,
  a run of compute dispatches, a run of copies, resolves or clears, or one kind of work of simone's own (DLSS and FSR upscaling, uploads, copies back, the present's copy).
  Every 10 seconds the log has the 70 passes with the most GPU time a frame, with their targets, draw counts and top programs,
  one line for each render phase of the title with the time of its draws, compute dispatches, copies, resolves and clears,
  and the sum of all passes against the time of the lists and the span of the queue (the coverage). The title's render phases name the passes.
  All passes with the same signature are one line. A frame is one present of the title.
  The title sends no PIX marker calls (the logs of seven runs have no `method: not implemented` line for them), so the phases are the only marker text.
  Without the switch, each place costs one cached check. No shader recompile follows from this change.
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
- Diagnostics build: the frame capture can save more (`SIMONE_DUMP_SOURCES`, off by default). With
  it, a capture also saves each texture of the title that a program of the frame reads, the other
  levels of a colour texture, and the first level of each volume texture as a file of bytes (a
  colour table). The values line of a capture gives the mean. A debug line gives the place of each
  member of the shared alias pool on the host. The release build does not change. No shader
  recompile.

### Changed
- The query of the write watch for a submission takes a new number for its second part
  (`watch.rs`, `ask_once`). The query has two parts, and the lock of the journal is free between
  them. The second part noted the pages that it found under the number of the first part. A reader
  of the journal between the two parts would then hold a number as high as the note, and its copy
  on the card would keep the old bytes of that 64 KiB page until the title wrote the page again.
  With `SIMONE_UPLOAD_WATCH` off no such reader exists: each user of the journal runs
  in a submission, and only one submission runs at a time. Thus this change corrects no fault that a player could see,
  and it does not explain textures that stay old or absent. It keeps the rule safe for a user
  of the journal on a different thread, and `SIMONE_UPLOAD_WATCH` (now on by default) adds one. The cost is one addition under a lock that the code
  already holds. Two unit tests with real watched memory show the rule, and the first one fails
  without the change. Not tested in a game. No shader recompile.
- Less processor time on the threads of the title when they make views of placed memory: the hash
  of the shape of a view takes two words at a time (`SIMONE_SHAPE_PAIRS`, on by default, `0` or
  `off` turns it off). The numbers of the shapes do not change. The gain in a game is not
  measured. No shader recompile follows from this change.
- Less processor time on the threads of the title when they record command lists: the state that
  simone follows for the cuts of a list keeps its memory from one recording to the next
  (`SIMONE_CARRY_KEPT`, on by default, `0` or `off` turns it off). Before, each recording
  allocated this state again. The host gets the same commands. The gain in a game is not
  measured. No shader recompile follows from this change.
- Less processor time in the replay of the command lists: a use of the host copy of a title
  texture takes no lock after the copy is made, and a use that only names the copy takes no
  reference (`SIMONE_HOSTED_ONCE`, on by default, `0` or `off` turns it off). The copy is the same
  object, and no call to the host changes. A run in the game with the old and new paths in turns
  shows no gain above the noise. No shader recompile follows from this change.
- Less processor time in the replay of the command lists: the counts of draws, dispatches and
  constant views read in place are in 32 stripes, each on its own line of memory
  (`SIMONE_STRIPED_COUNTS`, on by default, `0` or `off` turns it off). Before, each replay thread
  wrote the same counter at each of these. The numbers in the reports and in the frame trace do not
  change. A test on 6 threads that add with no other work gives 79 ns for one add before and 1.8 ns
  now. A run in the game with the old and new paths in turns shows no gain above the noise. No
  shader recompile follows from this change.
- Less processor time in the replay of the command lists: an ask for the host copy of the fed
  graphics heap takes no reference (`SIMONE_FED_BORROW`, on by default, `0` or `off` turns it off).
  Before, each such ask wrote the reference count of the one shared copy two times, from 6 replay
  threads. The copy is the same object, and no host call changes. A test on 6 threads that ask with
  no other work gives 142 ns for one ask before and 1.3 ns now. A run in the game with the old
  and new paths in turns shows no gain above the noise. No shader recompile follows from this
  change.
- A list call that the title records takes one lock in simone and not two
  (`SIMONE_DEFER_RECORD=stream`). The record threads of the title make tens of thousands of such
  calls in each frame. The host commands are the same. `SIMONE_OPT_NOTE_LOCK=0` gives the second
  lock back, for a measurement. No shader recompile follows.
- The copies between a depth texture and its colour twin are recorded together for each barrier call of
  the title. Before, each entry of the call moved the twin to a copy state, made one copy and moved the
  twin back. The title names the slices of a small shadow map one by one (3 or 6 entries in one call), or
  8 maps in one call. Now one `ResourceBarrier` call moves all the twins of the call, the copies follow in
  the order of the title, and one call moves the twins back. The copies are the same, so the picture is the
  same. Measured on an RTX 4060 in a room with local lights, one run for each mode with
  `SIMONE_GPU_PASSES`: the pass "depth textures and their twins" takes 0.43 ms a frame and not 0.47 ms.
  The change of the frame sum is smaller than the difference between two runs, so the frame rate does not
  change in a way that a player can see. `SIMONE_TWIN_BATCH=0` gives the earlier recording. No shader
  recompile follows from this change.
- The title thread priority cap (`SIMONE_TITLE_PRIORITY_CAP`) and the audio priority
  (`SIMONE_AUDIO_PRIORITY`) now work together on one thread. The cap holds a request of the title for
  "highest" at above normal until simone sees the thread do audio work with a deadline. Then simone raises
  the thread to the audio priority and takes it out of the cap. A later request of the title for that
  thread passes as asked, so the cap does not lower an audio thread again. A thread that simone finds at
  the audio priority or above (a mixer at time critical) leaves the cap too. At most 8 threads leave the
  cap. With `SIMONE_AUDIO_PRIORITY=0` no thread leaves it. The log has one line for each of the first
  four requests that pass for an audio thread. No shader recompile follows from this change.
- The DirectStorage world limit and the stream budget steps read one world probe
  (`mousehook::world_runs`). Before, each had its own function with the same checks. The two always see
  the same state now. No shader recompile follows from this change.
- DirectStorage starts fewer workers by default. Before, it started one worker for each usable processor
  (10 on a six-core PC with `SIMONE_CPU_RESERVE=1`), and in a burst of requests the workers took processor
  time from the threads of the title. Now the count follows the usable processors and the installed
  memory: at most 4 workers with 16 GB or less, 6 to 24 GB, 12 to 32 GB, 16 to 64 GB and 24 above. A
  process with 12 usable processors or fewer gets at most 4 workers, or 6 with 24 GB of memory or more.
  `SIMONE_DSTORAGE_WORKERS=<count>` still sets the count, and `SIMONE_DSTORAGE_WORKERS=all` gives the
  count of before. The log says the count at INFO. A first load of a new area can be slower on a fast
  NVMe drive. This is not measured in a game run. No shader recompile follows from this change.
- `SIMONE_D3D12_DRED` has two modes now. `SIMONE_D3D12_DRED=1` (what `gpu_debug = on` in `options.ini`
  sends) is the lean mode: Direct3D 12 keeps the page-fault record only. On a device removal the log gives
  the faulting GPU address and the names of the objects there, and it says that the full mode gives more.
  It does not name the command at which each list stopped. `SIMONE_D3D12_DRED=full` gives the behaviour of
  before: the auto-breadcrumbs for each command of each list, and one marker for each draw and dispatch of
  the title. Before, each value of the switch turned the full data on, and each draw and dispatch made a
  text, a marker command and a lock (several thousand a frame in the world). Set `full` before you
  reproduce a device removal for a report. A diagnostics build with `SIMONE_GPU_TIMING` notes its commands
  in the two modes, as before. The gain in frame time was not measured in a game run. No shader recompile
  follows from this change.
- Audio: the convolution reverb costs less CPU time on the audio thread of the title. The transform and
  the sums of the partitions now use separate rows of real and imaginary parts, so the compiler does 4 or 8
  values in one instruction (AVX2 where the processor has it, without FMA). The output has the same bits
  as before. Unit tests compare the new code with the earlier code bit for bit. Measured on one PC with
  the play build: one block of 8 partitions takes 18 us (before: 48 us), 32 partitions 24 us (before:
  56 us), 94 partitions 38 us (before: 82 us). No shader recompile follows from this change.
- Audio: with `SIMONE_AUDIO_DECODE_THREAD=0` the mixer thread of the title decodes as before, but it now
  also uses one decode buffer for each thread, so a packet makes no allocation. No shader recompile follows
  from this change.
- Pipeline recompile: yes, once (not a shader recompile). The compiled pipelines on disk are now kept in a
  folder for each adapter and driver (`blobs-<16 hex digits>` of the PCI vendor id, the PCI device id and the
  driver version) on native Windows. Every user makes the pipelines again once at the next start, in the
  start-up hold. The old `blobs` folder is not used any more and can be deleted. After a driver update the
  same happens again. Before, the driver refused each old blob (`D3D12_ERROR_DRIVER_VERSION_MISMATCH`),
  the start-up hold passed over the pipelines that had an entry, and each one was compiled while a draw
  waited (1 to 2.6 s each, stalls of 20 s). The first refused blob now gives a warning in the release log.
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
- The frame generation line with the times between the pictures sometimes gave
  18446744073709551615 title frames shown late, or generated pictures let go. A second line reads
  the same two counts and set them back to zero. Each line now keeps what it read before. No
  shader recompile follows.
- One refused make call for a heap of placed buffers stopped its pool for the rest of the run
  (`heaps.rs`). When the host could not make a heap one time, for example because the card had no
  free memory at that moment, simone made no more heaps for that pool until the exit. From then
  on, a buffer that found no room in the heaps of the pool became a committed buffer. A chunk of a
  reserved buffer (streamed geometry, the structure memory and the positions of ray tracing) has no
  committed form, so each such chunk was refused. Now simone tries the make call again, at most
  one time in 10 seconds for each pool, so a full card does not get a make call for each buffer.
  During the 10 seconds the behaviour is as before. The warning in the log (`no heap for placed
  buffers could be made`) now says what occurs. It comes one time for each row of refusals, and
  the log has a line when a heap can be made again. This applies to each pool, also with
  `SIMONE_HEAP_LIFE=0`. Not tested in a game. No shader recompile follows.
- simone does not release a heap of placed buffers inside the destructor of a buffer of that heap.
  The host gives the piece of a placed buffer back when it destroys the buffer. If this made the
  heap empty, simone released the heap inside that call. No fault from this is known. Now simone
  puts such a heap on a list and releases it at the next look, which comes one time each second
  while frames are shown. The heap stays in the memory account until then. This applies also with
  `SIMONE_HEAP_LIFE=0`. Not tested in a game. No shader recompile follows.
- The copy back of a readback buffer is now valid by the legacy resource state rules. In one run
  with the D3D12 debug layer (11 minutes), the layer gave 4,029 errors with the id 538: a
  `CopyBufferRegion` of simone read a card buffer that had the state `COPY_DEST`. A copy of the
  title wrote the buffer earlier in the same `ExecuteCommandLists` call. simone makes its card
  buffers with the legacy creation calls, so the legacy state rules apply to them: the copy
  promotes the buffer from `COMMON` to `COPY_DEST`, and a buffer in a write state is not a valid
  copy source before the call ends. The global barrier that simone records after the copy of
  the title gives the card the order of the two copies, but a global barrier names no buffer
  and changes no state. Now the barrier call that simone records before the copies back holds
  one more entry for each such buffer: a transition from `COPY_DEST` to `COPY_SOURCE`. simone
  adds no barrier call and no host list. The entry is there only when the copy of the title and
  the copy back go to the queue in the same call. The fault is old: the code of the installed
  version is the same in this part. By the enhanced barrier rules the order was correct before,
  so the data that the title reads is not expected to change. Not tested in a game. No shader
  recompile follows.
- The pool budget for stream memory could leave the title starved on a card below 10 GiB. In a
  session of 7.5 hours on a card of 8 GB, simone gave four steps of the budget back in one minute
  because the card was over its target. The card memory in use did not go down: the memory that
  the title gave back became free space in the texture heaps of simone (650 to 910 MB), and a heap
  goes back to the system only when it is empty. The last step put the budget 63 MB below the
  pool's use. Then the scene needed more memory. For 5 minutes the pool was full at the start
  value of 2,396 MB, and the title was refused 57,000 to 381,000 times each second. The player
  could not use objects in a house, and the page of the pause that came next stayed blank. No rule
  raised the budget, because a step up needed room below the target of the card. New rules apply
  (`SIMONE_STREAM_BUDGET_STARVE`, on by default, `0` gives the rules before):
  - For the question if the card is over its target, simone subtracts the free space in its
    texture heaps from the card memory in use. In that session the card was over its target for
    286 of 444 minutes by the old count and for 45 minutes by the new count.
  - simone gives a step back only when the pool's use is 64 MiB or more below the budget and the
    title is not starved. A step down never puts the budget below the pool's use.
  - simone calls the title starved when 15 or more of the last 20 seconds of the world had a
    refusal with the pool full, and the 20 seconds had 400,000 refusals or more. The minutes of
    that session with a correct picture had at most 10,083 refusals each second, in bursts of a
    few seconds. The minutes with the fault had 39,286 or more. A starved title gets one step up
    of 64 MiB, also when the card is over its target. The step needs room: the card memory in use,
    minus the kept textures and the free space in the texture heaps, must be 320 MiB or more below
    the system's budget for the process. Without this room simone raises the budget to at most
    320 MiB above the start value (2,716 MB on a card of 8 GB), and no further. After such a step
    simone gives no step back for 900 seconds.
  - When the pool's use is above the budget in the world, simone waits while the title gives
    memory back. simone raises the budget to the use only when the use did not go down for 6
    seconds, or after 30 seconds above the budget. Before, simone raised the budget after 6
    seconds in each case, also while the title gave the loan of a pause back.
  - A pause lends stream memory up to the title's own budget when `SIMONE_STREAM_PAUSE_LOAN_MB`
    is not set. The default was 384 MiB. What was seen: the blank pause page had used its loan
    to the last MiB. A test at a different place with no loan at all had 9.5 million refusals in
    the pause, and the same page opened in 3 seconds. Thus the loan is not confirmed as the cause
    of the blank page, and the larger loan is a safety measure.
    `SIMONE_STREAM_PAUSE_LOAN_MB=384` gives the loan before. A pause can now use up to 1.2 GB
    more card memory than before.

  The log has an INFO line for each new step (`pool budget raised from ... for a starved title`,
  with the refusals and the card figures) and a line when a starved title gets no step. The minute
  line now ends with the seconds in which the title was starved. Refusals at this rate do not
  prove a wrong picture: a test at a stand showed 120,000 refusals each second with a correct
  picture. Thus the step for a starved title has the limits above. In that test a budget of
  3,200 MB had 0 refusals with a pool of 2,640 MB, and the card memory in use was about 100 MB
  higher than with 2,396 MB. The storage reads were 2.6 GB each minute and not 8.5 GB. The frame
  rate at the stand was not better (one run each). These rules are not tested in a game yet. A shader recompile does not follow from this change.
- In a pause (the pause menu, the map, a shop menu), the title could keep back loads when simone had
  lowered its stream budget. simone lends stream memory past the lowered pool budget in a pause
  (`SIMONE_STREAM_PAUSE_LOAN_MB`). But the title makes two decisions of its own before it asks for
  memory, and the two use the pool budget value in the memory of the title, which the loan did not
  change. The title calculates its free pool pages as the budget minus the use. When the use is
  above the budget, the result is negative. The title then adds no load to the set of loads of that
  tick, and it lowers the detail limits of the texture owners with the lowest priority. It asks
  simone for nothing, so the log showed no refusal. Now, while the title is paused, simone sets the
  pool budget value of the title to the limit of the loan, and it sets the category budgets above
  32 MiB to the title's own values. simone continues to compare each request with the lowered budget
  and the loan, so the title cannot get more stream memory than the loan permitted before. When the
  pause ends, simone writes the lowered pool budget and the lowered category budgets again. simone
  writes these values only at a request or a release of the title, so a pause without one gets no
  change. `SIMONE_STREAM_PAUSE_CATEGORIES=0` turns this off. The test switch
  `SIMONE_TEST_PAUSE_BUDGET_CUT_MB` turns it off too.
  Limit of the evidence: the code of the title shows the two decisions. No run shows that they kept
  back the tattoos and the preview pictures that did not appear in a shop menu of one session. In
  that menu (173 seconds) the pool held 2,415 to 2,535 MiB with a budget of 2,396 MiB. In the same
  pause the title got 42,233 loans and about 2,000 MiB of stream memory in two minutes, so the two
  decisions do not stop every load. A category above its budget does not keep back a load by itself.
  It only selects the texture owners that the title examines in a tick.
  Effect on memory: in a pause the title can now use the full loan, which is up to 384 MiB of card
  memory above the lowered budget. The title gives it back after the pause.
  New log lines at INFO: one at the first request of a pause (`the title is paused: its pool budget
  is`), one after the pause (`the pause ended: the title's pool budget is`), and the use and the
  budget of each stream category (`the title's categories`) 10 seconds into a pause, then each 20
  seconds, and at the end of a pause of 3 seconds or more.
  No shader recompile follows from this change.
- With `SIMONE_PIPELINE_WAIT_MS`, simone could drop the decoration draws of a character. The title
  draws tattoos and other body decorations into the skin textures of a character one time, with
  the shaders `PS_BakeDecorations_*` and `PS_DecorationBlend_*`. If the pipeline of such a draw was
  not made in the wait budget, simone dropped the draw, and the title did not make it again. simone
  protected these draws with a list of 6 shader hashes. The pipeline cache of one installation has
  338 of these shaders (322 and 16) in 590 pipelines, so 332 shaders had no protection. Now simone
  finds these shaders by the name that the title gives them, in all builds. A draw with one of them
  always waits until its pipeline is made, also with its quad mask variant. The hash list now has
  only the 6 shaders of the lighting lookup tables, because their names have no common start.
  Limit of the evidence: in one session of 5 hours 26 minutes the title drew 11 decoration pipelines
  for the first time, and 3 of them had no protection. The title drew all 11 in the first 2 hours 15
  minutes. It drew no new decoration pipeline in the later visits to the tattoo shop. Thus this
  fault does not explain tattoos that did not appear in those visits.
  New log line: a release build now writes one INFO line (`pipeline: a draw dropped`) for the first
  draw of a pipeline that the wait budget drops, with the names of its shaders. simone writes the
  line for the first 32 pipelines, and then for pipeline 64, 128 and each subsequent power of two.
  No shader recompile follows from this change.
- The adaptive stream budget (`SIMONE_STREAM_BUDGET_ADAPT`) could put the stream pool of the title
  above its budget and leave it there. The title gets no stream memory while the use of its pool is
  above the budget. The log of one session of 2 hours 48 minutes on a card of 8 GB shows this
  sequence. The card was over its memory target for 151 of 167 minutes. In the first 34 seconds of a
  pause simone lowered the budget by four steps, to 166 MB below the use of the pool, and the title
  did not go below that use. After the pause simone refused the title about 38,000 times each second.
  The title read no mip and made 689 storage requests in a minute (42,491 in the minute before). The
  world had about 1,240 draws in a frame (about 5,300 before). The player saw a grey picture, the
  pause menu did not bring the game picture back, and the player closed the game. A test in the lab
  shows the effect in a smaller form. A pause left the use of the pool 340 MB above its budget. The
  car then moved away, and in 16 seconds the draws in a frame went from about 5,350 to about 2,500.
  The world had blurred surfaces without detail and models of low detail. The picture came back 21
  seconds after the pause, when the title had brought the use of its pool below the budget. With the
  changes, the same test kept 4,966 to 7,295 draws in a frame and a correct picture. The tests did
  not show a full grey picture. In the tests the title could always go below the budget, and in the
  session of the log it did not. At a scene with no movement the title held its draws with a budget
  1000 MB below the use of the pool. The changes:
  - simone gives no step back in a pause. When the card is over its target with less than 64 MiB of
    kept textures for 5 seconds, simone lowers the pool budget by one step of 64 MiB while the world
    runs. It does this 10 seconds or more after a pause, at most one time each 20 seconds, only while
    the use of the pool is at or below the budget, and never below the start value. After such a step
    no step up is made for 300 seconds.
  - When the use of the pool stays above the budget for 6 seconds of the world, simone raises the
    budget to the first step at or above the use, and gives no step back for 900 seconds. The log
    line is `streamed memory: pool budget put back from ...`. If a pause starts before the title is
    below a step that simone gave back, simone puts that step back at once.
  - The loan of a pause (384 MiB) starts from the use of the pool when that use is above the budget,
    by at most 256 MiB. `SIMONE_STREAM_PAUSE_LOAN_MB=<MiB>` sets the loan. A test showed why the loan
    is necessary: when simone refused the title in a pause, a blurred picture without the menu
    stayed for 31 seconds after the key that closes the pause menu, and then the world came back.
  - A step up must leave 512 MiB of room on the card (256 MiB before). The last three steps up of
    that session had 421, 330 and 351 MB of room. simone does not make such steps now.
  - A step up is possible 5 seconds after a load, a menu or a pause (30 seconds before). Thus the
    first step comes 7 seconds after the world starts, when the pool is full, the title is refused
    and the card has the room. A measurement at a stand on a card of 8 GB gave the reason: the start
    value of 2,396 MB is 40 MB below the 2,436 MB that the title uses there. With the start value
    simone refused the title 5,900 to 86,700 times each second, and the title read 14 to 41 MB each
    second from the disk. With room, simone refused nothing and the title read 3.4 MB each second.
    The start value does not change. It is the lowest value of the budget, also when the card is
    over its target, and simone can give a step back.
  - Each pause writes its account at INFO: one line after 10 seconds and one line at its end
    (`streamed memory: the title is paused for ...`, `streamed memory: a pause of ... ended`). The
    lines give the draws in a frame, the use and the budget of the pool, and how many requests simone
    lent and refused in the pause. The line `streamed memory: pool budget lowered from ...` now says
    `while the world runs` or `in a pause`, and gives the use of the pool.

  A limit that the tests showed: a smaller pool does not lower the memory use of the card. In a test
  the title gave back about 180 MB of its pool after three steps, and the use of the card stayed at
  about 7270 MB. The texture heaps of simone keep the space that the title frees, because a heap block of
  64 MiB goes back to the system only when it is empty. Thus the larger room of a step up is what
  keeps the card below its target, and the steps back do not bring a card down that is already over
  it. `SIMONE_STREAM_BUDGET_SHED=0` gives the behaviour before this change, and
  `SIMONE_STREAM_BUDGET_MARGIN_MB=<MiB>` sets the room of a step up. All of these switches are read
  once at the start. No shader recompile follows from this change.
- New warnings for two faults that left a picture or a part of it not shown with no line in the log
  of a release build: a later plane of a present (the interface, when the title presents it apart) that
  has no host texture, and a present for which the swap chain gave no back buffer. Each warning comes
  at the first, second, fourth, eighth time and so on. New log line at INFO one time each minute,
  below the line `card memory, last minute`: `card memory by pool, last minute` gives the card memory
  of each pool of simone, the free space in the heaps of simone, and the memory that no pool names.
  With it a later log shows which pool grows in a long session. New test switches, not for play:
  `SIMONE_TEST_CARD_BALLAST_MB=<MiB>` with `SIMONE_TEST_CARD_BALLAST_AFTER_S=<seconds>` takes card
  memory away after the world has run for that time, so that a test of some minutes puts the card over
  its target, and `SIMONE_TEST_CARD_BALLAST_FOR_S=<seconds>` gives it back after that time.
  `SIMONE_TEST_PAUSE_BUDGET_CUT_MB=<MiB>` puts the stream budgets below the use of the pool at the
  start of each pause. No shader recompile follows from this change.
- The sound of the title now comes back after Windows loses its last playback device and gets one
  again. Before, the title stayed silent until the game restarted. This occurred in a session of
  4 h 49 min: the sound connection of the display went away for 2 seconds, and it was the only
  active playback device at that time. The cause is in the title. At such a loss the title goes into
  a mode without an audio output. Its recovery sets the outputs up again when a device is back, but
  it leaves the mode only if the first setup at the start of the game failed. simone now sets the
  mark of the title that makes the recovery leave the mode after the next good setup. While the
  title is in the mode, a thread of simone looks at the state of the title two times each second.
  If a device is back and the title is still in the mode, simone asks the title for a new setup, at
  most 5 times. simone changes no code of the title for this. Measured in the world, with each
  active playback device hidden for 4 seconds: before the fix the speaker had no signal in 192 of
  192 looks after the return (45 seconds). With the fix the speaker had a signal in 186 of 187
  looks, and the title left the mode 4.3 seconds after it went into the mode. The log has a warning
  at the loss ("Windows has no playback device that the title can use") and a line at the return
  ("the title has an output again, after N s without one"). `SIMONE_AUDIO_OUTPUT_RETURN=0` turns
  this off. A game that starts without a usable playback device behaves as before. Game build
  1.0.2.1 only. No shader recompile follows from this change.
- The `lod_scale` option of `settings.ini` and of the `F10` menu now keeps its value. Before, the
  start-up of the title's level-of-detail system wrote 1 over the value at the start of a session, so
  the option did nothing. simone now writes the value again after that start-up. The log shows a
  "detail" line when this occurs. Game build 1.0.2.1 only. No shader recompile follows from this change.
- Audio: a job thread of the title is no longer taken for an audio thread. The title sends its message
  registrations to the audio coprocessor one time at its start, from a thread of its job pool. simone
  counted that as audio work with a deadline. It raised that thread to the audio priority
  (`SIMONE_AUDIO_PRIORITY`) and took it out of the title thread priority cap. Thus one job thread ran at
  "highest" while the other job threads ran at above normal. Now only the commands that the mixer
  sends in play count (flowgraphs, XMA commands). In a game run the log shows the two real audio threads
  of the title at time critical, and simone leaves them as they are. No shader recompile follows from
  this change.
- Audio: if the XMA decoder thread does not start, the log now has an ERROR line. Before, there was no
  line, and each wake-up call woke the calling thread of the title. `docs/environment-variables.md` now
  has the row for `SIMONE_XMA_PRIORITY`. No shader recompile follows from this change.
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
