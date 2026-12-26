# Start here (23 December 2026)

What a new session, or a new agent, reads before it proposes, builds or measures anything. One page: where we stand, what is
being worked on, what is settled and where it is written. The detail is behind the links; this page is corrected in the same
commit that makes a line of it untrue.

## Where we stand

| | p50 | p95 |
|---|---:|---:|
| Live, 19/12 (Series X, 1440p, DLSS Performance, no frame generation) | 27 to 28 ms | 37 to 41 ms |
| **Live, 23/12, everything finished so far, 14 s; the camera very likely did not turn** ([page](findings-live-set-2026-12-23.md)) | 29.7 | 39.7 |
| All of our processor work, nothing on the card (10/12) | 22.0 | 31.0 |
| The title alone, no draw of ours (10/12) | 16.7 | 16.9 |
| **The goal** | | **16.67** |

- **The card:** it holds the frame live (idle 0 to 2.5 ms of 29 to 31). The recorded street frame takes 20.8 to 21.3 ms a title frame in the replay, the known
  differences make some 25, and about 4 have no name. That frame looks one way and draws 5,300; a turning camera draws 6,900 on
  the mean, up to 8,600, and the run of 23/12 drew some 7,000; what the other view costs is not measured ([draw-count](findings-draw-count-2026-12-24.md)). It is full in percent and nearly empty in work.
- **The processor:** 356 thread ms a 32.6 ms frame: the title 137 (98 with our draws and dispatches
  left out, a run of 30/11), our list threads 102, the driver compiling
  behind 38, landing and relay 23, the line 22, the rest 34. The title alone is at the tick, so what is over it is ours.
- **On the console the title ticks at 30 a second**; we ask 60 of it (`VICTORY_FRAME_INTERVAL_MS`), so the same work a frame has half the time.
- The player's executable is of 21/12. **A new one is installed only when p95 is at 16.67 ms** (the owner, 22/12).

**Newest numbers (24/12, camera turning, player's settings): p50 26.3, p95 35.4 ms** ([three openings](findings-live-three-openings-2026-12-24.md)). The long frames wait mostly at our guard on the title's descriptor heap and at our
reading of it (the guard's faults on the tables' ring are taken out, [built, not run in the game](findings-heap-guard-2026-12-24.md)); the largest card cost that the old recorded frame did not show is the indirect light, 2.12 ms.
**The two card cuts work in the game** (-1.55 ms of card work, six runs) **and give only 0.3 ms of frame: the processor side is as long as the card now** ([page](findings-live-cuts-2026-12-24.md)). Both must fall together.
**The long frames are the card standing, not more card work** (+10.7 ms standing against +1.1 of work in the longest 5 %; [page](findings-slow-card-frames-2026-12-24.md)). Cut a frame's card time at the card's own end of frame, never at the title's frame count.

## The direction since 23/12 (the owner's order), and what it came to

Our layer's own share is nearly used up, so **the title itself is made a PC game**, everything the picture of the bigger console shows kept. Five maps were made and attacked, one plan written (outside
Git: `D:\VIctory-data\pc-game\PLAN.md`). **With what is known 16.67 is not in reach:** the card has to lose some 11 ms, and none of the cuts found is both exact and ready:
the geometry's 0.6 ms is built and off until a game run, the multiply's 0.42 is not exact, the title's queue order wants a new
recording. The plan's steps 1 and 5 (turn the geometry by compute on, move the clamps) failed as first written
([clamps-ahead](findings-clamps-ahead-2026-12-23.md)); [the runs are mended](findings-runs-whole-2026-12-23.md).

