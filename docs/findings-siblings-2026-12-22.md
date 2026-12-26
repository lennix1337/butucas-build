# Ports from the sibling review (22/12, branch `claude/siblings-1222`)

The review is [siblings-review-2026-12-22.md](siblings-review-2026-12-22.md). No game run and nothing on the card:
what is below is proven by tests on this Windows and by reading the code.

## Built, on by default

| What | Proven | Not proven |
|---|---|---|
| A save's commit and delete ask the rename again while Windows refuses it (errors 5, 32, 33), 9 asks over 2.3 s (`xgamesave.rs::rename_held`) | a folder with a file held by another handle is refused with error 5, and the rename goes through once the holder lets go | that a scanner ever held a save of ours: no failed save is in the logs kept |
| Raw mouse input taken back when nobody reads it, looked at once a second (`gameinput/mouse.rs::keep_raw`): no one registered or the named window closed, at once; handed to the title's own window or to the keyboard focus, while that window is in front, 3 times at most until it has stayed ours for 2 looks | the five states on real registrations, a second window of the test's standing for the title's | which overlay does this to a player of ours, and anything in the title. Another program's live window is left alone |
| The title's heap samplers with an anisotropy above 1 keep point mips, where the card has that filter, as the translated shaders' own do (`sampler.rs`) | the console's mip field against the host filter, by test | that the title has such a sampler at all (below), and so any difference in the picture |
| A title sampler with an anisotropy of 1 is point or bilinear as its filter says, not anisotropic (`sampler.rs`) | the title's converter and one of its callers in the decompiler; the heap of a recorded frame (below) | the picture: nothing was run on the card |

## The title's point samplers were drawn bilinear

Read with fast-decomp: the title makes its heap samplers from a table of 128 descriptions with a `D3D12_FILTER` in
each, and one function turns a description into `CreateSamplerX`. For the XY filters it writes 1 where the filter is
linear, 3 where it is anisotropic and **2, anisotropic point, where it is point**, with the description's anisotropy,
which is 1 where the callers read here set point. We took 2 and 3 for anisotropic and gave the host
`D3D12_FILTER_ANISOTROPIC`, which is linear at any maximum. Seen in the sampler heap of a recorded frame
(`r1219b`): one caller asks for point then linear over three address triples, and slots 2 to 7 hold
`ANISOTROPIC`, `MIN_MAG_MIP_LINEAR` in that order with those triples. The only point filters below slot 128 were
clamped ones of levels 0 to 0, as our null sampler is. The samplers inside the shaders are decoded from the
hardware's words, where the console's compiler wrote 0 for point, so they were right.

Now a sampler is anisotropic only above an anisotropy of 1. That rests on the hardware taking one sample at 1 under
either anisotropic XY filter, and on the title's own description asking for point. Not seen in a replay or a run: the
next run should look once at what reads noise, depth or tables through these (the recorder's heap keeps the host
form, so a capture made before this change keeps the old filters).

Also not settled: whether any title sampler has an anisotropy above 1 with point mips. The hard-coded callers ask for
linear mips with it; the rest of the table is read from the title's effect data, which the code does not show, and a
capture made before the port holds the host form, always linear. The log says it once when such a sampler is made.

## The 16-byte element pool nobody watches (decompiler)

Another fork has two reports of the title ending after 61 and 69 minutes at one `int3`, on an empty free list. Our
title has the same code: a cache from a key to a 16-byte element, taken on a miss and given back when the element's
asset has no reference left and its fence is done. The pool's size comes from a configuration lookup at boot, like
the job contexts and 304-byte objects of [findings-title-pools-2026-12-22.md](findings-title-pools-2026-12-22.md),
but it is not among the pools `title_pools` watches. The addresses are in the decompiler's index.

Not known: its size in a run, and whether the elements are many at once (demand: more room is the fix) or never
given back (the reference count is then the thing to follow; more room only delays it). What answers it is one more
mark in the "title pools" line: its header keeps the count in use (+0x10) beside its size (+0xC), so no free list
has to be walked. It needs a `pool_marks.*` fact, which is `title.toml`'s and was left alone here (another branch is
on the title facts, and the file's digest is pinned).
