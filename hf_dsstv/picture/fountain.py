"""RaptorQ fountain-code wrapper.

raptorq 2.0.2 API: ``Encoder.with_defaults(data, mtu)`` and
``Decoder.with_defaults(transfer_length, mtu)``. Here ``mtu`` is the *symbol
size* (not symbol + payload id): serialized packets are ``4 + mtu`` bytes
(1 byte source block number + 3 byte ESI, then the symbol). For payloads up to
at least 70 KB at the symbol sizes we use, the library emits a single source
block. Both sides use the shared ``_params`` helper, so the decoder is built
from (transfer_length, symbol_size) alone.

The library cannot generate repair packets lazily from an arbitrary index
(``get_encoded_packets(n)`` returns all k source packets followed by n repair
packets), so the encoder builds a pool of ``max(4*k, k+64)`` packets on first
use and serves ``packet(i)`` from it.
"""
from __future__ import annotations

import raptorq

from hf_dsstv.link.packets import PACKET_OVERHEAD
from hf_dsstv.modem.params import Profile

PAYLOAD_ID = 4
ALIGN = 8


def symbol_size(profile: Profile) -> int:
    """Largest multiple of 8 with symbol + 4 <= info bytes - PACKET_OVERHEAD."""
    avail = profile.info_bytes_per_codeword - PACKET_OVERHEAD - PAYLOAD_ID
    return (avail // ALIGN) * ALIGN


def pool_size(k: int) -> int:
    """Distinct packets a FountainEncoder of k source symbols can serve."""
    return max(4 * k, k + 64)


def _params(transfer_length: int, symbol_size: int) -> tuple[int, int]:
    """Shared (transfer_length, mtu) used by both encoder and decoder."""
    return transfer_length, symbol_size


class FountainEncoder:
    def __init__(self, data: bytes, symbol_size: int):
        if not data:
            raise ValueError("data must be non-empty")
        length, mtu = _params(len(data), symbol_size)
        self._symbol_size = symbol_size
        self._k = -(-length // symbol_size)
        self._enc = raptorq.Encoder.with_defaults(bytes(data), mtu)
        self._pool: list[bytes] | None = None

    @property
    def k(self) -> int:
        return self._k

    @property
    def pool_size(self) -> int:
        """Number of distinct packets ``packet`` can serve (orders 0..pool_size-1)."""
        return pool_size(self._k)

    def _build(self) -> list[bytes]:
        if self._pool is None:
            total = self.pool_size
            pool = [bytes(p) for p in self._enc.get_encoded_packets(total - self._k)]
            if len(pool) < total or any(len(p) != self._symbol_size + PAYLOAD_ID for p in pool):
                raise RuntimeError("raptorq produced unexpected packets")
            self._pool = pool[:total]
        return self._pool

    def packet(self, esi_order_index: int) -> bytes:
        pool = self._build()
        if not 0 <= esi_order_index < len(pool):
            raise IndexError(esi_order_index)
        return pool[esi_order_index]


class FountainDecoder:
    def __init__(self, transfer_length: int, symbol_size: int):
        length, mtu = _params(transfer_length, symbol_size)
        self._packet_len = symbol_size + PAYLOAD_ID
        self._dec = raptorq.Decoder.with_defaults(length, mtu)
        self._received = 0
        self._result: bytes | None = None

    @property
    def received(self) -> int:
        return self._received

    def add(self, packet: bytes) -> bytes | None:
        """Feed a packet; returns the data once decodable, else None.

        Malformed packets are ignored and never raise.
        """
        if self._result is not None:
            return self._result
        if len(packet) != self._packet_len:
            return None
        if packet[0] != 0:
            # Our transfers are always a single source block. raptorq *panics*
            # (pyo3 PanicException, a BaseException) on an out-of-range SBN.
            return None
        try:
            out = self._dec.decode(bytes(packet))
        except (KeyboardInterrupt, SystemExit):
            raise
        except BaseException:  # includes pyo3_runtime.PanicException from native code
            return None
        self._received += 1
        if out is not None:
            self._result = bytes(out)
        return self._result
