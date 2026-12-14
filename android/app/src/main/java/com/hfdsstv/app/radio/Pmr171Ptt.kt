package com.hfdsstv.app.radio

import android.content.Context
import com.hoho.android.usbserial.driver.Cp21xxSerialDriver

// PMR-171 CAT over its USB virtual COM port or Bluetooth serial (SPP), with the same frames
// either way (as the desktop's rig/pmr171.py and FT8CN's Guohe driver):
//   A5 A5 A5 A5 | length | command | data | CRC-16/CCITT-FALSE (high, low)
// PTT is command 0x07 and is inverted: 00 keys the transmitter, 01 releases it.
// The radio's USB cable also carries its sound card, which RadioAudio picks up (audio route USB).
class Pmr171Ptt(
    private val context: Context,
    /** Paired radio's Bluetooth address; null = USB cable. */
    val bluetoothAddress: String? = null,
) : Ptt, CatRadio {
    /** Written on open/close (main or radio-io thread), read on the tx and release threads. */
    @Volatile private var port: CatPort? = null
    override val label = if (bluetoothAddress == null) "PMR-171" else "PMR-171 (Bluetooth)"
    override val isOpen: Boolean get() = port != null
    /** Called (on the Bluetooth reader thread) if a Bluetooth link drops by itself. */
    @Volatile var onLost: (() -> Unit)? = null

    /** Test hook: a radio already on [p]. */
    internal constructor(context: Context, p: CatPort) : this(context, null as String?) { port = p }

    override fun open(onResult: (Boolean) -> Unit) {
        if (bluetoothAddress != null) {
            // Blocking connect: RadioLink calls open() on its radio-io thread.
            val p = try {
                BluetoothCatPort.connect(context, bluetoothAddress) { port = null; onLost?.invoke() }
            } catch (e: Exception) {
                null
            }
            port = p
            if (p != null) {
                try { send(p, PTT_RELEASE) } catch (_: Exception) {} // never start keyed
            }
            onResult(p != null)
            return
        }
        // Prefer a device that is not a Digirig (CP210x), in case both are plugged in.
        UsbSerialOpener.open(context, BAUD, { list ->
            list.firstOrNull { it !is Cp21xxSerialDriver } ?: list.firstOrNull()
        }) { usb ->
            val p = usb?.let(::UsbCatPort)
            port = p
            if (p != null) {
                try { send(p, PTT_RELEASE) } catch (_: Exception) {} // never start keyed
            }
            onResult(p != null)
        }
    }

    override fun setKeyed(on: Boolean) {
        val p = port ?: return
        send(p, if (on) PTT_KEY else PTT_RELEASE)
    }

    override fun close() {
        try { setKeyed(false) } catch (_: Exception) {} finally {
            try { port?.close() } catch (_: Exception) {}
            port = null
        }
    }

    // The active VFO's mode code from a status request (0x0B), or null if the radio did not
    // answer. 0 = USB, 1 = LSB; 7 is DMR (printed "DIGI" in the manual).
    override fun readMode(): Int? {
        val p = port ?: return null
        return try {
            val buf = ByteArray(64)
            drainStale(p, buf)
            p.write(frame(CMD_STATUS), 500)
            val acc = java.io.ByteArrayOutputStream()
            val deadline = System.currentTimeMillis() + 1000
            while (System.currentTimeMillis() < deadline) {
                val n = p.read(buf, 100)
                if (n > 0) acc.write(buf, 0, n)
                val data = findFrame(acc.toByteArray(), CMD_STATUS)
                if (data != null && data.size >= 12) {
                    val vfoB = data[11].toInt() != 0
                    return (if (vfoB) data[2] else data[1]).toInt() and 0xFF
                }
            }
            null
        } catch (e: Exception) {
            null
        }
    }

    // Mode code and frequency (Hz) of the active VFO from a status request (0x0B), or null.
    // Data layout as rig/pmr171.py parse_status: TX/RX, mode A, mode B, freq A (u32 BE),
    // freq B (u32 BE), active VFO. Display only; the transmit/listen check uses readMode.
    override fun readStatus(): Pair<Int, Long>? {
        val p = port ?: return null
        return try {
            val buf = ByteArray(64)
            drainStale(p, buf)
            p.write(frame(CMD_STATUS), 500)
            val acc = java.io.ByteArrayOutputStream()
            val deadline = System.currentTimeMillis() + 1000
            while (System.currentTimeMillis() < deadline) {
                val n = p.read(buf, 100)
                if (n > 0) acc.write(buf, 0, n)
                val data = findFrame(acc.toByteArray(), CMD_STATUS)
                if (data != null && data.size >= 12) return parseStatus(data)
            }
            null
        } catch (e: Exception) {
            null
        }
    }

    override fun modeName(code: Int) = Companion.modeName(code)
    override fun isSideband(code: Int) = Companion.isSideband(code)

    // Drops stale bytes before a request; bounded (64 reads or 200 ms) so a chattering port
    // cannot hold the caller (and RadioLink's port lock) forever.
    private fun drainStale(p: CatPort, buf: ByteArray) {
        val deadline = System.currentTimeMillis() + 200
        var reads = 0
        while (reads++ < 64 && System.currentTimeMillis() < deadline && p.read(buf, 20) > 0) { /* drop */ }
    }

    /**
     * Sends a PTT frame and waits for the radio's echoed 0x07 reply, as the desktop does.
     * Throws if none arrives, so a key or release the radio missed is reported (and a release
     * is retried by the transmitter) instead of passing as success.
     */
    private fun send(p: CatPort, pttValue: Int) {
        val buf = ByteArray(64)
        drainStale(p, buf)
        p.write(frame(CMD_PTT, byteArrayOf(pttValue.toByte())), 500)
        if (!awaitReply(CMD_PTT, PTT_REPLY_TIMEOUT_MS) { buf.copyOf(maxOf(0, p.read(buf, 100))) }) {
            val what = if (pttValue == PTT_KEY) "key" else "release"
            throw java.io.IOException("the PMR-171 did not confirm the PTT $what")
        }
    }

    companion object {
        const val BAUD = 115200 // the manual gives none; a USB virtual COM port ignores it
        const val CMD_PTT = 0x07
        const val CMD_STATUS = 0x0B
        const val PTT_KEY = 0x00
        const val PTT_RELEASE = 0x01
        /** How long a PTT frame waits for the radio's echo (the desktop allows 1 s too). */
        const val PTT_REPLY_TIMEOUT_MS = 1000L
        val MODES = listOf("USB", "LSB", "CWR", "CWL", "AM", "WFM", "NFM", "DMR", "PKT")

        fun modeName(code: Int): String = MODES.getOrNull(code) ?: "mode $code"

        // (mode code, frequency Hz) of the active VFO from status reply data (>= 12 bytes).
        fun parseStatus(data: ByteArray): Pair<Int, Long> {
            require(data.size >= 12) { "status reply too short" }
            fun u32(at: Int): Long = (0 until 4).fold(0L) { acc, i -> (acc shl 8) or (data[at + i].toLong() and 0xFF) }
            val vfoB = data[11].toInt() != 0
            val mode = (if (vfoB) data[2] else data[1]).toInt() and 0xFF
            return mode to (if (vfoB) u32(7) else u32(3))
        }

        // HF_DSSTV needs single sideband: USB or LSB only.
        fun isSideband(code: Int): Boolean = code == 0 || code == 1

        // Data bytes of the first complete, CRC-valid frame with this command, or null.
        fun findFrame(bytes: ByteArray, cmd: Int): ByteArray? {
            var i = 0
            while (i + 5 <= bytes.size) {
                if (bytes[i] == 0xA5.toByte() && bytes[i + 1] == 0xA5.toByte() &&
                    bytes[i + 2] == 0xA5.toByte() && bytes[i + 3] == 0xA5.toByte()) {
                    val n = bytes[i + 4].toInt() and 0xFF
                    val end = i + 5 + n
                    if (n >= 3 && end <= bytes.size) {
                        val body = bytes.copyOfRange(i + 4, end - 2)
                        val got = ((bytes[end - 2].toInt() and 0xFF) shl 8) or (bytes[end - 1].toInt() and 0xFF)
                        if (crc16(body) == got && (body[1].toInt() and 0xFF) == cmd) {
                            return body.copyOfRange(2, body.size)
                        }
                    }
                }
                i++
            }
            return null
        }

        /**
         * Calls [read] (one chunk per call, possibly empty) until a CRC-valid frame with [cmd]
         * has arrived or [timeoutMs] passes. True if it arrived.
         */
        fun awaitReply(
            cmd: Int,
            timeoutMs: Long,
            now: () -> Long = System::currentTimeMillis,
            read: () -> ByteArray,
        ): Boolean {
            val acc = java.io.ByteArrayOutputStream()
            val deadline = now() + timeoutMs
            while (now() < deadline) {
                acc.write(read())
                if (findFrame(acc.toByteArray(), cmd) != null) return true
            }
            return false
        }

        fun crc16(data: ByteArray): Int {
            var crc = 0xFFFF
            for (b in data) {
                crc = crc xor ((b.toInt() and 0xFF) shl 8)
                repeat(8) {
                    crc = if (crc and 0x8000 != 0) (crc shl 1) xor 0x1021 else crc shl 1
                    crc = crc and 0xFFFF
                }
            }
            return crc
        }

        fun frame(cmd: Int, data: ByteArray = ByteArray(0)): ByteArray {
            val body = byteArrayOf((data.size + 3).toByte(), cmd.toByte()) + data
            val c = crc16(body)
            return byteArrayOf(0xA5.toByte(), 0xA5.toByte(), 0xA5.toByte(), 0xA5.toByte()) +
                body + byteArrayOf((c shr 8).toByte(), (c and 0xFF).toByte())
        }
    }
}
