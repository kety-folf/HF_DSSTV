package com.hfdsstv.app.radio

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.os.Build
import android.util.Log
import com.hoho.android.usbserial.driver.Cp21xxSerialDriver
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

enum class LinkKind { NONE, DIGIRIG, PMR171, CIV, VOX }

/** What the status bar shows: the PTT link and, for a CAT radio, its mode and frequency. */
data class LinkState(
    val kind: LinkKind = LinkKind.NONE,
    /** The connected radio's name ("Digirig", "PMR-171", "X6100"...), null if none. */
    val label: String? = null,
    val connecting: Boolean = false,
    /** e.g. "USB 14.074" (CAT radios only), null if unknown. */
    val radio: String? = null,
    /** Last mode problem (a CAT radio not in USB/LSB), null if fine or unchecked. */
    val modeProblem: String? = null,
)

/**
 * The PTT link (Digirig RTS, PMR-171 or CI-V CAT) and USB detach handling. Every access to the PTT
 * serial port (keying, mode/status reads) goes through one lock so a status read can never
 * steal the reply to another request. USB I/O runs on a background executor or the calling
 * (TX/RX) thread, never the main thread, except [Ptt.setKeyed]`(false)` from an abort.
 */
class RadioLink(private val context: Context) {
    private val app = context.applicationContext
    private val _state = MutableStateFlow(LinkState())
    val state: StateFlow<LinkState> = _state.asStateFlow()

    private val io = Executors.newSingleThreadExecutor { r -> Thread(r, "radio-io").apply { isDaemon = true } }
    /** A ReentrantLock (not `synchronized`) so [emergencyUnkey] can give up instead of deadlocking. */
    private val portLock = ReentrantLock()
    @Volatile private var raw: Ptt? = null
    /** Bumped by each connect/disconnect on the main thread; a stale open result is closed, not used. */
    @Volatile private var connectSeq = 0L

    /** Called (on the main thread) when any USB device is detached, before the link is closed. */
    var onDetach: ((UsbDevice?) -> Unit)? = null
    /** Called (on radio-io) when a Bluetooth CAT link drops by itself, after the link is closed. */
    var onLost: (() -> Unit)? = null
    /** Messages for the user (connect results). */
    var onMessage: ((String) -> Unit)? = null

    /** The open PTT, wrapped so keying shares the port lock with status reads; null if none. */
    val ptt: Ptt?
        get() = raw?.takeIf { it.isOpen }?.let { LockedPtt(it, portLock) }

