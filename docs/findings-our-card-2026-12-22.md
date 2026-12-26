# Our own work on the card (22 December 2026)

RTX 4070 SUPER, the street frame of 19/12 (`r1219b`, two title frames, ray tracing off), `lab\pass` with the player's two
programs and `VICTORY_REPLAY_X=aliascast`. Stamps are the time from the command before to the command's own end, so a
command after a wait carries the wait: the figures say where to look, an arm says what a cut is worth. No game run.

## By owner, ms a title frame (and commands a title frame)

| owner | ms | n | verdict |
|---|---|---|---|
| copies of textures, card to card (alias copies, straight) | 0.43 | 112 | done by `VICTORY_ALIAS_CAST`; `noalias` bounds the rest at 0.03 |
| argument clamps | 0.40 | 98 | a guard; the provable ones already go straight (`CLAMP_PROVED`); reading the rest straight lost live (3/12) |
| hash and compare passes | 0.37 | 518 | needed for the copy back; joining them was flat (3/12, findings.md) |
| ambient stand-in (only without ray tracing) | 0.33 | 15 | it is picture; not touched |
| card-to-card buffer copies (constants into the list's scratch) | 0.17 | 714 | 564 of them copy a source range already copied in the same run: under 0.07 ms in all, not built |
| texture read-backs | 0.13 | 17 | the title's CPU reads them |
| uploads into title buffers, 21.7 MiB | 0.08 | 278 | on the copy queue live already |
| budget read-back and its zeros | 0.11 | 36 + 36 | 16 bytes a list; says when a clamp refused work; kept |
| changed words sent to the card | 0.02 | 41 | nothing |

`CopyResource` (0.09, 12) is the title's own blur ping-pong and one depth twin.

## The waits: barrier calls with no work between them

Of 3,924 barrier calls of the two frames, 1,008 follow another with no work between: 590 with nothing at all between, 418
with only state-setting commands. `VICTORY_JOIN_BARRIERS` (on) was meant to join these and did not, for three reasons:

- every command of the list, a pipeline or a root constant too, recorded what was held (the 418);
- a resource changed a second time recorded what was held, so a round trip stayed two waits: 114 of depth write to shader
  read and straight back, 20 of render target, 58 the same unordered-access wait twice;
- the clamps, the budget and the list's closing moves called `ResourceBarrier` themselves (about 250).

Changed in `host/rec.rs` (under the same switch): the state-setting commands have methods on `Rec` that leave what is held;
`join` makes two changes of one resource one or none (from unordered access, a wait; a round trip of a copy or resolve
destination stays two calls); the clamps and the closing moves ask through `Rec`. All of it is what `--merge-barriers` of
the replay does, but for that last case: no work moves, and no resource is in another state at any work.

The replay cannot run the recorder's code. Its `--merge-barriers` is the bound: `--compare`, 30 turns, 42.62 to 42.07 ms
for the two title frames, **-0.27 ms a title frame**, picture blake3 the same (`eda640584636663a`); it joined 1,248 calls
(it runs before `aliascast`). The host code joins no more than that, and only in the title's lists. A unit test holds the
rules of `join`; the lib tests of
`victory-gpu` pass with the change (1,684, 61 ignored).
The line "barrier calls per frame (VICTORY_JOIN_BARRIERS): N asked for, M made of them" does not show the gain against an older
executable: the clamps and closing moves used to call the list directly and were not counted, and now are. Compare with the switch
off in the same executable. The live gain is somewhat under the bound: a few state commands (the depth bounds, about 100 a frame)
still record what is held.
