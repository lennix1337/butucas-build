# Why the card is full in percent and half empty in watts (22 December 2026)

RTX 4070 SUPER, Ryzen 9800X3D, Series X, 1440p, DLSS Performance, no frame generation. Everything here is the replay of the
street frame of 19/12 (`r1219b`, two title frames, ray tracing off) unless it says "live". No game run was made.

## The number that was wrong first

The recorded frame holds the DXIL of two programs the player no longer runs: the hair shadow mask without its early exits and a
decal program in the paired form. With the current translations of those two (`--shaders`, both sides of every A/B) the frame is
21.4 ms and not 25.7, picture the same bytes. All other translations of the player's switches together: +0.04 ms, flat. Give
that folder to every arm, or record the frame again. With `--buffers vram --only-buffers "name=bytes a submission sends up"`
the per-submission uploads are where the live up queue puts them; without it the frame is 1.4 ms longer, which is the replay's.

## What the card does

Live, 19/12 evening: 94 % busy, 114 W of 220, 2,700 MHz. That clock is the card's own ceiling (the driver's reason is
"reliability", the voltage limit): nothing holds it back, and there is nothing to win from a power setting.

A GPU trace of the replay (Nsight, Top-Level Triage, 70 ms; taken before the two programs were replaced):

| | |
|---|---|
| graphics engine active | 98.7 % |
| shader units, instructions of what they could do | 9.3 % |
| warp slots in use (compute, pixel, geometry) | 9.2, 2.3, 0.7 % |
| front end standing in a wait for idle | 31 % |
| card memory, L2, pixel output | 12.8, 9.1, 0.6 % |

So "busy" says that a command is in the engine, not that the card works. The frame is a chain of 8,300 commands, most of them a
few microseconds long: 667 of its 1,227 groups between two waits hold one single command.

## What the waits are worth

ms a title frame; the first column's base is 25.7.

| left out | ms | picture |
|---|---|---|
| texture moves between written and read | -0.1 | same |
| every global unordered-access barrier | -1.1 | differs |
| our buffer moves in copy states | -0.5 | same |
| our moves of clamped arguments into the indirect state | -3.1 | differs |
| our argument clamps with those moves | -0.5 to -0.7 | same |
| our compares | -0.3 | same |

**The -3.1 is not a gain.** Without that wait the draws read arguments that are not written yet, and much of the indirect work does
not run. The arm that hands every execution its right arguments wins 0.5. The bound of -1.6 in the notes of 4/12 (`bufind`) has
the same fault. All waits together are worth about 2.8 ms at most, nearly all of them the title's.

Reordering independent commands so that they share a wait: 0.5 to 1.1 ms by a model with sound descriptor reach, 0.3 to 0.4 if
programs that pick views by a computed index block everything. Not built.

## What was cut

**Alias copies (`VICTORY_ALIAS_CAST`, on): -0.96 ms** (23.44 to 22.48, spread 0.23, picture the same bytes). The title writes light
as R32_UINT and reads it through R9G9B9E5 views of the same memory. On the host these are two textures, and what was written went
over through a buffer: two copies and five barrier calls each, 108 levels a frame here, 78 to 220 copies a frame live. The texture read is now
R32_UINT too, made castable to the view's format, so one copy brings it over. The copy itself stays, since a draw may write
the source while it reads the view. `VICTORY_REPLAY_X=aliascast` plays an older capture that way; `noalias` leaves the copies out
(-0.99, so nothing is left to win there).

## Flat or closed

- The queue that keeps the card awake: 0 (and off for the player already).
- Buffers in PC memory that shaders read, the 24 MB table of element strides among them: 0 once the uploads are out of the way.
- Two lists of one frame that are the same as in the frame before: 0.25 % of the commands. Lists cannot be reused whole.
- Constant reads, scalar loads, the legacy multiply, uniform first-lane reads: measured before, no exact change left.

## New words of the replay

`VICTORY_REPLAY_X=marks` names every run of waits (`S`) and of work (`W`) in a GPU trace: list, first command, how many, the first
pipeline. Nsight needs an elevated shell (`ngfx --activity "GPU Trace Profiler" --architecture Ada --metric-set-id 2 --exe <victory>
--args "replay <capture> --loops 3000" --no-timeout --start-after-ms 20000 --max-duration-ms 70 --auto-export
--set-gpu-clocks unaltered`). A copy of the executable under a new name compiles every pipeline first: warm it with one replay.
