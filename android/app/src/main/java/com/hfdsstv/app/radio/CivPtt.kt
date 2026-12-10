package com.hfdsstv.app.radio

import android.content.Context
import com.hoho.android.usbserial.driver.Cp21xxSerialDriver
import com.hoho.android.usbserial.driver.UsbSerialPort

/** A radio with CAT: its mode and frequency can be read, which the transmit/listen check uses. */
interface CatRadio {
    val label: String
    /** The radio's mode code, or null if it did not answer. Blocking USB I/O. */
    fun readMode(): Int?
    /** (mode code, frequency Hz), or null if it did not answer. Blocking USB I/O. */
    fun readStatus(): Pair<Int, Long>?
    fun modeName(code: Int): String
    /** HF_DSSTV needs single sideband: USB or LSB. */
    fun isSideband(code: Int): Boolean
}

/** The CI-V radios offered, with their default CI-V address (Hamlib's rigs/icom/xiegu.c). */
enum class CivRadio(val label: String, val short: String, val addr: Int, val baud: Int) {
    X6100("Xiegu X6100 / X6200", "X6100", 0xA4, 19200),
    G90("Xiegu G90", "G90", 0x88, 19200),
    X5105("Xiegu X5105 / X108G", "X5105", 0x70, 19200),
}

// Icom CI-V CAT, as the desktop's rig/civ.rs: FE FE | to | from (E0) | command | data | FD.
// PTT is 1C 00 with 01 (key) / 00 (release); the radio answers FB (OK) or FA (refused), and the
// Xiegu X108G family answers PTT with its own 1C frame, which counts as OK. Over the X6100's
// own USB port (its first serial port) or a Digirig with a CI-V cable (G90, X5105). On a
// one-wire CI-V bus what we send comes back too: only frames from the radio to us count.
class CivPtt(private val context: Context, val radio: CivRadio) : Ptt, CatRadio {
    /** Written on open/close (main or radio-io thread), read on the tx and release threads. */
    @Volatile private var port: UsbSerialPort? = null
    /** The opened USB device's id, so an unplug of exactly that device closes the link. */
    @Volatile var deviceId: Int = -1
        private set
    override val label = radio.short
    override val isOpen: Boolean get() = port != null

    override fun open(onResult: (Boolean) -> Unit) {
        // The X6100's own USB serial chip first; a Digirig (CP210x) carries CI-V for the G90/X5105.
        UsbSerialOpener.open(context, radio.baud, { list ->
            list.firstOrNull { it !is Cp21xxSerialDriver } ?: list.firstOrNull()
        }) { p ->
            // The radio must answer at its address, so a wrong radio choice fails here and not
            // at the first over. Release PTT too: never start keyed.
            val ok = p != null && try {
                request(p, CMD_READ_FREQ, ByteArray(0)) != null && setPtt(p, false)
            } catch (_: Exception) {
                false
            }
            if (ok) {
                port = p
                deviceId = p!!.driver.device.deviceId
            } else {
                try { p?.close() } catch (_: Exception) {}
            }
            onResult(ok)
        }
    }

    override fun setKeyed(on: Boolean) {
        val p = port ?: return
        if (!setPtt(p, on)) {
            throw java.io.IOException("the ${radio.short} did not confirm the PTT ${if (on) "key" else "release"}")
        }
    }

    override fun close() {
        try { setKeyed(false) } catch (_: Exception) {} finally {
            try { port?.close() } catch (_: Exception) {}
            port = null
        }
    }

    override fun readMode(): Int? {
        val p = port ?: return null
        return try {
            val r = request(p, CMD_READ_MODE, ByteArray(0)) ?: return null
            if (r.size >= 2 && r[0].u() == CMD_READ_MODE) r[1].u() else null
        } catch (_: Exception) {
            null
        }
    }

    override fun readStatus(): Pair<Int, Long>? {
        val mode = readMode() ?: return null
        val p = port ?: return null
        return try {
            val r = request(p, CMD_READ_FREQ, ByteArray(0)) ?: return null
            if (r.isNotEmpty() && r[0].u() == CMD_READ_FREQ) bcdToFreq(r.copyOfRange(1, r.size))?.let { mode to it } else null
        } catch (_: Exception) {
            null
        }
    }

    override fun modeName(code: Int) = Companion.modeName(code)
    override fun isSideband(code: Int) = Companion.isSideband(code)

    /** True if the radio accepted the PTT command. */
    private fun setPtt(p: UsbSerialPort, on: Boolean): Boolean {
        val r = request(p, CMD_PTT, byteArrayOf(SUB_PTT.toByte(), (if (on) 1 else 0).toByte())) ?: return false
        return r[0].u() != ACK_NG
    }

