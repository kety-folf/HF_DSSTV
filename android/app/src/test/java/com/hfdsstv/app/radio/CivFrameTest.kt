package com.hfdsstv.app.radio

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class CivFrameTest {
    private fun bytes(vararg v: Int) = ByteArray(v.size) { v[it].toByte() }

    @Test
    fun framesMatchTheCiVLayout() {
        assertArrayEquals(bytes(0xFE, 0xFE, 0xA4, 0xE0, 0x1C, 0x00, 0x01, 0xFD), CivPtt.frame(0xA4, 0x1C, bytes(0x00, 0x01)))
        assertArrayEquals(bytes(0xFE, 0xFE, 0x88, 0xE0, 0x03, 0xFD), CivPtt.frame(0x88, 0x03))
    }

    @Test
    fun theDesktopsAddressesAndBaud() {
        assertEquals(0xA4, CivRadio.X6100.addr)
        assertEquals(0x88, CivRadio.G90.addr)
        assertEquals(0x70, CivRadio.X5105.addr)
        assertTrue(CivRadio.entries.all { it.baud == 19200 })
    }

    @Test
    fun aReplyIsFoundThroughEchoNoiseAndOtherRadios() {
        val stream = bytes(0x00, 0x55) +
            CivPtt.frame(0xA4, 0x1C, bytes(0x00, 0x01)) + // our own echo (one-wire bus)
            bytes(0xFE, 0xFE, 0x00, 0xA4, 0x00, 0x00, 0x00, 0x23, 0x14, 0x00, 0xFD) + // broadcast
            bytes(0xFE, 0xFE, 0xE0, 0x94, 0xFB, 0xFD) + // another radio
            bytes(0xFE, 0xFE, 0xFE, 0xE0, 0xA4, 0xFB, 0xFD) // the answer, three FE
        assertArrayEquals(bytes(0xFB), CivPtt.findReply(stream, 0xA4, 0x1C))
        assertNull(CivPtt.findReply(stream, 0x88, 0x1C))
    }

    @Test
    fun theXieguPttReplyAndARefusalAreReplies() {
        val quirk = bytes(0xFE, 0xFE, 0xE0, 0x70, 0x1C, 0x00, 0x01, 0xFD)
        assertArrayEquals(bytes(0x1C, 0x00, 0x01), CivPtt.findReply(quirk, 0x70, 0x1C))
        val ng = bytes(0xFE, 0xFE, 0xE0, 0xA4, 0xFA, 0xFD)
        assertArrayEquals(bytes(0xFA), CivPtt.findReply(ng, 0xA4, 0x03))
    }

    @Test
    fun aCutFrameAndAnIncompleteTailAreSkipped() {
        val cut = bytes(0xFE, 0xFE, 0xE0, 0xA4, 0x03, 0x00) + bytes(0xFE, 0xFE, 0xE0, 0xA4, 0xFB, 0xFD)
        assertEquals(listOf(CivPtt.Frame(0xE0, 0xA4, bytes(0xFB))), CivPtt.parseFrames(cut))
        assertTrue(CivPtt.parseFrames(bytes(0xFE, 0xFE, 0xE0, 0xA4, 0x03, 0x00, 0x00)).isEmpty())
    }

    @Test
    fun garbageNeverThrows() {
        var x = 0x2545F491
        repeat(300) { round ->
            val b = ByteArray(round % 120) {
                x = x * 1664525 + 1013904223
                when ((x ushr 24) % 5) { 0 -> 0xFE.toByte(); 1 -> 0xFD.toByte(); else -> (x ushr 16).toByte() }
            }
            CivPtt.parseFrames(b)
            CivPtt.findReply(b, 0xA4, 0x03)
        }
    }

    @Test
    fun awaitReplyAssemblesPiecesAndTimesOut() {
        val reply = bytes(0xFE, 0xFE, 0xE0, 0xA4, 0x03, 0x00, 0x00, 0x23, 0x14, 0x00, 0xFD)
        val chunks = ArrayDeque(reply.toList().chunked(3).map { it.toByteArray() })
        var t = 0L
        val got = CivPtt.awaitReply(0xA4, 0x03, 1000, now = { t += 10; t }) { chunks.removeFirstOrNull() ?: ByteArray(0) }
        assertArrayEquals(bytes(0x03, 0x00, 0x00, 0x23, 0x14, 0x00), got)
        t = 0L
        assertNull(CivPtt.awaitReply(0xA4, 0x03, 1000, now = { t += 10; t }) { ByteArray(0) })
    }

    @Test
    fun bcdFrequencyAndModes() {
        assertEquals(14_230_000L, CivPtt.bcdToFreq(bytes(0x00, 0x00, 0x23, 0x14, 0x00)))
        assertEquals(7_074_123L, CivPtt.bcdToFreq(bytes(0x23, 0x41, 0x07, 0x07, 0x00)))
        assertNull(CivPtt.bcdToFreq(bytes(0x0A, 0, 0, 0, 0)))
        assertNull(CivPtt.bcdToFreq(ByteArray(0)))
        assertTrue(CivPtt.isSideband(0x00) && CivPtt.isSideband(0x01))
        assertFalse(CivPtt.isSideband(0x05))
        assertEquals("FM", CivPtt.modeName(0x05))
        assertEquals("mode 42", CivPtt.modeName(0x42))
    }

    @Test
    fun theModeProblemNamesTheRadio() {
        val cat = object : CatRadio {
            override val label = "G90"
            override fun readMode(): Int? = null
            override fun readStatus(): Pair<Int, Long>? = null
            override fun modeName(code: Int) = CivPtt.modeName(code)
            override fun isSideband(code: Int) = CivPtt.isSideband(code)
        }
        assertNull(RadioLink.problemFor(cat, 0x01))
        assertEquals("The G90 is in CW mode. Set it to USB or LSB first.", RadioLink.problemFor(cat, 0x03))
    }
}
