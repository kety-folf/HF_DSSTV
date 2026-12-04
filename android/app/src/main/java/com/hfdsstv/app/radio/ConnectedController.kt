package com.hfdsstv.app.radio

import android.util.Log
import com.hfdsstv.app.ArqCommand
import com.hfdsstv.app.HfCore
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/** The connected-mode driver half of the JNI surface (fake in tests). Handles are from `arqNew`. */
interface ArqCore {
    fun arqNew(configJson: String): Long
    fun arqConnect(h: Long, call: String, webp: ByteArray, width: Int, height: Int, family: Int, nowMs: Double)
    fun arqOnRx(h: Long, rx: Long, nowMs: Double)
    fun arqOnPlayed(h: Long, overId: Long, nowMs: Double)
    fun arqAccept(h: Long, nowMs: Double)
    fun arqDecline(h: Long, nowMs: Double)
    fun arqAbort(h: Long, nowMs: Double)
    fun arqPoll(h: Long, nowMs: Double): String
    fun arqTakePcm(h: Long, overId: Long): ShortArray
    fun arqState(h: Long): String
    fun arqFree(h: Long)

    object Native : ArqCore {
        override fun arqNew(configJson: String) = HfCore.arqNew(configJson)
        override fun arqConnect(h: Long, call: String, webp: ByteArray, width: Int, height: Int, family: Int, nowMs: Double) =
            HfCore.arqConnect(h, call, webp, width, height, family, nowMs)
        override fun arqOnRx(h: Long, rx: Long, nowMs: Double) = HfCore.arqOnRx(h, rx, nowMs)
        override fun arqOnPlayed(h: Long, overId: Long, nowMs: Double) = HfCore.arqOnPlayed(h, overId, nowMs)
        override fun arqAccept(h: Long, nowMs: Double) = HfCore.arqAccept(h, nowMs)
        override fun arqDecline(h: Long, nowMs: Double) = HfCore.arqDecline(h, nowMs)
        override fun arqAbort(h: Long, nowMs: Double) = HfCore.arqAbort(h, nowMs)
        override fun arqPoll(h: Long, nowMs: Double) = HfCore.arqPoll(h, nowMs)
        override fun arqTakePcm(h: Long, overId: Long) = HfCore.arqTakePcm(h, overId)
        override fun arqState(h: Long) = HfCore.arqState(h)
        override fun arqFree(h: Long) = HfCore.arqFree(h)
    }
}

/**
 * Runs one connected-mode driver ([ArqCore]) for the app. The only path that keys PTT is
 * [TransmitController.transmit], which the controller calls for each `Play`; the controller holds
 * no PTT reference. Receive pauses while an over plays and resumes by itself.
 *
 * Threads: a "connected" thread polls the driver every [pollMs] and dispatches its commands;
 * a "connected-tx" thread plays the overs, so a `StopTx` can still cut an over on the air.
 * [stop] (app stop, USB detach, crash) aborts the session and un-keys at once.
 */
