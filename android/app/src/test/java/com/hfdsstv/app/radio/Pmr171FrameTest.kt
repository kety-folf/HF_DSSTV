package com.hfdsstv.app.radio

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test

// Same check values as the desktop tests (tests/rig/test_pmr171.py).
class Pmr171FrameTest {
    private fun hex(s: String) = s.chunked(2).map { it.toInt(16).toByte() }.toByteArray()

    @Test fun crcCheckValues() {
        assertEquals(0x29B1, Pmr171Ptt.crc16("123456789".toByteArray()))
        assertEquals(0x69A9, Pmr171Ptt.crc16(hex("0502" + "24A4")))
    }

    @Test fun statusRequestMatchesManual() {
        assertArrayEquals(hex("A5A5A5A5030BF937"), Pmr171Ptt.frame(0x0B))
    }

    @Test fun pttFramesMatchDesktop() {
        // desktop: frame(0x07, b"\x00") and frame(0x07, b"\x01")
        val key = Pmr171Ptt.frame(Pmr171Ptt.CMD_PTT, byteArrayOf(0))
        val release = Pmr171Ptt.frame(Pmr171Ptt.CMD_PTT, byteArrayOf(1))
        assertArrayEquals(hex("A5A5A5A504070089CB"), key)
        assertArrayEquals(hex("A5A5A5A504070199EA"), release)
    }

    @Test fun findsStatusFrameAfterEchoAndGarbage() {
        // mode A = DMR (7), mode B = LSB (1), freq A, freq B, active VFO = B
        val data = byteArrayOf(0, 7, 1) + hex("00D6C0D0") + hex("006BF0D0") + byteArrayOf(1) + ByteArray(12)
        val stream = hex("0011") + Pmr171Ptt.frame(0x07, byteArrayOf(1)) + Pmr171Ptt.frame(0x0B, data)
        val got = Pmr171Ptt.findFrame(stream, 0x0B)!!
        assertArrayEquals(data, got)
        assertEquals(null, Pmr171Ptt.findFrame(stream.copyOf(stream.size - 1), 0x0B)) // truncated
        assertEquals("DMR", Pmr171Ptt.modeName(7))
        assertEquals(false, Pmr171Ptt.isSideband(7))
        assertEquals(true, Pmr171Ptt.isSideband(1))
    }

    @Test fun aPttEchoSplitAcrossReadsIsConfirmed() {
        val echo = hex("00") + Pmr171Ptt.frame(Pmr171Ptt.CMD_PTT, byteArrayOf(1))
        val chunks = ArrayDeque(listOf(echo.copyOfRange(0, 4), ByteArray(0), echo.copyOfRange(4, echo.size)))
        var t = 0L
        val ok = Pmr171Ptt.awaitReply(Pmr171Ptt.CMD_PTT, 1000, { t }) { t += 100; chunks.removeFirstOrNull() ?: ByteArray(0) }
        assertEquals(true, ok)
    }

    @Test fun noPttEchoIsReportedAfterTheTimeout() {
        var t = 0L
        var reads = 0
        // only a status frame and noise arrive: not a PTT confirmation
        val ok = Pmr171Ptt.awaitReply(Pmr171Ptt.CMD_PTT, 1000, { t }) {
            t += 100; reads++
            if (reads == 1) Pmr171Ptt.frame(0x0B, ByteArray(12)) else hex("FF")
        }
        assertEquals(false, ok)
        assertEquals(10, reads)
    }

    @Test fun aCorruptPttEchoIsNotAConfirmation() {
        val bad = Pmr171Ptt.frame(Pmr171Ptt.CMD_PTT, byteArrayOf(1)).also { it[it.size - 1] = (it[it.size - 1] + 1).toByte() }
        var t = 0L
        var first = true
        val ok = Pmr171Ptt.awaitReply(Pmr171Ptt.CMD_PTT, 500, { t }) {
            t += 100
            if (first) { first = false; bad } else ByteArray(0)
        }
        assertEquals(false, ok)
    }
}