| Step | ms of card (replay) | State |
|---|---|---|
| The geometry's work by compute ([page](findings-geo-build-2026-12-23.md)) | **-1.08 to -1.24** in the replay arm of the runs as built ([page](findings-run-ends-2026-12-24.md): draws that write no buffer stay in, batched clamps go ahead, a texture-taking program cuts behind a texture store), 26 runs in two title frames; +1.9 first. The layer also ends a run at every title barrier or sync, the ones that record nothing included: the arm has none of those, so the live gain may be smaller, not measured. Some +0.7 thread ms a title frame of recording | off: `VICTORY_MESH_COMPUTE=<programs>`; never run in the game; the layer's own card time not measured; the list of the 14 programs is outside Git. With the preload fix of 24/12 only: before it the preload made one pipeline a program and certified none of them (so it could not end ready: inferred) |
| The card's own multiply in three fog programs ([page](findings-pc-passes-2026-12-23.md), [list](findings-fog-mul-2026-12-24.md)) | -0.39 to -0.43 | **not to be turned on**: two of the three meet 0 times infinity in the recorded frame ([count](findings-mul-count-2026-12-24.md)) |
| The multiply guard out where the program proves it, all programs ([page](findings-mul-wide-2026-12-24.md), [since: no exact rule worth 0.1 ms found; a fault mended](findings-mul-64-2026-12-24.md)) | **-0.26** exact; -0.42 with loads trusted | off: `VICTORY_LEGACY_MUL_PROVEN=1`, `VICTORY_LEGACY_MUL_TRUST=@<list>` (not exact; a watch run strikes programs off the list, it cannot clear it); textures and buffers of up to 64 MiB the same; never run in the game |
| The legacy multiply without its guard wherever the module proves it ([page](findings-mul-wide-2026-12-24.md)) | -0.26 (eight starts), all written textures and buffers the same; -0.42 with loads trusted, not exact; -1.66 if no guard were needed, but 74 programs of the frame need it | off: `VICTORY_LEGACY_MUL_PROVEN=1` (exact; the first start after it compiles most pipelines anew, minutes). To go on with the geometry once a game run has shown both |
| Both of these together ([page](findings-run-ends-2026-12-24.md), "The two cuts together") | **-1.21** (-1.42 to -1.08, eight starts, the player's translator switches): they add; every texture and buffer (to 64 MiB) that is stable without the cuts is the same | off; the run that decides both is prepared (`lab\the-run-settings-cuts.sh`, outside Git); its runs `profile\cuts1224-*` are not read yet |
| The title's own order of queues | open (-1.5 on a recording that is gone) | needs a new recording |
| [Classic vertex form](findings-pc-geometry-2026-12-23.md); [empty groups](findings-empty-groups-2026-12-23.md) left out; what nobody reads; what comes out the same twice | -1.36 against -1.51 for the form being built; 0; -0.15; -0.16 | rejected |
| Secondary work at 30 a second ([page](findings-pc-pace-2026-12-23.md)) | 0 until the frame is near 17 ms | put aside |
| The title's processor work ([page](findings-pc-processor-2026-12-23.md)) | no large cut found | closed |

**[Why the card is full in percent and a tenth full in work](findings-empty-card-2026-12-23.md)** ( outside Git `pc-game\EMPTY-CARD.md`): of 20.7 ms some 9 are work a second copy of the same command cannot share, 12 are
where the copy fits for free: commands alone between waits, their latency, the front end; mostly chains of compute. Two frames through each other: a doubled frame costs 14.8 to 16 a frame at best, the
dependences between frames leave 1.3 ms in the model: not built. Ideas from three points of view, attacked: none keeps 3 ms. The critical path of the frame with free waits and unlimited queues is
14.1 ms, before DLSS (1.5) and rays (2.1). **So 60 without generated frames at the full picture is out of reach on this card by anything known**; not looked at yet: the unnamed 4 ms live and a
pair of different passes side by side. The rays' 2.1: the programs that walk were 1.0 of it in a timing run, the builds were never timed; the recorder keeps them since 23/12, so **the next recording with rays on
splits it** ([page](findings-record-rays-2026-12-23.md)).

Answers of 23/12, by question:

| Question | Answer | Branch |
|---|---|---|
| Did the live run use the fast programs | yes, byte for byte; the comparison with 19/12 was of unlike runs, so the live gain is not measured; the replay says 5.8 ms ([page](findings-live-programs-2026-12-23.md)) | in the set |
| Pipelines made late | those made before the driver's limit are safe, also with a real compile pending; reviewed | in the set |
| 32 MB upload buffer made again and again (36 slow makings, 5 to 37 ms, in one short run); the landing's gathering | both built, reviewed, on by default (a piece's first leave 119 to 227 us, now 9 to 27, constructed inputs, before the order was mended); no frame figure ([page](findings-tail-small-2026-12-23.md)) | in the set |
| The recorder's queue and wait files | built, reviewed, the arm that hung the card mended (one mode now, stricter waits); needs a new recording to say what the title's own queue order gives | in the set |
| [The frame by function](findings-pc-table-2026-12-23.md) | 20.1 ms: geometry and depth 5.4, clouds and fog 1.4, global illumination 1.1, sun cascades 0.9, water 0.6, ours 1.3 and 0.5 of copies only the port needs; what nobody reads and what comes out the same twice come to 0.25 together, none of it safe to leave out as it stands (reviewed) | in the set |