class ConnectedController(
    private val core: ArqCore,
    private val rx: RxControl,
    private val tx: TransmitController,
    /** A finished picture from the driver (called on the controller thread: hand it to a store thread). */
    private val onReceived: (ArqCommand.Received) -> Unit,
    /** One-line status for the operator. */
    private val onStatus: (String) -> Unit,
    /** Driver config JSON (`arqNew`). */
    private val config: () -> String,
    private val nowMs: () -> Long = { android.os.SystemClock.elapsedRealtime() },
    private val pollMs: Long = POLL_MS,
    private val playExecutor: ExecutorService = Executors.newSingleThreadExecutor { r ->
        Thread(r, "connected-tx").apply { isDaemon = true }
    },
) {
    private val lock = Any()
    /** The driver handle; 0 when none. Guarded by [lock]. */
    private var handle = 0L
    @Volatile private var running = false
    /** Bumped by every abort, so an over queued before it never keys. */
    @Volatile private var epoch = 0L

    /** Places a caller session. Returns the problem for the operator, or null when the call is placed. */
    fun connect(call: String, webp: ByteArray, width: Int, height: Int, family: Int): String? {
        if (tx.isBusy) return "The transmitter is busy. Try again in a moment."
        synchronized(lock) {
            if (handle == 0L) {
                handle = try {
                    core.arqNew(config())
                } catch (e: Exception) {
                    return "Connected mode unavailable: ${e.message}"
                }
            }
            try {
                core.arqConnect(handle, call, webp, width, height, family, nowMs().toDouble())
            } catch (e: Exception) {
                return e.message ?: "Could not place the call."
            }
        }
        startLoop()
        return null
    }

    fun accept() = withHandle { h, now -> core.arqAccept(h, now) }

    fun decline() = withHandle { h, now -> core.arqDecline(h, now) }

    /** Operator abort: un-key now and end the session. */
    fun abort() {
        epoch++
        tx.abort()
        withHandle { h, now -> core.arqAbort(h, now) }
    }

    /** Ends everything and un-keys now (app stop, USB detach, crash). The driver is freed on its thread. */
    fun stop(reason: String) {
        abort()
        running = false
        if (reason.isNotEmpty()) onStatus(reason)
    }

    private fun withHandle(f: (Long, Double) -> Unit) {
        synchronized(lock) {
            if (handle == 0L) return
            try {
                f(handle, nowMs().toDouble())
            } catch (e: Exception) {
                Log.e(TAG, "driver call failed", e)
                onStatus("Connected mode: ${e.message}")
            }
        }
    }

    private fun startLoop() {
        synchronized(lock) {
            if (running) return
            running = true
            Thread({ loop() }, "connected").apply { isDaemon = true; start() }
        }
    }

    private fun loop() {
        try {
            while (running) {
                val h = synchronized(lock) { handle }
                if (h == 0L) break
                val now = nowMs().toDouble()
                val rxh = rx.driverRx
                if (rxh != 0L) {
                    // a receiver that went away meanwhile is just missed for this tick
                    try {
                        core.arqOnRx(h, rxh, now)
                    } catch (e: IllegalArgumentException) {
                        Log.w(TAG, "receiver gone: ${e.message}")
                    }
                }
                for (c in ArqCommand.parseAll(core.arqPoll(h, now))) dispatch(c, h)
                Thread.sleep(pollMs)
            }
        } catch (e: InterruptedException) {
            // stopping
        } catch (e: Throwable) {
            Log.e(TAG, "connected driver failed", e)
            epoch++
            tx.abort() // un-keys
            synchronized(lock) {
                if (handle != 0L) try { core.arqAbort(handle, nowMs().toDouble()) } catch (_: Throwable) {}
            }
            onStatus("Connected session ended: ${e.javaClass.simpleName}: ${e.message}")
        } finally {
            running = false
            synchronized(lock) {
                if (handle != 0L) {
                    try { core.arqFree(handle) } catch (_: Throwable) {}
                    handle = 0L
                }
            }
        }
    }

    private fun dispatch(c: ArqCommand, h: Long) {
        when (c) {
            is ArqCommand.Play -> play(c, h)
            is ArqCommand.StopTx -> {
                epoch++
                tx.abort()
            }
            is ArqCommand.Received -> onReceived(c)
            is ArqCommand.Completed -> onStatus("Picture delivered to ${c.header.toCall}.")
            is ArqCommand.Failed -> onStatus("Connected call failed: ${c.reason}")
            is ArqCommand.Incoming -> onStatus("Incoming call from ${c.from}: accept or decline.")
            is ArqCommand.Log -> Log.i(TAG, c.message)
            is ArqCommand.State, is ArqCommand.Progress -> Unit
        }
    }

    private fun play(c: ArqCommand.Play, h: Long) {
        val pcm = try {
            core.arqTakePcm(h, c.overId)
        } catch (e: IllegalArgumentException) {
            ShortArray(0)
        }
        val myEpoch = epoch
        playExecutor.execute {
            if (epoch == myEpoch && pcm.isNotEmpty()) {
                rx.pause()
                try {
                    if (!tx.transmit(pcm, c.rate)) {
                        (tx.state.value as? TxState.Error)?.let { onStatus(it.message) }
                    }
                } finally {
                    rx.resume()
                }
            }
            // always report the over: a stale or stopped one is ignored by the driver
            synchronized(lock) {
                if (handle != 0L) try {
                    core.arqOnPlayed(handle, c.overId, nowMs().toDouble())
                } catch (e: IllegalArgumentException) {
                    Log.w(TAG, "over reported after the session ended: ${e.message}")
                }
            }
        }
    }

    companion object {
        private const val TAG = "HF_DSSTV"
        const val POLL_MS = 30L
    }
}
