# Waterfall loops in the translation (22 December 2026)

A console loop that serves one descriptor a pass (`v_readfirstlane_b32`, `v_cmp_eq`, EXEC narrowed, back with the lanes
still waiting) is one instruction on the host when each lane takes its own descriptor with a non-uniform index. This is
what the translator does with them over the 1,359 programs of the recorded street frame (`r1219b`), what was found, and
why nothing was built into the translator. No game run.

## The rule

A loop of one block may be one pass over all its lanes, for every input, when all of this holds by data flow:

1. The block ends in `s_cbranch_execnz` to itself, and the first-lane reads are made in it.
2. Every first-lane read is compared with the lane's own source (`v_cmp_eq` / `v_cmpx_eq`, 32 or 64 bits).
3. The access runs exactly the lanes that match, under the mask of the lanes still waiting.
4. The back edge keeps exactly the waiting lanes that did not match.
5. No pass leaves anything for the next besides that mask (no scalar read of the pass before, no VGPR sum made before EXEC
   is narrowed), and nothing looks at which lanes a pass holds (`v_readlane`, `v_writelane`, `v_mbcnt`, `v_permlane`, DPP,
   `ds_*`, a count of EXEC, a first-lane read that no compare narrows by).

Then each lane takes its own table or heap entry and the compares are true. Null and out-of-range indices go through the
same clamp to the null slot, and derivatives and LOD are the lane's own quad's either way.

What a failed proof does depends on where the descriptor comes from. A table offset read by first lane keeps the loop
(the read stays the first lane's, which is what the hardware does). A descriptor read straight from the first lane has
nothing to fall back to: the whole program fails to translate (`ShaderError::Unsupported`).

`resource/waterfall.rs` proves 1 to 4 today, for both. It does not test 5 (a comment there says so). The saved patch tests
5 on the offset form only, where a refusal is safe. With the test added, no program of the frame is refused and no output
changes; the test does not look at atomics made before EXEC is narrowed (no loop of this frame whose handle the first lane
picks holds one).

## What the translator does today

| | loops | programs |
|---|---|---|
| console loops of this shape (some are other loops with a compare in them) | about 13,000 | 326 |
| host loops that compare the first lane's value with the lane's own (32 or 64 bits) | 9,784 | 264 |
| of them: the heap handle is picked by the first lane's index (a real loop of several passes) | 9,668 | 249 |
| of them: the handle does not depend on it | 116 | 20 |

A loop counts once, at the loop that holds the compare itself: 144 of the 9,668 hold the compare around an inner loop with
a ballot. Another 138 loops pick a handle by the first lane's index with no direct compare anywhere in them or around them.

Of the 116 with a handle that does not depend on the first lane, 83 (nine mesh programs) compare a sampler the code keeps
per lane, the same in every lane by the translator's lane-copies proof: one pass. The other 33 are not descriptor
waterfalls and may take several passes: 27 pick a register by the first lane's index, 3 only compare and count, 3 hold wave
operations and atomics. Loops over the union of a tile's light bits read a first-lane mask and run one pass a light; they
compare nothing with the lane's own value and are in none of these counts.

**The three tile-lighting programs of list 16 have none.** Their first-lane reads (26, 22 and 8) are not in a loop of this
shape: they take values the whole wave shares back from VGPRs, and the light index of loops over the wave's union of tile
light bits. None of their host loops compares a first-lane value with the lane's own. `findings-compute-2026-12-22.md`
(branch `claude/cs-top`) calls these reads waterfalls; they are not.

## Why the loops with a first-lane handle are not proven

Most of them because the proof's search gives up. It asks whether some lane can be both in the retry mask and among those
served, under the block's reach. In a deeply nested light loop the reach is a long condition; the search splits on it
first, runs out of its 65,536 splits and answers "some lane may". The two conditions contradict each other without the reach
at all. Asking without it first is exact (what no lane satisfies without a condition, none satisfies with it):

```rust
let meet = |conditions: &[(Bool, bool)]| {
    let own: Vec<_> = conditions.iter().copied().filter(|&c| c != reach).collect();
    self.meet(lanes, &own) && self.meet(lanes, conditions)
};
```

With it: **9,001 of the 9,524 single loops with a compare and a first-lane handle are gone** (and 50 of the 282 single
loops without a direct compare), 197 programs' DXIL changes (57.3 to 56.1 MB), all 1,359 translate. Left with a first-lane
handle: 575 loops that only ask a texture its size, 523 with the compare in the body and 52 without (the console code reads
descriptor words as numbers, so there is no access instruction and the proof is never asked), and 180 that sample inside
wave-wide forms with a ballot, 144 of them inside the loop that holds their compare (why those are not proven was not
looked into).

## What it gains on the card: nothing

Replay, both sets from one load (`pass.py ab`, the 505 programs with such loops translated by today's translator and with
the change), picture digest the same. Card time by stamps, ms a title frame, three loops a side:

| | today | with the change |
|---|---|---|
| the 197 changed programs | 0.261, 0.254, 0.259 | 0.256, 0.254, 0.255 |
| all stamped segments that hold one of them | 0.590, 0.565, 0.566 | 0.571, 0.570, 0.565 |

(The whole-frame time of that run was disturbed, spread 19.7 ms; the stamps by program are steady.) 9,000 loops gone, 0.00 ms:
the changed programs take 0.26 ms in all and the waves of this frame evidently ask for few distinct indices. Not committed
into the translator: under the 0.3 ms line by measurement, and a translator change costs everyone a new cache.

The patch (the change above, and rule 5 as a refusal on the offset form only) is
`D:\VIctory-data\patches\waterfall-proof-2026-12-22.patch`. It applies to this branch and passes clippy with `-D warnings`
and the crate's tests; the validator and `textures.py` were **not** run on it. Rule 5 refuses nothing of this frame on
either form, so the replay and the counts here hold for it. Worth another look only with a frame whose decal, particle or
light-list programs are dear, or waves that hold many distinct indices.

## The loops that make one pass already, and the size queries

- 83 sampler loops in nine mesh programs (16, 16, 10, 10, 8, 8, 5, 5, 5; 2.17 ms of card in all) run one pass. Their
  bookkeeping (first-lane reads, compares, the mask and the pass count) is 2.1 to 3.6 % of those programs' DXIL
  instructions: at most 0.08 ms of card, 0.05 ms of frame at 0.6 a ms of card. Not built.
- The 575 size queries: the programs with a first-lane-handle loop left take 0.36 ms of card in all, so even free they give
  at most 0.22 ms of frame. Not built.
