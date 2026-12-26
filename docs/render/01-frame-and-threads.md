# 01. One frame, end to end, and every thread

Part 1 of the map of how this layer renders a frame of the title (Xbox D3D12.X title to Windows D3D12).
Read in the working tree of branch `claude/fps30-integ` on 2026-12-01 (commit c5d42b6a and later).
Statements marked "inferred" were not checked in a run or in one place of the code.
No game bytes, hashes or addresses are in this file (docs/asset-policy.md).
Other parts: 02-recording.md, 03-descriptors-and-constants.md, 04-memory-copies.md, 05-submission.md,
06-landing.md, 07-textures.md, 08-pipelines-and-shaders.md, 09-present-indirect-rt.md, 10-tools-and-debugging.md.
This part gives the whole path at overview level and names every thread. Detail lives in the other parts.

## 1. What it is for

The title was written for a console where CPU and GPU share one memory. Here they do not.
So each frame is a chain of threads that notice what the title wrote, move it to the card,
let the card run the title's lists, bring back what shaders wrote, and only then tell the title.
This file says who does each hop, in which order, and who waits for whom.
Most of the frame's cost is in four things: noticing writes, moving bytes, waiting, and the card (docs/findings.md, "The one idea behind most of it").

## 2. Where it sits

Input: the title's own threads call our COM-like objects (function tables in `object.rs`, `list.rs`, `queue.rs`, `fence.rs`, `frame.rs`).
Output: host D3D12 work on one direct queue, a present to our window, and the fence values and memory writes the title waits on.

Entry points of a frame (no line numbers, they rot):