## Where the code is

`main` is behind. Everything finished since 21/12 is on **`claude/batch-1222`** (all checks passed; `claude/card-floor` is where the next
commits are joined first). A front is a branch of its own, cut from it. It ran in the game once, 14 s of street, on 23/12.

| Front | Branches | State |
|---|---|---|
| The processor | eight fronts `claude/cpu-*` in the set since 23/12: 12 to 18 of 120 ms, on paper ([sum](findings-cpu-sum-2026-12-23.md)) | tables the card reads by number: [saves 5 to 10 thread ms](findings-num-real-2026-12-23.md) for +0.31 ms of card, about even, put aside with its brief written. The stands at decoration bakes are gone, on, not run in the game ([bake-new](findings-bake-new-2026-12-23.md)); the title's jobs have a namer, off ([jobs-pools](findings-jobs-pools-2026-12-23.md)) |
| Ray tracing from the player's own files | in the set, **on by default** (`VICTORY_RT_AUTO`, [plan and proof](rt-host-plan.md)) | all 64 programs come out of our translator. Over 256 seeds each equals its replacement, or a corrected copy where the replacement is wrong, on inputs that race no write. Four run 25 to 67 % slower than the pack's, two of them for fast math in the pack. A build with the pack still runs the pack's; one without it, the released package included, runs these. Never run in the game |
| The card's shape: two queues, the compute chain, the long passes | `claude/shape-async`, `-compute`, `-long` | the chain ([page](findings-shape-compute-2026-12-23.md)) and two queues ([page](findings-shape-async-2026-12-23.md)): closed. The long passes: **the geometry's work done by compute, -1.3 ms of card, read twice, textures equal**; [built as an option, off, not run in the game](findings-geo-build-2026-12-23.md): it [cost 1.9 ms](findings-clamps-ahead-2026-12-23.md) until [its runs were mended](findings-run-ends-2026-12-24.md) (-1.08 to -1.24 in the replay arm, 26 runs, without the cost of the title's silent barriers) |

## Rules learned the hard way

- **Count thread ms on the processor side.** An exact cut of 2 thread ms or more is built even if it moves the frame by less than
  0.3 ms alone; about 120 have to go. Why the title's own threads take
  137 with our work beside them and 98 without is open: shared cores or the shared cache and memory, being measured again (`claude/cpu-hooks`).
- **A card difference under 0.5 ms from one process is no proof** ([why](findings-remeasure-2026-12-22.md)): three processes, or lists recorded again.
- **A pipeline just made is slower for a minute or two.** One made after lists have recorded some 255 MB of compiled code keeps the driver's first code
  (replay; for the life of the process: inferred): the driver's second pass does not run on it. One made before gets it, also when its compile was still waiting then, so what the
  game makes during loading should not pay ([late game](findings-late-game-2026-12-23.md); replay, not run in the game), and the player's log cannot yet say whether a session gets there (`E-GPU-PIPELINE-MANY-RECORDED` counts 2,000 pipelines, and the bytes can be passed before). The driver's work behind is spared by the preload's wait, not by what our library stores ([driver tiers](findings-driver-tiers-2026-12-22.md)).
- **Ask what the title already knew** when it caused the work, and read it in its code; the notes on its code are outside Git
  (AGENTS.md, "The title's side through the decompiler"): read the index first, add to it in the same task.
- The picture's digest being equal in the replay does not prove a translation exact (AGENTS.md).

## Settled: do not do it again without a new reason

| Subject | Verdict | Where |
|---|---|---|
| Merging neighbouring executions into one | at most 0.3 ms: a command costs 0.09 us, not 1.2 | [shape-merge](findings-shape-merge-2026-12-22.md) |
| Moving waits, scoped barriers in the compute tail | every wait costs the same; nothing built | [cs-tail](findings-cs-tail-2026-12-22.md), [watts](findings-watts-2026-12-22.md) |
| Hoisting, joining loads, packing outputs, waterfalls, the legacy multiply | flat or not exact | [remeasure](findings-remeasure-2026-12-22.md), [loads](findings-loads-2026-12-22.md), [mesh-outputs](findings-mesh-outputs-2026-12-22.md), [waterfall](findings-waterfall-2026-12-22.md), [legacy-mul](findings-legacy-mul-2026-12-22.md) |
| The dear compute passes | two programs in the paired form, on; the rest is the title's | [compute](findings-compute-2026-12-22.md), [pair-two](findings-pair-two-2026-12-22.md) |
| Our own work on the card | barriers joined, alias copies halved, on | [our-card](findings-our-card-2026-12-22.md), [watts](findings-watts-2026-12-22.md) |
| Live against the recorded frame | explained but for about 1 ms | [live-gap](findings-live-gap-2026-12-22.md) |
| Hooks that say what the title writes, reads or did not change | no new one pays; the 17 of the heap feed never fed in 112 runs (`claude/cpu-hooks` switches them off, in review); for lists two small openings | [said-writes](findings-said-writes-2026-12-22.md), [said-reads](findings-said-reads-2026-12-22.md), [said-lists](findings-said-lists-2026-12-22.md) |
| Sending ready lists early; tables the card reads by number | live: 0.45 ms a frame to gain; 65 % of the placed views are new, so about even | [live-set](findings-live-set-2026-12-23.md) |
| Pipelines that keep the driver's first code | only those made after lists were recorded with some 255 MB of compiled code (some 1,600 to 2,000 pipelines at the sizes measured); those made before get the better one; the log counts pipelines, not bytes | [late game](findings-late-game-2026-12-23.md) |
| The processor's budget and chain | who uses it, what the frame waits for, what was cut | [sum](findings-cpu-sum-2026-12-23.md), [shape-cpu](findings-shape-cpu-2026-12-22.md), [cpu-chain](findings-cpu-chain-2026-12-22.md), [list-cpu](findings-list-cpu-2026-12-22.md), [list-next](findings-list-next-2026-12-22.md), [floors](findings-floors-2026-12-10.md) |
| Frames over 50 ms, freezes, the title's watchdog | causes found, fixed, not seen in a run yet | [line-spikes](findings-line-spikes-2026-12-22.md), [watchdog](findings-watchdog-2026-12-22.md), [title-pools](findings-title-pools-2026-12-22.md) |
| Slower after half an hour | not a full card by itself; press F10 while it is slow and keep the dump and the log: the recorder names the stall in builds of `claude/batch-1222`, not in the player's of 21/12 | [late-session](findings-late-session-2026-12-22.md), [stall-names](findings-stall-names-2026-12-22.md), [session-growth](findings-session-growth-2026-12-22.md) |
| Memory of the PC and of the card | by owner, with a ranked plan | [ram](findings-ram-2026-12-22.md), [vram-next](findings-vram-next-2026-12-22.md) |
| Even pacing of frames | an option, off: steadier, 6.5 ms later | [frame-pacer](findings-frame-pacer-2026-12-22.md) |
| Ports from sibling projects | what came in, what was refused | [siblings](findings-siblings-2026-12-22.md), [review](siblings-review-2026-12-22.md), [vodka-ports](vodka-ports.md) |
| Warnings and open faults | gone through | [logs](findings-logs-2026-12-22.md), [open-faults](findings-open-faults-2026-12-22.md), [bug-journal](bug-journal.md) |
| Ray tracing at 60, recorded-frame faults | 19/12 | [rt60](findings-rt60-2026-12-19.md), [lab](findings-lab-2026-12-19.md) |

Older pages: [refresh and landing](findings-refresh-landing-cpu-2026-12-14.md), [subpage readback](findings-subpage-readback-2026-12-14.md) and the rounds of 14/12
([1](findings-tenfold-2026-12-14.md) to [8](findings-tenfold-round8-2026-12-14.md)), [frame warp](findings-frame-warp-2026-12-15.md), [V11](findings-v11-2026-12-12.md),
[cumulative trial](findings-native-cumulative-2026-12-10.md), [4 to 7/12](findings-2026-12-04-to-07.md), [26 and 27/11](findings-1127.md),
[RX 7900 XTX](findings-2026-11-23-27.md); every switch ever tried, one line each: [tried.md](tried.md); the long record: [findings.md](findings.md).

## How to find out whether something was tried

1. This page, the table above. 2. `grep` the switch, the pass or the idea in [tried.md](tried.md), then in `docs/findings*.md`. 3. The index of the notes on the
title's code. 4. `git log --all --oneline --grep=<word>`: a front that was given up keeps its branch ([archived-branches.md](archived-branches.md)).

A finding is done when it has its own page or line, a line in tried.md, and a link from here or from tried.md: `cargo xtask policy` refuses a
`docs/findings-*.md` that neither page links.
