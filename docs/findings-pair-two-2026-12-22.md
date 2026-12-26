# The paired form where counted loops stand at group barriers (22 December 2026)

RTX 4070 SUPER, the street frame of 19/12 (`r1219b`, two title frames, ray tracing off), `lab\pass` tools, no game run.
Follows [findings-compute](findings-compute-2026-12-22.md), "The paired form for the two 1,024-thread programs".

## Why it is so much better for two programs and worse for the others

The two (H1 and H2 there) are a sort's two passes: each wave counts its threads in 25 buckets, thread 0 makes running
totals over 16 waves, every thread stores its item. A console wave of 64 is two host waves, which meet at a group
barrier for every wave-wide operation. Thread 0's totals are behind a branch only its wave takes (`s_cbranch_execz`),
and a meeting cannot stand behind a branch some threads skip, so the form in use is the one without the console's
skips: every one of the 32 host waves walks the 400 rounds of the totals with EXEC clear, meeting at each.

The barriers in the text do not show it (418 and 428, most of them a meeting for each LDS access of thread 0). What a
thread passes, each barrier times the constant rounds of the loops around it, is 3,004 and 2,966. The paired form keeps
the skips and needs no barrier for a wave-wide operation: 5 and 4. So a group barrier of 1,024 threads is 40 to 50 ns
here (0.155 and 0.124 ms saved).

The paired form has costs of its own: a lane holds two console lanes' values, there are half as many warps, and a branch
some lanes take runs one half after the other or both under selects. Where the split form pays little for its barriers
these show: every other program tried was flat or slower (below), and the decal classification program, whose title fact
names its wide form, goes from 0.004 to 1.30 ms (one warp a group for a long dependent loop in place of two).

## The rule (`VICTORY_PAIRED_LOOPS`, on)

Taken: the paired form of a console wave64 compute program on a 32-lane host where the form in use makes a thread pass
**1,000 or more** group barriers (`bitcode/repeat.rs`: loops by their constant counts; a loop without one, or with a
second way out, is one round), the paired form **of the program as it is** (no early-out or skip taken out) translates
and spares at least 1,000 of them, and the title's facts name no form for the program (`emit.wide_kernels`,
`emit.exec_load_skips`).

Why a threshold and not "any barrier in a loop". That first criterion was tried on the card: it picks twelve programs of
this frame, and only the two gain.

| Programs | barriers a thread, in use | paired form | card, ms a title frame, split to paired |
|---|---|---|---|
| the sort's two passes, H1 and H2 | 3,004, 2,966 | 5, 4 | **0.217 to 0.062, 0.171 to 0.047** |
| eight programs whose loops are lane loops (one round each) | 146 and under | 0 | +0.083 in all, each slower |
| two more | 342 and under | 0 | flat (0.002, 0.004) |

The sort's times are of this tree's translations of both forms (`pass.py ab`, one load, five sets; each pass is one
dispatch; the PC was full and the whole frame, 22.53 against 22.01 ms, has half of its loops within 0.96, so the passes
are the measure): **0.28 ms of card a title frame**. The other two rows are of an earlier sitting with an older
translator build. The dearest loss seen is 0.029 ms; 1,000 barriers at 40 to 50 ns are 0.04 to 0.05 ms, above it.
Picture `eda64058` in every arm.

## Every other program of the title

The title's files hold 25,985 shader containers, 1,166 of them with a console wave64 compute program. All 1,166 were
translated with the switch off and on (player settings, none refused): **four change**, the sort's two passes and a
second variant of each that makes the sort key another way (same root parameters, same barrier counts, not dispatched
in the recorded frame). No other program makes a thread pass 1,000 barriers. The variants were put in the recorded
passes' place (their interface is the same), so that they read the sort's inputs: 0.214 to 0.062 and 0.176 to 0.045 ms.
The 271 programs of the recorded frame that no file holds are pixel and vertex programs. Which letter is which:
`lab\pass\pair-two\programs.txt`, outside the tree.

