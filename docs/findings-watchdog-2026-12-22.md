# The title's watchdog and pipeline waits (22/12, claude/pipeline-watchdog, no game run)

Read from the code and from the flight files and log of the owner's session of 20/12.

- **The watchdog** (title side, fast-decomp): 30 ticks of 1 s without a change of its heartbeat end the run; the title's
  frame tick stores a performance-counter time there. Our waits are capped one by one (10 s), not a frame's sum, and
  only the opt-in phase wait fed it, by the clock. Now a pipeline finished while a thread the title waits for stands on
  one changes the heartbeat (`victory_gpu::title_races`); no switch.
- **Priority inversion.** A list thread (normal priority) stood on a worker at the lowest or below normal; the boost
  comes only after a wait of 100 ms and not to the compile under way. The waiter now raises the maker. In the log the
  waits were 30-220 ms, of pipelines no earlier run had drawn (compile 27-108 ms): how much of that was the priority is
  not measured. The title's bind already queues them (`VICTORY_THIN_PIPELINE_AHEAD`); earlier would be at creation,
  and the known book holds about 112,000 pipelines against 13,450 kept for loading or slow: not done.
- **Long list chunks with no span inside.** Pipeline waits were not spans (now they are). Some are not pipeline waits:
  in the last dump before the freeze 99 of the 117 chunks over 20 ms had at least 90 % of their time outside any span
  (16 had none at all; that build had no span for a pipeline wait, so some may be one), and six list threads stood 140-540 ms together at world entry, in a window whose log
  line notes paging and no pipeline waited for. The cause is not known: each chunk of 5 ms or more now says how long
  its thread was on a processor.
