# Golden fixtures (Python reference -> Rust tests)

`data/` holds test inputs and expected outputs produced by the Python modem
(`hf_dsstv/`), which is the reference. The Rust crate `hfcore` tests read them;
nothing here is generated at test time. The data is committed.

Regenerate everything (repo root, about one minute):

    .venv\Scripts\python.exe build\android\core\tests\golden\make_golden.py

Or only some groups: `... make_golden.py ldpc frame`. Groups: `params link header
mapping interleave ldpc frame resample plan rx rx_units tx`. Generation is deterministic
(fixed seeds): two runs give byte-identical files. The `plan`/`rx` groups read
`testing/sweep/test_160x128.png` (not tracked by git; the resulting 1242-byte
WebP is stored in the fixtures, so Rust never needs the PNG). Size of `data/`:
about 65 MB (almost all of it the `rx_*.wav` and, since task 10, the two 48 kHz
`tx_*.wav` files, 18 MB together).

## Array fixtures: `<name>.json` + `<name>.bin`

`<name>.json`:

    {"format": "hfgolden-1", "bin": "<name>.bin", "endian": "little",
     "meta": { ...fixture specific scalars/strings... },
     "arrays": {"<key>": {"dtype": "f64|i16|u8|c128", "shape": [..], "offset": N, "nbytes": M}}}

`<name>.bin` is the arrays back to back, each starting at an 8-byte aligned
`offset` (bytes from file start), C order (row-major), little-endian.
dtypes: `f64` = IEEE double, `i16` = signed 16 bit, `u8` = byte (bits are one
per byte, 0 or 1; booleans 0/1), `c128` = complex as interleaved (re, im) f64
(`shape` counts complex elements, `nbytes` = 16 x elements). Float32 results
(waveforms, resampler output) are stored widened to f64 exactly.
LLR sign convention is Python's: positive = bit 0.

| fixture | arrays / content |
|---|---|
| `header_<pid>_<class>` (pid 0-5, class 0-2) | `chips` f64[32]: `encode_header` |
| `header_decode` | `soft` f64[20,32] (incl. NaN, inf, pure noise, reserved class/profile rows), `valid` u8[20], `profile_id` i16[20] (-1 if none), `frame_class` i16[20] (-1), `confidence` f64[20]; meta `kinds` describes each row |
| `mapping_<bpc>` (1-5) | `bits` u8[600] -> `cells` c128[600/bpc] (`map_bits`); `tx_bits` u8[100*bpc], `noisy_cells` c128[100] (noise_var 0.1) -> `llr` f64[100*bpc] (`demap_llr`, scalar var); `var_cells` f64[100] -> `llr_per_cell_var` |
| `interleave` | `input`/`interleaved`/`deinterleaved` u8[672] (interleave and deinterleave of the same input); `llr_input`/`llr_deinterleaved` f64[672] |
| `ldpc_1_2`, `ldpc_3_4` | `info` u8[5,k] -> `codewords` u8[5,672] (`encode`); `llr` f64[10,672] with `sigma` f64[10] (first 5 easy, last 5 hard: some fail) -> `decoded` u8[10,k], `ok` u8[10] (`decode`, max_iter 50) |
| `frame_<PROFILE>` | `payloads` u8[cw,bytes], `coded_bits` u8[cw*672] (whitened, interleaved), `waveform` f64[n] = `build_frame(profile, DATA, payloads, 1500)` |
| `resample` | `to_modem_in` f64[48000] -> `to_modem_out`; `from_modem_in` f64[4000] -> `from_modem_out` (48 kHz); `stream_in` f64[48000] -> `stream_whole_out`, `stream_out_4800`, `stream_out_1000`, `stream_out_7` (StreamingDecimator(48000), fresh object per block size, outputs concatenated) |
| `rx_<case>` (rx_units group: `clean_<PROFILE>`, `awgn_STANDARD`, `awgn_ROBUST`, `awgn_PSK8`, `moderate_HYPER`; these `rx_*.json/.bin` are array fixtures, unlike the `rx_*.json` + `.wav` receiver cases below) | `audio` f64[n] (float32 values; 1000 zeros + one frame + 4000 zeros, optional channel), meta `centre` (flat-top centre of the smoothed pilot metric in baseband index), `sc_p`, `q_at`, `sc_at`, `r0` (-80), and the `demodulate` result (`res_profile_id`, `res_class`, `snr`, `cfo`, `start`, `coherence`, `drift`; arrays `llr`, `cells`). Metric cases (`clean_STANDARD`, `awgn_STANDARD`, `moderate_HYPER`) also have `baseband` c128, `sc_m`/`sc_p`, `pilot_m`/`pilot_q`, `pilot_sm`/`pilot_sq` (smoothed), `sc_sm`/`sc_sp`, `pad_sm`/`pad_sq` (smoothed with i0 = 5, zero padded), `smooth_abs_q`, `cfo_p`/`cfo_even`/`cfo_odd` (`frac_cfo_hz`, mixer bin 60/61) over d = `search_i0` .. +`search_n`. `rx_noise`: white noise, `demodulate` -> None |
| `plan_<PROFILE>` | `webp` u8[1242], `frame_classes` u8[F] (0 data, 1 control, 2 header), `packets` u8[F,cw,packet_size]: `plan_broadcast`, redundancy 0.25, header from "ZL1ABC" to "CQ", transfer id = crc32(webp) & 0xFF; meta `header` has the ImageHeader fields |
| `plan_strips_STANDARD` | 3 bands (top 48 rows of the 160x120 picture, `encode_strips` rows 16): `band<i>_webp`, `band<i>_frame_classes`, `band<i>_packets`; meta `band<i>` as above, `base_tid` |