| Stage | Entry point |
|---|---|
| a list call from the title | `list/thin.rs::list_reset`, `set_pipeline`, `dispatch`, `targets` ... (the table is `list/thin.rs::table`; `list.rs::new_list` picks it when `thin::on`) |
| list closed | `list/thin.rs::list_close` → `Front::close` → `Front::hand_over` |
| list translated | `list/thin.rs::Recording::run` → `translate` (on `victory-list-N`); with `VICTORY_THIN_VERIFY` (launcher 1) it is done only after the title submitted it and the descriptor records it read were read again (translated anew if one changed) |
| submit | `queue.rs::execute_tagged` → `queue/behind.rs::submit` (`Job::Lists`) |
| signal, wait | `queue.rs::signal`, `wait` → `queue/behind.rs::signal`, `wait` |
| the line | `queue/behind.rs::Lane::serve` → `step` → `Job::go` |
| prepare | `host/submit.rs::Host::execute_parts` → `send_late` → `submit_cut` |
| send | `host/send_thread.rs::hand_over` → `worker` → `Job::run` |
| land | `host/relay.rs::relay_worker` → `Host::relay_land` (and `late_helper`) |
| tell the title | `host/relay.rs::relay_land` (end), `fence.rs::set`, `queue.rs::Written::write` |
| present | `queue.rs::present` → `behind::present` → `Job::Present` → `queue.rs::show_planes` → `host/present.rs::Host::present_planes_with` |
| frame pacing | `frame.rs::wait` (on the title's thread) |

Without `VICTORY_THIN` (and without `VICTORY_ASYNC_SUBMIT`) the title's own thread records and submits inline (`list.rs` tables, `queue.rs::submit_cut`, `Host::execute`).
This file describes the thin path, which the launcher turns on.

## 3. Threads

### 3.1 Title threads the layer meets

The title runs on threads it makes through our import wrappers (victory-hle) after `title-main` (a thread of the loader, `victory-loader/src/windows.rs`).
What we know about them (from docs/field-notes.md and `recorders.rs`; not re-checked in a run):

- The render/main thread: calls `ExecuteCommandLists`, `Signal`, `Wait`, `Present` (`queue.rs`), waits for frames (`frame.rs::wait`, which sleeps to our own clock), polls fences.
- Five recording threads: write list calls. `recorders.rs` finds them by priority 0 and a fixed group mask from static notes (inferred, switches off by default).
- A job pool of workers (13 in the field notes), about 4 % busy; hard core masks.
- A streaming reader: our DirectStorage threads (`dstorage N`, victory-hle) serve it.
- The title's own watchdog thread: it ends the process on purpose when the main thread stands about 30 s. A hook removes it with `VICTORY_NO_WATCHDOG=1` (`victory-loader/src/hooks.rs`); its ending of a run is a store to address 0, and the crash report names it as the watchdog (`crash.rs`). Shader translation and pipeline creation therefore never run on a title thread (`pipeline/make.rs` workers).
- The title's thread priorities are left alone unless `VICTORY_TITLE_PRIORITIES` / `VICTORY_TITLE_RECORD_PRIORITY` say otherwise (launcher: `VICTORY_TITLE_PRIORITIES=0`).

### 3.2 Threads started by the layer (victory-gpu)

Every `thread::Builder` in `crates/victory-gpu/src` is listed. "Fast cores" is `cores::keep_*_on_fast_cores`: it acts only when stage ≥ its level (`VICTORY_FAST_CORES`, default 2: level 1 and 2 threads act, level 3 do not) and only on CPUs with two core kinds (inferred: no effect on the Ryzen 9800X3D, whose cores are alike).
"Raised" means `cores::Priority::keep`: the thread runs at the submitting thread's last priority (at most above normal) while `VICTORY_HELPER_PRIORITY` is set.

Frame chain (what the frame waits for):

| Thread | File::function | Purpose | Priority | Waits on |
|---|---|---|---|---|
| `victory-submit` | `queue/behind.rs::started` → `Lane::serve` | the line: takes the oldest free entry of each queue, prepares and sends it | above normal at start; `VICTORY_SUBMIT_HIGH` (launcher 1) lifts it to time critical; fast cores level 1; `placement::place_submit`, `cores::place_split` | `Lane.work` condvar (empty) or 1 ms timeout (entries not free); inside a submission: submission lock, `send_thread::wait_idle`, `relay_wait`, `wide` joins, write watch |
| `victory-list-{i}` | `list/thin.rs::start` | translate recorded list calls into host list recording (`Recording::run`); with `VICTORY_THIN_VERIFY` they also look at the recording's descriptor records again after the submission (`Recording::run`, `thin::looked_at`) | normal; `VICTORY_LIST_HIGH` (launcher 1) = highest of the class; fast cores level 3 (not at default) | `READY` queue + `WORK` condvar; 10 ms sleep loop for the 4 extra threads of `ab` builds |
| `victory-wide-{i}` | `shadow/wide.rs::workers` | fork-join pool for refreshes, snapshots, merges (`shadow::wide`); the submitting thread is one more worker | raised; fast cores level 2 | `Workers.more` condvar after a short spin (`VICTORY_WIDE_SPIN_ON`) |
| `victory-send` | `host/send_thread.rs::start` → `worker` | puts a submission's lists on the host queue, signals its fence, runs the "tail" (card copies) and queued Present | raised only for jobs with a tail; fast cores level 1; split core | `STATE` + `WORK` condvar; never the queue-order, submission or line locks (module doc) |
| `victory-relay` | `host/late_helper.rs::late_threads` → `relay_worker` | lands flights in line order: fetch from the card, merge into title memory, tell the title | not set by the thread (inherits); fast cores level 1; `placement::place_relay`; split core | `RELAY_MOVED` on `LINE` (empty line) or the host fence by event (`WaitForSingleObject INFINITE`) |
| `victory-late-wait` | `host/late_helper.rs::late_helper` | with the relay: after a landing, resets and recycles landed lists and looks at what queues hold; without the relay it also waits for the card and settles | inherits; fast cores level 1; split core | `LINE_MOVED` for a poke |
| `victory-land-{i}`, `victory-take-{i}`, `victory-under-{i}` | `land.rs::Pool::new` | helper pools for landing pieces, for the send thread's pairs, and for title bytes under flights' writes (`each_under`, 6 threads with the caller) | `land`: raised; `take`/`under`: fast cores level 3 | pool condvar `more` |
| `victory-aside` | `host/aside.rs::queue` | the heap-view pass of a list, run while the title records (`VICTORY_HEAP_PASS_ASIDE`, on) | raised; fast cores level 1 | an mpsc channel; the submitting thread waits for its result at a list's close (`Coming`) |
| `victory-heap-sync` | `descriptor.rs::begin_sync_heaps` | mirrors the title's descriptor heap pages to host heaps in rounds (`VICTORY_HEAP_SYNC_EARLY` default 4 ms) | raised; fast cores level 1 | `SYNC_ROUNDS` condvar; the submitting thread waits for a round before it sends |
| `victory-lists-ahead` | `list.rs::top_up` | keeps 16 to 32 idle host lists ready (`SPARE_LOW`, `SPARE_HIGH`) | off-chain (`register_off_chain_thread`) | a sync channel |
| `victory-bury` | `host/retire_queue.rs::bury` | drops retired objects `bury_lag()` submissions late (64; 16 on a PC with little RAM) | off-chain | an mpsc channel |
| `victory-card-awake` | `host/awake.rs::start` | keeps the card clocked up with a compute queue (`VICTORY_CARD_AWAKE`; stops after 0.25 s without submissions per docs/field-notes.md) | normal | its own stop flag |
| `victory-card-clock` | `host/card_work.rs::card_clock` | started at the first send in every build (inferred from the code): waits for a fence the send signals and times the card's idle | normal | the clock fence |

Helpers that feed the frame but are off its critical chain:

| Thread | File::function | Purpose | Waits on |
|---|---|---|---|
| `victory-pipelines-{i}`, `victory-pipelines-slow-{i}`, `victory-pipeline-rescue` | `pipeline/make.rs::workers`, `spawn_role` | translate shaders and make host pipelines (count: two thirds of the CPUs, 2 to 16; priority lowest, one step up while the picture waits) | pipeline queue |
| `victory-known`, `victory-programs`, `victory-library-trim`, `victory-library-save`, `victory-code-sweep` | `pipeline/known.rs`, `library.rs`, `pipeline.rs` | the book of known pipelines (flush every 2 s), the programs index, library files, host code let go 30 s after use | sleep or work |
| `uploads ahead {0,1}`, `textures read ahead {0,1}` | `texture/ahead.rs` | first uploads on a copy queue and reads ahead (`VICTORY_UPLOAD_AHEAD`, `VICTORY_TEXTURE_READ_AHEAD`) | queues |
| `victory-blocks-ahead` | `pool/mod.rs::nudge_blocks` | makes pool blocks ahead (`VICTORY_BLOCKS_AHEAD`) | channel |
| `victory-arenas` | `memory.rs::wake_ahead` | makes by-address arenas ahead | condvar |
| `victory-pretake`, `victory-picked` | `shadow/pretake.rs::pretake_per_frame`, `picked.rs::ask` | take copies once (below normal; `VICTORY_PRETAKE`), ask which shaders store through picked views (below normal) | sleep 20 ms, channel |
| `victory-send-ahead`, `victory-send-gone` | `host/send.rs` | make the first send's memory ahead; drop big send blocks (`VICTORY_FIRST_SEND_AHEAD`) | none |
| `victory-window`, `victory-caption` | `host/meter_window.rs::window`, `present_planes_with` | the window's message pump; sets the caption so presenting never waits for it | message loop; 100 ms sleep |
| `victory-freeze`, `victory-freeze-card` | `freeze.rs::presented` | freeze watchdog, started at the first present when `VICTORY_FREEZE_MS` (default 250) is above 0 | sleep |
| `settings menu keys` | `host/menu.rs::keys` | polls the F1 menu keys every 10 ms | sleep |

Thread counts, from the code (inferred where it reads the CPU count): `victory-wide` starts `n/4` (2 to 6) threads, and `n/2` (2 to 10) with `VICTORY_WIDE_MORE`, so 8 on 16 logical CPUs; the land pool has `n/4` (1 to 4) threads counting its caller; pipeline workers are two thirds of the CPUs (2 to 16).

Off by default or diagnostics only: `victory-beside-{0,1}` (`host/beside.rs`, `VICTORY_FILLS_BESIDE`, `VICTORY_WRITES_BESIDE`), `victory-front-{n}` (`host/front_ahead.rs`, `VICTORY_FRONT_AHEAD`), `victory-stale` (`host/stale_beside.rs`, `VICTORY_STALE_BESIDE`), `victory-dirty-pump` (`dirty.rs`), `victory-ask-early` (`watch.rs`, early asking, off unless an interval is set), `victory-memory-map` (`copystat.rs`), `victory-card-split` (`host/card_split.rs`), `victory-burn-{i}` (`cores.rs`), `victory-card-burn` (`host/burn.rs`), `victory-freeze-look` (`freeze.rs`), `victory-sample` and `victory-timeline` (`timeline/record.rs`), `slot check` (`book.rs`), `card accounting` (`resource/census.rs`), `pop watch` (`popwatch.rs`).

Other crates: `victory-log` (victory-core, async log writer, `VICTORY_LOG_ASYNC`), `title-main` (victory-loader), `victory-apu` (below normal), `victory XMA decoder`, `dstorage {i}`, `mapping {i}` (`VICTORY_MAP_THREADS`), `victory-mouse`, `victory dualshock 4`, `victory-image-watch`, `victory-soft-views`, `victory timing probe` (victory-hle).

### 3.3 Locks and who waits for whom

- `Lane` mutex (`queue/behind.rs`): title threads push entries; the line's thread takes them. Title threads wait in `room` (more than `VICTORY_SUBMIT_DEPTH` submissions in the line) and in `wait_presents` (more than `VICTORY_SUBMIT_FRAMES` presents).
- Submission lock (`Host::hold(HOLD_SUBMIT)`, a mutex of `Host`): one submission is prepared at a time, from preparing to the send. `victory-submit` holds it; settles by other threads take it too (`HOLD_SYNC`, `HOLD_VALUE`, `HOLD_CARD_DONE` ...).
- `QUEUE_ORDER` lock: held by the submitting thread while it waits for the send thread in `wait_idle`. So the send thread must never take it.
- `LINE` mutex (`host/line.rs`): the flights in the air. Pushed by the submitting thread, drained by `relay_worker`; `LINE_MOVED`, `RELAY_MOVED`, `LINE_LANDED` condvars.
- Threads that read memory a flight may write (title threads included) wait in `relay_wait` for the relay to land (`Host::settle` with the relay does not settle by itself: it waits for `victory-relay`).
- `victory-relay` takes neither the submission lock nor anything a caller of `settle` may hold (`relay_worker` doc).

## 4. Data

Structs, in the order a frame meets them:

| Struct | File | What its fields mean |
|---|---|---|
| `Front` | `list/thin.rs` | per title list: `recording` (the `Arc<Recording>`), `words` (the stream not handed over; a call = op word + args + copies of what they point at), `closed`, `submitted`, `size_queries` (BVH sizes asked) |
| `Recording` | `list/thin.rs` | `inner.chunks` (streams to translate), `kept` (translated, kept until the end), `back` (the list of ours the calls replay onto), `done` (translated to its end), `abandoned` (the title reset it without submitting) |
| `Job` | `queue/behind.rs` | one entry of the line: `Wait`, `Value`, `Run`, `Lists` (a submission still being translated), `Joined`, `Signal`, `Present` |
| `Lane` / `State` | `queue/behind.rs` | `items` (all queues, in the title's call order), `floors`/`met` (marks for the port journal), `presents`, `runs`, `asked`/`served` (look tickets) |
| `HostList` | `host/lists.rs` | the host D3D12 list plus `deferred` (steps for submission time: copies, fills, constants, refreshes), `scratch`, `states` (texture states assumed), `twins`, `prelude` |
| `Shadow` | `shadow.rs` | the host copy of a title buffer: `data` (our PC memory), `buffer`, `copied` (per page: the write-watch asking after which it was copied), `pending` (ranges shaders of unlanded flights may write), `flights` (how many flights declared each), `before` (snapshot for compare), `card` (the copy's card side) |
| `Batch` | `host/refresh.rs` | one submission's refresh plan (`refresh_front`, `flush`) |
| `CardPlan` | `host/card_work.rs` | what a submission sends to copies in the card's memory: `ranges`, `check` (the compare list), `sends` (send memory), `up` (copy-queue slot), `sent_as` (send number for ordering) |
| `send_thread::Job` | `host/send_thread.rs` | `lists`, `cuts` (where parts begin), `fence` (value to signal), `sent_as`, `before` (queued Work), `tail` |
| `Flight` | `host/line.rs` | a submission on the card not yet landed: `number`, `fence`, `lists`, `order`, `card`, `back` (declared ranges), `own` (lists of ours that ran ahead), `texture_back_ranges` |
| `Late`, `Line` | `host/line.rs` | `Late::Run(Flight)`, `Late::Write` (a bottom-of-pipe write), `Late::Signal` (a fence); `Line.written` = title ranges flights may write, `lists` = host lists in the air, `landed` = lists to recycle, `in_hand` = writes taken out but not yet published |

Where the bytes are, hop by hop (docs/04-memory-copies.md has the full rules):

1. Title memory (PC address space the title writes; guarded or write-watched by `watch.rs`).
2. The list stream (`Front.words`): our PC memory, argument words and copies of small arrays; moved by the title's recording thread once; read by a `victory-list` thread. Upload memory of `allocate_upload` is PC memory the title writes and the card reads at the same address (`upload.rs`); it is not copied at the call.
3. Our PC copy: `Shadow.data`, refreshed from title memory by `Shadow::update` / `host/copy_mapped.rs::copy_mapped` on the submitting thread and on `victory-wide` (one hop; `host/refresh.rs`).
4. For copies with a card side (`shadow::cards`, `VICTORY_CARD_BUFFERS` on by default): changed ranges go PC copy → send memory (`host/send.rs::take`, upload heap, frozen at prepare) → card (`host/upq.rs` copy queue, or `card_before` on the direct queue).
5. The card runs the lists. Shaders write copies in the card's memory or the PC copies.
6. Back: a compare pass on the card finds changed 64 KiB pieces; those are fetched into read-back memory and merged into title memory by `victory-relay` with the `land` pool (`Shadow::card_merge`, `land.rs`). PC copies that shaders wrote are compared on the CPU against `before` and merged (`hand_back`, `Shadow::relay_merge`).
7. Only after title memory is complete does `relay_land` publish bottom-of-pipe writes and fences.

## 5. Step by step

One frame of the title, thin path, launcher settings.

1. The title's recording thread calls `ID3D12GraphicsCommandList` methods. Each lands in `list/thin.rs` (e.g. `set_pipeline`, `dispatch`); `Front::put` appends words. Upload memory is handed out at once (`allocate_upload`). Nothing is recorded on the card side yet.
2. Every `CHUNK` (1024) words, or at `Close`, `Front::hand_over` queues the recording on `READY` and wakes a translating thread if one is idle.
3. A `victory-list-N` takes a recording and runs `Recording::run` → `translate`: each call is replayed through the ordinary list methods (`list.rs`, `draw.rs`, `descriptor/host.rs`) onto the recording's own list of ours (`back_list`). This records the host D3D12 list (see 02-recording.md and 03). It may start while the title is still recording.
4. When a recording ends (CLOSE) it sets `done`, wakes `front_ahead` and the line (`queue::line_moved`).
5. The title calls `ExecuteCommandLists` (`queue.rs::execute_tagged`). With the line on: `thin::submitted` closes the fronts and returns the recordings, `behind::submit` pushes `Job::Lists` with a ticket and returns (`room` may wait).
6. `Signal` and `Wait` of queues go into the same line behind the lists (`behind::signal`, `wait`; `push_behind`).
7. `Lane::serve` on `victory-submit` wakes. `step` looks at the first entry of each queue; a `Job::Lists` is free when all its recordings are `done`; a wait is free when the fence or memory value is met (`Job::ready`). It takes the oldest free one.
8. `Job::unfold` turns `Lists` into `Run` jobs: `jobs_of` → `list::detach` / `detach_parts`, which cut the submission at lists that wait for a memory value.
9. `step` may take following entries along (`take_along`, `VICTORY_JOIN_PARTS`, `VICTORY_JOIN_LISTS`, `VICTORY_JOIN_QUEUES`) up to a present or a wait not met.
10. If nothing is free but a present stands in the line, the oldest entry goes anyway ("forced": a wait is not kept across frames; log id `E-GPU-QUEUE-BEHIND-QUEUE-STILL-STOOD-WAIT` at the 1st, 2nd, 4th .. such wait, with what it waited for and whether anything in the line writes it).
11. `Job::go` → `prep::dispatch` → `Host::execute_late` / `execute_parts`: `late_threads()` starts the relay once; `card_steps::cut_for` may split the group; `send_late` → `submit_cut`.
12. `submit_cut` (one submission at a time, under the submission lock; sections timed by `prep::SEC_*`):
    - HEAD: `sets::begin`, `card_steps::views`, plan of steps on the card (`Host::card_steps`), start the heap-sync round.
    - ASK: `Batch::plan_front`, `watch::ask_once` (one asking of the write watch for the whole group).
    - STALE: title bytes under flights' writes (`stale_under_flights`, `stale_from_spans`; settles if it cannot).
    - REFRESH: `Batch::refresh_front` (title memory → PC copies, on `victory-wide`).
    - STEPS: per list `run_deferred` (title copies, fills, constants), `prelude`, `Batch::flush`.
    - DECLARE: `take_snapshots`, `picked::declare`, `declared_writes` (ranges shaders may write).
    - SEND: `card_before` (sends and compare for copies in the card's memory; on the send thread as a tail when `VICTORY_CARD_BEHIND`), wait for the heap records (`heaps_synced.on_card`), `descriptor::make_waiting`, then `send_thread::hand_over(Job)`.
13. `victory-send` runs `Job::run`: queued Work (recording of the submission's own lists), tail, `ExecuteCommandLists`, `Signal` of the fence value, `awake::sent`, `Host::card_sent`. It always signals, even after an error.
14. Back in `send_late`: the `Flight` goes into `LINE` (`Late::Run`) with its bottom-of-pipe writes (`tell_writes`); the relay is woken. The thread settles or waits only for the reasons `WHY_*` (`WHY_WRITES`, `WHY_READ`, `WHY_MOST` at `VICTORY_LATE_WAIT_LISTS` = 256 lists in the air); else it goes on to the next submission. `late_poke::after_send` pokes the helper.
15. The card runs the lists. The host queue's fence moves.
16. `victory-relay` (`relay_worker`) finds the first flights whose fence the card passed (`landable`) and calls `Host::relay_land`: fetch changed pieces from the card (copy queue, `VICTORY_RELAY_COPY`), look through and merge into title memory (`relay_card_back`, `hand_back.merge`, `land` pool), `copy_back_done` for each flight's ranges, then in line order read-backs, bottom-of-pipe writes (`publish_relay_write`) and fence signals (`fence::set`), then `card_done` and the rest of our own objects (`VICTORY_LAND_SHORT`). Last, `FINISHED` is stored and `bury` is called; `poke` wakes `victory-late-wait`, which resets landed lists (`land()`, `list::recycle`).
17. The title calls `Present` (`queue.rs::present`). With the line on it only takes the plane's host copy and pushes `Job::Present` (`behind::present`), then waits in `wait_presents(VICTORY_SUBMIT_FRAMES)` (default 1: the frame before is sent, this one may not be).
18. The line's thread reaches the present in order: `shadow::next_frame`, `show_planes` → `Host::present_planes_with`: a copy/compose list of ours is sent as a flight (`execute_own`), upscaling and frame generation hook in (`dlss.rs`, `fg.rs`, `streamline.rs`), and the swap chain's `Present` is queued behind it on the send thread (`VICTORY_PRESENT_BEHIND`, `send_thread::queue_present`), else called here. `host::early_bound` runs (see 09-present-indirect-rt.md).
19. The title's next frame wait (`frame.rs::wait`) sleeps to the next tick of our clock (`VICTORY_FRAME_INTERVAL_MS`, launcher 16.667) on the title's thread.

Diagrams.

```mermaid
sequenceDiagram
    autonumber
    participant TR as title recording threads
    participant TM as title main thread
    participant LT as victory-list-N
    participant LN as victory-submit (the line)
    participant WD as victory-wide-N
    participant SD as victory-send
    participant CD as card (host queue)
    participant RL as victory-relay
    participant LW as victory-late-wait
    TR->>TR: list calls written as words (thin Front::put)
    TR->>LT: hand_over chunk (READY queue)
    LT->>LT: translate, record host list (Recording::run)
    TM->>LN: ExecuteCommandLists, Signal, Wait (Job::Lists, Signal, Wait)
    LN->>LN: step: free entry, unfold, take along
    LN->>WD: refresh title memory to PC copies (fork-join)
    LN->>LN: submit_cut: ask, stale, steps, declare
    LN->>SD: hand_over(Job)
    SD->>CD: ExecuteCommandLists + Signal(fence)
    LN->>RL: Flight into LINE
    CD-->>RL: fence reached
    RL->>RL: fetch, merge into title memory (land pool)
    RL->>TM: fence::set, bottom-of-pipe writes
    RL->>LW: poke (recycle landed lists)
    TM->>LN: Present (Job::Present)
    LN->>SD: copy list as flight, queue_present
    SD->>CD: Present
    TM->>TM: frame::wait to the 60 Hz tick
```

```mermaid
flowchart LR
    A[title memory] -->|list calls as words| B[Front.words]
    B --> C[victory-list-N translate]
    C --> D[host list recording]
    A -->|write watch ask, refresh| E[Shadow PC copy]
    D --> F[Job::Lists in LANE]
    F --> G[victory-submit step, unfold, take along]
    E --> G
    G --> H[submit_cut: ask, stale, refresh, steps, declare]
    H -->|send memory, copy queue| I[card side of copies]
    H --> J[victory-send ExecuteCommandLists + Signal]
    J --> K[card runs lists]
    I --> K
    K -->|compare, fetch pieces| L[victory-relay relay_land]
    L -->|merge, land pool| A
    L --> M[fence::set, bottom-of-pipe writes to the title]
    G -->|Job::Present| N[show_planes, present_planes_with]
    K --> N
    N --> O[swap chain Present]
```

## 6. Switches

"Launcher" is `Play-VIctory.cmd` (also `apps/victory/src/play.rs` `SETTINGS` and `scripts/play-*.ps1` keep lists that can drift; only the .cmd was read).
Read style (`switch.rs`): "once" = read once into a `OnceLock`; `toggled!` on unless 0; `toggled_off!` / `asked_for!` off unless set (`asked_for!` only for exactly 1). In `ab` and diagnostics builds a name in `VICTORY_AB` flips live; in release all are once.

| Name | Launcher | What it changes | Read |
|---|---|---|---|
| `VICTORY_THIN` | 1 | list calls are written down and translated on our threads; turns the line on | once, exactly 1 |
| `VICTORY_THIN_THREADS` | 6 (code default 8, clamp 1 to 32) | number of `victory-list` threads | once |
| `VICTORY_THIN_VERIFY` | 1 (code default off) | a recording is looked at again once submitted (descriptor records), translated anew if one changed; `done` only then. Mends the launcher's own vanishings | once |
| `VICTORY_LIST_HIGH` | 1 | list threads at highest priority of the class | toggled_off! |
| `VICTORY_ASYNC_SUBMIT` | not set | the line's thread; implied by `VICTORY_THIN`; needs relay stage 3 and cut waits | once (live in ab) |
| `VICTORY_SUBMIT_DEPTH` / `VICTORY_SUBMIT_FRAMES` | not set (64 / 1) | submissions in the line / presents in the line before the title is held | once |
| `VICTORY_SUBMIT_HIGH` | 1 | `victory-submit` at time critical | toggled_off! (each loop) |
| `VICTORY_HELPER_PRIORITY` | 1 | helpers follow the submitter's priority; the same variable parsed as a number (-2..2) sets every helper thread's base priority in `cores::ask` | toggled_off! and once |
| `VICTORY_FAST_CORES` | not set (2) | which threads ask for fast cores | once |
| `VICTORY_CORE_SPLIT`, `VICTORY_SUBMIT_CORE`, `VICTORY_RELAY_CORE`, `VICTORY_HELPERS_LOW` | not set | core placement, threads below the title's recorders | once |
| `VICTORY_QUEUE_WAIT`, `VICTORY_SPLIT_WAITS`, `VICTORY_CUT_WAITS`, `VICTORY_WAIT_FORCE` | not set (on) | queues honour fences, lists cut at memory-value waits, a present forces held waits; `0` turns each off | once |
| `VICTORY_JOIN_QUEUES` | 1 | a submission takes along other queues' entries | toggled_off! |
| `VICTORY_JOIN_PARTS` / `VICTORY_JOIN_LISTS` | 16 / 96 (code 1 / 48) | most parts / lists joined in one group | once |
| `VICTORY_JOIN_READS` | 1 | parts that read what earlier parts write have the card do the fills | toggled_off! |
| `VICTORY_PREP_WORKERS`, `VICTORY_PREP_MODEL` | not set | prepare groups beside each other (not built: only tickets and a model) | once / asked_for! |
| `VICTORY_FRONT_AHEAD`, `VICTORY_FRONT_JOINT` | not set | refreshes in front done ahead by threads / jointly for the whole line | toggled_off! |
| `VICTORY_SEND_THREAD` | 1 | `victory-send` does the queue calls | once, exactly 1 |
| `VICTORY_RECORD_BEHIND` | 1 | recording of the submission's own lists on the send thread | asked_for! |
| `VICTORY_SENDS_BEHIND`, `VICTORY_CARD_BEHIND` | 1, 1 | the card-copy list and the card plan done on the send thread | toggled_off! |
| `VICTORY_PRESENT_BEHIND` | 1 | swap chain `Present` called by the send thread | toggled_off! |
| `VICTORY_RELAY` | 2 | the landing thread (code: on unless 0; 2 = second stage) | once |
| `VICTORY_RELAY_COPY` | 1 | fetches on the copy queue | once, exactly 1 |
| `VICTORY_LATE_WAIT` | not set (3 with the relay) | submissions are not waited for; 3 = present is a flight too | once |
| `VICTORY_LATE_WAIT_LISTS` | not set (256) | host lists in the air before a settle | once |
| `VICTORY_LAND`, `VICTORY_LAND_THREADS`, `VICTORY_LAND_BESIDE` | not set (on; n/4, 1 to 4; on) | landing pool | once |
| `VICTORY_LAND_EARLY` | not set | tell waiters when the copy-back is done, before the landing ends | toggled_off! |
| `VICTORY_CARD_STEPS` | 2 | card-side steps for reads of memory flights write | once |
| `VICTORY_HEAPS_ON_CARD` | 1 | the card waits for the heap records on a fence | toggled_off! |
| `VICTORY_WIDE_MORE`, `VICTORY_WIDE_BACK` | 1, 1 | more `victory-wide` threads; snapshots and compares in pieces | once |
| `VICTORY_STALE_BESIDE`, `VICTORY_STALE_FROM_SPANS` | not set, 1 | how title bytes under flights are looked at | toggled_off! |
| `VICTORY_FRAME_INTERVAL_MS` | 16.667 | our frame clock (0: no wait) | once |
| `VICTORY_EARLY_SIGNAL`, `VICTORY_MARKS`, `VICTORY_PAIRED_LANES` | 0, 0, 0 | tell the title before the landing; off after the flicker, see 7 | once |
| `VICTORY_PLACED_FORWARD`, `VICTORY_RESULTS_RING` | not set, 1 | fills read a placed copy's source (off); the compare's results go around their area (on since 5/12) | once |
| `VICTORY_BURY_LAG` | not set (64, 16 low RAM) | submissions an object is held after | once |
| `VICTORY_CARD_AWAKE` | 1 | keep the card clocked | once |
| `VICTORY_FRAME_TIMES` | not set | the frame-rate and frame-times lines in a release build | toggled_off! |
| `VICTORY_AB`, `VICTORY_FREEZE_MS`, `VICTORY_NO_WATCHDOG`, `VICTORY_TIMELINE` | not set | probes, see 8 | once |

## 7. Invariants and races

What must hold:

- The title's order of calls is the order in the line within a queue; one line holds all queues (`queue/behind.rs` header). A present in the line goes behind everything before it, met or not.
- What the card reads of title memory (descriptors, constants, upload memory, indirect arguments) must stay as it is until the list has run; no fence behind a list is signalled before the list has run (`queue/behind.rs`, `list/thin.rs` headers). The title is told later than before, never earlier.
- Objects a list names (pipelines, resources) must live until the list has run; a recording the title resets without submitting is abandoned.
- One submission is prepared at a time under the submission lock. Tickets (`prep.rs`) must be taken under that lock: taken before it, a later number that wins the lock waits for an earlier one that waits for the lock (comment in `submit_cut`; docs/field-notes.md "Mistakes not to repeat").
- The send thread must signal every job's fence value, even on error, empty list or panic, or every waiter waits for good. It must not take the queue-order, submission or line locks (`send_thread.rs` header). Its tail runs `Host::card_before`, which that header does not describe (inferred: other locks are taken there).
- The fence value of a flight is reserved by the submitting thread and the flight is in `LINE` before the next submission looks; the value counts as done only after the send thread signals it (`send_thread.rs` rule 2).
- Flights land in line order on one thread; title memory is complete before the title is told anything (`relay_land`).
- Whoever must see finished work calls `behind::drain` (not on the line's own thread, `OURS`) or `Host::settle`.
- A failed spawn of `victory-relay` is fatal (`late_threads`); a panic on `victory-submit` or a list thread calls `host::fail`.
- Helper priority never goes above the submitting thread's last reported priority (`cores::note_submitter`). Do not raise a helper above it (docs/field-notes.md).
- No title thread may stand for 30 s (the title's watchdog). Pipeline and translation work goes to workers.
- The title's range allocator (the free lists `VICTORY_POOL_CHECK` watches) is only whole while its recursive lock is held across `slot_ensure`, which checks a range's size before the lock: `VICTORY_RANGE_LOCK` (on, `title_races.rs`) takes it around that function. Without it two workers on one slot can link a node twice (a hang until the watchdog, or the free-list crash of 5/12).

Known faults and measured dead ends in this area (heading in docs/findings.md unless said):

- The flicker: foliage, hair, plants and ground marks vanish for a frame. Two causes. (1) The launcher's own vanishings (some 10 in 108 s): the title writes descriptor records again between the translation of a list by our threads and its submission (79 lists a second), so a draw ran with another draw's constants or views; found by bisection (`THIN=0`, `THIN_THREADS` 1 to 3, `THIN_AFTER`, `THIN_LOOKED`), mended by `VICTORY_THIN_VERIFY` (0 of 4,546 frames, 24.3 ms p50), on; part 10, section 8.4. (2) The extra flicker of `EARLY_SIGNAL`, `MARKS`, `PLACED_FORWARD`, `RESULTS_RING`: culling counters in the title's per-frame ring begin at a count of an earlier use, because a landing or a page sent up whole puts earlier results over memory the title gave to the new frame (part 06). That one is still open with `EARLY_SIGNAL` and `MARKS`, which stay off (with `THIN_VERIFY` on, the other two alone showed nothing, fr1; `RESULTS_RING` is on since 5/12). The launcher keeps `THIN=1` with 6 threads and `THIN_VERIFY=1`, `EARLY_SIGNAL=0`, `MARKS=0`, `PAIRED_LANES=0`.
- Long frames come in two heaps (14 to 21 ms and 25 to 33 ms): the submitting thread stands in `relay_wait` at `submit_cut` for title memory flights may write (7.1 ms in f60tr16) and in `settle` for `card_results_low` (2.6 ms). Same heading. The named waits are fills of constants the title copies out of its ring and reads in the same list ("Who waits (g3names-1201-0930)").
- Submission groups prepared beside each other are not built; `VICTORY_PREP_WORKERS` above 1 only checks ticket order ("Submission groups prepared beside each other"). A second thread finishing submissions (`VICTORY_SUBMIT_PIPELINE`, dropped, patch outside the repo) gained nothing ("The end of a submission on a thread of its own, again").
- `VICTORY_FENCE_NOW`: the title crashes in loading (fn1, fn2).
- Mini freezes under memory pressure and freezes of 1 to 9 s (pipeline library file, `lazy::others_held`): resolved 30/11 (bullets "Mini freezes" and "Freezes of 1 to 9 s" in "Nsight on the world, and the first round of agents").
- A first run of a new translator needs `VICTORY_NO_WATCHDOG=1` (nd0, agt1).
- docs/tried.md lists every switch with its verdict ("On in the launchers", "Off: measured flat or worse").

## 8. How to look at it

Log lines (grep these exact words; most need a diagnostics or `ab` build, the first two work in release with `VICTORY_FRAME_TIMES=1` and `VICTORY_LOG=warn,victory_gpu::frames=info`):

- `{fps} fps, {ms} ms/frame (release)` and `frame times, ms:` (`frames.rs`); in diagnostics builds the frame-rate line of `host/meter_window.rs::Meter::frame`.
- `list calls translated by threads of ours per frame (VICTORY_THIN)` (`list/thin.rs::line`).
- `submissions prepared by a thread of ours, per frame (VICTORY_ASYNC_SUBMIT)`, `that thread stood`, `submissions that took nothing more along` (`queue/behind.rs::line`).
- `submissions sent by a thread of their own per frame (VICTORY_SEND_THREAD=1)` and its follow-up lines (`host/send_thread.rs::line`).
- `submissions sent ahead per frame`, `the relay per frame (VICTORY_RELAY=1)`, `the submission lock held per frame, by holder` (`host/late_line.rs::late_line`).
- `prep model`, `model:`, `prep tickets a frame` (`host/prep.rs::line`, needs `VICTORY_PREP_MODEL=1`).
- `the card's clock per frame` (`host/card_clock.rs::card_clock_line`); `fork-joins on the kept threads, per frame` (`shadow/wide.rs::wide_line`).
- `frame pacing: times between frame beginnings` (`VICTORY_TIMER_LOG=1`).
- Start-up lines: `list calls are written down and translated by threads of ours`, `submissions are prepared and sent by a thread of ours`, `submissions are sent to the card without a wait for each`, `what shaders wrote is copied back by a thread of its own`. A missing one means that path is off.
- Warnings: `E-GPU-QUEUE-BEHIND-QUEUE-STILL-STOOD-WAIT` (a queue stood at a wait at a present), `E-GPU-FREEZE-STANDING`.

Probes and switches that help:

- `VICTORY_AB=<s>,<switch>...` (`ab.rs`, `ab`/diagnostics builds): flips switches in phases; names need the `VICTORY_` prefix (docs/measuring.md).
- `VICTORY_BURN_SUBMIT`, `VICTORY_BURN_LIST`, `VICTORY_BURN_CARD`, `VICTORY_BURN_TITLE` with `VICTORY_BURN_US` (`burn.rs`): add time to one stage to see if the frame waits for it.
- `VICTORY_TIMELINE=<file>` (`timeline/`): Chrome trace of a few frames with the chain each present came out of.
- `VICTORY_FREEZE_MS=55` with the `STANDING` line: what each thread stood in.
- `VICTORY_PRESENT_LOG`, `VICTORY_UPCOPY_CHECK` for the flicker; the other flicker probes are a patch outside the tree (part 10, section 5.6).
- `recordings whose descriptors were looked at again per frame (VICTORY_THIN_VERIFY)` (`list/thin.rs::line`): recordings looked at again and translated anew a frame.
- `victory replay` (`replay/`, docs/replay.md): a recorded frame, for changes only the card sees.
- Tests: `queue/behind.rs` (`a_submission_needs_what_was_written_before_it_and_its_queues_waits`, `queues_keep_their_order_and_wait_for_each_others_fences`, `a_present_goes_behind_everything_before_it_met_or_not`, `the_title_goes_on_and_is_told_in_order`), `list/thin.rs` (`every_recording_method_is_written_down`, `a_stream_gives_back_what_was_written`), `host.rs` (`flights_land_in_the_order_they_were_sent`, `relay_predictions_*`, `a_settle_waits_for_what_was_in_the_line_and_no_more`), `host/prep.rs` (`tickets_keep_each_sections_order` ...), `host/send_thread.rs` (`rising_fences_are_in_order` ...), `frame.rs`, `queue.rs`, `land/tests.rs`, `host/late_tests.rs`.

## 9. Costs

All on the RTX 4070 SUPER, Ryzen 9800X3D PC of docs/field-notes.md; one run each unless said.

- Frame levels: gm5 (30/11 22:20, profile-guided release) p50 19.0, p95 28.8, p99 37.5 ms (docs/tried.md, "Where it stands"); f60smt, 60 s, p50 18.4, p95 30.9, p99 34.4 (findings, "30/11, 23:00"). The title with none of our draws: 16.5 mean, 15.0 p50 (ng1).
- `victory-submit`: 11 to 15 ms of CPU a frame; one group takes 2.4 ms to prepare and 2.05 to run (ntm2) (tried.md, "What holds the frame"). Older: 31 to 33 ms of a 33 ms frame (field-notes; before the later cuts).
- Inside the line (tl30-1130-1103): asking the write watch 3.3, front refreshes 5.4 (8,350 copies, 7,530 copy nothing), deferred steps 3.8, card copies 3.7, plan 1.2 ms; 58 fork-joins a frame, 8.1 ms worked, 3.3 waited.
- List threads: 85 to 95 ms of CPU a frame over six threads, 62 % of it in `State::tables` (tried.md; us1, us2, us5); 36,000 list calls a frame, 45,000 to 67,000 in a chase.
- The card: 13.7 ms of the title's commands, about 2 ms of ours, 4.7 ms idle in gaps (tried.md); 16.5 ms of commands and 85 % busy in tl30.
- Gains of switches in this area (tried.md, "On in the launchers"): `LIST_HIGH` -0.64 ms, `PRESENT_BEHIND` -0.53 in es3 (mixed elsewhere), `RECORD_BEHIND` -0.8, `SENDS_BEHIND` -0.6, `SUBMIT_HIGH` -0.39 to 0, `JOIN_QUEUES` -0.77, `JOIN_READS` -0.39. `ASYNC_COMPUTE` +0.71 (nk9, off).
- Causal slopes (burn30c, burn30d): 1 ms of card = 0.11 to 0.36 ms of frame; 1 ms of submit thread = 0.24 to 0.6; 1 ms of list-thread CPU = 0.02 to 0.03 (tried.md).
- Landing: the relay thread was 58 to 60 ms of a 104 ms frame before the land pool (record-1, `land.rs` header); no current figure for the whole landing (not measured as one number; see 06-landing.md).
- Send thread: not measured as its own gain; its counters are in the `submissions sent by a thread of their own` line.
- The 60 Hz gap: with none of our draws the frame holds the clock (p50 16.7, p95 17.0 to 17.1; f60cut-1201-0133); as it is 20.2 to 20.9 p50, 25.6 to 26.1 p95. About 1.9 us of frame a draw.

## 10. Which file does what

### 10.1 crates/victory-gpu/src

Frame path (core):

| File | One line |
|---|---|
| `lib.rs` | module list and crate doc |
| `object.rs` | header every console graphics object starts with (function table pointer, refcount); table helpers |
| `device.rs` | the device object the title creates, laid out as its inlined code expects |
| `dxgi.rs` | adapter and output side of the device |
| `console.rs` | which console model the title sees (Series S/X) |
| `queue.rs` | command queues: Execute, Signal, Wait, Present, CopyPageMappings entry points |
| `queue/behind.rs` | the line: one ordered lane for all queues, served by `victory-submit` |
| `list.rs` | allocators and command lists; detach, cut at waits, recycle; non-thin tables |
| `list/thin.rs` | thin lists: calls written as words, translated by `victory-list` threads |
| `list/enhanced.rs` | what the title's enhanced barrier groups ask the card to wait for |
| `host.rs` | the `Host` struct, how the device is made, the list of the children below (about 750 lines) |
| `host/lists.rs`, `host/texture_states.rs`, `host/deferred_work.rs`, `host/list_scratch.rs`, `host/list_keep.rs`, `host/diag_notes.rs`, `host/list_timing.rs` | `HostList`: making, closing and resetting a list, texture states and twin copies, the work deferred to the submission, scratch, what it keeps alive |
| `host/submit.rs`, `host/joins.rs`, `host/blocked.rs`, `host/card_work.rs`, `host/card_before.rs`, `host/card_clock.rs` | the submission: `execute*`, `submit_cut`, joining, what a late list may not run past, the card's compare work |
| `host/line.rs`, `host/late_switches.rs`, `host/early_signals.rs`, `host/settle.rs`, `host/late_helper.rs`, `host/relay.rs` | the line of flights, its switches, early signals, settling, the late and relay threads and the landing |
| `host/memory_pools.rs`, `host/copy_mapped.rs`, `host/keep_policy.rs`, `host/retire_queue.rs`, `host/device.rs` | upload/read-back/scratch pools, copies of title bytes, keep and retire policy, device and view heaps |
| `host/meter_window.rs`, `host/probes.rs`, `host/counters.rs`, `host/flight_trail.rs`, `host/removal_log.rs`, `host/split_stats.rs` | the window and meter, clocks, counters, the trail and the device-removal log, the split of a submission's time |
| `host/prep.rs` | submission group tickets and the preparing-time model |
| `host/refresh.rs` | `Batch`: front refresh and mid-submission flush of host copies |
| `host/send.rs` | submission's own send memory, frozen at prepare |
| `host/send_thread.rs` | `victory-send`, its jobs, tail, queued Present |
| `host/card_steps.rs` | steps that read memory flights write, done on the card in flight order |
| `host/place.rs` | title buffer copies done on the card at their place in the list |
| `host/upq.rs` | CPU-side changes of card copies go up on a copy queue |
| `host/gather.rs` | one gather kernel instead of many small copies |
| `host/card_join.rs` | passes over card copies in fewer dispatches |
| `host/sets.rs` | refresh sets: one step for the title-memory copies a list needs |
| `host/summary.rs` | per-list summary worked out at close |
| `host/lean.rs` | submitting thread's work done less; counters of where its steps go |
| `host/front_ahead.rs` | refreshes in front done while the submission stands in the line |
| `host/stale_beside.rs` | title bytes under flights' writes, beside the lane |
| `host/aside.rs` | heap-view pass on `victory-aside` |
| `host/beside.rs` | fills and writes of a group on two kept threads |
| `host/group_pass.rs` | one pass of work for a group |
| `host/plan_once.rs` | decisions made once per candidate and half-group |
| `host/late_poke.rs` | poke after a send for the helper that recycles lists |
| `host/allocators.rs` | command allocators shared by host lists |
| `host/rec.rs` | a host list with barrier calls joined |
| `host/batch.rs`, `host/refresh_tests.rs`, `host/late_tests.rs`, `host/sparse_tests.rs`, `host/tests.rs` | tests of the files above |
| `host/awake.rs` | keeps the card's clocks up |
| `host/paged.rs` | new buffers made resident by the paging queue |
| `host/resident.rs` | making new card memory resident before use |
| `host/async_compute.rs` | title compute queues on a host compute queue (off) |
| `host/two_queues.rs` | where each submission would go with a compute queue (plan) |
| `host/hot.rs` | 64 KiB pieces shaders wrote, for learned declarations |
| `host/torn.rs` | pieces fetched while a later flight was writing them |
| `host/indirects.rs`, `host/indirect_trace.rs` | what indirect executions ran, for device-removed reports |
| `host/font.rs`, `host/menu.rs`, `host/panel.rs` | dot font, F1 settings menu, numbers on the picture |
| `frame.rs` | frame pacing: our clock, wait/schedule/set interval |
| `fence.rs` | fences: value and waiting events |
| `fast_wait.rs` | cheaper hand-offs between the title's own threads |
| `recorders.rs` | priority and processors of the title's five recording threads |
| `cores.rs` | which cores our threads use; priorities |
| `placement.rs` | a physical core of its own for submit and relay (`VICTORY_SUBMIT_CORE`) |
| `light.rs`, `sharded.rs` | light lock of the list threads; read-mostly sharded lock |
| `switch.rs` | `VICTORY_*` switch macros |
| `safecopy.rs` | copies between our and title memory that fail instead of faulting |
| `land.rs`, `land/tests.rs` | landing pool: merge pieces into title memory |
| `lazy.rs`, `lazy/tests.rs` | what shaders wrote left on the card until the CPU touches it |
| `watch.rs`, `watch/bits.rs`, `watch/notes.rs`, `watch/writers.rs` | write tracking of title memory: the constants and re-exports (about 120 lines), bitsets, notes, writers |
| `watch/journal.rs`, `watch/asking.rs`, `watch/standing.rs`, `watch/noted_writes.rs` | the journal of title writes, asking the write watch (`ask_once`, union, early), standing and carried asks, reading the journal |
| `watch/block_state.rs`, `watch/ring_soft.rs`, `watch/holes.rs`, `watch/guard_book.rs`, `watch/landed.rs`, `watch/protecting.rs`, `watch/install_hook.rs`, `watch/names.rs` | guards of view memory: block bit sets, resting blocks, holes, the book of guards, our own landings, protecting and opening, the fault handler |
| `watch/writing.rs`, `watch/mapping.rs` | the title's writes and mapping calls reported to the watch |
| `dirty.rs` | dirty-event epochs and the write-behind pump |
| `inplace.rs` | host heap opened on title memory |
| `titlewrite.rs`, `titlewrite/decode.rs` | title stores into guarded memory done in its place |
| `fresh.rs` | refreshes that need not be made again (`MARKS`) |

Memory and copies:

| File | One line |
|---|---|
| `shadow.rs` | the `Shadow` and `Card` structs and their accessors (about 600 lines) |
| `shadow/update.rs`, `shadow/stale.rs`, `shadow/under_writes.rs`, `shadow/pretake.rs`, `shadow/snapshots.rs` | refreshing a copy from title memory: pages, stale pages under flights, the first whole copy |
| `shadow/copy_back.rs`, `shadow/merge_back.rs`, `shadow/word_runs.rs`, `shadow/land_pieces.rs`, `shadow/relay_prep.rs` | what shaders wrote coming back: copy-back, merges, word compares, the per-copy landing, the preparation of a submission |
| `shadow/card_room.rs`, `shadow/card_sent.rs`, `shadow/card_side.rs`, `shadow/hot_move.rs`, `shadow/write_combined.rs` | the card side of a copy: limits and room, what was sent, spans and pieces, hot copies, write-combined ranges |
| `shadow/registry.rs`, `shadow/lookup.rs`, `shadow/loose.rs`, `shadow/shadow_keep.rs`, `shadow/let_go.rs` | which copy covers an address, loose and exact copies, the life of a copy and giving back idle ones |
| `shadow/wide.rs`, `shadow/fanout.rs`, `shadow/snapshot_pool.rs`, `shadow/diff.rs` | the fork-join pool, the snapshot pool, byte differences |
| `memory.rs` | title memory by raw address (ray tracing arenas) |
| `upload.rs` | memory `allocate_upload` hands out |
| `pool/mod.rs`, `pool/allocator.rs`, `pool/reclaim.rs` | blocks for textures, staging, pooled copies; range allocator; return on release |
| `resource.rs`, `resource/` | heaps, committed and placed resources, sizes (`create`, `memory`, `hosted`, `host_texture`, `room`, `census`, `placed`, `layout`, `formats`, `twins`, `footprints`) |
| `residency.rs` | host-memory admission and pressure |
| `book.rs` | who has what card memory (diagnostics) |
| `hot.rs` | which windows of title memory get a card side |
| `declare.rs` | which bytes of a copy shaders can write |
| `copyskip.rs` | copies between formats of one texel width |
| `picked.rs` | buffers shaders write through views they pick |
| `texback.rs` | textures shaders write that the CPU then reads |
| `tiles.rs` | levels on demand: host copies by level |
| `texture.rs`, `texture/ahead.rs` | texture contents the title writes; first uploads ahead |
| `port.rs`, `port_cbv.rs`, `port_descriptors.rs`, `port_journal.rs` | renderer ports: title graphics heap as card memory, constants, descriptors, journal |

Descriptors, draws, pipelines:

| File | One line |
|---|---|
| `descriptor.rs`, `descriptor/host.rs`, `descriptor/host/` | descriptor heaps, host heaps mirrored at the title's slots (`slots`, `mirror`, `listed`, `flip`, `spans`, `queue`, `texture_slots`, `keep`, `nulls`, `make_views`, `buffers`, `desc`, `view_words`) |
| `root.rs`, `sampler.rs`, `signature.rs`, `query.rs`, `primitive.rs` | root signatures, samplers, command signatures, query heaps, rectangle lists |
| `draw.rs`, `draw/` | state of a list and what a draw brings (`bind`, `tables`, `marks`, `calls`, `interface`, `dispatch`, `indirect`, `bake`, `heap_textures`, `heap_buffers`, `ready`, `describe`) |
| `draw/dedupe.rs`, `draw/heap_sweep.rs`, `draw/native.rs`, `draw/native_census.rs`, `draw/native_kept.rs`, `draw/batch_tests.rs`, `draw/cbv_tests.rs`, `draw/heap_sweep_tests.rs` | root dedupe, heap span index, native tables (off) and their census, tests |
| `indirect.rs`, `indirect/batch.rs`, `indirect/merge.rs`, `indirect/bench.rs`, `indirect/trace.rs`, `indirect/stats.rs`, `indirect/stats/*` | clamped indirect execution, batching, merge, bench, trace, statistics probe |
| `pipeline.rs`, `pipeline/host.rs`, `pipeline/make.rs`, `pipeline/pieces.rs`, `pipeline/known.rs`, `pipeline/library.rs`, `pipeline/failures.rs` | pipeline states, host pipelines, workers, pipelines from pieces, book on disk, driver library, failure notes |
| `shader_cache.rs` | translated shaders kept on disk |
| `ambient.rs` | stand-in for the traced indirect light |
| `aspect.rs` | 32:9 projection patch |
| `quality.rs` | numbers of the title's own that say how much it draws |
| `prompts.rs`, `prompts/plan.rs`, `prompts/shapes.rs`, `keyicons.rs`, `keybinds.rs` | button prompts and key icons, stand-in pad keys |

Present and upscaling:

| File | One line |
|---|---|
| `compose.rs` | two-plane (scene + interface) composer |
| `hdr.rs` | HDR10 output state |
| `dlss.rs`, `streamline.rs`, `streamline/abi.rs`, `streamline/runtime.rs`, `streamline/plan.rs`, `streamline/reflex.rs`, `streamline/targets.rs`, `fg.rs` | DLSS via NGX and Streamline, Reflex, frame generation |
| `external.rs` | host work recorded into a title list in place of a console library's |
| `tdr.rs` | timeout detection and recovery settings |
| `loading.rs` | what is loading, for the menu lines |

Diagnostics and tools:

| File | One line |
|---|---|
| `ab.rs`, `burn.rs` | in-run switch A/B; time added on purpose to a stage |
| `frames.rs`, `freeze.rs`, `capture.rs`, `census.rs`, `copystat.rs`, `faultbook.rs`, `popwatch.rs`, `slowmake.rs` | release frame times, freeze catcher, PNG capture, census, copy statistics, write-fault book, pop watch, slow makes |
| `timeline.rs`, `timeline/hooks.rs`, `timeline/record.rs`, `timeline/report.rs` | timeline of a few frames |
| `replay/mod.rs`, `edit.rs`, `gpu.rs`, `hook.rs`, `pso.rs`, `record.rs`, `snap.rs`, `states.rs`, `wire.rs`, `play.rs`, `play/bound.rs`, `play/diverge.rs`, `play/look.rs`, `play/merge.rs`, `play/pixel.rs`, `play/upcopies.rs` | record one frame and replay it with experiments (docs/replay.md) |

### 10.2 Other crates and apps

| Path | One line |
|---|---|
| `crates/victory-core` | config, asset-policy guard, logging, stable error ids |
| `crates/victory-pe` | read-only PE32+ and import-library analysis |
| `crates/victory-loader` | prepares, maps, binds and starts the title image; thread notices, crash reporter, hooks, frame rate |
| `crates/victory-hle` | our implementation of console system APIs (memory, files, audio, input, DirectStorage) |
| `crates/victory-shader` | Xbox shader containers to host shaders (IR, structurisation, DXIL emit) |
| `crates/victory-formats` | GPU texture layouts, BCPack, audio codecs |
| `crates/victory-pipeline` | converter trait and content-addressed cache |
| `crates/victory-game` | title-specific formats, build identities |
| `apps/victory` | command-line front end (run, replay, preload, play) |
| `xtask` | asset-policy check, git hooks |
| `tests/fixtures/hle-probe` | a stand-in "title" for loader tests |
| `scripts/capture` | `capture.sh` and analysis scripts for runs |
