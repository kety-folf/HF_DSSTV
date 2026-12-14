package com.hfdsstv.app.radio

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

// The PMR-171 driver over a CatPort, as over Bluetooth serial: replies arrive in small pieces.
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class Pmr171PortTest {
    private class FakeRadio(private val answer: Boolean = true, private val piece: Int = 3) : CatPort {
        val written = mutableListOf<ByteArray>()
        private var out = ByteArray(0)
        var closed = false
        override fun write(bytes: ByteArray, timeoutMs: Int) {
            written += bytes
            if (answer) out += bytes // the radio echoes a PTT frame back
        }
        override fun read(buf: ByteArray, timeoutMs: Int): Int {
            val n = minOf(piece, out.size, buf.size)
            out.copyInto(buf, 0, 0, n)
            out = out.copyOfRange(n, out.size)
            return n
        }
        override fun close() { closed = true }
    }

    private val ctx: Context = ApplicationProvider.getApplicationContext()

    @Test fun keysAndReleasesWithTheSameFramesAsUsb() {
        val radio = FakeRadio()
        val ptt = Pmr171Ptt(ctx, radio)
        assertTrue(ptt.isOpen)
        ptt.setKeyed(true)
        ptt.setKeyed(false)
        assertArrayEquals(Pmr171Ptt.frame(Pmr171Ptt.CMD_PTT, byteArrayOf(0)), radio.written[0])
        assertArrayEquals(Pmr171Ptt.frame(Pmr171Ptt.CMD_PTT, byteArrayOf(1)), radio.written[1])
        ptt.close()
        assertTrue(radio.closed)
        assertEquals(false, ptt.isOpen)
    }

    @Test fun aRadioThatDoesNotAnswerIsReported() {
        val ptt = Pmr171Ptt(ctx, FakeRadio(answer = false))
        assertThrows(java.io.IOException::class.java) { ptt.setKeyed(true) }
    }

    @Test fun labelsSayWhichLink() {
        assertEquals("PMR-171", Pmr171Ptt(ctx).label)
        assertEquals("PMR-171 (Bluetooth)", Pmr171Ptt(ctx, "00:11:22:33:44:55").label)
    }
}
