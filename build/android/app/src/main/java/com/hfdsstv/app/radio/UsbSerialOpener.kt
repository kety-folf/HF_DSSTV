package com.hfdsstv.app.radio

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbManager
import android.os.Build
import com.hoho.android.usbserial.driver.UsbSerialDriver
import com.hoho.android.usbserial.driver.UsbSerialPort
import com.hoho.android.usbserial.driver.UsbSerialProber

// Finds a USB serial device, asks Android for permission if needed, and opens its first port.
// Shared by the Digirig (CP210x) and the PMR-171 (its own USB virtual COM port).
object UsbSerialOpener {
    private const val ACTION = "com.hfdsstv.app.USB_PERMISSION"

    fun drivers(context: Context): List<UsbSerialDriver> {
        val um = context.getSystemService(Context.USB_SERVICE) as UsbManager
        return UsbSerialProber.getDefaultProber().findAllDrivers(um)
    }

    // pick chooses the device; onResult gets the open port, or null (not found, denied, failed).
    fun open(
        context: Context,
        baud: Int,
        pick: (List<UsbSerialDriver>) -> UsbSerialDriver?,
        onResult: (UsbSerialPort?) -> Unit,
    ) {
        val um = context.getSystemService(Context.USB_SERVICE) as UsbManager
        val driver = pick(drivers(context))
        if (driver == null) {
            onResult(null)
            return
        }
        if (um.hasPermission(driver.device)) {
            onResult(openPort(um, driver, baud))
            return
        }
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context, intent: Intent) {
                ctx.unregisterReceiver(this)
                val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
                onResult(if (granted) openPort(um, driver, baud) else null)
            }
        }
        val filter = IntentFilter(ACTION)
        if (Build.VERSION.SDK_INT >= 33) {
            context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            context.registerReceiver(receiver, filter)
        }
        // Android 14 throws if a FLAG_MUTABLE PendingIntent wraps an implicit Intent, so the
        // Intent names this app's package. MUTABLE is needed: the system adds the grant extra.
        val intent = Intent(ACTION).setPackage(context.packageName)
        val flags = if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
        val pi = PendingIntent.getBroadcast(context, 0, intent, flags or PendingIntent.FLAG_UPDATE_CURRENT)
        um.requestPermission(driver.device, pi)
    }

    private fun openPort(um: UsbManager, driver: UsbSerialDriver, baud: Int): UsbSerialPort? {
        val connection = um.openDevice(driver.device) ?: return null
        val p = driver.ports.firstOrNull() ?: return null
        return try {
            p.open(connection)
            p.setParameters(baud, 8, UsbSerialPort.STOPBITS_1, UsbSerialPort.PARITY_NONE)
            try {
                p.setRTS(false) // never start keyed on an RTS-wired cable
                p.setDTR(false)
            } catch (e: Exception) {
                // some USB serial chips do not support control lines; CAT PTT does not need them
            }
            p
        } catch (e: Exception) {
            try { p.close() } catch (_: Exception) {}
            null
        }
    }
}
