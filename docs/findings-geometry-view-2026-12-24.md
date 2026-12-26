# One view of a host copy instead of one an address (claude/geometry-view, 24 December 2026)

No game run, no card, no build: **the code is written and not compiled.** `VICTORY_GEOMETRY_VIEW=1`, off. Marks: [code]
read, [data] counted here, [bench] a figure of an earlier bench, [inferred] arithmetic.

## What is today [code, data]

A title root SRV is a one-view table: a raw view of the host copy from the address to the copy's end
(`State::root_srv_table`). A list makes one dynamic slot and one view for every address it meets.

| A frame | street (rec r1219b) | turning (rec turn-card3-1120) |
|---|---:|---:|
| tables set for root SRVs | 4,122 | 6,895 |
| views new in their list | 3,694 | 6,103 |
| host buffers named, once a list each | 82 | 86 |
| tables left to set (the buffer of the root parameter changes) | 1,338 | 2,426 |

- All of them are graphics: 266 mesh and 10 vertex pipelines in the street, 343 and 11 turning. No compute [data].
- A root signature has one such table at most. The largest with one is 53 dwords of 64 [data].
- Every view ends at its host buffer's end and begins on 16 bytes. All but some 36 (street) and 114 (turning) a frame are in buffers of pieces of
  256 MiB, whose copy is the whole buffer: a piece's view reaches past its piece to the block's end today [data, code].
  So one view of the copy lets nothing be read past the end that cannot be read now.
- A second count, by frame, gives the same: 3,714 and 3,674 views become 83 and 81 (street), 6,006 and 6,200 become 76 and 97
  (turning). It also finds that all but one or two draws a frame whose root SRV changes set that stage's root constants
  anyway [data]: the word adds no call.
- A buffer of pieces is one resource over one range of addresses, reserved, its chunks mapped on demand [code]. A view over
  unmapped chunks is what is made today.

## What is built

- **Translator** [code]: the loads of a title root SRV (a root constant buffer read as raw bytes too) add the dword
  `USER_VIEW_BIAS`, at one place (`Shader::op`, every `rawBufferLoad`), after all of the program's own offset arithmetic. The
  dword lies where the console's layout keeps a root view's address, which no program reads as a word: no new call, and the
  root constants grow only if that dword is past what the stage declares (to the next 4).
- **Host** [code]: `State::root_srv_word` makes the word and the view together, from one copy. One slot and one view a copy a
  list, from the buffer's first byte to the copy's end. The word is the address's offset in the buffer. The entry an address
  has stays, so a later draw of the list keeps the copy the address found first, as today.
- A file of `VICTORY_SHADER_REPLACE` reads at the title's offsets: its translation's SRV words are taken out before the file is
  judged, so it is taken as today and keeps a view at the address.
- The recorder and the replay take root arguments as they were set: nothing to change. A recording made with the switch on
  must be retranslated with it on: its views are of whole copies, and only a program that adds the word reads them right.

- After the program's own instructions the list of handles that take the word is emptied: the pass that pairs the host's waves
  numbers every value anew, and an old number may then name another view.

## The player's `VICTORY_USER_ZERO=1` [code, not counted]

The guard against stale user data takes its zero from the row of the first dword a program reads, and a root SRV's load can
now be that first read. The word never settles it where its row has no free dword: the program's own first read then
chooses, as without the word, and the program's own dwords keep their guard. The word itself is read unguarded in two
cases: that one (read first, no free dword in its row), and a program with no free dword at all (as its other dwords are
today). A stale word moves a draw's geometry. Where the word's row has a free dword and the word is read first, the zero is
taken there instead. How many programs fall in the first case needs a translation of the title's programs: **count it
before the switch is turned on.**

## Exact, by argument

| Input | Today | With the switch |
|---|---|---|
| offset in the copy | bytes at address + offset | the same bytes |
| offset past the copy's end | zeros (view's end) | zeros (the same end) |
| offset near 2^32 | zeros | zeros: the offset is held to 0xC000_0000 before the word is added, or it would wrap to the bytes under the address |
| address not on 16 bytes | null view | the same, word 0 |
| no address, no copy | null view | the same, word 0 |
| under a dword left, or the copy ends past 2^29 bytes | view at the address | the same, word 0 |
| program with a spilled user-data table, replaced program | view at the address | the same |
| `VICTORY_ROOT_SRV_DIRECT=1` | root descriptor | the same bytes: the word is the address's low 4 bits, taken off the descriptor |

Not covered by an argument: one load of several dwords that itself begins within 16 bytes under 2^32. D3D12 does not say
what its later dwords are today.

Do not combine with `VICTORY_ROOT_DATA_STATIC` bits 2 and 4: a table now stays set across draws over a whole block, so
"static while set" would promise far more than before.

The new dword counts in the translator's budget for promoted constant buffers (`VICTORY_ROOT_CBV`) if it is placed before a
promotion is decided: a program may keep one in its table. The bytes read are the same.

## The card [code, not measured]

Each load gets a `UMin` against a constant and an add of a root constant. The add may fold into the add the load's offset
already has; the minimum is a per-lane instruction and keeps the driver from seeing that two loads are neighbours. The loads
in question are the mesh programs' vertex and index reads, the card's largest piece. **The price is not known; this is why the
switch is off.**

It can be measured by replay, without the game: in a recording made without the switch the dword holds 0 and the views are at
the addresses, so a retranslated program reads the same bytes and pays the two instructions [inferred; a pipeline whose
recorded root signature has too few constants would be refused, and `pass.py` says so]:

```
python D:\VIctory-data\lab\pass\pass.py rtr gv-off -w D:\VIctory-data\worktrees\geometry-view
python D:\VIctory-data\lab\pass\pass.py rtr gv-on -w D:\VIctory-data\worktrees\geometry-view VICTORY_GEOMETRY_VIEW=1
python D:\VIctory-data\lab\pass\pass.py ab gv gv-off gv-on -B
```

## The list threads [inferred, not measured]

Gone a frame, turning: some 6,000 dynamic slots taken and given back, as many `CreateShaderResourceView`, resource holds and
retirements, and 4,500 table sets. Kept: the map entry an address and the look-up of its copy. Added, for each root SRV of
each draw: one map look-up (the word's), and a second for a new address (its copy's).

At 0.15 to 0.35 us a view (bench: 71 to 89 ns the driver's call, 65 ns write and hold, the rest the slot) this is 0.5 to
1.3 thread ms in the street and 0.9 to 2.1 turning, the added look-ups not taken off. The one figure of the game is the whole
function, 3.9 thread ms inclusive on 3/12, on an older tree: it holds the copy's refresh and the look-ups, which stay. The
slots' return is outside it. **A ceiling over 3 thread ms is not shown**; twice the bench's price (as game prices have run)
would give 2 to 4 turning. The list bench has no root SRVs, so only a game run settles it: a profile with and without the
switch (`VICTORY_PROFILE`, diagnostics build), reading `State::root_srv_table` with `root_srv_word`.

Not to be combined with `VICTORY_NATIVE_PASSES` (off) unless its files were made from translations with this switch on: a
file that does not add the word would read from the copy's first byte.

Counts: `python -B D:\VIctory-data\lab\geometry-view\count.py <recording folder>` (outside Git; per two frames), and by
frame `count2.py` beside it.
