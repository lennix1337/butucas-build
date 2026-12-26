# Our code on the title's threads, and what the title asks of Windows (22/12, claude/cpu-hooks)

No game run. Read from: the code, the title's decompiler, three sampled traces with context switches (29/11 and two of
1/12; no symbols for our frames), 112 diagnostics logs of 13/12 to 19/12, the symbols of the 19/12 diagnostics runs,
two benches and a probe. The traces predate the heap feed.

## Where the title threads' time is

Shares of the title threads' samples in the three traces:

| What | Share |
|---|---|
| the title's code | 69 to 71 % |
| some frame of `victory.exe` | 9 to 11 % |
| kernel, not the profiler's | 9 to 11 % (sleep of the thread that waits the fence 1 to 3, set event about 1, wait about 1, page faults and exception dispatch under the title's code and copies about 3) |
| **the profiler**: the kernel walking the stack for the trace | 6.6 to 7.6 % |
| user-mode DLLs | 3 to 4 % |

The "16 % of the title threads' samples in the kernel's wake and wait" read before (and "enter a wait 5 %, set an event
4 %" of this file's first form) counted the profiler: most of the samples under a wait or a set are the stack walk the
trace itself asks for. Real waits and sets are about 2 % of the samples, some 2.5 thread ms a frame, not 22.

## Waits: a spin before the sleep, priced

The trace of 1/12 (evening) has 663 waits a frame on the title's threads that another thread ends: asleep for 8 us at
p10, 47 at p50, 460 at p90; 24 % under 20 us, 52 % under 50. What a spin of length S would cost in processor time, with a
sleep and wake taken at 3 us of it (6 us gives the same verdict):

| S | waits that end in the spin | processor time lost a frame |
|---|---|---|
| 2 us | 4 % | 1.2 ms |
| 5 us | 7 % | 3.0 ms |
| 20 us | 24 % | 11 ms |
| 100 us | 71 % | 34 ms |

Rejected: at every length the spin costs more than the sleeps it spares, on a machine with 11 of 16 logical processors
busy. A faster wake is latency, not thread ms (wake to running: 10 us at p50, 164 at p90 in the trace).

## victory-hle, the watch and the descriptors on the title's threads

| What | Share of title samples | Thread ms a frame | From |
|---|---|---|---|
| `apu`, Opus decode | 2.8 % | 2.3, since moved to a worker (`VICTORY_APU_ASYNC`) | symbolised samples of 3/12 (tried.md) |
| `XMemMapPhysicalPages` | about 1 % | 0.58, the title's main thread | the same |
| `GetAsyncKeyState`, 247 keys a poll | 0.7 % | 0.6 | the same |
| `dsp` convolver | 0.4 % | | the same |
| all of `victory-hle` / the watch / descriptors | 5.5 / 2.8 / 2.6 % | about 14 together at 125 ms | trace of 2/12 (free-cores notes) |
| writing the list calls down (`Front::put`) | | **0.16** (3.1 ns a call at 50,000; `list/thin/put_bench.rs`) | bench |

The title's waits and event sets go to the host's kernel32 as they are. `XMemAlloc`, `XMemFree`, `VirtualAlloc` and
`VirtualQuery` were not measured apart (open). Four of the title's workers have 1 to 2 % of their samples in
`NtQueryVirtualMemory` called from our code; the trace has no symbols for the caller.

## Write faults, a frame

Median of 817 gameplay windows: **84** stores made beside the guard, **69** left out (same bytes), **143** not made (the
block opened). The console had none of them.

| | no busy threads | 8 busy threads |
|---|---|---|
| fault, stored beside the guard | 1.43 us | 2.46 us |
| fault, left out | 1.31 us | 2.21 us |
| fault, block opened | 3.04 us | 5.37 us |
| asking that guards the opened block again | 0.44 us | 1.40 us |
| no fault: guard looked up, stored beside | 0.11 us | 0.18 us |

(`watch/fault_bench.rs`, the real handler.) Whose are the faults the handler understands, at the busiest places of two
symbolised runs of 19/12:

| Who | Part of them | About, a frame |
|---|---|---|
| the title's table filler (three vector stores into the descriptor ring) | about half | 100 |
| **our own** `descriptor::record`, writing a view's record into the title's slot | 7 to 10 % | 13 to 20 |
| other places of the title's (several mostly write what is there) | the rest | |

The 143 not made had no name: only understood stores were counted by place. Now every one is counted by place, reason
(unknown instruction, over a block's end, unaligned locked) and first bytes, at the end of the "writes beside the
guards" line of a diagnostics run. The decoder also takes `movntps`/`vmovntps` now (the title has a 1 KB zeroer of 32
of them; where it fills a block the site is learned as a filler and opens at once, as before). Still not decoded, and
the likely rest: `rep movs`/`stos`, the AVX-512 forms the C runtime's long copies use on this processor, the VEX maps 2
and 3.

## The title grows from 98 to 118..137 thread ms with draws: what the probe says now

`<data dir>/tools/smt-probe`: a pointer chase over 24 MB on one logical processor, cycles of its own thread, against
neighbours of the title's kind (pointer chase) and of the layer's kind (hash lookups, short copies, atomic counts). The
first form of this file showed five of its arms and concluded that sharing a core explains the growth. The arms it left
out say otherwise. Fourth run (the quietest: quartiles within a few per cent for most arms; "alone" 115 cycles a step):

| Neighbours | times alone |
|---|---|
| the other half of the core, layer's kind / title's kind / spinning on `pause` | 1.29 / 1.25 / 0.92 |
| another core, layer's kind | 1.02 |
| 10 busy elsewhere, data inside their own caches; with the other half busy too | 0.99; 1.09 |
| 10 busy elsewhere, data inside the L3 (35 MB together); with the other half busy too | 1.43; 2.51 |
| 10 busy elsewhere: the layer's kind past the L3, the title's kind small | 2.90 |
| 10 busy elsewhere: the title's kind past the L3, the layer's kind small | 3.17 |
| 10 busy elsewhere, data past the L3 (190 MB); with the other half busy too | 3.74; 4.27 |

So the cost of a busy neighbour is mostly **the bytes it streams through the shared cache and memory**, not that it
runs: 10 busy processors whose data stays in their own caches cost the measured thread nothing. The other half of the
core adds 8 to 75 % (most where it brings its own megabytes). Either kind alone, past the L3, does most of the damage.
For every front: count the bytes our threads read and write a frame, not only their cycles. Limits: these footprints are
not the game's, and builds of others ran beside.

## Built

| What | Effect |
|---|---|
| the heap feed's seventeen hooks only with `VICTORY_HEAP_FEED=1` (or `VICTORY_AB` naming it) | about 0.5 thread ms (46 to 61 ns a statement at the game's pace, some 10,000 a frame, the layer's own among them) and the hooks' walks, not measured |
| `movntps` decoded by the store handler | exact; how often it matters is not known |
| the stores not made, counted by place (diagnostics) | names the 143 on the next diagnostics run |

The heap feed: in **112 diagnostics runs** with the hooks in, every line said `0 pages answered without the kernel, 0
region audits ... regions fed 0`. A region is fed only after 240 audits, and an audit happens only when the region is
asked of the kernel, which it never was (inferred: the regions are views, where the guards answer). The row in
`scripts/title-facts.txt` went with it; the facts stay in `title.toml`. `heapfeed.rs` and `heap_events.rs` stay in the
tree until the branches that edit around their calls are merged.

## Not built

| Idea | Saves | Why not |
|---|---|---|
| patch the title's table filler to write through our view | about 0.25 thread ms (100 faults at 2.3 us) | a hook and title facts for that |
| `descriptor::record` writes beside itself, without the fault | about 0.05 ms, less a look at the guards on every record made | nothing left |
| `VICTORY_COPY_BESIDE=1` (built 25/11, never run): the title's copies look before they write | the long copies' part of the 143 | that part is not known; the new line says it |
| a spin before the title's sleeps; user-mode events | loses; nothing | above; measured flat before |
