# The dear compute passes of the recorded frame (22 December 2026)

RTX 4070 SUPER, the street frame of 19/12 (`r1219b`, two title frames, ray tracing off), `lab\pass` tools, no game run.
Per program times are taken with the replay word `solo` (a barrier after every compute dispatch), so that each is timed
alone; the card runs neighbours side by side, so these do not add up to the frame. The letters stand for programs; which
is which is in `lab\pass\cs-top-programs.txt`, outside the tree.

## Which dispatches the time is

The stamps of a run of dispatches with nothing between them stand at the end of the longest one, so a list's time cannot
be split by name. In list 16 most of the tile lighting programs run **zero groups** in this frame. The 1.35 ms are three
of its thirty-five:

| program | group | groups | console / host instructions | alone, ms | bound by |
|---|---|---|---|---|---|
| T1 | 8x4, wave 32 | 25 | 3,614 / 10,542 | 1.11 | 25 warps, each a long chain: light loop, waterfalls (26 first-lane reads), 340 constant loads |
| T2 | 8x4, wave 32 | 355 | 3,258 / 9,410 | 0.94 | the same code, more tiles |
| T3 | 8x4, wave 32 | 567 | 2,371 / 6,894 | 0.22 (0.69 in one run of two) | the same |

They are the console's waves as they are (no wide or paired form). Nothing exact was found for them: the card has 56 SMs
for 25 warps, the loops and waterfalls are the title's own, and the constant reads were already looked at (no exact change
left, `findings-watts-2026-12-22.md`).

## The others

| program | group, groups | form on a 32-lane host | console / host | group barriers in the DXIL | alone, ms |
|---|---|---|---|---|---|
| A | 128, 1,399 | wave 64 as two host waves, without skips | 12,638 / 44,080 | 115 | 0.38 |
| B | 256, 2 | the same | 5,816 / 21,050 | 33 | under 0.06 |
| C | 256, 0 | the same | 4,112 / 14,538 | 35 | 0 |
| W | 64, 15 | two host waves, 7 branches wave-wide | 2,498 / 9,490 | 154 | 0.59 (the player runs a replacement, `SHADER_REPLACE=water`) |
| D | 8x4, 21,120 | wave 32 | 1,901 / 4,915 | 0 | 0.20 (676 k threads: real work) |
| E | 8x4, 7,680 | wave 32 | 2,591 / 6,092 | 0 | 0.13 |
| H1 | 1,024, 4 | two host waves, without skips | 631 / 5,106 | 418 | 0.21 |
| H2 | 1,024, 4 | two host waves, without skips | 665 / 5,464 | 428 | 0.17 |
| R | 64, 183 to 192 (4 calls) | paired (refusal recovery) | 6,705 / 35,397 | 0 | 0.25 |
| hair shadow mask | 64, 160x90 | paired with early exits | 5,608 / 45,772 | 2 | 0.14 |
| S | 64, 5 or 6 | two host waves, 4 branches wave-wide | 1,155 / 2,823 | 16 | small |

## The hair shadow mask: the player runs the fast form

Live 3.6 ms (run `lite-a-1219-1652`, 19/12 16:52) was before the paired form got its early exits (commit of 19/12 17:34).
The player's settings (`PAIRED_REFUSAL=1`, `PAIRED_LANES=0`, not in `emit.wide_kernels` nor `pipeline.wide_heavy`) give the
paired form, and the player's own shader cache holds, in entries written 19/12 18:21, 19:43 and 20/12, a DXIL whose digest
is that of today's `--retranslate` under those settings. So the live cost is the replay's 0.14 ms plus what neighbours add.

## One thread's LDS accesses with no meeting (tried, not kept: 0.04 ms)

H1 and H2 begin with thread 0 clearing a histogram of 464 words, and every LDS access of the console program is a group
barrier in the split forms. Tried: ask `lds::single_thread_lds` (accesses one thread makes, with no other thread's between
the same two `s_barrier`s; so far only the local-waves form asks) in every split form, counting the EXEC that guards an
access. In the DXIL 418 barriers were 15 and 428 were 28; of the frame's 1,359 programs only these two changed; side by
side with the other dispatches, two runs an arm, 0.210 to 0.178 and 0.171 to 0.161 ms. Taken out again:

- It left meetings out under `VICTORY_LDS_MEET_ALL=1`, which the player runs to keep them all (added for a glow in dark
  ray-traced areas). Behind that switch it does nothing for the player, and the 0.04 ms were measured with the switch set.
- 0.04 ms is far under what an in-run A/B can show (about 0.3 ms). The barriers are not what the two programs cost.

Anyone taking it up again also needs every `s_barrier` to wait (`VICTORY_GROUP_SYNC=2`, the default; with 1 or 0 a stretch
between two of them is not ordered against the next one). The thread compare now refuses SDWA and DPP forms: a byte select
of the thread number names four threads of a group of 1,024.

## The paired form for the two 1,024-thread programs (0.29 ms alone)

Since taken by a rule, without a list: [findings-pair-two](findings-pair-two-2026-12-22.md). As found before it:

Alone on the card (`solo`), ms, the split form (two runs) against `--retranslate` with `VICTORY_PAIRED_LANES=1` (one):

| program | split | paired |
|---|---|---|
| H1 | 0.210 | **0.056** |
| H2 | 0.171 | **0.032** |
| A | 0.379 | 0.495 |
| F | 0.150 | 0.205 |
| G, B, I | 0.053, 0.051, 0.030 | 0.060, 0.065, 0.045 |
| S | 0.012 | 1.31 |

H1 and H2 keep the console's skips in the paired form and lose them in the split one. No rule in the translator picks
them: the paired form is for every program (`PAIRED_LANES`, which lost foliage and hair live) or for refused ones. It
needs a list of the two in the title facts (as `emit.wide_kernels`; `title.toml` is an approved input by digest) and a
look at the game, since the replay cannot judge their buffers. 0.29 ms alone is at the edge of what a game run shows.

## Comparing outputs on this frame

About 80 of the 526 textures the frame writes depend on the card's timing: each has two values, and runs of one side
often agree by luck. `frame.py --outputs` called 28 of them changed by the barrier rule tried above; in a second sitting
all 28 differed between two runs of the old side itself. The same executable with `solo` (same programs, other timing)
"changes" 47. Among the 446 textures equal in two old runs and two `solo` runs, neither the barrier rule nor the two
paired programs change one. The picture's digest is the same in every run of every side. The buffers H1 and H2 write were
not compared.
