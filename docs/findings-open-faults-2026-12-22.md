# Open faults gone through (22/12, claude/open-faults, no game run)

The lists at the end of docs/render, the open lines of docs/bug-journal.md and the "TODO", "shortcut:" and "not known" comments of
`victory-gpu` and `victory-hle` that name a wrong result, read against the code. No game, no replay, the card not used.
"Seen" means in the error ledger of the 19/12 logs.

## Fixed

**A file read into memory left on the card failed.** What shaders wrote can stay on the card with the title's pages made
no-access (`lazy.rs`); the kernel does not fault into the handler that would land them. `kernel_writing` (`ReadFile`,
DirectStorage into a plain address) landed only the pieces left through views; a piece in private memory stayed no-access
and the read failed (`ERROR_NOACCESS`; DirectStorage fails the request after its retries). The same call could also
take pages away under a kernel write already going on: `defer` did not look at the list of writes before protecting.

- What a player would see: a resource that does not load (hole, placeholder, or what the title does with a failed read).
- How likely: low. It takes private title memory that a shader wrote, that stayed on the card with no CPU touch, and that
  the title then reads a file into. Not seen (`E-HLE-FILES-READFILE-BUFFER-NOT-WRITTEN` is not in the ledger).
- Proof: a test of constructed bytes (a piece deferred, `kernel_writing`, a real `ReadFile` from a temporary file) failed
  with os error 998 before the change and passed after it. A second check, that no piece is left where a write is listed,
  failed before and passed after too. Not kept in the tree; the 100 tests of `lazy::` and `watch::` pass (3 ignored).
- Now: `lazy::land_for_kernel` lands both kinds; `defer` and `aliased::hold` look at the list after noting the piece and
  before touching a page. On with `VICTORY_LAZY_LANDING` (no switch of its own). Cost with nothing left on the card: one
  atomic load a kernel write.

## True, and left

| Fault | What a player would see | How likely | Why it is left, and what settles it |
|---|---|---|---|
| Indirect dispatch over 65,535 groups in x loses its tail on a card that is not AMD (`indirect.rs::widest`) | the lowest tiles of a screen pass missing (in the captured frame at 2560x1440: 1,905 tiles of one list) | only a scene of more than 1080p's pixels (one group per 8x4 tile). As captured, 2560x1440: 1440p output with DLAA or no upscaler, 4K output with DLSS quality or no upscaler. More at 4K DLAA; in between (4K balanced) it depends on the split between the two lists; never at 1080p | a second dispatch needs the group number offset in the shader (translator), or the card must be shown to run a wider indirect count: a hardware test on the 4070 SUPER |
| `VICTORY_REMAP_LAND_LATER` (on): texel read-backs that meet a change of mapping land after the fence (`texback.rs`) | what floats on the water follows old heights: the title's CPU reads the water maps from before the change until they land | while a mapping changes. They are as old as the lock stays taken: about a frame for the usual change (about 50 us), several to tens of frames in the stalls the switch was made for (150 to 700 ms, findings A2 28/11), longer if changes follow each other (`land.rs::anytime`: while the world streams one is under way nearly all the time, run textures-4). Their age in the title is not measured | the trade the switch was made for (else the landing stands those 150 to 700 ms and the frame freezes); the owner's to decide. An allocation the change touches is dropped. Not built: landing them through a view of ours, as buffer pieces do (`VICTORY_LAND_ANYTIME`), would need no lock if the maps lie in section memory; neither that nor its safety is shown |
| Landing over memory the title was told it may use again (`VICTORY_EARLY_SIGNAL`) | foliage and hair gone for a frame | not at all: off in code and launchers | stays off |
| Kernel reads of memory left on the card fail; a title's change of protection there is not seen | a file written straight from such memory fails | low; not seen | no hook on the title's writes of files |
| Occlusion queries answer "visible" (`list.rs::resolve_queries`), no query runs | a flare or corona that should fade behind a wall would stay | yes: for effect probes and gameplay checks, not for the scene ([findings-occlusion](findings-occlusion-2026-12-24.md), 24/12) | real queries; how many a frame is not measured |
| An overlapped `ReadFile` goes on after `kernel_writing` is dropped (`files.rs`) | a buffer or texture keeps older bytes | not known whether the title makes one | the info line "a read of the title's goes on after the call" says so in a log |
| Buffers picked by a computed index are refreshed once a frame (`draw/heap_buffers.rs`) | shaders see the title's write of that frame a frame late | not known whether the title writes between lists | the pass per list cost 18 s a frame (run 11) |
| Compacted-size reads can overlap on streaming bursts (`rt` builder) | wrong or missing ray-traced geometry | only with `VICTORY_BVH_BUILDER=1` (0 in the launcher) | bug-journal.md |

## No longer true, or not a fault

- `fg.rs::present_end` does sleep for Reflex holding `Control`, but nothing else waits for that lock: its three takers are
  all reached through `present_planes_with`, under the `Host.presenter` mutex, and the only other taker of that mutex is
  the `upscaler-check` command. No player effect; code unchanged.
- `play-foxhound.ps1` sets no retired switch (`test-panel-compatibility.ps1` already asserts it). The comments that said so
  are corrected (`descriptor.rs`, parts 03 and 04).
- No shader identity is written in code or launchers any more: the lists come from the title's facts. Some measurement
  documents still name program hashes (not touched here; a matter of the asset policy, not of the picture).
- `VICTORY_PREP_WORKERS` above 1 is a design not built (part 05), not a fault: 1 is the default.
- Render target views "made again as they are now" after a cut: only without `VICTORY_THIN`. With it (the launcher) the
  handles name the copies taken at the call.
- `VICTORY_RESULTS_RING` is on in the launcher since 5/12; parts 01, 02, 03, 06 and 10 still said it was off.
- Indirect mesh dispatches and lists named twice in a waiting submission: still dropped as written; neither warning is in the ledger.
