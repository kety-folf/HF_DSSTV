package com.hfdsstv.app

/**
 * JNI surface of the Rust core (libhfcore.so). Errors arrive as [IllegalArgumentException]
 * (bad input) or [IllegalStateException] (internal error); the app never crashes on a Rust panic.
 */
object HfCore {
    init {
        System.loadLibrary("hfcore")
    }

    /**
     * The whole transmission as mono int16 at [outRate] (0.5 s silence each side, peak 0.9).
     * [stripRows] = 0: [parts] is one WebP. > 0: [parts] are the band WebPs top to bottom
     * and [height] is the whole picture height.
     */
    @JvmStatic
    external fun buildBroadcast(
        parts: Array<ByteArray>, fromCall: String, profile: Int, width: Int, height: Int,
        stripRows: Int, redundancyPct: Int, centerHz: Double, outRate: Int,
    ): ShortArray

    /** Seconds on air (frames only) for parts of these sizes. */
    @JvmStatic
    external fun estimateAirtime(partSizes: IntArray, profile: Int, redundancyPct: Int): Double

    /** New receiver for mono PCM at [rateIn] (a multiple of 8000, e.g. 48000). Returns a handle (> 0). */
    @JvmStatic
    external fun rxNew(rateIn: Int, centerHz: Double): Long

    /** Feed the first [n] samples of [pcm]; returns a JSON array of events (see [RxEvent.parseAll]). */
    @JvmStatic
    external fun rxFeed(h: Long, pcm: ShortArray, n: Int): String

    /** Waterfall rows since the last call: 256 bytes per row (0-4000 Hz, -100..0 dB -> 0..255). */
    @JvmStatic
    external fun rxSpectrum(h: Long): ByteArray

    /** Free a receiver. A zero, unknown or already-freed handle is a no-op. */
    @JvmStatic
    external fun rxFree(h: Long)

    /** Let the receiver [h] hand its decoded frames and audio to a driver (idempotent). */
    @JvmStatic
    external fun rxKeepForDriver(h: Long)

    /** New connected-mode driver from [configJson] (see [ArqCommand] for the command shapes). Handle > 0. */
    @JvmStatic
    external fun arqNew(configJson: String): Long

    /** Start a caller session. [family]: 0 = A (ROBUST..PSK8), 1 = B (FAST..QAM32). [nowMs] is the host clock. */
    @JvmStatic
    external fun arqConnect(
        h: Long, call: String, webp: ByteArray, width: Int, height: Int, family: Int, nowMs: Double,
    )

    /** Move what receiver [rx] decoded into the driver [h] (decode once, nothing copied through Kotlin). */
    @JvmStatic
    external fun arqOnRx(h: Long, rx: Long, nowMs: Double)

    /** Over [overId] has finished playing. Stale ids are ignored. */
    @JvmStatic
    external fun arqOnPlayed(h: Long, overId: Long, nowMs: Double)

    @JvmStatic
    external fun arqAccept(h: Long, nowMs: Double)

    @JvmStatic
    external fun arqDecline(h: Long, nowMs: Double)

    @JvmStatic
    external fun arqAbort(h: Long, nowMs: Double)

    /** Commands due up to [nowMs] as a JSON array (see [ArqCommand.parseAll]). */
    @JvmStatic
    external fun arqPoll(h: Long, nowMs: Double): String

    /** PCM of a Play, mono i16 at the Play's rate. Taken once; empty when unknown. */
    @JvmStatic
    external fun arqTakePcm(h: Long, overId: Long): ShortArray

    /** `null` or `{"role","state","peer"}` of the active session. */
    @JvmStatic
    external fun arqState(h: Long): String

    /** Free a driver. A zero, unknown or already-freed handle is a no-op. */
    @JvmStatic
    external fun arqFree(h: Long)
}