    private val detachReceiver = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context, intent: Intent) {
            if (intent.action != UsbManager.ACTION_USB_DEVICE_DETACHED) return
            @Suppress("DEPRECATION")
            val dev: UsbDevice? = intent.getParcelableExtra(UsbManager.EXTRA_DEVICE)
            Log.w(TAG, "USB detached: ${dev?.productName}")
            onDetach?.invoke(dev)
            // Close the link if its kind of serial device is gone (the same choice open() makes).
            io.execute {
                val p = raw ?: return@execute
                val drivers = try { UsbSerialOpener.drivers(app) } catch (_: Exception) { emptyList() }
                val stillThere = when (p) {
                    is VoxPtt -> true // no USB device
                    is Pmr171Ptt -> if (p.bluetoothAddress != null) true else drivers.any { it !is Cp21xxSerialDriver }
                    is DigirigPtt -> drivers.any { it is Cp21xxSerialDriver }
                    is CivPtt -> drivers.any { it.device.deviceId == p.deviceId }
                    else -> drivers.any { it !is Cp21xxSerialDriver }
                }
                if (!stillThere) closeNow("${p.label} unplugged. Un-key the radio by hand if it is still transmitting.")
            }
        }
    }

    init {
        val f = IntentFilter(UsbManager.ACTION_USB_DEVICE_DETACHED)
        // A system broadcast is delivered to a not-exported receiver too.
        if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(detachReceiver, f, Context.RECEIVER_NOT_EXPORTED)
        else app.registerReceiver(detachReceiver, f)
    }

    fun connectDigirig() = connect(DigirigPtt(app), LinkKind.DIGIRIG)
    fun connectPmr171() = connect(Pmr171Ptt(app), LinkKind.PMR171)
    fun connectCiv(radio: CivRadio) = connect(CivPtt(app, radio), LinkKind.CIV)
    fun connectVox() = connect(VoxPtt(), LinkKind.VOX)

    /** PMR-171 CAT over Bluetooth serial to the paired radio at [address]. */
    fun connectPmr171Bluetooth(address: String) {
        val p = Pmr171Ptt(app, address)
        p.onLost = {
            io.execute {
                if (raw === p) {
                    closeNow("PMR-171 Bluetooth link lost. Un-key the radio by hand if it is still transmitting.")
                    onLost?.invoke()
                }
            }
        }
        connect(p, LinkKind.PMR171)
    }

    /**
     * Takes the old port out of use at once (main thread), then on radio-io closes it and only
     * after that opens [next], so the old port's close (RTS off, interface disable) can never
     * land on the new port of the same chip. Connecting while connected re-opens the port.
     */
    private fun connect(next: Ptt, kind: LinkKind) {
        val seq = ++connectSeq
        val old = raw
        raw = null
        _state.value = LinkState(kind = LinkKind.NONE, connecting = true)
        io.execute {
            if (old != null) closePort(old)
            if (seq != connectSeq) return@execute // a newer connect/disconnect came meanwhile
            // open() may show the USB permission dialog; then its callback arrives on the main thread.
            try {
                next.open { ok ->
                    if (seq != connectSeq) {
                        // Superseded while waiting for permission: never leave this port open.
                        if (ok) io.execute { closePort(next) }
                        return@open
                    }
                    if (ok) {
                        raw = next
                        _state.value = LinkState(kind = kind, label = next.label)
                        onMessage?.invoke(
                            if (next is VoxPtt) "VOX: the radio must key itself on the audio. Turn VOX on in the radio."
                            else "${next.label} PTT ready."
                        )
                        if (next is CatRadio) refreshStatus()
                    } else {
                        _state.value = LinkState()
                        val why = if (next is Pmr171Ptt && next.bluetoothAddress != null) {
                            onMessage?.invoke("Could not connect to the PMR-171 over Bluetooth. Check that it is on, paired and in range, and that Bluetooth is on.")
                            return@open
                        } else if (next is CivPtt) ", permission denied, or the radio did not answer at CI-V address %02Xh (check its CI-V address and baud, 19200)".format(next.radio.addr)
                            else ", or permission denied"
                        onMessage?.invoke("No ${next.label} USB serial port found$why.")
                    }
                }
            } catch (e: Exception) {
                if (seq == connectSeq) _state.value = LinkState()
                onMessage?.invoke("Could not open the ${next.label}: ${e.message}")
            }
        }
    }

    fun disconnect() {
        connectSeq++ // a connect still waiting for its port is dropped
        io.execute { closeNow(null) }
    }

    /** Closes the link (PTT released by Ptt.close). Blocking; call off the main thread. */
    fun closeNow(reason: String?) {
        val p = raw ?: return
        raw = null
        closePort(p)
        _state.value = LinkState()
        reason?.let { onMessage?.invoke(it) }
    }

    /** Closes [p] under the port lock (its close releases PTT). Blocking. */
    private fun closePort(p: Ptt) {
        portLock.withLock { try { p.close() } catch (_: Exception) {} }
    }

    /**
     * Crash backstop ([PttCrashGuard]): un-keys the open PTT directly, but only if the port lock
     * comes free within [EMERGENCY_LOCK_MS], so a crash handler never hangs behind a stuck holder.
     */
    fun emergencyUnkey(): Boolean = unkeyWithin(portLock, raw, EMERGENCY_LOCK_MS)

    /** Re-reads the CAT radio's mode/frequency for the status bar (background). */
    fun refreshStatus() = io.execute { readStatus() }

    private fun readStatus() {
        val cat = raw as? CatRadio ?: return
        val st = portLock.withLock { cat.readStatus() }
        _state.value = _state.value.copy(
            radio = st?.let { (mode, hz) -> "${cat.modeName(mode)} ${"%.3f".format(java.util.Locale.US, hz / 1e6)}" },
            modeProblem = st?.let { (mode, _) -> problemFor(cat, mode) },
        )
    }

    /**
     * Why the radio's mode stops RX/TX, or null if it is USB/LSB or cannot be checked (the
     * Digirig has no CAT here, so that radio's mode is set by hand). Blocking USB I/O: call it
     * on the RX/TX thread.
     */
    fun modeProblem(): String? {
        val cat = raw as? CatRadio ?: return null
        val code = portLock.withLock { cat.readMode() }
        val problem = if (code == null) "Could not read the ${cat.label}'s mode. Check the USB cable." else problemFor(cat, code)
        _state.value = _state.value.copy(modeProblem = problem)
        if (code != null) io.execute { readStatus() } // refresh the frequency shown
        return problem
    }

    /** Releases PTT and closes the port (ViewModel cleared). Returns at once; the close runs on radio-io. */
    fun shutdown() {
        connectSeq++
        try { app.unregisterReceiver(detachReceiver) } catch (_: Exception) {}
        try { io.execute { closeNow(null) } } catch (_: Exception) {}
        io.shutdown() // queued close still runs
    }

    private class LockedPtt(private val inner: Ptt, private val lock: ReentrantLock) : Ptt {
        override val label get() = inner.label
        override val isOpen get() = inner.isOpen
        override fun open(onResult: (Boolean) -> Unit) = inner.open(onResult)
        override fun setKeyed(on: Boolean) = lock.withLock { inner.setKeyed(on) }
        override fun close() = lock.withLock { inner.close() }
        override fun equals(other: Any?) = other is LockedPtt && other.inner === inner
        override fun hashCode() = System.identityHashCode(inner)
    }

    companion object {
        private const val TAG = "HF_DSSTV"
        /** How long [emergencyUnkey] waits for the port lock. */
        const val EMERGENCY_LOCK_MS = 300L

        /**
         * `ptt.setKeyed(false)` under [lock] if the lock is free within [timeoutMs] (a holder on
         * the calling thread counts as free). True if the release was sent; never throws.
         */
        fun unkeyWithin(lock: ReentrantLock, ptt: Ptt?, timeoutMs: Long): Boolean {
            if (ptt == null) return false
            val got = try { lock.tryLock(timeoutMs, TimeUnit.MILLISECONDS) } catch (_: InterruptedException) { false }
            if (!got) return false
            return try {
                ptt.setKeyed(false)
                true
            } catch (_: Throwable) {
                false
            } finally {
                lock.unlock()
            }
        }

        fun problemFor(code: Int): String? =
            if (Pmr171Ptt.isSideband(code)) null
            else "The PMR-171 is in ${Pmr171Ptt.modeName(code)} mode. Set it to USB or LSB first."

        fun problemFor(cat: CatRadio, code: Int): String? =
            if (cat.isSideband(code)) null
            else "The ${cat.label} is in ${cat.modeName(code)} mode. Set it to USB or LSB first."
    }
}
