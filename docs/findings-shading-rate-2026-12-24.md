# Shading rate: does the title ask for coarse shading that we shade whole (24 December 2026)

**Verdict: no. Nothing to build. Gain at the console's picture: 0 ms.** The title, on the settings of
the bigger console, never asks for a rate coarser than 1x1. Our layer drops its rate calls, and in
this setting there is nothing coarse in them to drop.

Read in the title's code and in saved files. No build, no replay, no game.

## The two mechanisms the title has

1. **A rate image** (tier 2: an image with 8 or 16 pixel tiles, filled by programs of the title).
   The set-up is reached at start and returns at once. It goes on only if an enable byte is already
   set, and the only writes of that byte found in the title write 0 [code]. So the image is never
   made or bound, and the programs that would fill it never run. They have a second gate of their own,
   also only ever written 0 [code]. The tile size byte it reads has no writer that was found [code].
   The per-pass table of this mechanism would use the image in one pass only [code].
2. **A fixed rate per draw group** (2x2 on five of eight groups of the scene's draws, 2x1 or 1x2 on
   the other three). One gate, written only when the title's own saved shading rate setting is true
   [code]. The byte that gate reads is that setting: the title's own schema of the settings file lists
   80 members and 80 offsets, and the shading rate member lands on it [code]. Its default is false, and
   the player's saved file has it false, with the card described as the bigger console [seen]. So this
   is off too. The setting is read once, at start.

There is no third way in. The title's programs could mark a rate per primitive, but the card ignores
it unless the rate call sets a combiner, and the default combiners pass the list's rate through.

The rate is set through a cached value that is sent to the list only when it changes. With both
mechanisms off it stays 1x1, so no rate call is sent at all [code].

## What was seen

- 425 game logs hold no "method not implemented" line. The call that binds a rate image, and the other
  rate call of the per-pass table, are not in our method table, so either one would have left a line.
- The rate call itself is dropped silently (`list.rs`, `ignored_state`), so the logs say nothing about
  it. That half rests on the code and on the saved setting.
- The saved file read is the one in the data folder that the player's launcher uses on this PC
  (`D:\VIctory-data\data`, written on 7 December).

## What the console does at the player's sizes

The same: full rate, at any input or output size, because the setting is off. There is no 8 to 16
pixel tile conversion to write.

## The title's coarse mode as an option of ours (not written)

It would take the title's setting turned on in its settings file, and our layer passing the rate call
to the host list. That the saved file is loaded before the setting is read was not checked. It shades coarser than the bigger console does, so it is a loss of picture, not a
part of the console that we do in full. At an input of 1280x720, 2x2 is shading at 640x360 for those
surfaces before upscaling; expected to be visible in texture and normal detail [inferred]. Its gain
was not measured, and which materials the eight groups hold was not identified.

## Not excluded

A write through a computed address would not show in the cross references. No stored pointer to the
enable bytes is in the image. Those bytes start as zero: they are in the part of the image's data that
the file does not fill.