    /** Sends a command; the radio's reply payload (FB / FA / the command with data), or null. */
    private fun request(p: UsbSerialPort, cmd: Int, data: ByteArray): ByteArray? {
        val buf = ByteArray(64)
        drainStale(p, buf)
        p.write(frame(radio.addr, cmd, data), 500)
        return awaitReply(radio.addr, cmd, REPLY_TIMEOUT_MS) { buf.copyOf(maxOf(0, p.read(buf, 100))) }
    }

    // Drops stale bytes before a request; bounded (64 reads or 200 ms) so a chattering port
    // cannot hold the caller (and RadioLink's port lock) forever.
    private fun drainStale(p: UsbSerialPort, buf: ByteArray) {
        val deadline = System.currentTimeMillis() + 200
        var reads = 0
        while (reads++ < 64 && System.currentTimeMillis() < deadline && p.read(buf, 20) > 0) { /* drop */ }
    }

    data class Frame(val to: Int, val from: Int, val payload: ByteArray) {
        override fun equals(other: Any?) =
            other is Frame && other.to == to && other.from == from && other.payload.contentEquals(payload)
        override fun hashCode() = (to * 31 + from) * 31 + payload.contentHashCode()
    }

    companion object {
        const val PREAMBLE = 0xFE
        const val END = 0xFD
        const val CONTROLLER = 0xE0
        const val CMD_READ_FREQ = 0x03
        const val CMD_READ_MODE = 0x04
        const val CMD_PTT = 0x1C
        const val SUB_PTT = 0x00
        const val ACK_OK = 0xFB
        const val ACK_NG = 0xFA
        /** How long a request waits for the radio (the desktop allows 1 s too). */
        const val REPLY_TIMEOUT_MS = 1000L

        private fun Byte.u() = toInt() and 0xFF

        fun frame(to: Int, cmd: Int, data: ByteArray = ByteArray(0)): ByteArray =
            byteArrayOf(PREAMBLE.toByte(), PREAMBLE.toByte(), to.toByte(), CONTROLLER.toByte(), cmd.toByte()) +
                data + byteArrayOf(END.toByte())

        /** Every complete frame in [bytes] (noise and frames cut short by a new preamble skipped). */
        fun parseFrames(bytes: ByteArray): List<Frame> {
            val out = mutableListOf<Frame>()
            var i = 0
            while (i + 1 < bytes.size) {
                if (bytes[i].u() != PREAMBLE || bytes[i + 1].u() != PREAMBLE) { i++; continue }
                var s = i + 2
                while (s < bytes.size && bytes[s].u() == PREAMBLE) s++
                var e = s
                while (e < bytes.size && bytes[e].u() != END && bytes[e].u() != PREAMBLE) e++
                if (e >= bytes.size) break // incomplete: wait for more
                if (bytes[e].u() == PREAMBLE) { i = e; continue } // cut short: start again there
                if (e - s >= 3) out += Frame(bytes[s].u(), bytes[s + 1].u(), bytes.copyOfRange(s + 2, e))
                i = e + 1
            }
            return out
        }

        /** The payload of the first frame from [addr] to us that answers [cmd], or null. */
        fun findReply(bytes: ByteArray, addr: Int, cmd: Int): ByteArray? =
            parseFrames(bytes).firstOrNull { f ->
                f.to == CONTROLLER && f.from == addr && f.payload.isNotEmpty() &&
                    f.payload[0].u().let { it == ACK_OK || it == ACK_NG || it == cmd }
            }?.payload

        /**
         * Calls [read] (one chunk per call, possibly empty) until the radio's reply to [cmd]
         * arrives or [timeoutMs] passes. The reply payload, or null.
         */
        fun awaitReply(
            addr: Int,
            cmd: Int,
            timeoutMs: Long,
            now: () -> Long = System::currentTimeMillis,
            read: () -> ByteArray,
        ): ByteArray? {
            val acc = java.io.ByteArrayOutputStream()
            val deadline = now() + timeoutMs
            while (now() < deadline) {
                acc.write(read())
                findReply(acc.toByteArray(), addr, cmd)?.let { return it }
            }
            return null
        }

        /** CI-V BCD (least significant byte first) to Hz, or null if not BCD. */
        fun bcdToFreq(data: ByteArray): Long? {
            if (data.isEmpty() || data.size > 8) return null
            var hz = 0L
            for (b in data.reversed()) {
                val hi = b.u() shr 4
                val lo = b.u() and 0x0F
                if (hi > 9 || lo > 9) return null
                hz = hz * 100 + hi * 10 + lo
            }
            return hz
        }

        fun modeName(code: Int): String = when (code) {
            0x00 -> "LSB"
            0x01 -> "USB"
            0x02 -> "AM"
            0x03 -> "CW"
            0x04 -> "RTTY"
            0x05 -> "FM"
            0x06 -> "WFM"
            0x07 -> "CW-R"
            0x08 -> "RTTY-R"
            0x17 -> "DV"
            else -> "mode %02X".format(code)
        }

        fun isSideband(code: Int): Boolean = code == 0x00 || code == 0x01
    }
}