`tx_whole_48k.wav`, `tx_strips_48k.wav` (+ `tx_meta.json`): `tools tx` output (48 kHz mono
int16, via `_write_plans`; STANDARD, 25 %, centre 1500, call ZL1ABC) for the `plan_STANDARD`
WebP and for the three `plan_strips_STANDARD` bands (rows 16). `api::build_broadcast` of those
WebPs must equal these files within 1 LSB (`tests/api.rs`). Python's int16 conversion is
`floor(x * 32768)` of the float32-rounded value (measured against soundfile).

`cross_decode.py` (not a fixture): Python tools <-> `hfcore_tool` round trips and the
recordings comparison; see its docstring.

JSON-only: `params.json` (all constants: profiles, `FRAME_SAMPLES`, `symbol_layout`,
`carrier_bins_1500`, `CARRIER_GAINS`, `PILOT_SEQ`, `REF_SEQ`, `SC_SEQ`,
`HEADER_SCRAMBLE`, `WHITENING_PRBS` (3360 bits)) and `link.json` (callsign
pack/unpack, `crc16`, `pack_packet`/`unpack_packet` for every PacketType at sizes
6, 42, 63; byte strings are lowercase hex).

## Receiver cases: `rx_<case>.wav` + `rx_<case>.json`

WAV: 8 kHz mono 16-bit PCM, centre 1500 Hz. Built like `tools tx` (plan_broadcast,
`_write_plans`, 0.5 s silence each side, peak 0.9, 48 kHz file read back and
resampled to 8 kHz) and then, as `tools sim`, passed through
`sim.channel.simulate` and renormalised to peak 0.9 (written at 8 kHz directly).
The expected values come from decoding that very WAV file in the `tools rx`
way: `read_audio` -> `to_modem_rate` -> `FrameReceiver(1500).feed` in 1-second
chunks -> `flush` -> `TransferReceiver`.

JSON: `profile`, `channel`, `snr_db`, `freq_hz`, `ppm`, `seed`, `frames_transmitted`,
`plan_frames_total`, `webp_len`, `webp_sha256`, and `rx`:
`frame_count`, `frames_all_payloads_ok`, `frames` (each: `profile`, `frame_class`,
`snr_db`, `freq_offset_hz`, `start_sample`, `payloads_ok`, `payloads_hex` with
null for a failed codeword), `headers`, `pictures` (`transfer_id`, `webp_hex`),
`picture_hex` (first decoded WebP or null).

Cases:
- `rx_clean`, `rx_good` (12 dB), `rx_moderate` (15 dB), `rx_poor` (18 dB),
  `rx_offset20` (AWGN 15 dB, +20 Hz), `rx_ppm100` (AWGN 15 dB, +100 ppm): STANDARD,
  whole plan (28 frames), picture decodes in all of them.
- `rx_awgn_<PROFILE>_<snr>`: AWGN sweep, 5 SNRs at 0.5 dB steps around each
  profile's empirical ~50 % frame-success point (`snr` tag: `m` negative, `p`
  positive, `p` for the decimal point, e.g. `m5p5` = -5.5 dB). Each file holds the
  first 20 frames of the plan (whole plan if shorter: HYPER 11, QAM32 9), so the
  picture is usually not complete; compare frame counts and per-frame fields.

Sweep noise: all 5 files of one profile use the same noise seed (400 + profile id),
so the noise realisation is identical and only its scale changes with the SNR; the
Python counts are then monotone in SNR (checked).

Parity metric: `rx.frames_all_payloads_ok` (frames whose codewords all decoded, i.e.
every `payloads_ok` entry true) is the metric to compare. `rx.frame_count` also
counts frames with some failed codewords, and a spurious detection can add to it, so
do not use it for parity. Rule supported: for every sweep point s, the Rust
all-payloads-OK count at s must be >= the Python count at s - 0.5 dB (same file
series, same noise realisation); for the clean/channel cases the decoded picture
(`picture_hex`) must match byte for byte.

Empirical 50 % points (dB in 2500 Hz; `make_golden.py find50`): ROBUST -8.5,
STANDARD -5.5, FAST -3.0, HYPER +3.5, PSK8 -2.5, QAM32 +6.5. Frame success there
means all codewords of a transmitted frame decoded (16 frames x 3 noise seeds,
6 bisection steps); the ROBUST curve is noisy at 20 frames.
