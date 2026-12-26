# DualSense haptics, speaker and feel: the plan (24/12, nothing built)

Tequila 520ac57 plays the console's haptic sounds and the pad's own speaker on a DualSense. None of it came in: the
player's pad in our logs is a DualShock 4, which has no such actuators, and the port is large. This page is what a port
would take, so that nobody has to read the fork again to start.

## What it is there

| Part (their `crates/larp-hle/src/modules/gameinput/`) | Lines | What it does |
|---|---:|---|
| `haptics.rs` | 2,828 | hooks the title's audio mixer, takes the pad's two haptic channels into a ring, a thread plays them on the pad |
| `playstation.rs` | 3,962 | their whole Sony pad reader and writer; only its output reports matter here, we have `ds4.rs` |
| `band.rs` | 112 | low pass under 1.3 kHz: the actuators take 3 kHz, and higher tones fold back into a buzz |
| `feel.rs` | 324 | the other console build's gain, engine haptics by vehicle class and pad shake levels |
| `ps5_trigger.rs`, `feedback.rs` | 529 | adaptive triggers and the feedback glue |

On USB the pad is a four channel audio endpoint: channels 3 and 4 are the actuators, 1 and 2 the speaker (WASAPI,
shared mode, 48 kHz). While a stream is open the rumble-emulation bits of the output report stay clear, and the title's
motor values are played as a low hum on the actuators. On Bluetooth there is no endpoint: haptics go in HID report 0x32
at 3 kHz, the speaker in report 0x35 as Opus. A mod DLL that does the same is detected and left alone.

## Licences

| What | Licence | Can come |
|---|---|---|
| Haptics, speaker, feel (larp-more-better v0.8.1, ported there by Ememas07) | GPL-3.0-or-later | yes, with credit |
| Opus encoder, for the speaker on Bluetooth only (libopus 1.5.2, in their `third-party/`) | BSD-3-Clause | as source or a crate, not their binaries |
| PadLights, light colours of other makers' pads (WaterFB) | used there with its author's permission | no: the permission is theirs, not ours. Ask the author or leave it |

## Steps, each behind its own switch and off

1. **Title facts.** The sites are checked against our image (19 of 19 the same bytes, outside Git:
   `D:\VIctory-data\rea\tq-player-sites.md`). Read each in the decompiler before hooking it: only the bytes were checked.
   Decision for the owner first: addresses may not go in the tree, so the hooks read them from the local title folder
   (`VICTORY_TITLE_DIR`), and a build without it has no haptics.
2. **USB haptics** (`VICTORY_DS_HAPTICS=1`): the hook on the mixer's per-group output, the ring, the player thread
   (new `gameinput/haptics.rs`, `gameinput/band.rs`), and in `ds4.rs` the DualSense report without the rumble bits while
   the stream is open. Compare the prologue bytes before writing; on any difference do nothing and say so once.
3. **USB speaker** (`VICTORY_DS_SPEAKER=1`): the hooks that send the pad's mix group there (phone calls, police radio,
   interface), channels 1 and 2; with headphones in the pad the sound stays where it is.
4. **Bluetooth**: reports 0x32 and 0x35, the Opus encoder.
5. **The feel of the other build** (`VICTORY_DS_PS5_FEEL=1`): it changes what the title mixes and how it shakes, so last.

Each step needs a DualSense on the PC and somebody holding it: no replay and no capture can tell that a motor moved.
The cost on the mixer thread (one copy of 2 x 256 floats a mixer frame) is not measured.

Not part of this: the light bar. Nothing here writes it, so there is nothing of theirs to mend in it.
