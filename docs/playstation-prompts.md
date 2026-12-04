# PlayStation button prompts

The title supplies Xbox-style vector button pictures. With
`VICTORY_PROMPTS=ps`, VIctory redraws its button-icon movie in memory
before the title loads it. No replacement assets are distributed or
written to disk.

| Original control | Displayed prompt |
|---|---|
| A, B, X, Y | cross, circle, square, triangle |
| LB, RB | L1, R1 |
| LT, RT | L2, R2 |
| Left and right stick clicks | L3, R3 |
| View | touchpad silhouette |
| Menu | Options symbol |
| Direction pad | individual arrows, with pressed directions highlighted |

The symbols use the colours and frames of the title's original shapes.
Animated hold indicators remain outside the icon movie and are preserved.
The gamepad illustration in the title's own settings screen and the
stick-direction pictures are unchanged.

## Selecting the icons

The launcher or F1 settings control `VICTORY_PROMPTS`:

- `ps`: redraw the icon movie with PlayStation pictures, even when a
  controller remapper makes the pad appear as XInput;
- `auto`: use the PlayStation movie if Windows detects a connected
  DualShock 4, DualSense or DualSense Edge at startup; otherwise use the
  existing draw-time prompts that follow the last input device;
- `xbox`: keep the title's original icons;
- `keys`: use the existing draw-time keyboard prompts.

The movie hook is installed once before the title starts. **Restart the
title to change the icon setting after PlayStation movie prompts have
been installed.** The F1 menu marks this setting as requiring restart.
The gamepad still works through the existing XInput or native Sony HID
input module. The icon setting does not change input mappings.

## Per-build requirements

The hook is enabled only for a build whose `image.build` matches the
title. Three additional facts live in the player's private
`VICTORY_TITLE_DIR/title.toml`:

```toml
# Example names and format only. The actual offsets and icon numbers
# must be determined for the player's verified build and kept outside Git.
"prompts.movie_address_builder_rva" = 0x0
"prompts.string_assign_rva" = 0x0
"prompts.icon_controls" = ["101:A", "102:B", "103:Up,Down"]
```

Those numbers are illustrative and will not install a hook. The loader
checks that the first fact points to an aligned data slot containing a
function pointer within the mapped executable, and the second to code
within the executable. If a fact is missing, a build does not match or
the hook refuses an offset, VIctory keeps the existing draw-time prompt
system and reports the reason in the log.

## Implementation and provenance

The GFx movie parser is in `victory-formats/src/gfx.rs`; the icon redraw
code, font outlines and movie-address hook are in
`victory-game/src/prompts/`; the initialization is in
`apps/victory/src/run.rs`. The title facts are never embedded in
source or tests. Synthetic tests cover movie parsing, button geometry,
icon safety checks and replacement at the memory-address hook.

These components were adapted from
[tyr0nsur/Darner](https://github.com/tyr0nsur/Darner), licensed under
GPL-3.0-or-later, to use VIctory's loader, settings, gamepad detection
and private title facts. Both codebases use GPL-compatible licenses.
