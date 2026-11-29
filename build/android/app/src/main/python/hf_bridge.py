"""Android entry point for the HF_DSSTV receiver (called from Kotlin via Chaquopy).

Uses only the stdlib `wave` module for WAV input, so libsndfile is not needed on Android.
The hf_dsstv package here is a copy made by sync_python.ps1 from the desktop project.
"""
import wave

import numpy as np

from hf_dsstv.audio.resample import StreamingDecimator, to_modem_rate
from hf_dsstv.modem.frames import FrameReceiver

CHUNK = 8000  # one second at the 8 kHz modem rate


def _frame_dict(fr) -> dict:
    return {
        "snr_db": round(float(fr.snr_db), 1),
        "freq_offset_hz": round(float(fr.freq_offset_hz), 1),
    }


class LiveReceiver:
    """Streaming receiver for the phone's USB audio input.

    Kotlin passes each capture block as little-endian int16 PCM bytes at `rate_in`
    (48000 from AudioRecord). Blocks can be any size; the decimator keeps state
    across calls, so the split does not change the result.
    """

    def __init__(self, rate_in: int = 48000, center_hz: float = 1500.0):
        self._dec = StreamingDecimator(rate_in)
        self._rx = FrameReceiver(center_hz)

    def feed_pcm16(self, pcm: bytes) -> list:
        x = np.frombuffer(bytes(pcm), dtype="<i2").astype(np.float32) / 32768.0
        audio = self._dec.process(x)
        return [_frame_dict(fr) for fr in self._rx.feed(audio)]

    def flush(self) -> list:
        return [_frame_dict(fr) for fr in self._rx.flush()]


def tx_wav_pcm16(path: str) -> dict:
    """Read a mono 16-bit WAV for playback. Returns {"rate": int, "pcm": bytes}.

    The bytes are little-endian int16 ready for AudioTrack at that rate.
    """
    with wave.open(path, "rb") as w:
        if w.getsampwidth() != 2 or w.getnchannels() != 1:
            raise ValueError("transmit file must be mono 16-bit PCM")
        return {"rate": w.getframerate(), "pcm": w.readframes(w.getnframes())}


def read_wav(path: str):
    """16-bit PCM WAV -> (float32 samples in [-1, 1], rate). Stereo keeps shape (n, 2)."""
    with wave.open(path, "rb") as w:
        if w.getsampwidth() != 2:
            raise ValueError("need a 16-bit PCM WAV file")
        rate = w.getframerate()
        channels = w.getnchannels()
        raw = w.readframes(w.getnframes())
    x = np.frombuffer(raw, dtype="<i2").astype(np.float32) / 32768.0
    if channels == 2:
        x = x.reshape(-1, 2)
    return x, rate


def decode_wav(path: str, center_hz: float = 1500.0) -> list:
    """Decode every frame in the file. Returns one dict per frame."""
    x, rate = read_wav(path)
    audio = to_modem_rate(x, rate)
    rx = FrameReceiver(center_hz)
    results = []
    for i in range(0, len(audio), CHUNK):
        for fr in rx.feed(audio[i:i + CHUNK]):
            results.append({
                "snr_db": round(float(fr.snr_db), 1),
                "freq_offset_hz": round(float(fr.freq_offset_hz), 1),
            })
    for fr in rx.flush():  # frames still waiting at the end of the file
        results.append({
            "snr_db": round(float(fr.snr_db), 1),
            "freq_offset_hz": round(float(fr.freq_offset_hz), 1),
        })
    return results
