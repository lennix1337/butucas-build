# What is left of the title's own upscaler and of outputs a PC does not show (24 December 2026)

Branch `claude/upscaler-leftovers`. Code and records only: no build, no replay, no game run.

**Verdict: no lever. What runs with DLSS on and is read by nobody is some 0.05 ms of card a frame.** The bar was 0.3 ms a
frame or 1 ms of the long frames. Nothing was built.

Live figures are the turning view with rays and DLSS (the card stamps of 24/12, 94 frames cut at the card's DLSS command).
A stamp is the time from the command before to the command's own end, so it carries the wait in front of it.

## The title's upscaling with DLSS on

| Part | Runs? | Card ms a frame | How known |
|---|---|---:|---|
| The title's own temporal upscaler and antialiasing (the bigger console's path) | no | 0 | code: with DLSS the launcher patches the title onto its FidelityFX path; live log: DLSS records at that call |
| What the FidelityFX dispatch does inside (history, dilated depth and motion, locks, accumulation, sharpening) | no | 0 | code: DLSS is recorded in place of the dispatch |
| Reactive and composition masks made for that dispatch | no | 0 | code: their switch in the title's upscaler object is set to off by its constructor, and no other writer was found; live: DLSS is given no reactive mask |
| The title's passes behind its dispatch, in the same function | only with a highlight layer on; not in the recording | 0.005 as recorded; not measured with the layer on | live: behind DLSS in its list stand a barrier, one copy and a barrier, in all 94 frames; code: below |

**The code does run passes behind the dispatch in one case.** The title's scripts can switch on a layer over chosen
entities (by its name, a highlight), drawn at render size. Behind the FidelityFX dispatch the title then brings that
layer's two targets to the output size with compute passes and a draw, and later post passes compose them. They are
picture: DLSS does not replace them, and leaving them out would change the highlight. Read in code; the recording has the
layer off; their cost is not measured. A run shows it: `VICTORY_CARD_PASSES` in a scene with the highlight on.

A note of ours had the title's heat haze pass down as the mask pass. It is the heat haze: it is picture, not upscaler work.
The jitter stays: DLSS needs it.

## What the PC replaced or does not show

| Part | Card ms a frame, live | Who reads it | Verdict |
|---|---:|---|---|
| The depth brought up to 1440p, then a copy of it | 0.028 and 0.036 | the dispatch: something in the recorded frame; the copy: nothing in that frame | the copy is the only piece of any size; too small to patch |
| The depth clear of the 3840x2160 interface plane | 0.005 | nothing in the recorded frame | too small |
| Compression information for a console display plane | 0.003 | no reader on a PC (inferred) | too small |
| The interface plane composed and encoded | 0.024 (one frame read, not a mean) | the picture | stays |
| Half-resolution temporal history in front of DLSS | 0.065 | reflections and indirect light | stays |
| Motion and depth guides made in front of the upscaler, in every mode | not summed | the temporal pass that follows, and later passes (code) | stays |
| The upscale of the stochastic reflections | in the reflections' cost | the reflections (by its name) | stays |
| Denoisers in front of DLSS (reflections, water, shadow mask) | some 0.10 | the picture | stays: DLSS as set is no denoiser |
| A second output (HDR beside SDR) | 0 | one tone mapping, to 1440p | not made |
| Dynamic resolution's helpers | 0 | the render size is a fixed ratio of the output, set when settings are applied (code) | not made |

"Nothing in the recorded frame" is [findings-pc-table](findings-pc-table-2026-12-23.md): a street frame with an almost still
camera, without DLSS. A copy made for a decal, a marker or a menu may have a reader in another scene, and the title's
condition for it was not found. The one capture the layer answers for the title is the screenshot, on demand; no per-frame
capture or streaming copy shows as a cost behind the tone mapping.

## Why no patch

The unread pieces sum to 0.044 ms. With the depth dispatch too, which does have a reader, it is 0.07 ms. Neither is near the
bar, and none of them is in the long frames more than in any other.

## Open, not a time lever

With DLSS upscaling, the title's own FidelityFX context is made at the smallest size its library accepts and is never
dispatched: when DLSS declines such a context, nothing runs. What that context holds of card memory and host memory is not
measured. The measurement is a memory census of a run (`VICTORY_MEM_CENSUS=1`) with the library's resources told apart.
