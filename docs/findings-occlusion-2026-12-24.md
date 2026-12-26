# Occlusion queries: what a true answer would save (claude/occlusion, 24 December 2026)

The layer runs no query on the card: `list.rs::resolve_queries` answers 1,048,576 samples for every occlusion query. **That is not a
speed lever. The title asks these queries only for small visibility probes of effects and gameplay checks, never for the scene it
draws.** Nothing of the world, of vehicles, people, lights, shadows, water, reflections or interiors waits on a query. No patch and no
query heap were written. Read from the title's code (decompiler export), from our code and logs, and from frames recorded before
today's task; no game run, no build, no replay. A second reader checked it the same day.

## Who asks (read in the title's code; addresses in the private notes)

- Query objects are made by one function, which is the only user of the query heap interface. It makes four per-frame pools of
  occlusion queries (a ring of four frames), four of timestamps and one of pipeline statistics.
- Occlusion queries are begun by two users only. A pool of probe items (capacity 512 unless a setting says otherwise): each frame
  the items inside the view draw one small proxy (four shapes) inside a query. And a probe object with 12 positions, one draw each.
- The results are resolved into a read-back buffer and read by the processor only. No card program reads them.
- No use of predication: our list has no such method, and no log under `D:\VIctory-data\profile` has the warning for a missing one.

## What a zero would leave out

| Reader | What it does with "no pixel seen" |
|---|---|
| Glow and flare intensity (seen pixels over expected pixels) | the effect's own sprite fades |
| Script points and markers (more than 10 pixels, or a threshold) | the script is told "not visible" |
| "Is this entity seen" checks of gameplay code (entity, marker and HUD code) | game logic answers "hidden" |
| The 12-position probe (more than 16 pixels) | a callback per position is not called |

The proxies themselves are drawn today too: the layer drops `BeginQuery` and `EndQuery`, not the draws. So a true answer removes no
draw of the scene and no proxy. It can remove only the sprites of effects that are hidden. The whole forward pass of transparent
geometry and particles is 0.31 ms of the street frame (`pc-table.tsv`), and those sprites are at most a part of it. **Gain: about
0 ms a frame and 0 ms of the long frames; under the 0.3 ms bar** (inferred: how many probes a frame stand hidden is not measured).
On the processor, a "hidden" answer would change what gameplay code does with the few entities that have a probe. At 0.03 to 0.06 ms of
frame for each ms of thread time, that would have to save 5 ms of thread time to reach the bar. Not every caller of the entity check was
read (some 15 are left); the ones opened are gameplay, none records a pass.

**The proxies themselves are not a lever either.** Since we answer "seen" for all of them, their draws tell the title nothing here. A
recorded street frame (the pass listing of 22/12) has one run of 27 box draws a title frame with a pixel program that binds nothing,
over a read-only depth buffer; that these are the probes is inferred, not shown (the frame also binds a color target, and the run's
color write mask was not read). Even at a loose 25 us of thread time a draw (all title and list thread time over all commands of a
frame) 27 of them are 0.7 thread ms, at most 0.04 ms of frame. Not built.

## What is true about the picture

Every probe reads as fully seen, so an effect the console would fade behind a wall keeps its full strength here, if its draw has no
depth test of its own (not read). That is the open fault already listed in [findings-open-faults](findings-open-faults-2026-12-22.md). It
is a correctness item, not a speed one, and it needs real queries (begin and end recorded in the list, resolve on the card into the
title's buffer, "seen" for a list that never ran). Not written.

## Where the title does leave hidden things out, and it runs here as there

- Its card culls (meshlets, trees, imposters) write the indirect arguments; we run the same programs.
- The depth pyramid is built in two variants. One of its three call sites (the end of the depth prepass) takes the one "with processor
  occlusion": it adds an occlusion picture made on the processor to the scene's depth, before the tree and grass cull. **It is fed here.**
  In the recorded turning frame (rays on) both title frames give that program a filled record (size 128 by 72 and three non-zero depth
  numbers) and a 128 by 72 picture with an occluder in 5,532 and 5,317 of its 9,216 texels. Which title code draws the picture was not
  traced; nothing hangs on it, since the program gets it. Whether the console's picture holds more occluders cannot be read from here.

## Correction

[findings-draw-count](findings-draw-count-2026-12-24.md) said the title asks for occlusion queries in two places. Those two calls are
allocations from the title's own object pools, which sit at the same table offset as `BeginQuery`. The real queries are the two users
above.

## Not measured, and what would show it

- **How many probes a frame, and how many are hidden.** A counter beside `resolve_queries` (sum of `count` for kind 0) in one run gives
  the first number. The second needs real queries.
