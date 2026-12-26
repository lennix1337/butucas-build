# Tequila's card side, gone through (24 December 2026, claude/tq-card)

Source: github.com/recompdev/tequila, head `520ac57d5` (v0.6.0, GPL-3.0-or-later), a sibling on VODKA and
larp-more-better. Read: the subjects of the commits that touch its graphics crate, the bodies and diffs of some of them.
Nothing of it was built or run. Its figures are of another PC: leads, not results. No game run here.

## What came in

| What | State | What is known |
|---|---|---|
| Native sidecar sources (`scripts/compile-replace-shaders.py`): a constant buffer read as `float4`, and a binding whose declaration stands under `#if` | in | with it, the replacements Tequila holds for 9 compute programs among our dear ones compile, and 4 pixel programs'; 3 more pixel programs state another user data layout and are refused. The sources restate the title's programs: they and what is compiled from them are outside Git (`VIctory-data\shaders-replace-tq`). **Compared in the replay: not shown to write the same or to save anything** (below). Not in the player's pack |
| `VICTORY_COMMAND_MEMORY_AHEAD=<lists>` (part of their `eed2bc6`): the driver's command memory taken at the start, with 6 GiB of RAM and of commit left | option, off; built, never run (the replay makes its own device and does not come to it) | see below |

### The replacements: what is left to do

The one lead of this area in whole milliseconds, and it is not measured. In the live list of 24/12 the programs that now
have a compiled replacement and had none are dear compute passes (fog march, sun shadow mask, two lighting resolves,
ambient denoise, material resolve): their cost is what the passes take, not what a replacement saves. Their merged-group
forms should take the console's own dispatches here, where the host halves none (their headers; not checked).

**Compared in the replay, not shown equal** (street frame `r1219b`, two title frames, 526 written textures; the replay
took 15 of 1,425 pipelines from the 13 files, none refused):

- Textures. The frame is not the same twice: of four unchanged runs, 79 textures vary, and the fourth gives new bytes
  in 48 against the first three. Each file alone against those four (the files at places 0, 6 and 7 to 12 of the folder) gives
  new bytes in 75 to 110 textures, 14 to 43 of them textures the unchanged runs never varied. Files 1 to 5 were run only
  against two unchanged runs: 52 to 159 steady textures differ (41 for files 0 and 6 in the same turn). With all 13:
  227 differ against two unchanged runs, 166 of them steady. So **none is shown to write the same**, and this frame
  cannot show it: its own noise is as large as some of the differences.
- Time. All 13 against none, turn by turn twice: 54.1 to 55.3 ms a loop without, 51.0 to 51.8 with (three timed loops
  each), about 1.6 ms a title frame less. **Not a gain**: a program that reads other constants can write less or make
  later work smaller. One at a time the time could not be read: files 0 to 3 are within 0.4 ms of the unchanged frame,
  and for the others the unchanged frame itself moved from 27.5 to 33.2 ms within the turn.
- The recording binds its constants as the layer's translation has them (34,854 root view commands, 11,332 tables).
  The files read constant views in tables. Whether the slots they read hold these views was not checked; zero refusals
  only says that the root signatures take them.

To do, before any time is taken for true: a frame recorded with `VICTORY_ROOT_CBV=0`, or one program's dispatch
compared at the command from the same memory (`--diverge` with `--draws`, `VICTORY_REPLAY_HASH_IDS` for what it writes,
`VICTORY_REPLAY_PREFIX=1`; `--draws` takes indirect dispatches, not direct ones). The scripts of these turns are in
`VIctory-data\lab\tq-card` (`turn.py`, `one.py`, `each.py`).

### The constant buffers read at a computed place: not brought

With `VICTORY_ROOT_CBV=1` such a buffer is a root view, which has no size. The shader clamps at 64 KiB, so a read past
the buffer's end gives what lies next to it, where the console gives zero. No picture fault of this tree is tied to such
a read. Tequila's answer has three parts: the buffer stays a view of its table (`a777eb6`, `abfdbaa`), every copy behind
that view is zero from the buffer's size to the next 256 bytes (`abfdbaa`), and a fixed read past the size gets such a
copy too (`5d73a96`).

The first part alone was built on the branch and reverted (`e6a87670a`). It does not give zero: a view is rounded up to
256 bytes, and between the size and that boundary a read gets stale upload memory or the title's next bytes. The second
part here means the list's scratch, the native ring, the copies made on the card, the pieces and the views of title
memory in place, and the last of these can only be refused, not padded. The replay cannot try any of it (a recording's
root signatures and heap slots are those of its own translation).

