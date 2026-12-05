package com.hfdsstv.app.radio

import android.util.Log
import com.hfdsstv.app.ArqCommand
import com.hfdsstv.app.HfCore
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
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

/** The active session as the UI sees it. [state] is the core's state name (e.g. PENDING_USER, DONE). */
data class SessionView(val role: String, val state: String, val peer: String)

/** Parses `arqState` (`null` or `{"role","state","peer"}`). */
fun parseSessionView(json: String): SessionView? {
    if (json == "null" || json.isBlank()) return null
    val o = org.json.JSONObject(json)
    return SessionView(o.getString("role"), o.getString("state"), o.getString("peer"))
}

/**
 * Runs one connected-mode driver ([ArqCore]) for the app. The only path that keys PTT is
 * [TransmitController.transmit], which the controller calls for each `Play`; the controller holds
 * no PTT reference. Receive pauses while an over plays and resumes by itself.
 *
 * Threads: a "connected" thread polls the driver every [pollMs] and dispatches its commands;
 * a "connected-tx" thread plays the overs, so a `StopTx` can still cut an over on the air.
 * [stop] (app stop, USB detach, crash) aborts the session and un-keys at once.
 *
 * Sessions are numbered by [generation]. A poll loop acts only while its own number is current,
 * and [stop] bumps the number and frees the handle itself, so a loop still winding down can never
 * free the handle of a session started after it.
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
    /** Number of the current session. Guarded by [lock]. */
    private var generation = 0L
    /** Generation of the poll loop that is running, or -1. Guarded by [lock]. */
    private var loopGeneration = -1L
    /** Bumped by every abort, so an over queued before it never keys. */
    @Volatile private var epoch = 0L
    /** True while a connected over is on the air (it outlives its session, e.g. a Disconnect). */
    @Volatile private var playingOver = false

    private val _session = MutableStateFlow<SessionView?>(null)
    /** The active session, or null. Updated by the poll loop. */
    val session: StateFlow<SessionView?> = _session.asStateFlow()

    private val _ended = MutableStateFlow<SessionView?>(null)
    /**
     * The session that just ended (state DONE or FAILED), kept so the UI can show its result for a
     * while. The UI calls [clearEnded] when the linger is over; a new call clears it too.
     */
    val ended: StateFlow<SessionView?> = _ended.asStateFlow()

    fun clearEnded() {
        _ended.value = null
    }

    /** Places a caller session. Returns the problem for the operator, or null when the call is placed. */
    fun connect(call: String, webp: ByteArray, width: Int, height: Int, family: Int): String? {
        if (tx.isBusy) return "The transmitter is busy. Try again in a moment."
        _ended.value = null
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

    /**
     * Runs the driver while the receiver listens, so an incoming call is heard. Idempotent.
     * Returns why it cannot run (e.g. no callsign yet), or null.
     */
    fun listen(): String? {
        synchronized(lock) {
            if (handle == 0L) {
                handle = try {
                    core.arqNew(config())
                } catch (e: Exception) {
                    Log.w(TAG, "connected listening off: ${e.message}")
                    return "Connected calls are off: ${e.message}"
                }
            }
        }
        startLoop()
        return null
    }

    /**
     * Listening stopped: ends a running session (and un-keys it) like [stop]; an idle driver is
     * only freed, so a broadcast on the air is left alone.
     */
    fun release(reason: String = "") {
        if (_session.value != null || playingOver) stop(reason) else shutdown("", unkey = false)
    }

    /** Settings changed: an idle driver is rebuilt with the new config (a session keeps its own). */
    fun refreshIfIdle(listening: Boolean) {
        if (_session.value != null || playingOver) return
        if (synchronized(lock) { handle == 0L }) return
        shutdown("", unkey = false)
        if (listening) listen()?.let(onStatus)
    }

    /** Lets the connected-tx thread go (ViewModel cleared). Call after [stop]. */
    fun close() {
        playExecutor.shutdown()
    }

    fun accept() = withHandle { h, now -> core.arqAccept(h, now) }

    fun decline() = withHandle { h, now -> core.arqDecline(h, now) }

    /** Operator abort: un-key now and end the session. */
    fun abort() {
        epoch++
        tx.abort()
        withHandle { h, now -> core.arqAbort(h, now) }
    }

    /** Ends everything and un-keys now (app stop, USB detach, crash). */
    fun stop(reason: String) = shutdown(reason, unkey = true)

    private fun shutdown(reason: String, unkey: Boolean) {
        if (unkey) abort() else epoch++ // a queued over never keys either way
        val toFree: Long
        synchronized(lock) {
            toFree = handle
            handle = 0L
            generation++ // the running loop, if any, sees it and exits
        }
        if (toFree != 0L) try { core.arqFree(toFree) } catch (_: Throwable) {}
        _session.value = null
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
            if (loopGeneration == generation) return // this session's loop is already running
            val my = generation
            loopGeneration = my
            Thread({ loop(my) }, "connected").apply { isDaemon = true; start() }
        }
    }

    /** True while [my] is still the current session. */
    private fun current(my: Long): Boolean = synchronized(lock) { generation == my }

    private fun loop(my: Long) {
        try {
            while (current(my)) {
                val h = synchronized(lock) { if (generation == my) handle else 0L }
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
                publishSession(my, h)
                Thread.sleep(pollMs)
            }
        } catch (e: InterruptedException) {
            // stopping
        } catch (e: Throwable) {
            if (!current(my)) return // stopped while a call was in flight: not an error
            Log.e(TAG, "connected driver failed", e)
            epoch++
            tx.abort() // un-keys
            synchronized(lock) {
                if (generation == my && handle != 0L) try { core.arqAbort(handle, nowMs().toDouble()) } catch (_: Throwable) {}
            }
            onStatus("Connected session ended: ${e.javaClass.simpleName}: ${e.message}")
        } finally {
            synchronized(lock) {
                if (loopGeneration == my) loopGeneration = -1L
                // a session that ended by itself frees its handle; a stopped one was freed by stop()
                if (generation == my) _session.value = null
                if (generation == my && handle != 0L) {
                    try { core.arqFree(handle) } catch (_: Throwable) {}
                    handle = 0L
                }
            }
        }
    }

    /** Publishes the driver's session state, but only while [my] is still the current session. */
    private fun publishSession(my: Long, h: Long) {
        val v = try {
            parseSessionView(core.arqState(h))
        } catch (e: Exception) {
            null
        }
        if (current(my)) _session.value = v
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
            is ArqCommand.State -> {
                if (c.state == "DONE" || c.state == "FAILED") {
                    // the session closes in this same poll, so keep its last view for the UI
                    _session.value?.let { _ended.value = it.copy(state = c.state) }
                }
            }
            is ArqCommand.Progress -> Unit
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
            // the Send tab may be transmitting: hold this over until it is done, up to a cap
            val until = nowMs() + BUSY_HOLD_MS
            while (tx.isBusy && epoch == myEpoch && nowMs() < until) Thread.sleep(BUSY_POLL_MS)
            if (tx.isBusy && epoch == myEpoch) onStatus("The transmitter stayed busy; a connected over was not sent.")
            if (epoch == myEpoch && !tx.isBusy && pcm.isNotEmpty()) {
                rx.pause()
                playingOver = true
                try {
                    // The epoch is checked again under the transmitter's claim lock: an abort
                    // racing this claim bumps it first, so the over is either refused here or
                    // claimed and then cut by that abort's tx.abort(). A Send-tab claim made
                    // after the check above is never taken over (send refuses a busy transmitter).
                    when (tx.send(pcm, c.rate, stillWanted = { epoch == myEpoch })) {
                        TxResult.FAILED -> (tx.state.value as? TxState.Error)?.let { onStatus(it.message) }
                        TxResult.NOT_STARTED -> if (epoch == myEpoch) {
                            onStatus("The transmitter was busy; a connected over was not sent.")
                        }
                        TxResult.SENT -> Unit
                    }
                } finally {
                    playingOver = false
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
        /** How long an over waits for a busy transmitter before it is given up. */
        const val BUSY_HOLD_MS = 20_000L
        const val BUSY_POLL_MS = 50L
    }
}
