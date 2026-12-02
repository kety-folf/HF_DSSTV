# Android: large-screen receive layout (future fix)

> **Update 2026-12-03:** the owner asked for this now. The waterfall, constellation and the three layouts (phone upright, phone sideways = constellation beside the picture with no waterfall, large screen = side by side) are in the spec and in plan Tasks 10, 11 and 13. This note is kept for background only.

Requested by the owner on 2026-12-03. This isn't part of the current Android plan (Tasks 0-14). Pick it up after the phone app has been tested on air.

## What the owner wants

On a larger screen such as a tablet, a phone in landscape, or a foldable opened out, the Receive screen should show these **side by side**:

- the **waterfall** (audio spectrum over time, with the signal's band marked)
- the **constellation** (equalised data cells from the latest frame)
- the **decoded picture**, filling in as it arrives

On a normal phone in portrait, the layout stays single-column as planned.

## Things to know before starting

1. **Neither the waterfall nor the constellation is in the current Android design.** The spec (`docs/superpowers/specs/2026-12-03-android-rust-kotlin-design.md`) has no waterfall or constellation view, so both need building first. The layout change comes after that.
2. **The data mostly exists already in the Rust core.**
   - The constellation needs the equalised cells per frame. `ofdm_rx::RxResult.cells` already holds them (Task 7), and `DecodedFrame` carries `cells` (Task 8). The JNI `rxFeed` JSON events would need a `cells` field (decimate to about 200-400 points per frame to keep JNI traffic small) or a separate `rxConstellation()` call.
   - The waterfall needs an FFT of the incoming audio. It is cheapest to compute in Rust (rustfft is already a dependency) and return one row of about 256 magnitude bins (dB, u8-scaled) per around 100 ms. Something like `rxSpectrum(handle): ByteArray`, or included in the `rxFeed` result.
3. **"Picture as it comes in" depends on the mode.**
   - **Striped pictures** arrive band by band. Each band can be drawn as soon as it decodes. This works with the planned `StripAssembler` events.
   - **Whole pictures** use fountain (RaptorQ) coding. The picture can't be decoded until enough packets arrive, then appears all at once. Until then, show a progress bar or packet count over a placeholder, not a partial image. (A later idea: send small pictures striped by default when the receiver benefits from progressive display.)

## Suggested approach

- Use Compose **window size classes** (`androidx.compose.material3.windowsizeclass`, `calculateWindowSizeClass`). Use the expanded layout when the width class is `Expanded`, or `Medium` in landscape. Base the choice on window width, not on "is this a tablet", so split-screen and foldables behave correctly.
- Expanded layout: a `Row` with the waterfall and constellation stacked in the left column (about 40 %) and the picture on the right (about 60 %). Status and controls go in a bar below.
- Compact layout: unchanged from the plan.
- Draw the waterfall with a `Canvas` and a scrolling bitmap (write one row per update into a ring-buffer `Bitmap`, and avoid re-allocating each frame). Draw the constellation as a `Canvas` scatter of the last frame's cells, fading older frames.
- Keep all DSP in Rust and on the receive thread. The UI thread only draws.

## Tests to include

- Robolectric/Compose UI tests: the expanded layout appears at a 1280×800 dp window, and the compact layout appears at 411×891 dp.
- Waterfall ring buffer: N rows written keep the last H rows in order.
- The JNI spectrum/cells calls never panic on empty or very short input (same `catch_unwind` rule as the rest of the JNI layer).
- Performance: the waterfall at 10 rows/s plus the constellation must not make receive fall behind on the test phone (measure alongside the Task 14 on-phone speed check).

## Open questions for the owner

- Should the waterfall and constellation also appear on phones (smaller, or behind a toggle), or only on large screens?
- Should the waterfall show only the modem band (about 300-2700 Hz) or the full audio range?
- In landscape on a phone, side-by-side or single column?