Counted with the first part and the player's switches, for whoever takes it up: 341 of the 1,359 programs of the
recorded street frame read at least one promoted buffer at a computed place (290 compute, 48 pixel, 2 mesh, 1 vertex);
promoted buffers over all programs 3,799 to 3,256; ten of the 40 dearest programs of the live list among them; 1,829 of
16,540 draws, dispatches and indirect calls (two title frames) use such a program. Each of those would make a table on a
list thread again, where root views [saved some 11 thread ms in the bench](findings-said-lists-2026-12-22.md):
arithmetic, some 1 thread ms a title frame, not measured. A bound taken in the shader from the buffer's own size would
keep the root view, but the shader is not given that size today.

### The command memory

Tequila found that the driver asks the kernel for command memory when a list is opened and its pool is empty, and gives
none back. This tree's logs have long waits at the reset of a command list. Of the 352 run logs (`profile\<run>\game.log`)
last written from 19/12 to 24/12 16:00, 19 name one of 5 ms or more, 116 in all, and 10 one of 50 ms or more, 21 in all;
the longest was 406 ms; none had more than 0.7 ms of a processor. One wait is one (log, thread, duration); the count is
`VIctory-data\lab\tq-card\resets.py`, and it is of the waits the freeze and flight lines name, not of all. Some stand beside a committed
resource being made at the same time, so how much of the wait is the pool's growth is not known. The switch opens that
many lists at the start and lets them go. A probe here (no game, one run, builds of other agents beside it): 800 lists
opened anew raise the system's commit by 0.6 to 0.7 GiB (first: 0.68; 800 more beyond a pool of 800: 0.63); 800 opened
again after the release raise it by 0.04, so the pool is kept. Openings took 0.14 ms at the median; of 1,600 with 800 new
ones, p99 was 29 ms and the longest 37 ms. The memory is several times their figure (0.6 GiB for 3,000 lists). Off: it
is memory taken for the life of the process on a PC near its commit limit, and whether it takes the game's waits away is
not measured.

## Had already

Uploads on the copy queue with a card bounce, texture uploads held to the submission and first uploads ahead; root
constants and root views with the user data's zero; no wait for a read-to-read barrier; thin lists closed on the
recording threads; 16-bit depth bias; the card kept awake; spare ray tracing buffers, wide spare scratch, upload and
readback pools, batched retirement and fills; the paired form of the two sort passes; a structure's claims ended when
the title frees its memory; a build or copy recorded behind a later one (`VICTORY_RT_BUILD_BEHIND`).

## Left out, and why

| Theirs | Why not |
|---|---|
| A copy of a structure behind a source still being refitted (`20b5ed2`) | a gap of this tree, not closed: a compaction copy is refused while a record of its source is pending. Our logs count such refusals (size or record unavailable, up to 0.18 a frame over five seconds) and instances that name no host structure; that the one comes from the other is not shown. The port changes the lifetimes of structures, where a fault loses the card, and only a drive in the game can try it |
| A computed read of a constant buffer bounded (`a777eb6`, `abfdbaa`, `5d73a96`) | see above: the part that was built did not give the console's zero, the rest is five copy paths, and no fault of our picture is known from it |
| The rest of `eed2bc6`: allocators no longer given up after 512 resets, and reset by every landing thread as soon as the card is done | we give none up by count (idle ones are released after 30 s, on by default); ours are reset when the next recording takes one, so one that waits keeps its share of the pool. How much that grows the pool is not measured. Their default of 800 or 3,000 lists by free RAM is not taken either: the number is the switch's |
| Uploads in the drawing queue's own call (`0507a24`) | it moves the copy over the bus onto the drawing queue; here the copy queue on and off was [0.00 ms](findings-1127.md) in an in-run A/B, and the replay without it is 1.4 ms longer |
| Two console tile groups in one host group, empty groups not started (`3e5c6c8`, `9c21051`) | needs the host to halve those dispatches. Whether our card's cap of thread groups per unit holds back one-wave groups is not measured |
| Narrower ray tracing waits (`51c306c`) | [every wait costs about the same](findings-cs-tail-2026-12-22.md); a barrier between builds is added only on overlap |
| Texture copies back on a queue of their own (`4e9b8d1`) | at most 0.19 ms in our replay, under the noise, and it moves when the title is told |
| Checked indirect records used again (`e28c780`) | their estimate is 0.02 to 0.035 ms |
| Mesh outputs trimmed (`faf90b8`) | [the driver already drops what is not read](findings-mesh-outputs-2026-12-22.md) |
| First `SetPipelineState` of each pipeline one at a time (`f2789b1`) | a guard for a driver fault this tree's journal does not have |
| Shared heaps for small resources, object slabs, heaps made ahead | memory and stall items, not card time; one of 20 long frames of 24/12 would fit (a ray tracing buffer made in 30 ms) |
| Upscaler features and ray passes made ahead; latency and frame generation changes; top-level refit | loading and mode changes; the player runs without frame generation; they keep the refit for Wine alone |

Compares (0.80 ms) and argument clamps (0.68 ms): nothing cheaper was seen in the commits read. Not compared line by
line: their bindless view remaking, the compare of locked buffer objects where they lie, the DLSS input cleaning and
most of their memory trimming.
