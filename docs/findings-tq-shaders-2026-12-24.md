# Tequila's hand-written card programs (24/12, claude/tq-shaders)

Source: Tequila (recompdev, nerofrizzy), `520ac57d5`, `shaders/replace`: 174 programs, 85 of them revisions of ours
and 89 new to us. Their HLSL is title-derived: copies, compiled files and the pack stay outside Git
(`<data dir>\shaders-replace-tequila`). No program of Tequila's went into the player's pack (`shaders-replace`, 64 `rt`
programs and one water program). The pack itself did change the same day, in six programs: five lamp shadows
(claude/tq-translator, old files in `out.bak-1224-tq`) and the checkerboard shadow trace (here, old file in
`out.bak-1224-tq-shaders`). The next build of the program packs them. No build for the player and no game run here.

## What came in

- The compile script adapts all 174 and dxc compiles all 174. Before, 45 failed on constant buffers bound natively,
  9 on their table layout, 5 on user data words and 1 on a heap pick. The script now refuses a compiled container
  (other than `rt`) that still binds what only the fork binds (`space2`, or registers from 128 on in `space1`): two
  programs passed that way at first, with a comment between the register and the brace.
- New in the loader: a `geometry` group (vertex and mesh programs) and a `.tables` file. A program whose views the
  fork bound natively is refused unless the translation's user data holds each table at the dword the text reads and
  the translation's code reads each entry the text reads.
- The `.samplers` file lists the declarations of the variant that is compiled, also those written without `space0`,
  and the loader refuses a program that binds a sampler register with no line. Before, the two variants of a source
  were listed together (27 programs refused for that) and a `register(sN)` was listed nowhere and so not checked
  (36 files empty).
- `VICTORY_REPLAY_ARMS=<file>` (diagnostics builds): many sets of shaders from one load, each with its command times,
  a digest of all it writes, and the bytes of the resources named.
- Today's 85 sources adapt to the same text as before (the prelude's two row readers aside).

## The loader, run

The 110 programs other than `rt` through `replace::accept`, with the translation of the console container as the
player's switches make it (a temporary test, not kept; CPU only). Containers of `turn-card3-1120`:

- 85 taken.
- 5 refused: they declare 4 more user data dwords than our translation does.
- 20 have no container in the recorded captures: not tried.

This says a program fits the translation's interface, not that it writes the same. The 64 `rt` programs take another
path (`.userdata`, `.views`) and were not run.

## What the two recordings can and cannot measure

The recordings were made with `VICTORY_ROOT_CBV=1`. The translation then reads constant buffers of tables through root
views, and the recorded heap holds a **null constant view** where a replacement reads them (seen with `--flow` on the
sun cascade dispatch of `turn-card3-1120`). A replacement run there reads zero constants and stops early.

A first turn of the card read such programs as about 10 times cheaper (cascades 0.678 to 0.061 ms, fog march 0.260 to
0.014, lamp probes 0.239 to 0.018, solo stamps). **Those figures are void**, and so are the pixel figures of the same
turn. Of the 65 programs of tequila with any cost on the two frames, 52 are of this kind, 12 can be measured and one
has no interface file to tell. Measurable: programs recorded as replacements (`rt`) and programs whose translation
promotes no constant buffer.

To measure the rest, one of these is needed: a recording made with `VICTORY_ROOT_CBV=0` (a game run), or the script
binding the replacement's constants at the translation's root views (read from its `.iface`; the loader then keeps the
translation's plan).

## Measured

`turn-card3-1120`, one process, one turn of the card, solo stamps, ms a title frame, 3 loops counted:

| program | unchanged (two arms) | tequila's | difference |
|---|---|---|---|
| ray-tile sort (compute, 6 dispatches a title frame) | 0.106 / 0.106 | 0.049 | -0.056 |
| a ray-tracing program | 0.123 / 0.122 | 0.113 | -0.010 |
| a ray-tracing program | 0.071 / 0.070 | 0.067 | -0.003, under the noise |

**Whether they write the same is not settled.** Their outputs also differ between two runs of the unchanged frame (496
of 2,668 written resources did so), so digests do not judge them; the values have to be compared, and that turn of the
card did not run. No three or eight process starts.

## Two picture faults of the pack, both mended outside Git

- Lamp shadows that break into dark 8x8 blocks on 32-lane cards (`2339fcd`, VODKA's `2d978926`): mended the same day
  by claude/tq-translator on the texts the pack is built from (its findings page). Nothing is left to copy.
- The checkerboard shadow trace read group memory that other lanes write with no barrier. Its text now has Tequila's
  two group barriers (`9c0cd54`): the shipped container had no barrier call, the new one has two, and only that
  `.dxil` changed (its text: `<data dir>\shaders-replace-tq-barrier\v081-mended`). Proof harness, 256 seeds of one
  group: the shipped text, the mended one and both on the console-layout sources write what the translation writes
  (0 words differ, 0 change from run to run, 17,386 written). With the 128 groups of the search's shape the made
  tiles collide between groups and every arm differs from itself, so that shape proves nothing here. No card time was
  measured (the one-group run has no timing; 0.0127 ms shipped and mended in the 128-group scene).

A program of Tequila's that the harness finds equal to the translation is still not to be copied into the pack as it
is: the pack's texts are VODKA's, with a shadow-mask byte layout of their own (the open point of
claude/tq-translator).

## Kept

**No program of Tequila's.** None is proven both faster and equal, so the card time of a title frame is unchanged on
both recordings. What was taken is the two barriers above, into the pack's own text.

Left, in this order (`<data dir>\shaders-replace-tequila\tools`, outside Git):

1. `tools\sets.py`, one turn of the card under 5 minutes: the measurable arms with their values (`tools\far.py turn`
   reads them), then the proof harness over the 64 `rt` programs.
2. The constant binding named above, before the replay can judge any compute or pixel program. Among them are the sun
   cascades, the fog march, the lamp probes and the G-buffer pixel programs.
3. The 5 programs the loader refuses for their user data dwords.

## In already, or left out

- In already: ray hygiene of the traces (non-finite rays, negative `tmin`), from the compile script; the paired lanes
  of the sort passes, from the translator (`VICTORY_PAIRED_LOOPS`).
- Not ported: two console groups of a tile pass in one (`3e5c6c8`) and no groups without work (`9c21051`). Both are
  host changes that need their program in place, and its own gain is not measured. Without them the program runs one
  group per console group: the script zeroes the group base word.
- Not taken: native root bindings in the host (no measured gain; see above for when they would be needed), the RTX 50
  and driver 616 to 620 fallbacks, raw shadow signals for Ray Reconstruction and the four-angle shadow edge (they
  change the picture).
- The 5/12 picture fault of the `compute` group is not looked at again: `VICTORY_SHADER_REPLACE` stays `water`.
