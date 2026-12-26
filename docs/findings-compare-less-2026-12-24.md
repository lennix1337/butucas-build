# What the card compares that no processor can read (claude/compare-less, 24 December 2026)

No game run. Counts from the recorded turning frame (`turn-card3-1120`, replay, per title frame), the logs of the live runs
of 24/12 and the code. Built and on; **the gain in the game is not measured**.

## What is compared [replay listing and compare results]

Store marks are on, so a piece only marked programs declared is read only if it was stored to.

| | pieces a title frame | changed | unchanged | read by the compare |
|---|---:|---:|---:|---:|
| by mark | 9,585 | 512 | 9,073 | 29 MB (the changed) |
| whole | 2,172 | 524 (33 MB) | 1,648 (105 MB) | 138 MB |

Live the same: 8,600 to 8,860 by mark, 2,170 to 2,190 whole, 10,700 to 11,100 compared, 350 to 370 fetched (12 MB).

By where the copy lies in title memory: the buffers of one reservation (about 420 MB of addresses) hold 5,666 of the
compared pieces and **128 of the 188 MB the compare reads**. The frame sends no byte of the processor's side up to them and
copies none into them; the other buffers get 2.3 MB a frame and more. That this reservation is the title's card-only pool is
**inferred** from that and from its size; the recording does not say.

## Who of the processor reads it

- The title's pool of card-only resources is a reserved section: no page is committed (`VICTORY_CAPACITIES`,
  `xmem::alias_pool_pages`). A processor read or write of one, the title's or ours, faults and commits first, and each
  such commit is warned (`E-HLE-XMEM-ALIAS-POOL-TOUCHED`). **0 of 410 game logs have the warning.** That is the proof by
  the layer's own rule, at run time, whatever the address. It covers faults only.
- A page can also be committed without a fault: by a call of the title's (`XMemVirtualAlloc`, `VirtualAlloc`) or by our
  write through a section's window (DirectStorage pages). Neither is warned. The first and the window tell `lazy::unread`,
  and a call also lands what is left there, as a fault does. **Not covered:** the title's own `VirtualAlloc` without the
  pool audit (the layer does not take that import then); nothing of the title is known to commit a view of the pool so.
- Elsewhere the title reads by plain pointer: no static proof ([said reads](findings-said-reads-2026-12-22.md)); the only
  proof is a fault on a page made inaccessible.

## What was built (`VICTORY_COMPARE_UNCOMMITTED`, on, `=0` off; `lazy/unread.rs`)

Before, a piece of the pool was left on the card only once the compare had found it changed (after eight landings of its
copy), and it was compared at every declaration all the same. Now a declared piece whose memory was never committed is left
on the card at once and left out of the compare. It is exact:

- no processor code can see it until a commit; a fault or a call that commits it lands it first;
- a flight that left it out looks again when it lands: committed meanwhile, it is fetched;
- once committed, it is fetched at every declaration and never judged by the old hash.

It acts only on flights the relay lands, without the compute queue, the store marks' check or the torn check. A diagnostics
build says what was left out: "compares left out per frame, memory never committed".

**A cost kept on purpose: the learned declarations** (`VICTORY_DECLARE_LEARNED`, on in the player's defaults) count every
piece left out, and its neighbours, as written by shaders; before, only pieces a compare had found changed did. Nothing
else is exact: a left piece is never compared, so nothing would ever say that shaders write it, and a constant buffer over
it would be read in the host copy, which is older (`card_steps::views`), instead of filled on the card. No processor read
of title memory can be held back by it (there is none there); what it can add is a fill on the card, a wait or a part not
joined. **Not measured**: look at the join and view counters of the first run.

**A change of mapping** over the pool lands each left piece there, one at a time, on the title's thread, with no fetch.
Such a landing is not noted as a touch, so the next declaration leaves the piece again. (The first version noted it, and
under `VICTORY_LAND_ONLY_READ=1`, the player's default, the piece was then compared for the life of its copy.) A landing
finds its views by an index, not by looking at every view of every piece. **Not measured in the game.**

## Cost on the processor

The first version asked, for every left piece at every declaration, two questions of the registry of views (a global read
lock and a tree of thousands each). A review's microbench put that loop at 0.45 to 0.5 ms a title frame for 5,666 left
pieces, about what the cut can save on the card. Now each copy keeps the runs of its pieces left in the pool
(`Held::reserved`), a left piece is one binary search there, and a flight carries runs of pieces, not one record a piece.
A microbench of that check alone (made-up data, 5,666 pieces in 60 copies, uncontended): 290 us a title frame the first
way, 7 us now. The rest of the planning (the pieces' geometry, the runs) is the same kind of work as before the cut and
was not timed.
The system is asked about a piece's region when it is first left (a few microseconds, measured on a reservation of 420 MB)
and, for a piece that cannot be left, again 64 to 1,200 frames later, spread by piece.

## What was checked after the review's mends

`clippy --all-targets --locked -D warnings` on `victory-gpu` and `victory-hle`, without and with `diagnostics`: clean.
**The tests and `cargo xtask policy` were not run on these mends**: the owner took the PC back (24/12 18:37). The path of a
piece in the reserved pool (a change of mapping then a new declaration, a commit by a call) has no test and was only read.

## What it saves

| | |
|---|---|
| Card, ceiling | 0.4 ms a title frame of the replay's 0.6 ms of compare and hash (128 of 188 MB read), if the reservation above is the pool; live 0.5 of 0.78. **A ceiling, not an estimate**: a piece is not left if its copy was touched, its cell was read, it is to go up, a texture is placed there, it overlaps another left piece or is not on 4 KiB edges, and how many pool pieces those are is not known. The real count is the "compares left out" line. **Not measured**: a replay plays the recorded compares |
| Card, what bounds it | replay, both title frames: compare cut to the changed pieces -0.86 ms; only unchanged whole pieces cut at run ends (1,097 of 3,297) -0.33; no compare or hash at all -2.11. The card was over its memory budget: not clean times |
| Bus | none beyond 4 bytes a result: what is left out was either unchanged or already left on the card |
| Landing before the fence | none, for the same reason |
| Processor | see "Cost on the processor"; **not measured in the game** |

Not done, and why: leaving unchanged pieces of committed memory behind a guard (the same 1,648 unchanged whole pieces as a
ceiling) makes more of the title's memory inaccessible, stalls every thread at each first touch and fails the kernel's reads
there; which of those pieces the title touches is not known without a run (`VICTORY_LAND_CENSUS=1`). The 350 to 370 fetched
are in committed memory the title read once or that cannot be guarded (the same census says which).
