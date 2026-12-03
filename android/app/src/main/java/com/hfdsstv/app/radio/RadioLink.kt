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

enum class LinkKind { NONE, DIGIRIG, PMR171 }

/** What the status bar shows: the PTT link and, for the PMR-171, its mode and frequency. */
data class LinkState(
    val kind: LinkKind = LinkKind.NONE,
    val connecting: Boolean = false,
    /** e.g. "USB 14.074" (PMR-171 only), null if unknown. */
    val radio: String? = null,
    /** Last mode problem (PMR-171 not in USB/LSB), null if fine or unchecked. */
    val modeProblem: String? = null,
)

/**
 * The PTT link (Digirig RTS or PMR-171 CAT) and USB detach handling. Every access to the PTT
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
                    is DigirigPtt -> drivers.any { it is Cp21xxSerialDriver }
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
                        _state.value = LinkState(kind = kind)
                        onMessage?.invoke("${next.label} PTT ready.")
                        if (kind == LinkKind.PMR171) refreshStatus()
                    } else {
                        _state.value = LinkState()
                        onMessage?.invoke("No ${next.label} USB serial port found, or permission denied.")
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

    /** Re-reads the PMR-171 mode/frequency for the status bar (background). */
    fun refreshStatus() = io.execute { readStatus() }

    private fun readStatus() {
        val pmr = raw as? Pmr171Ptt ?: return
        val st = portLock.withLock { pmr.readStatus() }
        _state.value = _state.value.copy(
            radio = st?.let { (mode, hz) -> "${Pmr171Ptt.modeName(mode)} ${"%.3f".format(java.util.Locale.US, hz / 1e6)}" },
            modeProblem = st?.let { (mode, _) -> problemFor(mode) },
        )
    }

    /**
     * Why the radio's mode stops RX/TX, or null if it is USB/LSB or cannot be checked (the
     * Digirig has no CAT here, so that radio's mode is set by hand). Blocking USB I/O: call it
     * on the RX/TX thread.
     */
    fun modeProblem(): String? {
        val pmr = raw as? Pmr171Ptt ?: return null
        val code = portLock.withLock { pmr.readMode() }
        val problem = if (code == null) "Could not read the PMR-171's mode. Check the USB cable." else problemFor(code)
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
    }
}
