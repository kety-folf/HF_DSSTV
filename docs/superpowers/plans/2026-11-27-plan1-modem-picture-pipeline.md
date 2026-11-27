# HF_DSSTV Plan 1 — Headless Modem + Picture Pipeline Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn a picture into ≤500 Hz OFDM/LDPC audio (WAV), pass it through a simulated HF channel, and decode it back to the identical picture — all from the command line.

**Architecture:** Pure-Python/numpy layers with no UI or radio: `modem` (OFDM, LDPC, sync), `link` (packets, CRC, callsigns, frame header code), `picture` (WebP, thumbnails, RaptorQ fountain, broadcast transfer assembly), `sim` (AWGN + Watterson channel), `audio` (resampling, WAV), and a CLI in `tools`. Later plans add sessions/ARQ, rig control, live audio (Plan 2) and the Qt app (Plan 3) on top of these interfaces.

**Tech Stack:** Python 3.12, numpy, scipy, Pillow (WebP), raptorq (PyPI), soundfile, pytest.

**Spec:** `docs/superpowers/specs/2026-11-27-hf-dsstv-design.md` (read §6–§8 and §13 before starting).

## Global Constraints

- Python ≥3.11 (dev machine has 3.12). Windows and Linux; no OS-specific code in this plan.
- Internal sample rate 8000 Hz; WAV output 48000 Hz mono 16-bit.
- Occupied bandwidth ≤500 Hz at −26 dB relative to peak.
- **REVISED by controller ruling after the Task 6 spike (spec §6 updated):** FFT 320, guard 104 (first 72 = sin² taper, cyclic postfix of 72 overlap-added), symbol 424 samples (53 ms), 16 carriers at 25 Hz spacing on bins c−8…c+7 with c = round(centre/25) (default 52–67), the two outer carriers at −6 dB (amplitude 0.526 vs 1.05, unit mean power), default audio centre 1500 Hz.
- Frame = 58 symbols: `[Preamble×2][Header×2][(Pilot + 4 Data)×10][Pilot + 2 Data][Pilot]`; 42 data symbols × 16 carriers = 672 cells. Header = 32 cells. PILOT_SEQ and REF_SEQ have 16 values; SC_SEQ has 8 values on even bins (time repeat period 160).
- (Original values, superseded: FFT 256, CP 48, 14 carriers, 61-symbol frame.)
- LDPC n = 672 (IEEE 802.11ad QC family, Z = 42). Rates used: 1/2 and 3/4.
- Profiles: ROBUST = BPSK r1/2, 1 codeword/frame; STANDARD = QPSK r1/2, 2 codewords/frame (default); FAST = QPSK r3/4, 2 codewords/frame.
- Packet = `type(1) | transfer_id(1) | index(2) | payload | CRC-16(2)`, exactly filling a codeword's info bytes (42 bytes at r1/2, 63 bytes at r3/4).
- Callsigns: up to 10 chars, charset `A–Z 0–9 /`, uppercase-normalised.
- Image codec WebP. Presets 160×120, 320×240 (default), 640×480, and "Keep original size" (native size/aspect, no crop or stretch). Thumbnail ≈40×30, ≤300 bytes.
- Broadcast redundancy default 25% (0–100%). Compact header every 8 frames; thumbnail resent once at the halfway point.
- SNR always means signal power over noise power in a 2500 Hz bandwidth.
- No macOS-specific work; don't block it either.

## Review Focus

