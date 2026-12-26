# What one frame hands to the next (claude/frame-to-frame, 24 December 2026)

No game run, no replay, no build. The two recordings (turning with rays, `turn-card3-1120`; street, `r1219b`; two title
frames each) read by script: every command's reads and writes, and every constant buffer copy simulated from the
capture's start contents, the processor's sends and the lists' own copies (shader writes are not simulated; none touches
a constant before its read). Scripts and tables outside Git (`<data folder>\pc-game\frame-to-frame`).

**What the recordings can show.** A frame is recorded with `VICTORY_NATIVE_R2=0`; the player runs with `2`. What is below
is the order in the recording. The 14 reads are of copies kept outside the card's heap, so the player's run very likely
takes the same path (**inferred**). The fills out of the card's heap and the reads the processor makes of a copy left to
the card do not exist in a recording: `claude/early-copies` found a fault of the second kind by reading the code
(`VICTORY_PLACED_OWED`, mended there, not merged). Its constants are a frame old too, and nothing here could see it.

## The constants each pass gets

10,928 constant bindings read through a copy of ours in the turning frames (10,942 in the street ones), from 26 ranges.
**28 bindings (14 a title frame) read a range their own list wrote before them; every other one gets what the order of
the lists gives.** The 28 are the fault of [findings-probe-life](findings-probe-life-2026-12-24.md) (`claude/probe-life`,
not merged). What it did to the four buffers that page did not read:

| passes | what they get without the mend | what the list order gives |
|---|---|---|
| surface reconstruction, disocclusion | **a 640x360 viewport** (the half-size block the resolve of the frame before left there) | 1280x720 |
| probe activation (3) | the frame before's block: frame number one less, older matrices | this frame's |
| shadow tiles (2) | the frame before's matrices, frame number one less | this frame's |
| decal arguments (1) | the frame before's matrices | this frame's |
| material tiles, light loop preparation, mask clear (5) | three values of the frame before | this frame's |

The street recording gives the same 14 a frame and the same viewport (its first frame's source is not in the simulation).

### The disocclusion ran on a quarter of the screen (proven in the recorded values; the effect read from the shaders)

Both passes are dispatched over 1280x720. Read in hand-written equivalents of the two programs (another front's
rewrite, outside Git), with the viewport at 640x360:

- the surface reconstruction writes the previous frame's reprojected depth only where `x < 640` and `y < 360`; the rest of
  the target keeps the clear value;
- the disocclusion takes the depth of every pixel outside that quarter as invalid. It then reprojects those pixels with
  the motion of the screen's first pixel, not their own, and its depth test rejects nothing there (with positive linear
  depths, **inferred**). Only the material mask is left, read at the wrong place when the camera turns.

The reader of its mask is the half-size temporal resolve of the scene colour. That resolve's output is what the half-size
blur passes and the depth of field's prefilter read (**inferred** from the programs' names). So over three quarters of the
screen old colour is kept or dropped on the wrong grounds: trails or smear in glow and blur behind what moves
(**inferred**; no picture was made). DLSS does not read this mask. Cost: none in ms.

The mend of `claude/probe-life` puts it right (both passes are among its 14). Nothing is built here for it.

## Cleared

| suspicion | settled by |
|---|---|
| a pass gets the frame number or matrices of another frame, beyond the 14, **through a root view** | the simulation above (tables filled by the processor: see Open) |
| the ray pass early in the second recorded frame reads the older camera block | it stands before that frame's post and interface passes: it is the end of the frame before (order of passes) |
| a copy between two host textures of one title memory is left out and a history freezes (`VICTORY_COPY_SKIP`) | read: stamps move in submission order at each list's prelude; a source at rest in a write state is always copied; a source the list wrote itself is copied in the list |
| the constant memo of a list answers with the bytes from before a copy of the list | read: a copy bumps the list's epoch, which the memo's stamp holds |
| a view fed by the list prelude is itself the source of another, and the second freezes (the prelude's copy does not move its destination's stamp) | data: no texture is both destination and source among the copy-only lists of either recording |
| a history texture is made anew between the frames | the pairs keep their ids over both frames |
| a temporal pass reads the wrong one of its two textures | the pairs followed (water, disocclusion count, resolve statistics, screen probe resolve) alternate as they should. Material passes read some probe textures two frames old, in both frames, from the title's own descriptors; whether they sample them was not read (**likely the title's**) |
| the upscaler gets no reactive mask | the title makes none (live: `reactive=false`) |

## The replay word `latefill` moves 4 of the 28 copies to the wrong place

`claude/probe-life` times and checks its mend with `VICTORY_REPLAY_X=latefill`, which moves each copy in front of a list
behind **the first** write of its source. That is not what the mend does live. By the recorded lists, in each recording:

| the read | the source's writes | `latefill` | live |
|---|---|---|---|
| a full-screen material mask pass (160x90 groups), 544 bytes, one a frame | one, **behind** the read | copies behind the write: the pass reads what the scratch held before, not this block | the copy in front, right |
| the half-size temporal resolve, 32 bytes, one a frame | two, both before the read | copies behind the first: **1280x720** for a 640x360 dispatch | the second, right |

So what a replay with `latefill` gives for the material passes and the half-size resolve is not the mended frame, in
picture or in time. The probe passes are moved rightly, so probe-life's counts of forced cells stand. Whether the group
counts it saw **rise** by 5 to 8% come from the first row was not checked. The mend of the word (the copy goes behind the
last write before the read's root view, or stays in front) is a patch outside Git that goes on top of probe-life's:
`<data folder>\lab\code-only\frame-to-frame-latefill.patch`, `git apply --check` passes, not compiled. The live mend
(`host/card_order.rs`) does not have this fault.

## Open

- **The upscaler's history thrown away by us** (not proven either way). NGX is told to reset when the dispatch or the
  present count did not step by one. The present count is read on the thread that records the dispatch, while the
  title's present of the frame before may or may not have been called yet; if that order varies, the count steps by 0 and
  then by 2, and the history goes. Nothing logged it. Built here (not compiled): one info line at the 1st, 2nd, 4th, 8th
  ... reset that the title did not ask for, with both counts.
- Constant buffers in descriptor tables that the processor fills at submission (1,966 reads by draws of the turning
  frames): their source address is not in the capture, so whether a list's copy wrote one of them was not checked.
- The card's own carried buffers (particles, last pose, visibility): their contents are not in the capture for the
  frames' middle, so a write of ours over them with older bytes was not looked for with data.

## To check with the card free

On a build of `claude/probe-life`: `victory replay <turning capture> --awake --images <out> --texture <the reconstructed
depth> --texture <the disocclusion mask> --until <the end of that list>`, plain against `VICTORY_REPLAY_X=latefill`
(ids in the notes outside Git). Expected: plain, the depth target is empty right of x = 640 and below y = 360. This stop is
before the two copies `latefill` moves wrongly; a comparison further on needs the patch above first.
