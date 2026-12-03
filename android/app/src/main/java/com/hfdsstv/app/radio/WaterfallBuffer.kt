package com.hfdsstv.app.radio

/**
 * Ring buffer of the last [rows] waterfall rows of [BINS] bytes each (from `HfCore.rxSpectrum`).
 * Written on the receive thread, read by the UI when it draws; all access is synchronized and
 * neither side allocates per row.
 */
class WaterfallBuffer(val rows: Int) {
    private val data = ByteArray(rows * BINS)
    /** Index of the row that the next write goes to. */
    private var head = 0
    /** Rows written, capped at [rows]. */
    private var filled = 0
    /** Total rows ever written (lets the UI skip redraws). */
    @Volatile var version = 0L
        private set

    init { require(rows > 0) }

    /** Appends whole 256-byte rows of [bytes]; a trailing partial row is ignored. */
    @Synchronized
    fun write(bytes: ByteArray) {
        val n = bytes.size / BINS
        if (n == 0) return
        // Only the last `rows` rows of a long chunk can survive.
        val skip = maxOf(0, n - rows)
        for (r in skip until n) {
            System.arraycopy(bytes, r * BINS, data, head * BINS, BINS)
            head = (head + 1) % rows
        }
        filled = minOf(rows, filled + n)
        version += n
    }

    @Synchronized
    fun clear() {
        head = 0
        filled = 0
        version++
    }

    /** The stored rows, newest first (for tests / inspection; allocates). */
    @Synchronized
    fun rowsNewestFirst(): List<ByteArray> = List(filled) { i ->
        val r = Math.floorMod(head - 1 - i, rows)
        data.copyOfRange(r * BINS, (r + 1) * BINS)
    }

    /**
     * Renders into [pixels] (BINS x [rows], row-major), newest row at the top, colours from
     * [palette] (256 entries); rows not yet written are [empty]. No allocation.
     */
    @Synchronized
    fun render(pixels: IntArray, palette: IntArray, empty: Int) {
        require(pixels.size >= rows * BINS && palette.size >= 256)
        for (y in 0 until rows) {
            val dst = y * BINS
            if (y >= filled) {
                java.util.Arrays.fill(pixels, dst, dst + BINS, empty)
                continue
            }
            val src = Math.floorMod(head - 1 - y, rows) * BINS
            for (x in 0 until BINS) pixels[dst + x] = palette[data[src + x].toInt() and 0xFF]
        }
    }

    companion object {
        const val BINS = 256
        /** Spectrum covers 0..MAX_HZ (8 kHz modem rate). */
        const val MAX_HZ = 4000.0
    }
}
