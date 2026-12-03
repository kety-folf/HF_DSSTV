package com.hfdsstv.app.radio

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class WaterfallBufferTest {
    private fun row(v: Int) = ByteArray(WaterfallBuffer.BINS) { v.toByte() }

    private fun rows(vararg v: Int): ByteArray {
        val out = ByteArray(v.size * WaterfallBuffer.BINS)
        v.forEachIndexed { i, x -> row(x).copyInto(out, i * WaterfallBuffer.BINS) }
        return out
    }

    @Test fun keepsLastRowsNewestFirst() {
        val b = WaterfallBuffer(4)
        b.write(rows(1, 2, 3))
        b.write(rows(4, 5, 6, 7)) // N = 7 > H = 4
        val got = b.rowsNewestFirst().map { it[0].toInt() }
        assertEquals(listOf(7, 6, 5, 4), got)
        assertTrue(b.rowsNewestFirst().all { r -> r.size == 256 && r.all { it == r[0] } })
        assertEquals(7L, b.version)
    }

    @Test fun oneChunkLongerThanTheBuffer() {
        val b = WaterfallBuffer(3)
        b.write(rows(*IntArray(10) { it }))
        assertEquals(listOf(9, 8, 7), b.rowsNewestFirst().map { it[0].toInt() })
    }

    @Test fun partialRowIsIgnored() {
        val b = WaterfallBuffer(4)
        b.write(rows(1, 2) + ByteArray(100) { 9 })
        assertEquals(listOf(2, 1), b.rowsNewestFirst().map { it[0].toInt() })
        b.write(ByteArray(255))
        b.write(ByteArray(0))
        assertEquals(2, b.rowsNewestFirst().size)
    }

    @Test fun rendersNewestAtTop() {
        val b = WaterfallBuffer(3)
        b.write(rows(10, 20))
        val palette = IntArray(256) { it }
        val px = IntArray(3 * 256)
        b.render(px, palette, -1)
        assertEquals(20, px[0])
        assertEquals(10, px[256])
        assertEquals(-1, px[512])
    }
}