On the frame, five of the eight lane-loop programs are today made with branches on a mask's SCC split per lane
(`VICTORY_SCC_WAVE`'s fallback, inexact by its own comment) where the paired form translates them without it. Not
looked at here: they are slower paired, and which of the two is right for them is a question of its own.

## Exactness

**By argument, for these four programs and any input.** (A second variant differs from its first only in how the sort
key is made of the item: scalar and per-lane arithmetic and one more branch on a scalar compare.)

- Wave operations: ballot, first-lane read, `v_mbcnt` and `s_ff1` over EXEC. The pass makes each over both halves (a
  ballot word a half, the first lane the lower of the two halves' minima, a lane outside a half's mask adding the
  identity). No `v_readlane`, `v_writelane`, permute or swizzle.
- EXEC: every loop closes with `s_cbranch_scc0`, the console wave's own scalar, so no lane leaves a loop before the
  others. The lane branches are the console's, each half's mask apart.
- Between halves: the console's order instruction by instruction is kept (bank 0, then bank 1); a region that both
  reads and writes memory is made jointly, not one half after the other.
- LDS: every dependence between threads is across one of the program's own `s_barrier`s (thread 0 clears; one lane a
  wave stores its count at its own dword; thread 0 totals; all read), and those stay group barriers. Thread numbers
  come from a counter at entry in the first dword, read before the barrier after which the program first touches it.
- Threads: a console wave is 64 consecutive thread ids in both forms, from the same kind of counter. What is written
  depends on the thread's id and the inputs, not on which host wave ran it.

**By the existing tests** (`paired_tests`, `wave64_tests`, `lds_sub_tests`, ...) and one for the count (`repeat.rs`).

**By the replay** (this tree's translations with the switch off and on). Every texture the frame writes: 526, none
different under the control below (80 vary by themselves). The two passes write buffers only (`--flow`): #1799, #1801,
#1803 and the list at #1805 are byte for byte the same straight after each of the two dispatches (`--until 277:476` and
`277:488`), in two runs of the new form, one of the old and one of the old with `--wait-all`. After the second sort the
list holds 21,197 bytes that are not zero. The second variants in their place write the same bytes in both forms too,
and not the bytes of the first variants (their keys differ), so the substitution did take effect.

## The foliage and hair that vanished with the paired form (30/11)

What happened (findings.md, "Paired isolation and loop regression" and the note of 30/11): with `PAIRED_LANES=1` the
paired form was taken for some 122 programs, by barriers in the text, **these two among them**. Three faults of the pass
were then shown with synthetic programs on the card and fixed, each with a test: a lane's block guard hid the source of
another lane's `v_readlane`; a computed `v_readlane` index was not cut to six bits; lanes that had left a loop went on
changing their registers. After the fixes the loss was still 77 frames in 1,000 with the title's fences told at the send
and 10 without (3.2 with the form off). A day later the launcher's own vanishings were traced to the translation of
lists before their submission (`THIN_VERIFY`, on since), and the early fences are off (`EARLY_SIGNAL=0`). The paired
form for all was not tried again, and no capture names the program that lost the meshes.

So it is **not shown** what that loss was. What is shown is that the three known faults cannot occur in these four (none
has a lane read or write, or a lane loop), and that what they write is the same bytes in the replay. A fourth
fault of the pass that these hit and the replay's one input does not reach is what is left; the argument above is
against it. The pass already runs live for the hair shadow mask and one other program (`PAIRED_REFUSAL=1`, launcher).
The switch back is `VICTORY_PAIRED_LOOPS=0`; look at hair and plants in the first run.

## `frame.py --outputs`: textures that depend on the card's timing

About 80 of the 526 written textures have two values or so, and runs of one side agree by luck, so three runs of the old
side against two of the new blamed innocent changes. Now the old side also runs once with `--wait-all` and once with
`--wait-lists` (they only add waits), and a texture differs only if the new side's value is none the old side took and,
where the old side varies, is further from all of them than twice their own spread. The command line is the same.
On the comparisons above: 526 textures, 79 to 80 vary, none to 5 of those only at the control's timings, none reported.
A value the old side takes rarely can still be reported: run the command again before blaming a change.
