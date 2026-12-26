# From Tequila: what the player touches (24/12, claude/tq-player)

Source: Tequila (github.com/recompdev/tequila, GPL-3.0-or-later), head `520ac57d5` (v0.6.0): launcher, overlay, mods,
ultrawide, controllers, photo mode, presence, presets, languages, settings export, updater, support bundle, replay tools,
scripts, Linux. Read, not built or run. Its figures are of another PC: leads. **Nothing here was run in the game**, and
nothing of it moves p50 or p95.

## Came in

| What | Theirs | Here | Checked by | Off with |
|---|---|---|---|---|
| A texture to buffer copy lands only the rows the copy wrote: the title's box or the mip's own size, at the corner it asks for; the other bytes of its memory stay. A corner other than 0,0,0 was refused, and a box or a smaller mip wrote the zeros of a new buffer over the rest | `4c2fc50`, `702ab48` (recompdev) | on | a test on constructed sizes, and one on the card through our list and queue: a box to a corner lands its two rows and no other byte | `VICTORY_READ_BACK=0` turns every read-back off, the exposure pair too. No switch brings the old copy back, on purpose: it wrote zeros over the title's memory |
| A pad button or trigger pressed and let go between two of the title's reads is in the next one; two presses arrive as two; held buttons and sticks as before. A press not yet taken is dropped when the F1 menu opens, the window goes out of front or the mouse is let go. The title's input update takes its buttons from the current reading alone (decompiler; note outside Git) | `191058d` (recompdev; taps from larpcity/larp `a5be5808`) | on | a test through our hub and `GetCurrentReading`; the drop with a temporary check through the same hub, its Windows side (menu, focus, mouse) only compiled | `VICTORY_PAD_TAPS=0` |
| Mouse wheel: a turn back drops the notches still waiting the other way; nothing turned before the mouse was let go plays afterwards | `a8b9333` (recompdev; from VODKA 0.9.0) | on | the existing wheel tests | `VICTORY_WHEEL_TURN=0` |
| The card kept busy while the frames are a menu's (under 500 draws), 180 s at most, only with `VICTORY_AWAKE_REST=1` | `accf510` (recompdev) | **off** | compiled only | `VICTORY_AWAKE_MENU=1` turns it on |

The read-back ours does is the exposure pair (5x1 and 1x1) in every log read; a boxed or offset one is what their
changelog names for the phone's camera preview, which no capture of ours opens. How often a press is lost to the player is
not measured. The card behind a menu: their RTX 4080 SUPER lost 4 to 5 frames of 40 to 57 ms behind every menu; nothing
of that is measured here, and their fix also asks the driver's boost, which ours does not, so the memory's clock may
still fall. To measure: the first 10 frames after the pause menu, with and without.

The title has a second reader of the pad (it chooses the active one); the conditions under which it reads were not
traced to the end. All 3,538 pad and keyboard reads of a traced run of 9/12 came from the input update. A press that the
second reader takes first is lost as before, not worse.

Gates: clippy of `victory-gpu` and `victory-hle`, all targets, warnings denied, with and without
`victory-gpu/diagnostics`; `cargo test --workspace` (3058 passed, 0 failed, 112 ignored), which holds the 46 `gameinput`
tests, the one new read-back test without a card and the device test above; `cargo xtask policy`.

## In already

| Theirs | Ours |
|---|---|
| PlayStation pads read while rumble goes out (`dbc058a`) | `ds4.rs` writes on its own thread and handle |
| Raw mouse taken back after an overlay (`967b293`) | `mouse.rs`, `keep_raw` |
| One bad line in the controls file keeps the rest (`9873bdd`) | `keybinds.rs` reads line by line; the mouse is let go out of front |
| One rebound key moves no other (`a8b9333`) | no layout told from the whole map here |
| A save waits for a scanner holding its files (`a6f7b60`) | `xgamesave.rs`, `rename_held` |
| A launcher value this build does not know (`a79a1dd`) | `load_for` falls back to the default |
| Phone photo row pitch (`81660da`, `5caa26f`), HDR photo brightness (`14e6d25`) | `copyback.rs` item pitch; `photo.rs` rolls off above a knee |
| Updater with checks, support bundle, console presets, on-screen numbers, photo pictures | `self-update.ps1`, `zip-logs.ps1`, the launcher's presets, F3, `photo.rs` |
| Replay tools (`docs/gpu-replay.md`, `cpu-replay.md`), `visual_compare.py` | `victory replay` (whole frames), `listbench`, the lab |

## Left out

| What | Why |
|---|---|
| DualSense haptics, speaker, the other build's feel, light bar, PadLights | the player's pad is a DualShock 4; large. The exact plan: [dualsense-plan.md](dualsense-plan.md) |
| Script reads and writes on a missing object give zero; the parachute guard (`3914159`) | a guard at the symptom. A player there crashed 3 of 3 times; never seen here. The sites are checked and kept outside Git, for the owner |
| Native mouse aim, menu mouse, `bindings.ini`, vehicle camera, first person, FOV | mouse and keyboard play; the player uses a pad |
| Discord presence | a network call, and it publishes the title's name |
| Mods manager, ASI loading | loads other people's native binaries |
| Ultrawide patcher | a 16:9 screen |
| 14 languages, new looks, settings export and import | Portuguese and English are what is read here; no present need |
| PC Setup tab (page file, shader cache, scheduling) | changes Windows and driver settings |
| F9 advisor alerts and F11, F10 painted off the present thread | no advisor here; our menu repaints on change (its cost not measured) |
| Keys asked only after an input event (`2ceb0bc`) | off there too; under 1 thread ms a frame here, and it can miss a tap |
| HDR items (`8857803`, `6b50149`) | HDR is off for the player |
| Draw distance, tree quality, crowds, weather holds | change the picture or add work; no stuck weather seen here |
| Support bundle cut to the last session | ours takes the whole run's log |
| Linux scripts | not this PC |
