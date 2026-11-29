package com.hfdsstv.poc

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import com.hoho.android.usbserial.driver.UsbSerialDriver
import com.hoho.android.usbserial.driver.UsbSerialPort
import com.hoho.android.usbserial.driver.UsbSerialProber

// Digirig PTT: the Digirig's USB serial chip (CP210x) is driven like a COM port.
// PTT is keyed by holding RTS high. The CAT baud rate is set but unused for PTT alone.
// Radios wired for RTS PTT on the Digirig's cable are the default assumption here;
// if your radio keys on DTR instead, change setDtr in setKeyed.
class DigirigPtt(private val context: Context) {
    private val usbManager = context.getSystemService(Context.USB_SERVICE) as UsbManager
    private var port: UsbSerialPort? = null

    fun findDriver(): UsbSerialDriver? =
        UsbSerialProber.getDefaultProber().findAllDrivers(usbManager).firstOrNull()

    // Asks Android for USB permission if needed, then opens the port. onResult gets true on success.
    fun open(onResult: (Boolean) -> Unit) {
        val driver = findDriver()
        if (driver == null) {
            onResult(false)
            return
        }
        val device: UsbDevice = driver.device
        if (usbManager.hasPermission(device)) {
            onResult(openPort(driver))
            return
        }
        val action = "com.hfdsstv.poc.USB_PERMISSION"
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context, intent: Intent) {
                ctx.unregisterReceiver(this)
                val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
                onResult(granted && openPort(driver))
            }
        }
        context.registerReceiver(receiver, IntentFilter(action), Context.RECEIVER_NOT_EXPORTED)
        val pi = PendingIntent.getBroadcast(
            context, 0, Intent(action),
            PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        usbManager.requestPermission(device, pi)
    }

    private fun openPort(driver: UsbSerialDriver): Boolean {
        val connection = usbManager.openDevice(driver.device) ?: return false
        val p = driver.ports.firstOrNull() ?: return false
        return try {
            p.open(connection)
            p.setParameters(38400, 8, UsbSerialPort.STOPBITS_1, UsbSerialPort.PARITY_NONE)
            p.setRTS(false)
            port = p
            true
        } catch (e: Exception) {
            false
        }
    }

    fun setKeyed(on: Boolean) {
        port?.setRTS(on)
    }

    fun close() {
        setKeyed(false)
        port?.close()
        port = null
    }

    val isOpen: Boolean get() = port != null
}
