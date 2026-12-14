package com.hfdsstv.app.radio

import android.media.AudioTrack
import android.util.Log
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** The part of [AudioTrack] the transmitter uses (fake in tests). */
interface AudioTrackLike {
    fun play()
    /** Blocking write of [len] samples from [off]; returns samples written or a negative error. */
    fun write(pcm: ShortArray, off: Int, len: Int): Int
    /** Frames played so far. */
    val playbackHeadPosition: Int
    fun pause()
    fun flush()
    fun stop()
    fun release()
}

class AndroidAudioTrack(
    private val t: AudioTrack,
    /** Runs after the track is released (e.g. bring the Bluetooth headset link back for RX). */
    private val onRelease: () -> Unit = {},
) : AudioTrackLike {
    override fun play() = t.play()
    override fun write(pcm: ShortArray, off: Int, len: Int) = t.write(pcm, off, len)
    override val playbackHeadPosition: Int get() = t.playbackHeadPosition
    override fun pause() = t.pause()
    override fun flush() = t.flush()
    override fun stop() = t.stop()
    override fun release() {
        try { t.release() } finally { onRelease() }
    }
}

/** Time source; real one sleeps, the fake in tests only advances a counter. */
interface TxClock {
    fun nowMs(): Long
    fun sleep(ms: Long)

    object System : TxClock {
        override fun nowMs() = android.os.SystemClock.elapsedRealtime()
        override fun sleep(ms: Long) = Thread.sleep(ms)
    }
}

/** How a [TransmitController.send] ended. */
enum class TxResult {
    /** Played to the end and PTT released. */
    SENT,
    /** Claimed the transmitter but did not finish (aborted, PTT or audio problem): see the state. */
    FAILED,
    /** Never claimed the transmitter (busy with another send, or no longer wanted); nothing keyed. */
    NOT_STARTED,
}

sealed class TxState {
    object Idle : TxState()
    /** Building the audio (WebP -> modem PCM) before keying. */
    object Building : TxState()
    object Keying : TxState()
    data class OnAir(val progress: Float) : TxState()
    object Done : TxState()
    data class Error(val message: String) : TxState()
}

/**
 * Keys PTT around one transmission and guarantees it is released: in `finally` (any throw
 * from the audio or PTT), on [abort] (also from another thread, e.g. `onStop` or a USB
 * detach), and never keyed at all if the mode check or the audio output fails first.
 *
 * [transmit] blocks; run it on the transmit thread, never on the main thread.
 */
