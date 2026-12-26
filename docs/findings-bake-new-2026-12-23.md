# A bake with new textures no longer stands for the card (23 December 2026)

No game run. Code, and two tests on the card. Follows [up-tail](findings-up-tail-2026-12-23.md).

## Why it waited, and why writing at once is wrong

The card reads a descriptor when it runs a list, so a slot pointed at a new texture is read by the lists already in the
air, which run before the upload that went behind them. The control of the test does that: the list in the air reads
**0**, not the old texture and not the neutral view (measured, RTX 4070 SUPER, 2 of 2 rounds). Which lists name a slot
cannot be listed (shaders index the heap), so "they do not name it" is not something we can show.

## Built, on: the slot is written at a point of the queue

`VICTORY_BAKE_BEHIND` (`0`: the old wait). The descriptor is made aside at once, with all the heap notes about the slot.
The drawing queue is told, behind the upload, to signal a fence and wait on a second; a thread of ours waits for the
first, copies the descriptors into the slots and signals the second. Every list sent before has run by then; none sent
after has started. No list thread, nor the line, stands.

- **The same for every list as the wait was:** a list sent before reads what the slot held, one sent after reads the new
  texture after its upload. The flips still in the air are shown at the same point, so the settle before the bake goes too.
- **Still waits** (as before): views to be made again (levels on demand), a slot that shows a buffer or has a raw twin (the
  card reads more of it than one descriptor), a slot whose old view the title has released, a view that could not be
  made. With a compute queue the switch does nothing.
- **Another wait is left, and was not counted before:** with all 8 upload lists in the air, `free_bake_list` waits for
  everything in the line. A bake that drained the card used to free them; now it does not. How often: not known.
- A slot written again before the point, from another record **or the same one** (a new texture at the same address and
  shape, a mip handle remade), is left as that write made it: any publication of the slot cancels what was made aside for
  it (`Made::set_aside`). A second making does not cancel the first: the lists between the two points read the first.

**Measured on the card** (`upcheck::a_slot_written_behind_the_lists_in_the_air`, a title heap, its host heap and title
textures, written through `Shown::show` as in a run; 8 rounds, 6 behind and 2 control): the list in the air read the old
texel every time (6 of 6), the list behind the point the new one (6 of 6), and the thread was away 77 to 96 us from
upload's flush to the second list sent (first round 1.1 to 1.4 ms: the thread was started; an earlier run of another
process: 65 to 99). The test does not drive a whole bake draw. `a_point_behind_the_card_is_quick`, idle queue, 200
points a run: from asking to the work running, over 12 runs in two sessions, median 7 to 9 us, p95 11 to 19, most 184 to
820 us, and 9.7 ms in one run. That is about what the card stands at a point (inferred): milliseconds are possible when
our thread is not scheduled or the driver stalls; which of the two it was is not known.

**Not measured:** what it gains in the game, or how many of the waits go. Up-tail counted 13 chunks and 412 ms of waits at
the upload's own submission and 3 and 108 ms at the settle, in 9 of 39 frames of 40 ms or more (records of 20/12): a list
thread's wait, so the frame gains at most that in those frames, and less where something else was behind it too. **No p95
figure is claimed.**

**A run reads** (flight counters), with the card-wait spans at bakes in frames of 40 ms or more, and checks the faces:

- `bake.sent_behind` (waits gone), `bake.waited` (waits left; `bake.waited_for_remakes` of them for views made again),
  `bake.settled` (left only for views to be made again), `bake.lists_full` (the 8 upload lists all in the air),
  `bake.sent_unwaited` (nothing moved).
- Why a slot was left to the wait: `bake.left_old_gone`, `bake.left_not_a_texture`, `bake.left_not_made`. If the first is
  common, decide from the resource the slot holds instead of its old record.
- `bake.behind_written` and `bake.behind_left` (slots written at the point, and left: written again since, or the heap
  gone, which also logs `E-GPU-DESCRIPTOR-HOST-BEHIND-HEAP-GONE`), `bake.behind_us` (asked to written, the card's backlog
  in it: not a stall).

## The other ways

- A second slot for the bake's draw: its slot numbers are in title constants and in records of 304 bytes, found by a
  guess (any word that names a texture slot). Rewriting by guess changes numbers that are not slots. Rejected.
- A second heap for the bake's list: the root tables point into the one heap. Rejected.
- Uploading when the compositor's object is made: still a descriptor moved under lists in the air; not needed now.