1. **MMSSTV 32-bit BMPs** (e.g. `Stock` images, 320×256, alpha byte = 0) must load as opaque RGB, not black/transparent. Test in Task 9.
2. **Portable/lowercase callsigns** such as `zl4dog/p` normalise to `ZL4DOG/P`. 11+ chars or other characters raise `ValueError` rather than being silently truncated. Test in Task 3.
3. **Back-to-back frames and a WAV that ends mid-frame:** both frames decode and the truncated tail neither crashes nor yields a false frame. Test in Task 8.
4. **Large phone photo with EXIF rotation + "Keep original size":** upright, and scaled to fit within 640×496 (Claude's cap) instead of sending a huge image. Test in Task 9.
5. **Receiving a 44.1 kHz stereo WAV** (what most recorders produce) still decodes. Test in Task 12.

---

### Task 1: Project scaffold and modem parameters

**Prerequisite (operator):** install Git for Windows. Then, in `HF_DSSTV`: `git init`.

**Files:**
- Create: `pyproject.toml`, `.gitignore`, `hf_dsstv/__init__.py`, `hf_dsstv/modem/__init__.py`, `hf_dsstv/modem/params.py`
- Test: `tests/modem/test_params.py`

**Interfaces:**
- Produces (in `hf_dsstv.modem.params`):
  - Constants `FS=8000`, `NFFT=256`, `NCP=48`, `NSYM=304`, `NCARRIERS=14`, `CARRIER_SPACING_HZ=31.25`, `DEFAULT_CENTER_HZ=1500.0`, `FRAME_SYMBOLS=61`, `DATA_SYMBOLS=48`, `DATA_CELLS=672`, `LDPC_N=672`, `HEADER_CELLS=28`.
  - `PILOT_SEQ: np.ndarray` (14 values of ±1), `REF_SEQ: np.ndarray` (14 values of ±1), `SC_SEQ: np.ndarray` (7 values of ±1, placed on even-offset carriers). These are fixed literals, written out in the file.
  - `symbol_layout() -> list[str]`: 61 entries, each one of `"preamble_sc"`, `"preamble_ref"`, `"header"`, `"pilot"`, `"data"`.
  - `carrier_bins(center_hz: float = DEFAULT_CENTER_HZ) -> np.ndarray`: 14 consecutive FFT bin indices `c-7 … c+6`, where `c = round(center_hz / 31.25)`.
  - `@dataclass(frozen=True) class Profile`: `id: int, name: str, bits_per_cell: int, ldpc_rate: str, codewords_per_frame: int`, with properties `info_bits_per_codeword` (336 for "1/2", 504 for "3/4"), `info_bytes_per_codeword` (42 / 63) and `info_bits_per_frame`.
  - `PROFILES: dict[str, Profile]` = ROBUST(0, 1, "1/2", 1), STANDARD(1, 2, "1/2", 2), FAST(2, 2, "3/4", 2). `PROFILE_BY_ID: dict[int, Profile]`.

- [ ] **Step 1: Write `pyproject.toml`** with dependencies `numpy`, `scipy`, `Pillow`, `raptorq`, `soundfile` and dev extra `pytest`. Run `python -m venv .venv`, activate it, then `pip install -e .[dev]`. Record the exact installed versions as `==` pins in `pyproject.toml`.
- [ ] **Step 2: Write the failing tests**

```python
from hf_dsstv.modem import params as p

def test_derived_timing():
    assert p.NSYM == p.NFFT + p.NCP == 304
    assert p.NSYM / p.FS == 0.038
    assert p.FS / p.NFFT == p.CARRIER_SPACING_HZ

def test_layout():
    lay = p.symbol_layout()
    assert len(lay) == p.FRAME_SYMBOLS == 61
    assert lay[:4] == ["preamble_sc", "preamble_ref", "header", "header"]
    assert lay.count("data") == 48 and lay.count("pilot") == 9
    assert lay[4] == "pilot" and lay[-1] == "pilot"
    assert lay.count("data") * p.NCARRIERS == p.DATA_CELLS

def test_carriers_default():
    b = p.carrier_bins()
    assert len(b) == 14 and list(b) == list(range(41, 55))
    assert (b[-1] - b[0] + 1) * p.CARRIER_SPACING_HZ <= 500

def test_profiles():
    s = p.PROFILES["STANDARD"]
    assert s.info_bits_per_codeword == 336 and s.info_bytes_per_codeword == 42
    assert s.info_bits_per_frame == 672
    assert p.PROFILES["FAST"].info_bits_per_frame == 1008
    assert p.PROFILES["ROBUST"].info_bits_per_frame == 336
    for prof in p.PROFILES.values():
        assert prof.bits_per_cell * p.DATA_CELLS == prof.codewords_per_frame * p.LDPC_N
    assert set(map(abs, p.PILOT_SEQ)) == {1} and len(p.PILOT_SEQ) == 14
```

- [ ] **Step 3: Run** `pytest tests/modem/test_params.py -v` — expect FAIL (module missing).
- [ ] **Step 4: Implement `params.py`** to the interface above.
- [ ] **Step 5: Run** the tests — expect PASS.
- [ ] **Step 6: Commit** `feat: project scaffold and modem parameters`.

---

### Task 2: LDPC (802.11ad, n=672, rates 1/2 and 3/4)

**Files:**
- Create: `hf_dsstv/modem/ldpc_tables.py` (base matrices as data), `hf_dsstv/modem/ldpc.py`
- Test: `tests/modem/test_ldpc.py`

**Interfaces:**
- Produces: `class LdpcCode` with `__init__(self, rate: str)` (`"1/2"` or `"3/4"`), attributes `n: int = 672` and `k: int` (336 / 504), plus:
  - `encode(info: np.ndarray) -> np.ndarray` (uint8 bits, length k → n, systematic: first k bits = info)
  - `decode(llr: np.ndarray, max_iter: int = 50) -> tuple[np.ndarray, bool]` → (k info bits, parity check satisfied)
- LLR convention, used everywhere: **positive LLR = bit 0**.

- [ ] **Step 1: Write the failing tests**

```python
import numpy as np
from hf_dsstv.modem.ldpc import LdpcCode

def bpsk_llr(cw, ebn0_db, rate, rng):
    x = 1.0 - 2.0 * cw
    sigma2 = 1 / (2 * rate * 10 ** (ebn0_db / 10))
    y = x + rng.normal(0, np.sqrt(sigma2), x.size)
    return 2 * y / sigma2

@pytest.mark.parametrize("rate,k", [("1/2", 336), ("3/4", 504)])
def test_codeword_valid(rate, k):
    c = LdpcCode(rate); rng = np.random.default_rng(1)
    info = rng.integers(0, 2, k, dtype=np.uint8)
    cw = c.encode(info)
    assert cw.shape == (672,) and np.array_equal(cw[:k], info)
    assert not (c.H @ cw % 2).any()

@pytest.mark.parametrize("rate", ["1/2", "3/4"])
def test_decode_noiseless(rate):
    c = LdpcCode(rate); info = np.random.default_rng(2).integers(0, 2, c.k, dtype=np.uint8)
    out, ok = c.decode(10.0 * (1 - 2.0 * c.encode(info)))
    assert ok and np.array_equal(out, info)

def test_rate_half_awgn_fer():
    c = LdpcCode("1/2"); rng = np.random.default_rng(3); fails = 0
    for _ in range(200):
        info = rng.integers(0, 2, c.k, dtype=np.uint8)
        out, ok = c.decode(bpsk_llr(c.encode(info), 2.5, 0.5, rng))
        fails += (not ok) or (not np.array_equal(out, info))
    assert fails / 200 < 0.05
```

- [ ] **Step 2: Run** — expect FAIL.
- [ ] **Step 3: Write `ldpc_tables.py`.** Copy the 802.11ad rate-1/2 (8×16) and rate-3/4 (4×16) base matrices, Z = 42 (shift values, −1 = zero block), from IEEE 802.11ad-2012 §21.6.7.2. Cross-check them against a reputable open implementation (e.g. AFF3CT or MATLAB's `dmgLDPC` documentation). Write the source used in a comment.
- [ ] **Step 4: Implement `ldpc.py`.** Expand H as a scipy sparse matrix. Encode with a dense systematic generator from GF(2) Gaussian elimination, computed once per rate and cached. Decode with layered normalised min-sum (α = 0.75), stopping early when the syndrome is zero.
- [ ] **Step 5: Run** — expect PASS. If the FER test fails, check the tables before tuning α.
- [ ] **Step 6: Commit** `feat: 802.11ad LDPC n=672 encoder/decoder`.

---

### Task 3: Link layer — CRC, callsigns, packets

**Files:**
- Create: `hf_dsstv/link/__init__.py`, `hf_dsstv/link/crc.py`, `hf_dsstv/link/callsign.py`, `hf_dsstv/link/packets.py`
- Test: `tests/link/test_packets.py`

**Interfaces:**
- `crc16(data: bytes) -> int` — CRC-16/CCITT-FALSE (poly 0x1021, init 0xFFFF, no reflection, xorout 0).
- `normalize_callsign(s: str) -> str` (strip, uppercase, validate `^[A-Z0-9/]{1,10}$`, else `ValueError`; the special value `"CQ"` is allowed).
- `pack_callsign(s: str) -> bytes` (8 bytes: 10 chars × 6 bits, charset index `" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/"`, space-padded) / `unpack_callsign(b: bytes) -> str` (trailing spaces stripped).
- `class PacketType(IntEnum)`: `IMAGE_HEADER=1, DATA=2, CONNECT=3, ACCEPT=4, ACK=5, DISCONNECT=6, COMPACT_HEADER=7`.
- `@dataclass class Packet`: `ptype: PacketType, transfer_id: int, index: int, payload: bytes`.
- `PACKET_OVERHEAD = 6`
- `pack_packet(pkt: Packet, size: int) -> bytes` (zero-pads the payload to `size - 6`; `ValueError` if the payload is too long).
- `unpack_packet(data: bytes) -> Packet | None` (`None` on CRC mismatch or unknown type; the payload keeps its padding).

- [ ] **Step 1: Write the failing tests**

```python
def test_crc_check_value():
    assert crc16(b"123456789") == 0x29B1

def test_callsign_normalise_and_pack():
    assert normalize_callsign(" zl4dog/p ") == "ZL4DOG/P"
    assert unpack_callsign(pack_callsign("ZL4DOG/P")) == "ZL4DOG/P"
    assert len(pack_callsign("ZL4DOG")) == 8
    for bad in ["ZL4DOGXXXXX", "ZL4-DOG", ""]:
        with pytest.raises(ValueError): normalize_callsign(bad)

def test_packet_roundtrip_and_crc():
    pkt = Packet(PacketType.DATA, 7, 513, b"hello")
    raw = pack_packet(pkt, 42)
    assert len(raw) == 42
    back = unpack_packet(raw)
    assert back.ptype == PacketType.DATA and back.transfer_id == 7 and back.index == 513
    assert back.payload[:5] == b"hello" and len(back.payload) == 36
    corrupt = bytearray(raw); corrupt[10] ^= 1
    assert unpack_packet(bytes(corrupt)) is None
    with pytest.raises(ValueError): pack_packet(Packet(PacketType.DATA, 0, 0, b"x" * 37), 42)
```

- [ ] **Step 2: Run** — FAIL. **Step 3: Implement.** **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** `feat: link layer packets, CRC-16, callsign packing`.

---

### Task 4: Frame header code

**Files:**
- Create: `hf_dsstv/link/frame_header.py`
- Test: `tests/link/test_frame_header.py`

**Interfaces:**
- `class FrameClass(IntEnum)`: `DATA=0, CONTROL=1, HEADER=2` (3 is reserved).
- `encode_header(profile_id: int, frame_class: FrameClass) -> np.ndarray` — 28 values of ±1.0
- `decode_header(soft: np.ndarray) -> tuple[int, FrameClass, float] | None` — returns (profile_id, class, confidence), or `None` if the best correlation is below threshold or decodes to an invalid id/class.

Code construction (fixed): 4 info bits `v = profile_id*4 + frame_class` (profile_id in 0–3). Codeword = row `v` of the Sylvester Hadamard matrix of order 32, truncated to its first 28 columns. Decode with ML: correlate against all 16 rows and take the best. Confidence = best correlation / (‖soft‖·√28). Threshold 0.5.

- [ ] **Step 1: Write the failing tests**

```python
def test_header_roundtrip_all():
    for pid in range(3):
        for fc in FrameClass:
            assert decode_header(encode_header(pid, fc))[:2] == (pid, fc)

def test_header_survives_noise():
    rng = np.random.default_rng(4); ok = 0
    for _ in range(500):
        x = encode_header(1, FrameClass.DATA) + rng.normal(0, 1.0, 28)
        r = decode_header(x); ok += r is not None and r[:2] == (1, FrameClass.DATA)
    assert ok / 500 > 0.98

def test_header_rejects_noise():
    rng = np.random.default_rng(5)
    rejects = sum(decode_header(rng.normal(0, 1, 28)) is None for _ in range(500))
    assert rejects / 500 > 0.9
```

- [ ] **Step 2–4:** FAIL → implement → PASS. If the rejection test fails, adjust only the threshold, and write the value chosen in the code.
- [ ] **Step 5: Commit** `feat: frame header Hadamard code`.

---

### Task 5: Mapping and interleaving

**Files:**
- Create: `hf_dsstv/modem/mapping.py`, `hf_dsstv/modem/interleave.py`
- Test: `tests/modem/test_mapping.py`

**Interfaces:**
- `map_bits(bits: np.ndarray, bits_per_cell: int) -> np.ndarray` (complex). BPSK: 0→+1, 1→−1. Gray QPSK: (b0,b1) → ((1−2b0) + j(1−2b1))/√2.
- `demap_llr(cells: np.ndarray, noise_var: np.ndarray | float, bits_per_cell: int) -> np.ndarray` — the exact LLRs for these mappings (BPSK `4·Re/N0`-style; QPSK per-axis `2√2·Re/σ²`, `2√2·Im/σ²`). `noise_var` is the complex noise variance per cell.
- `interleave(bits: np.ndarray) -> np.ndarray` / `deinterleave(x: np.ndarray) -> np.ndarray`: output position `(i * 241) mod N` gets input bit `i`, where `N = len(bits)` (672 or 1344). `deinterleave` works the same way on LLR arrays.

- [ ] **Step 1: Write the failing tests:** map→demap at high SNR recovers bits for both modes; LLR sign matches bits; `deinterleave(interleave(x)) == x` for N = 672 and 1344; bits adjacent in the input are ≥14 positions apart after interleaving (so they land on different symbols).
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: BPSK/QPSK mapping, LLR demap, interleaver`.

---

### Task 6: OFDM transmitter and spectrum test

**Files:**
- Create: `hf_dsstv/modem/ofdm_tx.py`
- Test: `tests/modem/test_ofdm_tx.py`

**Interfaces:**
- Consumes: `params`, `mapping.map_bits`, `frame_header.encode_header`.
- Produces: `modulate_frame(profile: Profile, frame_class: FrameClass, coded_bits: np.ndarray, center_hz: float = DEFAULT_CENTER_HZ) -> np.ndarray`. `coded_bits` is the already-interleaved concatenation of the frame's codewords (`profile.codewords_per_frame * 672` bits). Output is float32 at 8 kHz. Length is `61*304 + 2*RAMP`, with `RAMP = 16` samples of raised-cosine fade-in and fade-out. RMS is normalised to 0.25.
- Symbol construction: put the cells into FFT bins `carrier_bins(center_hz)`, mirror them for a real signal, IFFT 256, prepend the 48-sample CP. Neighbouring symbols overlap by `RAMP` samples using raised-cosine windows on a cyclic extension, which keeps the bandwidth low. The `preamble_sc` symbol puts `SC_SEQ` on carriers 0, 2, 4, … of the 14 (relative index), with zeros on the odd ones. The time signal then repeats with period 128 for Schmidl–Cox. `preamble_ref` uses `REF_SEQ`, `pilot` uses `PILOT_SEQ`, and `header` symbols carry the 28 header values (14 per symbol, BPSK). Data cells fill data symbols in time order, carrier by carrier.

- [ ] **Step 1: Write the failing tests**

```python
def test_frame_length_and_level():
    prof = PROFILES["STANDARD"]; bits = np.zeros(1344, np.uint8)
    x = modulate_frame(prof, FrameClass.DATA, bits)
    assert x.dtype == np.float32 and len(x) == 61 * 304 + 32
    assert abs(np.sqrt(np.mean(x[100:-100] ** 2)) - 0.25) < 0.02

def test_occupied_bandwidth_under_500hz():
    rng = np.random.default_rng(6); prof = PROFILES["STANDARD"]
    x = np.concatenate([modulate_frame(prof, FrameClass.DATA, rng.integers(0, 2, 1344, dtype=np.uint8)) for _ in range(4)])
    f, pxx = scipy.signal.welch(x, fs=8000, nperseg=4096)
    above = f[pxx >= pxx.max() * 10 ** (-26 / 10)]
    assert above.max() - above.min() <= 500
    assert 1200 < above.min() and above.max() < 1800
```

- [ ] **Step 2–4:** FAIL → implement → PASS. If the bandwidth test fails, lengthen `RAMP`. Don't drop carriers.
- [ ] **Step 5: Commit** `feat: OFDM frame transmitter`.

---

### Task 7: HF channel simulator and audio resampling

**Files:**
- Create: `hf_dsstv/sim/__init__.py`, `hf_dsstv/sim/channel.py`, `hf_dsstv/audio/__init__.py`, `hf_dsstv/audio/resample.py`
- Test: `tests/sim/test_channel.py`, `tests/audio/test_resample.py`

**Interfaces:**
- `add_awgn(x: np.ndarray, snr_db: float, rng) -> np.ndarray`. SNR is measured in 2500 Hz: noise power = `P_signal / 10**(snr/10) * (4000/2500)`.
- `watterson(x: np.ndarray, profile: str, rng, fs: int = 8000) -> np.ndarray` — `"good"` (0.5 ms, 0.1 Hz), `"moderate"` (1 ms, 0.5 Hz), `"poor"` (2 ms, 1 Hz): two equal-power paths, each with an independent complex Gaussian tap whose Doppler spread is Gaussian with the given 2σ value. Run on the analytic signal (Hilbert transform) and return the real part. Output power is normalised to match the input.
- `apply_offset(x: np.ndarray, freq_hz: float, ppm: float, fs: int = 8000) -> np.ndarray` — frequency shift on the analytic signal, plus resampling by `1 + ppm*1e-6`.
- `simulate(x, snr_db, channel: str = "awgn", freq_hz=0.0, ppm=0.0, seed=0) -> np.ndarray` — offset, then fading (unless `"awgn"`), then AWGN.
- `to_modem_rate(x: np.ndarray, rate: int) -> np.ndarray` (any rate, mono or stereo → mono 8 kHz float32, via `resample_poly`) and `from_modem_rate(x: np.ndarray, rate: int = 48000) -> np.ndarray`.

- [ ] **Step 1: Write the failing tests:**
  - Measured SNR from `add_awgn` is within ±0.5 dB of the request, measured by band-limiting the noise to 2500 Hz.
  - `watterson("moderate")` keeps power within ±1 dB averaged over 60 s, and its output envelope fades (min/max of a 1 s RMS series < 0.3).
  - `apply_offset(…, 50, 0)` moves a 1500 Hz tone to 1550 ± 1 Hz.
  - 44.1 kHz stereo → `to_modem_rate` gives length ≈ `n*8000/44100` (±2) and keeps a 1500 Hz tone.
  - `from_modem_rate(to_modem_rate(x, 48000))` preserves a tone.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: HF channel simulator and resampling`.

---

### Task 8: OFDM receiver and frame layer

**Files:**
- Create: `hf_dsstv/modem/sync.py`, `hf_dsstv/modem/ofdm_rx.py`, `hf_dsstv/modem/frames.py`
- Test: `tests/modem/test_rx.py`, `tests/modem/test_frames.py`, `tests/modem/test_performance.py`

**Interfaces:**
- `frames.build_frame(profile: Profile, frame_class: FrameClass, payloads: list[bytes], center_hz: float = 1500.0) -> np.ndarray`: payloads (each `profile.info_bytes_per_codeword` long, `len == codewords_per_frame`) → bits (MSB first) → LDPC encode → concatenate → interleave → `modulate_frame`.
- `@dataclass class DecodedFrame`: `profile: Profile, frame_class: FrameClass, payloads: list[bytes | None], snr_db: float, freq_offset_hz: float, start_sample: int`. A payload is `None` when its LDPC decode didn't converge.
- `class FrameReceiver`: `__init__(self, center_hz: float = 1500.0)`, `feed(self, samples: np.ndarray) -> list[DecodedFrame]` (streaming: any chunk size, keeps internal state, never returns the same frame twice), and `flush(self) -> list[DecodedFrame]` (end of input: decode anything complete; discard partial frames).
- Receiver method (`sync.py` + `ofdm_rx.py`):
  - Schmidl–Cox timing metric on the 128-sample repeat, searching ±60 Hz.
  - Coarse frequency offset from the SC phase, refined by `preamble_ref`.
  - Channel estimate per pilot row (pilot ÷ `PILOT_SEQ`), linearly interpolated in time between pilot rows, then 3-tap smoothed in frequency.
  - Per-symbol common-phase tracking from pilots. Sample-clock drift corrected by resampling the frame according to the phase slope across pilots.
  - Noise variance from pilot residuals, giving per-cell LLRs via `demap_llr`, then `deinterleave`, then `LdpcCode.decode`.
  - Header decoded first: frames with `decode_header → None` are dropped.
  - `snr_db` reported in 2500 Hz terms.

- [ ] **Step 1: Write the failing tests (`test_frames.py`, `test_rx.py`)**

```python
def payloads(prof, seed):
    rng = np.random.default_rng(seed)
    return [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8)) for _ in range(prof.codewords_per_frame)]

@pytest.mark.parametrize("name", ["ROBUST", "STANDARD", "FAST"])
def test_clean_loopback(name):
    prof = PROFILES[name]; pl = payloads(prof, 1)
    x = np.concatenate([np.zeros(4000, np.float32), build_frame(prof, FrameClass.DATA, pl), np.zeros(4000, np.float32)])
    out = decode_all(x)
    assert len(out) == 1 and out[0].profile == prof and out[0].payloads == pl

def test_offset_and_drift():
    prof = PROFILES["STANDARD"]; pl = payloads(prof, 2)
    y = simulate(np.concatenate([np.zeros(4000), build_frame(prof, FrameClass.DATA, pl), np.zeros(4000)]), 30, freq_hz=50, ppm=100)
    out = decode_all(y)
    assert len(out) == 1 and out[0].payloads == pl and abs(out[0].freq_offset_hz - 50) < 2

def test_back_to_back_and_truncated_tail():   # Review Focus 3
    prof = PROFILES["STANDARD"]; a, b = payloads(prof, 3), payloads(prof, 4)
    fa, fb = build_frame(prof, FrameClass.DATA, a), build_frame(prof, FrameClass.DATA, b)
    x = np.concatenate([np.zeros(2000), fa, fb, fb[: len(fb) // 2]])
    out = decode_all(add_awgn(x, 25, np.random.default_rng(0)))
    assert [f.payloads for f in out] == [a, b]

def test_streaming_chunks_equal_whole():
    # feed the same signal in 1000-sample chunks; results identical to one feed()
    ...

def test_noise_only_no_false_frames():
    rng = np.random.default_rng(9)
    assert decode_all(rng.normal(0, 0.1, 8000 * 120)) == []
```

`decode_all(x)` is a test helper: one `FrameReceiver`, `feed(x)` then `flush()`. Fill in the body of `test_streaming_chunks_equal_whole` as described in its comment.

- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement** `sync.py`, `ofdm_rx.py`, `frames.py`.
- [ ] **Step 4: Run** — PASS.
- [ ] **Step 5: Write `test_performance.py`** (marked `@pytest.mark.perf`, excluded from the default run via `pyproject` `addopts = -m "not perf"`). Over 100 frames, measure the share of frames with all payloads correct:
  - ROBUST at 0 dB AWGN ≥ 0.90 and at +6 dB CCIR moderate ≥ 0.90
  - STANDARD at +4 dB AWGN ≥ 0.90 and at +10 dB CCIR moderate ≥ 0.90

  Print the measured rates at a sweep of SNRs (−4 to +14 dB, 2 dB steps) for each profile/channel, and save the table to `docs/perf/plan1-baseline.md`.
- [ ] **Step 6: Run** `pytest -m perf -v -s`. If a target is missed, first check the receiver for bugs (sync, channel estimation, LLR scaling). If the target still can't be met, record the measured values in `docs/perf/plan1-baseline.md`, mark that test `xfail` with the measured number, and flag it in the task report. The spec says these targets are to be refined, so a miss is reported, not hidden.
- [ ] **Step 7: Commit** `feat: OFDM receiver, frame layer, performance baseline`.

---

### Task 9: Picture preparation (WebP, presets, thumbnail, MMSSTV BMPs)

**Files:**
- Create: `hf_dsstv/picture/__init__.py`, `hf_dsstv/picture/compress.py`
- Test: `tests/picture/test_compress.py`, fixtures created inside the tests (no binary files committed)

**Interfaces:**
- `class SizePreset(Enum)`: `SMALL=(160,120)`, `QVGA=(320,240)`, `VGA=(640,480)`, `ORIGINAL=None`.
- `MAX_ORIGINAL = (640, 496)`
- `load_image(path: str | Path) -> PIL.Image.Image`: returns RGB. Applies `ImageOps.exif_transpose`. For 4-channel BMPs whose alpha channel is all 0, ignores alpha (treats as opaque). Other RGBA images are composited onto black.
- `prepare_image(img, preset: SizePreset) -> Image`:
  - ORIGINAL: unchanged if it fits within `MAX_ORIGINAL`, otherwise scaled down to fit, keeping aspect.
  - Other presets: fit within the preset keeping aspect, then pad to the exact size with black (no crop or stretch).
- `compress_webp(img, quality: int) -> bytes` (quality 1–100, lossy, `method=6`).
- `make_thumbnail(img) -> bytes`: fit within 40×30. Try WebP quality 50, 40 … 5 and return the first ≤300 bytes (always ≤300; at worst quality 5).

- [ ] **Step 1: Write the failing tests**

```python
def test_mmsstv_32bit_bmp_with_zero_alpha(tmp_path):   # Review Focus 1
    arr = np.zeros((256, 320, 4), np.uint8); arr[..., 0] = 200; arr[..., 3] = 0
    p = tmp_path / "stock.bmp"; Image.fromarray(arr, "RGBA").save(p)
    img = load_image(p)
    assert img.mode == "RGB" and img.size == (320, 256) and img.getpixel((10, 10))[0] == 200

def test_original_keeps_mmsstv_size():
    img = Image.new("RGB", (320, 256), "blue")
    assert prepare_image(img, SizePreset.ORIGINAL).size == (320, 256)

def test_large_rotated_photo_original(tmp_path):     # Review Focus 4
    img = Image.new("RGB", (4000, 3000), "green"); exif = img.getexif(); exif[0x0112] = 6
    p = tmp_path / "phone.jpg"; img.save(p, exif=exif)
    out = prepare_image(load_image(p), SizePreset.ORIGINAL)
    assert out.size[0] <= 640 and out.size[1] <= 496 and out.size[1] > out.size[0]   # upright portrait

def test_preset_pads_not_crops():
    out = prepare_image(Image.new("RGB", (320, 256), "red"), SizePreset.QVGA)
    assert out.size == (320, 240) and out.getpixel((0, 120)) == (0, 0, 0)

def test_thumbnail_size_cap():
    noisy = Image.fromarray(np.random.default_rng(0).integers(0, 256, (240, 320, 3), dtype=np.uint8))
    assert len(make_thumbnail(noisy)) <= 300

def test_qvga_webp_budget():
    # a photo-like gradient at quality 60 should land near the spec's ~5 KB budget
    ...
```

Fill in `test_qvga_webp_budget` as its comment says: generate a smooth gradient plus mild noise at 320×240 and assert `2_000 < len(compress_webp(img, 60)) < 12_000`.

- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: picture loading, presets, WebP, thumbnails`.

---

### Task 10: Fountain code wrapper (RaptorQ)

**Files:**
- Create: `hf_dsstv/picture/fountain.py`
- Test: `tests/picture/test_fountain.py`

**Interfaces:**
- `symbol_size(profile: Profile) -> int`: the largest multiple of 8 such that `symbol_size + 4 ≤ profile.info_bytes_per_codeword - PACKET_OVERHEAD`. That gives 32 for r1/2 (36 available) and 56 for r3/4 (57 available).
- `class FountainEncoder`: `__init__(self, data: bytes, symbol_size: int)`, property `k: int` (source symbols), `packet(esi_order_index: int) -> bytes`. Returns the `i`-th serialized RaptorQ packet (4-byte payload id + symbol): the first `k` are source packets, and later ones are repair. Must support at least `i < 4*k`; generate the pool lazily or up front, as the library allows.
- `class FountainDecoder`: `__init__(self, transfer_length: int, symbol_size: int)`, `add(packet: bytes) -> bytes | None` (the full data once decodable, otherwise `None`; duplicate packets are harmless), property `received: int`.
- Use the `raptorq` PyPI package. **First step:** check its installed API in a Python REPL (`help(raptorq.Encoder)`). Use `with_defaults(data, mtu=symbol_size + 4)` for both encoder and decoder, so the decoder can be built from only (length, symbol_size). Check the library produces one source block for ≤64 KB; if not, set the parameters explicitly so it does.

- [ ] **Step 1: Write the failing tests:**
  - Round trip with 20% of packets dropped at random from the first `1.5*k`.
  - Decode succeeds from repair-only packets (indices `k … 2.2k`).
  - `symbol_size(STANDARD) == 32` and `symbol_size(FAST) == 56`.
  - For 5000 bytes at 32-byte symbols, `k == 157`.
  - Feeding the same packet twice doesn't break decoding.
- [ ] **Step 2–4:** FAIL → implement → PASS. Pin the `raptorq` version in `pyproject.toml`.
- [ ] **Step 5: Commit** `feat: RaptorQ fountain wrapper`.

---

### Task 11: Broadcast transfer assembly and reception (headless)

**Files:**
- Create: `hf_dsstv/picture/transfer.py`
- Test: `tests/picture/test_transfer.py`

**Interfaces:**
- `@dataclass class ImageHeader`: `from_call: str, to_call: str` (`"CQ"` for broadcast), `transfer_id: int, profile_id: int, width: int, height: int, length: int, thumbnail: bytes = b""`. Codec is always WebP in v1, as codec byte 1.
- Compact header payload (25 bytes, one packet, type COMPACT_HEADER): `pack_callsign(from)(8) | pack_callsign(to)(8) | codec(1) | width(2) | height(2) | length(4)`, big-endian. `profile_id` comes from the frame header, so it isn't repeated here.
- Full header = type IMAGE_HEADER packets. Index 0 carries the compact-header fields plus `n_parts(1) | thumb_len(2)`; indices 1… carry the thumbnail bytes in order.
- `plan_broadcast(image_bytes: bytes, header: ImageHeader, redundancy: float = 0.25) -> list[tuple[FrameClass, list[bytes]]]`: returns the frame-by-frame packet bytes for `frames.build_frame`, using the header's profile. Order:
  1. full header frames (`FrameClass.HEADER`)
  2. data frames (`FrameClass.DATA`) carrying `ceil(k*(1+redundancy))` fountain packets as `DATA` packets with `index` = packet order number
  3. after every 8 data frames, one `HEADER`-class frame holding the compact header. On 2-codeword profiles, the second slot carries the next DATA packet.
  4. full header again once, after half of the data frames

  The last frame's spare slots are padded with extra repair packets, never empty.
- `estimate_airtime_s(n_bytes: int, header: ImageHeader, redundancy: float) -> float`: `len(plan_broadcast(...)) * 61 * 0.038`, computed without encoding. It counts the frames by the same rules, so it agrees with the real plan; test that the two agree within one frame. The send pane (Plan 3) and the CLI print this value.
- `class TransferReceiver`: `add_frame(frame: DecodedFrame) -> list[TransferEvent]`. Events are dataclasses: `HeaderReceived(header)`, `ThumbnailReceived(transfer_id, webp: bytes)`, `Progress(transfer_id, received: int, k: int)`, `ImageComplete(transfer_id, header, webp: bytes)`.
  - DATA packets arriving before any header are buffered (up to 2000 packets per transfer_id), then replayed once a header gives length and profile.
  - Transfers are kept apart by (from_call, transfer_id).

- [ ] **Step 1: Write the failing tests**

```python
def run_plan(frames_plan, prof, drop=0.0, seed=0):
    rng = np.random.default_rng(seed); rx = TransferReceiver(); events = []
    for fc, pkts in frames_plan:
        if rng.random() < drop: continue
        events += rx.add_frame(DecodedFrame(prof, fc, pkts, 20.0, 0.0, 0))
    return events

def test_broadcast_complete_with_losses():
    img = os.urandom(5000); hdr = ImageHeader("ZL4DOG", "CQ", 3, 1, 320, 240, 5000, b"t" * 200)
    plan = plan_broadcast(img, hdr, 0.25)
    ev = run_plan(plan, PROFILES["STANDARD"], drop=0.15, seed=1)
    done = [e for e in ev if isinstance(e, ImageComplete)]
    assert len(done) == 1 and done[0].webp == img and done[0].header.from_call == "ZL4DOG"

def test_late_joiner_uses_compact_header():
    img = os.urandom(5000); hdr = ImageHeader("ZL4DOG", "CQ", 4, 1, 320, 240, 5000, b"t" * 200)
    plan = plan_broadcast(img, hdr, 0.6)
    ev = run_plan(plan[6:], PROFILES["STANDARD"])          # missed the opening header
    assert any(isinstance(e, ImageComplete) and e.webp == img for e in ev)

def test_compact_header_cadence_and_thumbnail_repeat():
    plan = plan_broadcast(os.urandom(5000), ImageHeader("ZL4DOG", "CQ", 5, 1, 320, 240, 5000, b"t" * 200))
    classes = [fc for fc, _ in plan]
    # every run of DATA frames is at most 8 long, and the full header appears exactly twice
    ...

def test_airtime_in_spec_range():
    n = len(plan_broadcast(os.urandom(5000), ImageHeader("ZL4DOG", "CQ", 6, 1, 320, 240, 5000, b"t" * 250), 0.25))
    assert 2.5 * 60 < n * 61 * 0.038 < 4.5 * 60
```

Fill in the body of `test_compact_header_cadence_and_thumbnail_repeat` as its comment says. Count full headers by decoding each HEADER frame's packets with `unpack_packet` and checking for `IMAGE_HEADER` with index 0.

- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: broadcast transfer planning and reception`.

---

### Task 12: CLI tools and end-to-end test

**Files:**
- Create: `hf_dsstv/audio/wav.py`, `hf_dsstv/tools/__init__.py`, `hf_dsstv/tools/__main__.py`
- Test: `tests/tools/test_cli_e2e.py`

**Interfaces:**
- `read_audio(path) -> tuple[np.ndarray, int]` (WAV or FLAC, any rate 8000–48000, mono or stereo; anything else raises `ValueError` naming the problem) / `write_audio(path, x: np.ndarray, rate: int = 48000)` (format from the extension: `.wav` or `.flac`, 16-bit PCM, mono). Uses soundfile. This is the audio-file export/import the operator asked for (spec §12), so testing needs no radio and no second station.
- CLI (`python -m hf_dsstv.tools …`), implemented with argparse:
  - In all commands, `.wav` paths may equally be `.flac`.
  - `tx IMAGE OUT.wav --call CALL [--profile STANDARD] [--preset QVGA|SMALL|VGA|ORIGINAL] [--quality 60] [--redundancy 25] [--center 1500]`: prints byte size, k, frame count and airtime. Writes 48 kHz audio with 0.5 s of silence at the start and end.
  - `rx IN.wav OUTDIR [--center 1500]`: writes `<FROM>_<transfer_id>.webp` and `.png`, plus `<FROM>_<transfer_id>_thumb.png` when the thumbnail arrives. Also writes a `<FROM>_<transfer_id>.json` sidecar (spec §8 metadata): `from_call, to_call, transfer_id, profile, width, height, bytes, mean_snr_db, freq_offset_hz, received_utc` (frequency is added in Plan 2 once rig control exists). Prints progress lines and the final SNR.
  - `sim IN.wav OUT.wav --snr DB [--channel awgn|good|moderate|poor] [--offset HZ] [--ppm PPM] [--seed N]`
- Exit codes: 0 on success. 1 on bad input (unreadable or unsupported file, bad arguments), with a one-line message and no traceback. `rx` exits 2 if no picture completed.

- [ ] **Step 1: Write the failing tests**

```python
def test_e2e_moderate_channel(tmp_path):
    src = tmp_path / "in.png"; make_test_picture(src)            # helper: 320x240 gradient
    run(["tx", src, tmp_path / "tx.wav", "--call", "ZL4DOG", "--preset", "SMALL", "--redundancy", "40"])
    run(["sim", tmp_path / "tx.wav", tmp_path / "ch.wav", "--snr", "15", "--channel", "moderate", "--offset", "20", "--ppm", "50"])
    run(["rx", tmp_path / "ch.wav", tmp_path / "out"])
    got = list((tmp_path / "out").glob("ZL4DOG_*.webp"))
    assert len(got) == 1 and got[0].read_bytes() == expected_webp_bytes(src, "SMALL", 60)
    meta = json.loads(got[0].with_suffix(".json").read_text())
    assert meta["from_call"] == "ZL4DOG" and meta["to_call"] == "CQ" and meta["profile"] == "STANDARD"

def test_rx_accepts_44k1_stereo(tmp_path):                       # Review Focus 5
    # tx → resample tx.wav to 44.1 kHz stereo with soundfile/scipy → rx decodes the picture
    ...

@pytest.mark.parametrize("ext,rate", [(".flac", 48000), (".wav", 8000), (".wav", 11025), (".wav", 22050)])
def test_export_import_formats_and_rates(tmp_path, ext, rate):
    # tx to tx.wav → resample to `rate` and save as rec{ext} via write_audio(..., rate) → rx decodes the picture
    ...

def test_import_rejects_unsupported(tmp_path):
    (tmp_path / "x.mp3").write_bytes(b"ID3fake")
    assert run(["rx", tmp_path / "x.mp3", tmp_path / "o"], check=False) == 1   # clear error message, no traceback

def test_rx_exit_code_when_nothing_decoded(tmp_path):
    write_audio(tmp_path / "noise.wav", np.random.default_rng(0).normal(0, 0.1, 48000 * 5))
    assert run(["rx", tmp_path / "noise.wav", tmp_path / "o"], check=False) == 2
```

`run(args, check=True)` calls the CLI's `main(argv) -> int` in-process with stringified args. `expected_webp_bytes` re-runs `load_image → prepare_image → compress_webp`. Fill in `test_rx_accepts_44k1_stereo` as its comment says.

- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Manual check:** run `tx` on a real MMSSTV picture (`C:\Ham\MMSSTV\History\Hist1.bmp`, `--preset ORIGINAL`), then `sim --snr 10 --channel moderate`, then `rx`. Open the output PNG, confirm it looks right, and report the airtime printed.
- [ ] **Step 6: Run the full suite** `pytest -v`. Expect all passing. Then `pytest -m perf -s` and confirm `docs/perf/plan1-baseline.md` is current.
- [ ] **Step 7: Commit** `feat: CLI tx/rx/sim and end-to-end test`.

---

## Not in this plan (Plans 2 and 3)

- **Plan 2:** broadcast/ARQ session state machines (CONNECT/ACCEPT/ACK/DISCONNECT, auto-accept setting, 6 connect attempts, bounded retries and timeouts), a two-virtual-station loopback harness through the channel simulator that saves each over as audio files, live sound-card I/O, rig adapters (flrig, Hamlib, serial, VOX), PTT delays, segment guard with the NZART table, busy detect, CW ID.
- **Plan 3:** PySide6 app (waterfall, send/receive panes, gallery, settings, Browse MMSSTV, File → Export transmission… / Decode audio file…), PyInstaller packaging for Windows and Linux.
