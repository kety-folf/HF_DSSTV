package com.hfdsstv.app.radio

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothSocket
import android.content.Context
import android.util.Log
import com.hoho.android.usbserial.driver.UsbSerialPort
import java.io.IOException
import java.util.UUID
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/** A byte pipe to a CAT radio: a USB serial port or a Bluetooth serial (SPP) link. */
interface CatPort {
    fun write(bytes: ByteArray, timeoutMs: Int)
    /** Reads what has arrived into [buf] (waits up to [timeoutMs]); 0 if nothing came. */
    fun read(buf: ByteArray, timeoutMs: Int): Int
    fun close()
}

class UsbCatPort(private val p: UsbSerialPort) : CatPort {
    override fun write(bytes: ByteArray, timeoutMs: Int) = p.write(bytes, timeoutMs)
    override fun read(buf: ByteArray, timeoutMs: Int) = p.read(buf, timeoutMs)
    override fun close() = p.close()
}

/**
 * Bluetooth serial (SPP, RFCOMM) to a paired radio, e.g. the PMR-171, which takes the same CAT
 * frames over Bluetooth as over USB. A reader thread queues what arrives so [read] can time
 * out like a USB serial read; [onLost] runs (on that thread) if the link drops by itself.
 */
class BluetoothCatPort(
    private val socket: BluetoothSocket,
    private val onLost: () -> Unit,
) : CatPort {
    private val chunks = LinkedBlockingQueue<ByteArray>()
    private var pending: ByteArray? = null
    @Volatile private var closed = false

    init {
        Thread({
            val buf = ByteArray(256)
            try {
                val input = socket.inputStream
                while (!closed) {
                    val n = input.read(buf)
                    if (n < 0) break
                    if (n > 0) chunks.put(buf.copyOf(n))
                }
            } catch (_: IOException) {
            }
            if (!closed) {
                closed = true
                Log.w(TAG, "Bluetooth serial link lost")
                try { onLost() } catch (_: Exception) {}
            }
        }, "bt-serial-rx").apply { isDaemon = true }.start()
    }

    override fun write(bytes: ByteArray, timeoutMs: Int) {
        if (closed) throw IOException("Bluetooth link closed")
        socket.outputStream.write(bytes)
        socket.outputStream.flush()
    }

    override fun read(buf: ByteArray, timeoutMs: Int): Int {
        val c = pending ?: chunks.poll(timeoutMs.toLong(), TimeUnit.MILLISECONDS) ?: return 0
        val n = minOf(c.size, buf.size)
        c.copyInto(buf, 0, 0, n)
        pending = if (n < c.size) c.copyOfRange(n, c.size) else null
        return n
    }

    override fun close() {
        closed = true
        try { socket.close() } catch (_: IOException) {}
    }

    companion object {
        private const val TAG = "HF_DSSTV"
        val SPP: UUID = UUID.fromString("00001101-0000-1000-8000-00805F9B34FB")

        private fun adapter(context: Context): BluetoothAdapter? =
            context.getSystemService(BluetoothManager::class.java)?.adapter

        /**
         * Paired devices that may take serial (SPP) connections, likely radios first: names
         * with PMR, 171 or Q900. Needs BLUETOOTH_CONNECT on Android 12+ (else empty).
         */
        @SuppressLint("MissingPermission")
        fun pairedRadios(context: Context): List<BluetoothDevice> = try {
            val bonded = adapter(context)?.bondedDevices.orEmpty().toList()
            val spp = bonded.filter { d -> d.uuids?.any { it.uuid == SPP } ?: true }
            (spp.ifEmpty { bonded }).sortedByDescending { d ->
                val n = d.name.orEmpty().uppercase()
                n.contains("PMR") || n.contains("171") || n.contains("Q900")
            }
        } catch (e: SecurityException) {
            emptyList()
        }

        @SuppressLint("MissingPermission")
        fun deviceName(context: Context, address: String): String? = try {
            adapter(context)?.getRemoteDevice(address)?.name
        } catch (_: Exception) {
            null
        }

        /** Connects to [address] (blocking, several seconds at most); throws on failure. */
        @SuppressLint("MissingPermission")
        fun connect(context: Context, address: String, onLost: () -> Unit): BluetoothCatPort {
            val a = adapter(context) ?: throw IOException("this phone has no Bluetooth")
            if (!a.isEnabled) throw IOException("Bluetooth is off")
            val dev = a.getRemoteDevice(address)
            try { a.cancelDiscovery() } catch (_: SecurityException) {} // needs BLUETOOTH_SCAN on 12+
            val s = dev.createRfcommSocketToServiceRecord(SPP)
            try {
                s.connect()
            } catch (e: IOException) {
                try { s.close() } catch (_: IOException) {}
                throw e
            }
            return BluetoothCatPort(s, onLost)
        }
    }
}