class TransmitController(
    private val ptt: () -> Ptt?,
    private val audioOut: (rate: Int) -> AudioTrackLike?,
    private val clock: TxClock = TxClock.System,
    /** Runs the PTT release requested by [abort] (its own thread: never the caller's, radio-io or tx). */
    private val releaseExecutor: java.util.concurrent.Executor = defaultReleaseExecutor(),
    /** Why the radio must not transmit now (PMR-171 not in USB/LSB), or null. Called on the TX thread. Last, so a trailing lambda binds here (not to the SAM Executor). */
    private val modeCheck: () -> String? = { null },
) {
    /** What to tell the user when [audioOut] finds no output (depends on the audio route). */
    @Volatile var missingOutput: () -> String = { "No USB audio output found." }

    private val _state = MutableStateFlow<TxState>(TxState.Idle)
    val state: StateFlow<TxState> = _state.asStateFlow()

    /**
     * Guards [busy], [generation], [aborted], [keyedPtt] and [track]. Held only for field
     * updates, never across USB I/O, so the main thread ([begin], [abort]) never waits on the
     * serial port.
     */
    private val stateLock = Any()
    /** Serialises keying and releasing (USB serial I/O). Taken before [stateLock], never inside it. */
    private val keyLock = Any()
    @Volatile private var aborted = false
    private val _busy = MutableStateFlow(false)
    /** True from a claim ([begin] or [send]) until PTT is released; observable by the UI. */
    val busyState: StateFlow<Boolean> = _busy.asStateFlow()
    private var busy: Boolean
        get() = _busy.value
        set(v) { _busy.value = v }
    /**
     * One number per send ([begin], or [transmit] without [begin]). A release queued by [abort]
     * acts only while its generation is still current, so a stale release can never un-key (or
     * report an error over) a later transmission.
     */
    private var generation = 0L
    /** The Ptt currently keyed by us (guarded by [stateLock]); null when released. */
    private var keyedPtt: Ptt? = null
    @Volatile private var track: AudioTrackLike? = null

    val isBusy: Boolean get() = busy

    /** Claims the transmitter for a send that first builds its audio. False if already busy. */
    fun begin(): Boolean = synchronized(stateLock) {
        if (busy) return false
        busy = true
        aborted = false
        generation++
        _state.value = TxState.Building
        true
    }

    /** Ends a [begin] that never reached [transmit] (build failed). */
    fun fail(message: String) {
        synchronized(stateLock) { busy = false }
        _state.value = TxState.Error(message)
    }

    /** True once [abort] was called for the current send. */
    val isAborted: Boolean get() = aborted

    /**
     * Plays [pcm] (mono int16 at [rate]) with PTT keyed. Returns true if the whole transmission
     * went out and PTT was released. See [send] for [afterBegin] and [stillWanted].
     */
    fun transmit(
        pcm: ShortArray,
        rate: Int,
        afterBegin: Boolean = false,
        stillWanted: () -> Boolean = { true },
    ): Boolean = send(pcm, rate, afterBegin, stillWanted) == TxResult.SENT

    /**
     * Plays [pcm] with PTT keyed and says how it went.
     *
     * With [afterBegin] the caller owns the claim it made with [begin] (still [TxState.Building]).
     * Without it the transmitter must be idle: a send that another caller is building is never
     * taken over (it would be dropped while its UI shows "Done").
     *
     * [stillWanted] is checked under the claim lock, so an abort that runs just before the claim
     * (and found nothing busy to abort) still stops this send: the caller's abort first makes
     * [stillWanted] false, then calls [abort], which then finds the claim and aborts it.
     */
    fun send(
        pcm: ShortArray,
        rate: Int,
        afterBegin: Boolean = false,
        stillWanted: () -> Boolean = { true },
    ): TxResult {
        val gen = synchronized(stateLock) {
            if (afterBegin) {
                if (!busy || _state.value != TxState.Building) return TxResult.NOT_STARTED
                if (!stillWanted()) return TxResult.NOT_STARTED
            } else {
                if (busy || !stillWanted()) return TxResult.NOT_STARTED
                busy = true
                aborted = false
                generation++
            }
            generation
        }
        run(pcm, rate, gen)
        return if (_state.value == TxState.Done) TxResult.SENT else TxResult.FAILED
    }

    private fun run(pcm: ShortArray, rate: Int, gen: Long) {
        var ok = false
        var error: String? = null
        var t: AudioTrackLike? = null
        try {
            if (aborted) { error = ABORTED; return }
            _state.value = TxState.Keying
            val key = ptt()
            if (key == null || !key.isOpen) {
                error = "Connect the radio first."
                return
            }
            val problem = modeCheck()
            if (problem != null) {
                error = problem
                return
            }
            t = audioOut(rate)
            if (t == null) {
                error = missingOutput()
                return
            }
            synchronized(stateLock) { track = t }
            // keyLock across the keying: a release queued by abort() waits for it, then un-keys.
            synchronized(keyLock) {
                synchronized(stateLock) {
                    if (aborted) {
                        error = ABORTED
                        return
                    }
                    keyedPtt = key // set first: if setKeyed throws half-way, finally still releases
                }
                key.setKeyed(true)
            }
            clock.sleep(KEY_UP_MS) // let the radio key up before audio starts
            if (aborted) { error = ABORTED; return }
            t.play()
            _state.value = TxState.OnAir(0f)
            val chunk = maxOf(1, rate / 10)
            var off = 0
            var stalledMs = 0L
            while (off < pcm.size) {
                if (aborted) { error = ABORTED; return }
                val n = minOf(chunk, pcm.size - off)
                val w = t.write(pcm, off, n)
                if (w < 0) throw IllegalStateException("audio write failed ($w)")
                if (w == 0) {
                    if (aborted) { error = ABORTED; return }
                    clock.sleep(10)
                    stalledMs += 10
                    if (stalledMs > STALL_TIMEOUT_MS) throw IllegalStateException("audio output stopped accepting data")
                    continue
                }
                stalledMs = 0
                off += w
                _state.value = TxState.OnAir(off.toFloat() / pcm.size)
            }
            // Wait for the buffered tail to play out (with a timeout in case the head never moves).
            val deadline = clock.nowMs() + DRAIN_TIMEOUT_MS
            while (!aborted && t.playbackHeadPosition < pcm.size && clock.nowMs() < deadline) clock.sleep(20)
            if (aborted) { error = ABORTED; return }
            clock.sleep(TAIL_MS) // let the tail leave the radio before unkeying
            ok = true
        } catch (e: Throwable) {
            Log.e(TAG, "transmit failed", e)
            error = "Transmit error: ${e.javaClass.simpleName}: ${e.message}"
        } finally {
            if (t != null) {
                synchronized(stateLock) { track = null }
                try { if (!ok) { t.pause(); t.flush() } } catch (_: Throwable) {}
                try { t.stop() } catch (_: Throwable) {}
                try { t.release() } catch (_: Throwable) {}
            }
            val releaseError = releasePtt(gen)
            val final = when {
                releaseError != null -> TxState.Error(releaseError)
                ok -> TxState.Done
                else -> TxState.Error(error ?: ABORTED)
            }
            synchronized(stateLock) { busy = false }
            _state.value = final
        }
    }

    /**
     * Stops the current send and returns at once (safe on the main thread): the write loop ends
     * at its next chunk, audio is flushed, and PTT is released on the [releaseExecutor] thread
     * (USB serial I/O, which may wait for the port), so neither `onStop` / detach nor the release
     * waits for a stuck TX thread. The TX thread's `finally` is the backstop. Safe to call from
     * any thread, any number of times, and when idle. Acts only on the send that is current when
     * it is called: the queued release does nothing once a later send has started.
     */
    fun abort() {
        val g: Long
        val t: AudioTrackLike?
        synchronized(stateLock) {
            if (!busy) return
            g = generation
            aborted = true
            t = track
        }
        try { t?.pause(); t?.flush() } catch (_: Throwable) {}
        try {
            releaseExecutor.execute {
                val err = releasePtt(g)
                if (err != null) synchronized(stateLock) {
                    if (generation == g) _state.value = TxState.Error(err)
                }
            }
        } catch (e: Throwable) {
            Log.e(TAG, "could not queue PTT release", e) // the TX thread's finally still releases
        }
    }

    /**
     * Releases PTT if send [expected] keyed it and is still the current send. Returns the
     * "un-key by hand" message if that failed (still keyed).
     */
    private fun releasePtt(expected: Long): String? = synchronized(keyLock) {
        // While keyLock is held no send can key, and the current send cannot end (its finally
        // releases through this lock too), so the generation checked here stays current.
        val k = synchronized(stateLock) {
            if (generation != expected) return null
            keyedPtt
        } ?: return null
        try {
            k.setKeyed(false)
            synchronized(stateLock) { if (keyedPtt === k) keyedPtt = null }
            null
        } catch (e: Throwable) {
            Log.e(TAG, "PTT release failed", e)
            // keyedPtt stays set: a later abort()/finally tries again.
            "Could not release PTT (${e.message}). Un-key the radio by hand."
        }
    }

    /**
     * Lets the release thread go (ViewModel cleared). Call after [abort]: a release it queued
     * still runs. Later aborts cannot queue a release; the TX thread's `finally` still releases.
     */
    fun close() {
        (releaseExecutor as? java.util.concurrent.ExecutorService)?.shutdown()
    }

    companion object {
        private const val TAG = "HF_DSSTV"
        const val ABORTED = "Transmission aborted."
        const val KEY_UP_MS = 300L
        const val TAIL_MS = 300L
        const val DRAIN_TIMEOUT_MS = 3000L
        const val STALL_TIMEOUT_MS = 2000L
        /** The idle release thread exits after this long (no parked thread per AppState). */
        const val RELEASE_KEEP_ALIVE_S = 5L

        /** One "ptt-release" thread, created on demand and gone when idle for [RELEASE_KEEP_ALIVE_S]. */
        fun defaultReleaseExecutor(): java.util.concurrent.ThreadPoolExecutor =
            java.util.concurrent.ThreadPoolExecutor(
                1, 1, RELEASE_KEEP_ALIVE_S, java.util.concurrent.TimeUnit.SECONDS,
                java.util.concurrent.LinkedBlockingQueue(),
            ) { r -> Thread(r, "ptt-release").apply { isDaemon = true } }
                .apply { allowCoreThreadTimeOut(true) }
    }
}
