import os
import random

from hf_dsstv.modem.params import PROFILES
from hf_dsstv.picture.fountain import FountainDecoder, FountainEncoder, symbol_size

STANDARD = PROFILES["STANDARD"] if "STANDARD" in PROFILES else PROFILES["standard"]
FAST = PROFILES["FAST"] if "FAST" in PROFILES else PROFILES["fast"]


def _feed(dec, packets):
    out = None
    for p in packets:
        r = dec.add(p)
        if r is not None:
            out = r
            break
    return out


def test_symbol_sizes():
    assert symbol_size(STANDARD) == 32
    # brief said 56, but 56 + 4 = 60 > 57 available; the stated rule gives 48
    assert symbol_size(FAST) == 48
    from hf_dsstv.link.packets import PACKET_OVERHEAD

    for p in PROFILES.values():
        assert symbol_size(p) + 4 + PACKET_OVERHEAD <= p.info_bytes_per_codeword


def test_k_for_5000_bytes():
    assert FountainEncoder(os.urandom(5000), 32).k == 157


def test_packet_length_and_pool():
    enc = FountainEncoder(os.urandom(5000), 32)
    for i in (0, enc.k - 1, enc.k, 4 * enc.k - 1):
        assert len(enc.packet(i)) == 36


def test_round_trip_with_20pct_loss():
    rng = random.Random(1)
    data = os.urandom(5000)
    enc = FountainEncoder(data, 32)
    idx = [i for i in range(int(1.5 * enc.k)) if rng.random() > 0.2]
    dec = FountainDecoder(len(data), 32)
    assert _feed(dec, [enc.packet(i) for i in idx]) == data
    assert dec.received > 0


def test_repair_only_decodes():
    data = os.urandom(5000)
    enc = FountainEncoder(data, 32)
    dec = FountainDecoder(len(data), 32)
    pk = [enc.packet(i) for i in range(enc.k, int(2.2 * enc.k))]
    assert _feed(dec, pk) == data


def test_fast_profile_round_trip():
    s = symbol_size(FAST)
    data = os.urandom(7001)
    enc = FountainEncoder(data, s)
    assert len(enc.packet(0)) == s + 4
    rng = random.Random(2)
    idx = [i for i in range(int(1.6 * enc.k)) if rng.random() > 0.2]
    dec = FountainDecoder(len(data), s)
    assert _feed(dec, [enc.packet(i) for i in idx]) == data


def test_duplicates_harmless():
    data = os.urandom(3000)
    enc = FountainEncoder(data, 32)
    dec = FountainDecoder(len(data), 32)
    out = None
    for i in range(enc.k + 20):
        p = enc.packet(i)
        out = dec.add(p)
        out2 = dec.add(p)
        if out is not None or out2 is not None:
            out = out or out2
            break
    assert out == data


def test_malformed_packets_ignored():
    data = os.urandom(2000)
    enc = FountainEncoder(data, 32)
    dec = FountainDecoder(len(data), 32)
    assert dec.add(b"") is None
    assert dec.add(b"\x01\x02") is None
    assert dec.add(enc.packet(0) + b"x") is None
    assert _feed(dec, [enc.packet(i) for i in range(enc.k + 30)]) == data


def test_small_payloads():
    for n in (1, 31, 32, 33):
        data = os.urandom(n)
        enc = FountainEncoder(data, 32)
        dec = FountainDecoder(n, 32)
        assert _feed(dec, [enc.packet(i) for i in range(enc.k, enc.k + 40)]) == data


def test_overhead_reasonable():
    rng = random.Random(3)
    extras = []
    for _ in range(5):
        data = os.urandom(5000)
        enc = FountainEncoder(data, 32)
        order = list(range(4 * enc.k))
        rng.shuffle(order)
        dec = FountainDecoder(len(data), 32)
        n = 0
        for i in order:
            n += 1
            if dec.add(enc.packet(i)) is not None:
                break
        extras.append(n - enc.k)
    assert max(extras) <= 20



def test_nonzero_source_block_number_ignored_without_panic():
    # C1: raptorq panics (BaseException) on SBN != 0; the decoder must not raise.
    data = os.urandom(5000)
    sym = symbol_size(STANDARD)
    enc = FountainEncoder(data, sym)
    dec = FountainDecoder(len(data), sym)
    for sbn in (1, 6, 255):
        assert dec.add(bytes([sbn, 0, 0, 1]) + bytes(sym)) is None
    assert dec.received == 0
    good = [enc.packet(i) for i in range(enc.k + 8)]
    assert _feed(dec, good) == data
