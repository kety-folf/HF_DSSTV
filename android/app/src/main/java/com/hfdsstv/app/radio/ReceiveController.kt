package com.hfdsstv.app.radio

import android.graphics.Bitmap
import android.media.AudioRecord
import android.util.Log
import com.hfdsstv.app.BuildConfig
import com.hfdsstv.app.HfCore
import com.hfdsstv.app.RxEvent
import com.hfdsstv.app.store.PictureStore
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.util.concurrent.Executor

/** The receiver half of the JNI surface (fake in tests). */
interface RxCore {
    fun rxNew(rateIn: Int, centerHz: Double): Long
    fun rxFeed(h: Long, pcm: ShortArray, n: Int): String
    fun rxSpectrum(h: Long): ByteArray
    fun rxFree(h: Long)
    /** Lets the receiver hand its decoded frames to a connected-mode driver. */
    fun rxKeepForDriver(h: Long) {}

    object Native : RxCore {
        override fun rxNew(rateIn: Int, centerHz: Double) = HfCore.rxNew(rateIn, centerHz)
        override fun rxFeed(h: Long, pcm: ShortArray, n: Int) = HfCore.rxFeed(h, pcm, n)
        override fun rxSpectrum(h: Long) = HfCore.rxSpectrum(h)
        override fun rxFree(h: Long) = HfCore.rxFree(h)
        override fun rxKeepForDriver(h: Long) = HfCore.rxKeepForDriver(h)
    }
}

/** What a connected-mode session needs from the receiver: its handle and pause/resume (see [ReceiveController]). */
interface RxControl {
    /** The receiver's handle while it listens, 0 otherwise. */
    val driverRx: Long
    fun pause()
    fun resume()
}

/** Mono int16 capture at [ReceiveController.RATE] (fake in tests). */
interface PcmSource {
    fun start()
    /** Blocking read; samples read, or <= 0. */
    fun read(buf: ShortArray): Int
    fun stop()
    fun release()
}

class AudioRecordSource(private val rec: AudioRecord) : PcmSource {
    override fun start() = rec.startRecording()
    override fun read(buf: ShortArray) = rec.read(buf, 0, buf.size)
    override fun stop() = rec.stop()
    override fun release() = rec.release()
}

/**
 * Time spent decoding per second of audio (the phone speed check: it must stay well under
 * 1000 ms, target under 300). Not thread-safe: one per receive loop.
 */
class RxTiming(private val rate: Int, private val reportEveryS: Int = 10) {
    private var nanos = 0L
    private var samples = 0L

    /** Adds one `rxFeed` of [n] samples that took [feedNanos]; returns ms per s of audio when a report is due. */
    fun add(feedNanos: Long, n: Int): Long? {
        nanos += feedNanos
        samples += n
        if (samples < rate.toLong() * reportEveryS) return null
        val msPerS = nanos / 1e6 / (samples.toDouble() / rate)
        nanos = 0
        samples = 0
        return Math.round(msPerS)
    }

    companion object {
        fun line(msPerS: Long) = "rx: $msPerS ms per s of audio"
    }
}

/** A picture being received (one card in the Receive tab). */
data class ActiveTransfer(
    val key: String,
    val from: String,
    /** Transfer id (whole picture) or base id (striped). */
    val id: Int,
    val width: Int,
    /** Whole picture height (striped: band rows x band count). */
    val height: Int,
    /** 0 = whole picture. */
    val stripCount: Int,
    val bandsDone: Int,
    /** Fountain progress of the current transfer (the band being received, if striped). */
    val received: Int,
    val k: Int,
    val meanSnr: Double?,
    val profileName: String,
    /** Striped pictures: the composite so far (missing bands black). Never mutated after publishing. */
    val preview: Bitmap?,
    val updatedMs: Long,
)

/** The last decoded frame, for the Signal tab. */
data class FrameInfo(val snrDb: Double, val freqOffsetHz: Double, val profileName: String, val ok: Int, val codewords: Int)

enum class ListenState { OFF, STARTING, LISTENING, PAUSED }

/**
 * Listening: capture + `rxFeed` + `rxSpectrum` on one background thread ("rx"); completed
 * pictures are written by [PictureStore] on [storeExecutor] so slow PNG writes never hold up
 * the audio. One receiver handle per listening session, kept across [pause]/[resume] (so
 * partial transfers survive our own transmission); a receiver that throws (a Rust panic
 * poisons it) is freed and replaced, and listening carries on. The UI only reads the flows.
 */
