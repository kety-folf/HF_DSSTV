package com.hfdsstv.app.radio

import android.content.Context
import com.hoho.android.usbserial.driver.Cp21xxSerialDriver
import com.hoho.android.usbserial.driver.UsbSerialPort

// Digirig PTT: the Digirig's USB serial chip (CP210x) is driven like a COM port.
// PTT is keyed by holding RTS high. If your radio keys on DTR instead, use setDTR in setKeyed.
class DigirigPtt(private val context: Context) : Ptt {
    /** Written on open/close (main or radio-io thread), read on the tx and release threads. */
    @Volatile private var port: UsbSerialPort? = null
    override val label = "Digirig"
    override val isOpen: Boolean get() = port != null

    override fun open(onResult: (Boolean) -> Unit) {
        UsbSerialOpener.open(context, 38400, { list ->
            list.firstOrNull { it is Cp21xxSerialDriver } ?: list.firstOrNull()
        }) { p ->
            port = p
            onResult(p != null)
        }
    }

    override fun setKeyed(on: Boolean) {
        port?.setRTS(on)
    }

    override fun close() {
        try { setKeyed(false) } finally {
            try { port?.close() } catch (_: Exception) {}
            port = null
        }
    }
}
