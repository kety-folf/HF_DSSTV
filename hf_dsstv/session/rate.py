"""Dynamic speed selector for connected (ARQ) transfers.

Walks the ladder ROBUST -> STANDARD -> FAST -> HYPER one rung at a time from
the SNR the receiver reports on each ACK/NACK. Thresholds are the shared
DEFAULT_THRESHOLDS (profile_select), so broadcast and ARQ use one scale.

Rules
    * Up one rung after ``up_confirmations`` consecutive feedbacks at or above
      the next rung's threshold plus ``up_margin_db``.
    * Down one rung as soon as the SNR is below the current rung's threshold
      minus ``down_margin_db``.
    * A NACK whose SNR is fine does not move the rate: it means packets were
      lost in a burst, which more packets fix, not a slower rate.
    * Never more than one rung per feedback.

Fountain symbol sizes: ROBUST and STANDARD share one size, FAST and HYPER
another. The sender may only apply a change across the two sizes between
pictures (see arq_sender); this selector only returns the wanted profile.
"""
from __future__ import annotations

import math
from collections.abc import Mapping

from hf_dsstv.modem.params import PROFILES, Profile
from hf_dsstv.session.profile_select import DEFAULT_THRESHOLDS

LADDER: tuple[str, ...] = ("ROBUST", "STANDARD", "FAST", "HYPER")


class RateSelector:
    def __init__(
        self,
        start: str = "STANDARD",
        thresholds: Mapping[str, float] = DEFAULT_THRESHOLDS,
        up_margin_db: float = 1.0,
        down_margin_db: float = 1.0,
        up_confirmations: int = 2,
    ) -> None:
        if start not in LADDER:
            raise ValueError(f"start must be on the ladder {LADDER}, got {start!r}")
        self._thr = thresholds
        self._up_margin = float(up_margin_db)
        self._down_margin = float(down_margin_db)
        self._up_needed = int(up_confirmations)
        self._i = LADDER.index(start)
        self._up_count = 0

    @property
    def current(self) -> Profile:
        return PROFILES[LADDER[self._i]]

    def on_feedback(self, snr_db: float) -> Profile:
        """Feed one ACK/NACK SNR; return the profile to use next."""
        try:
            snr = float(snr_db)
        except (TypeError, ValueError):
            return self.current
        if not math.isfinite(snr):
            return self.current

        if self._i + 1 < len(LADDER):
            up_t = self._thr[LADDER[self._i + 1]] + self._up_margin
            if snr >= up_t:
                self._up_count += 1
                if self._up_count >= self._up_needed:
                    self._i += 1
                    self._up_count = 0
                return self.current
        self._up_count = 0

        if self._i > 0 and snr < self._thr[LADDER[self._i]] - self._down_margin:
            self._i -= 1
        return self.current