class ReceiveController(
    private val core: RxCore,
    private val openSource: () -> PcmSource?,
    private val store: PictureStore,
    private val centerHz: () -> Double,
    private val storeExecutor: Executor,
    /** PMR-171 mode check before listening (blocking, runs on the rx thread). */
    private val modeCheck: () -> String? = { null },
    private val onMessage: (String) -> Unit = {},
    private val now: () -> Long = System::currentTimeMillis,
    waterfallRows: Int = 240,
    /**
     * Gets "rx: X ms per s of audio" (time in `rxFeed` per second of audio) about every 10 s of
     * audio; logged in debug builds for the phone speed check, off in release.
     */
    private val timingLog: ((String) -> Unit)? = if (BuildConfig.DEBUG) { m -> Log.i(TAG, m) } else null,
) : RxControl {
    /** What to tell the user when [openSource] finds no input (depends on the audio route). */
    @Volatile var missingInput: () -> String =
        { "No USB audio input found. Plug in the Digirig or PMR-171 and allow its USB access." }

    /** Handle of the live receiver, which keeps its frames for a connected-mode driver; 0 when not listening. */
    @Volatile override var driverRx: Long = 0L
        private set

    private val _state = MutableStateFlow(ListenState.OFF)
    val state: StateFlow<ListenState> = _state.asStateFlow()

    private val _transfers = MutableStateFlow<List<ActiveTransfer>>(emptyList())
    val transfers: StateFlow<List<ActiveTransfer>> = _transfers.asStateFlow()

    /** Latest frame's equalised cells, flat [re, im, ...]. */
    private val _constellation = MutableStateFlow<FloatArray?>(null)
    val constellation: StateFlow<FloatArray?> = _constellation.asStateFlow()

    private val _lastFrame = MutableStateFlow<FrameInfo?>(null)
    val lastFrame: StateFlow<FrameInfo?> = _lastFrame.asStateFlow()

    /** Filled from `rxSpectrum` on the rx thread; [waterfallVersion] ticks when rows arrive. */
    val waterfall = WaterfallBuffer(waterfallRows)
    private val _waterfallVersion = MutableStateFlow(0L)
    val waterfallVersion: StateFlow<Long> = _waterfallVersion.asStateFlow()

    /** Bumped whenever a picture file is written (the gallery reloads). */
    private val _galleryVersion = MutableStateFlow(0)
    val galleryVersion: StateFlow<Int> = _galleryVersion.asStateFlow()

    /** Number of receivers replaced after an error (tests / diagnostics). */
    @Volatile var restarts = 0
        private set

    private val pauseLock = Object()
    /** One listening session (start..stop). An old session's thread only ever touches its own flags. */
    private class Session {
        @Volatile var running = true
        @Volatile var paused = false
    }

    /** The current session, or null when not listening. Guarded by `this` for writes. */
    @Volatile private var session: Session? = null
    private var thread: Thread? = null

    // ---- transfer bookkeeping (rx thread + store thread), guarded by `book` ----
    private val book = Any()
    private class Track(var t: ActiveTransfer, var snrSum: Double = 0.0, var snrN: Int = 0)
    private val tracks = LinkedHashMap<String, Track>()
    private val tidToKey = HashMap<Int, String>()
    private var pendingSnr: Double? = null

    val isListening: Boolean get() = session?.running == true

    @Synchronized
    fun start() {
        if (session?.running == true) return
        val s = Session()
        session = s
        _state.value = ListenState.STARTING
        val previous = thread
        thread = Thread({
            // Let the previous session release its AudioRecord first (off the main thread).
            try { previous?.join(2000) } catch (_: InterruptedException) {}
            loop(s)
        }, "rx").apply { isDaemon = true; start() }
    }

    /**
     * Stops listening; returns at once (safe on the main thread). The thread ends after its
     * current read and frees the receiver and the capture itself.
     */
    @Synchronized
    fun stop() {
        val s = session ?: return
        s.running = false
        s.paused = false
        session = null
        synchronized(pauseLock) { pauseLock.notifyAll() }
        _state.value = ListenState.OFF
        resetTransfers()
        // The Signal tab must not show the previous session's last frame after a restart.
        _constellation.value = null
        _lastFrame.value = null
    }

    /** Stops feeding audio (capture stopped) but keeps the receiver handle. */
    override fun pause() {
        session?.paused = true
    }

    override fun resume() {
        val s = session ?: return
        s.paused = false
        synchronized(pauseLock) { pauseLock.notifyAll() }
    }

    /** Sets the shared state only if [s] is still the current session. */
    private fun setState(s: Session, v: ListenState) = synchronized(this) {
        if (session === s) _state.value = v
    }

    private fun loop(s: Session) {
        var src: PcmSource? = null
        var h = 0L
        try {
            if (!s.running) return
            val problem = modeCheck()
            if (problem != null) {
                onMessage(problem)
                return
            }
            if (!s.running) return
            src = openSource()
            if (src == null) {
                onMessage(missingInput())
                return
            }
            h = core.rxNew(RATE, centerHz())
            core.rxKeepForDriver(h)
            driverRx = h
            val block = ShortArray(BLOCK)
            src.start()
            setState(s, ListenState.LISTENING)
            var lastSweep = now()
            var errorSince = 0L
            val timing = timingLog?.let { RxTiming(RATE) }
            while (s.running) {
                if (s.paused) {
                    src.stop()
                    setState(s, ListenState.PAUSED)
                    synchronized(pauseLock) { while (s.paused && s.running) pauseLock.wait(500) }
                    if (!s.running) break
                    src.start()
                    setState(s, ListenState.LISTENING)
                    continue
                }
                val n = src.read(block)
                if (n <= 0) {
                    if (n < 0) {
                        // Device error. Persistent errors (input gone) stop listening.
                        val t = now()
                        if (errorSince == 0L) errorSince = t
                        if (t - errorSince >= READ_ERROR_STOP_MS) {
                            onMessage("The USB audio input stopped working (error $n). Listening stopped.")
                            break
                        }
                        Thread.sleep(20)
                    }
                    continue
                }
                errorSince = 0L
                val t0 = if (timing != null) System.nanoTime() else 0L
                val json = try {
                    core.rxFeed(h, block, n).also {
                        if (timing != null) timing.add(System.nanoTime() - t0, n)?.let { ms -> timingLog?.invoke(RxTiming.line(ms)) }
                    }
                } catch (e: Exception) {
                    // A panic inside rxFeed poisons the receiver: replace it and keep listening.
                    Log.e(TAG, "rxFeed failed; new receiver", e)
                    driverRx = 0L
                    try { core.rxFree(h) } catch (_: Exception) {}
                    h = 0L // so the finally block never frees the old handle twice if rxNew throws
                    h = core.rxNew(RATE, centerHz())
                    core.rxKeepForDriver(h)
                    driverRx = h
                    restarts++
                    if (session === s) resetTransfers()
                    continue
                }
                val events = try {
                    RxEvent.parseAll(json)
                } catch (e: Exception) {
                    Log.e(TAG, "bad event JSON: ${json.take(200)}", e)
                    emptyList()
                }
                if (session === s) for (ev in events) handle(ev)
                // An old session (stopped, maybe overlapping a new one) never writes the shared waterfall.
                if (session === s) {
                    val spec = try { core.rxSpectrum(h) } catch (e: Exception) {
                        Log.e(TAG, "rxSpectrum failed", e); ByteArray(0)
                    }
                    if (spec.isNotEmpty()) {
                        waterfall.write(spec)
                        _waterfallVersion.value = waterfall.version
                    }
                }
                val t = now()
                if (t - lastSweep > 5_000) { lastSweep = t; dropStale(t) }
            }
        } catch (e: InterruptedException) {
            // stopping
        } catch (e: Throwable) { // incl. UnsatisfiedLinkError: never kill the app from the rx thread
            Log.e(TAG, "receive loop failed", e)
            onMessage("Receive stopped: ${e.javaClass.simpleName}: ${e.message}")
        } finally {
            try { src?.stop() } catch (_: Exception) {}
            try { src?.release() } catch (_: Exception) {}
            driverRx = 0L
            try { if (h != 0L) core.rxFree(h) } catch (_: Exception) {}
            s.running = false
            // Only the current session resets shared state; a newer session is left alone.
            synchronized(this) {
                if (session === s) {
                    session = null
                    resetTransfers()
                    _state.value = ListenState.OFF
                }
            }
        }
    }

    private fun handle(ev: RxEvent) {
        when (ev) {
            is RxEvent.Frame -> {
                _constellation.value = ev.cells
                _lastFrame.value = FrameInfo(ev.snrDb, ev.freqOffsetHz, ev.profileName, ev.ok, ev.codewords)
                synchronized(book) { pendingSnr = ev.snrDb }
            }
            is RxEvent.Header -> synchronized(book) {
                val striped = ev.stripCount > 0
                val id = if (striped) (ev.tid - ev.stripIndex) and 0xFF else ev.tid
                val key = keyOf(ev.from, id, striped)
                tidToKey[ev.tid] = key
                val tr = tracks[key]
                val base = tr?.t ?: ActiveTransfer(
                    key, ev.from, id, ev.w, if (striped) ev.h * ev.stripCount else ev.h, ev.stripCount,
                    0, 0, 0, null, ev.profileName, null, now(),
                )
                val updated = base.copy(received = 0, k = 0, profileName = ev.profileName, updatedMs = now())
                val track = tr ?: Track(updated).also { tracks[key] = it }
                track.t = updated
                addSnr(track)
                publish()
            }
            is RxEvent.Progress -> synchronized(book) {
                val track = tidToKey[ev.tid]?.let { tracks[it] } ?: return
                addSnr(track)
                track.t = track.t.copy(received = ev.received, k = ev.k, meanSnr = track.mean(), updatedMs = now())
                publish()
            }
            is RxEvent.Complete -> complete(ev)
            is RxEvent.Conflict -> onMessage("Two stations are sending with id ${ev.tid}: ${ev.calls.joinToString(" and ")}")
        }
    }

    private fun Track.mean(): Double? = if (snrN == 0) null else snrSum / snrN

    private fun addSnr(track: Track) {
        val s = pendingSnr ?: return
        pendingSnr = null
        track.snrSum += s
        track.snrN++
        track.t = track.t.copy(meanSnr = track.mean())
    }

    private fun complete(ev: RxEvent.Complete) {
        val striped = ev.stripCount > 0
        val key = keyOf(ev.from, if (striped) ev.baseTid else ev.tid, striped)
        val snr = synchronized(book) {
            tidToKey.remove(ev.tid)
            val tr = tracks[key]
            if (tr != null) { addSnr(tr); tr.mean() } else pendingSnr
        }
        storeExecutor.execute {
            try {
                if (!striped) {
                    store.saveWhole(ev.from, ev.tid, ev.webp, snr, ev.profileName)
                    synchronized(book) { tracks.remove(key); publish() }
                } else {
                    val r = store.saveBand(
                        ev.from, ev.baseTid, ev.stripIndex, ev.stripCount, ev.h, ev.w, ev.webp, snr, ev.profileName,
                    )
                    synchronized(book) {
                        if (r.picture.complete || session == null) {
                            tracks.remove(key)
                        } else {
                            val tr = tracks[key] ?: Track(
                                ActiveTransfer(key, ev.from, ev.baseTid, ev.w, ev.h * ev.stripCount, ev.stripCount,
                                    0, 0, 0, snr, ev.profileName, null, now()),
                            ).also { tracks[key] = it }
                            tr.t = tr.t.copy(bandsDone = r.picture.bandsReceived, preview = r.composite,
                                received = 0, k = 0, updatedMs = now())
                        }
                        publish()
                    }
                }
                _galleryVersion.value = _galleryVersion.value + 1
            } catch (e: Throwable) { // incl. OutOfMemoryError from a hostile size: never kill the app
                Log.e(TAG, "could not save picture from ${ev.from}", e)
                onMessage("Could not save the picture from ${ev.from}: ${e.message}")
            }
        }
    }

    private fun dropStale(t: Long) = synchronized(book) {
        val gone = tracks.values.filter { t - it.t.updatedMs > STALE_MS }.map { it.t.key }
        if (gone.isEmpty()) return@synchronized
        gone.forEach { tracks.remove(it) }
        tidToKey.values.removeAll { it in gone }
        publish()
    }

    private fun resetTransfers() = synchronized(book) {
        tracks.clear()
        tidToKey.clear()
        pendingSnr = null
        publish()
    }

    /** Newest activity first. Caller holds [book]. */
    private fun publish() {
        _transfers.value = tracks.values.map { it.t }.sortedByDescending { it.updatedMs }
    }

    private fun keyOf(from: String, id: Int, striped: Boolean) = "$from/${if (striped) "S" else "W"}/$id"

    companion object {
        private const val TAG = "HF_DSSTV"
        /** Capture rate (the Receiver rejects 44100). */
        const val RATE = 48000
        /** 0.1 s blocks. */
        const val BLOCK = 4800
        /** A transfer with no news for this long is dropped from the cards. */
        const val STALE_MS = 180_000L
        /** Consecutive capture read errors for this long stop listening (input unplugged). */
        const val READ_ERROR_STOP_MS = 1_000L
    }
}
