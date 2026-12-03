package com.hfdsstv.app.radio

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class Pmr171StatusTest {
    private fun status(modeA: Int, modeB: Int, freqA: Long, freqB: Long, vfoB: Boolean): ByteArray {
        fun u32(v: Long) = ByteArray(4) { i -> (v shr (24 - 8 * i)).toByte() }
        return byteArrayOf(0, modeA.toByte(), modeB.toByte()) + u32(freqA) + u32(freqB) + byteArrayOf(if (vfoB) 1 else 0)
    }

    @Test fun activeVfoModeAndFrequency() {
        assertEquals(0 to 14_074_000L, Pmr171Ptt.parseStatus(status(0, 7, 14_074_000, 7_074_000, vfoB = false)))
        assertEquals(7 to 7_074_000L, Pmr171Ptt.parseStatus(status(0, 7, 14_074_000, 7_074_000, vfoB = true)))
    }

    @Test fun modeRule() {
        assertNull(RadioLink.problemFor(0)) // USB
        assertNull(RadioLink.problemFor(1)) // LSB
        val dmr = RadioLink.problemFor(7)!!
        assertTrue(dmr, dmr.contains("DMR") && dmr.contains("USB or LSB"))
    }
}
