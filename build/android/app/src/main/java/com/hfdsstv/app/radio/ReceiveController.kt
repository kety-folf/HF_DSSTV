package com.hfdsstv.app.radio

import android.graphics.Bitmap
import android.media.AudioRecord
import android.util.Log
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

    object Native : RxCore {
        override fun rxNew(rateIn: Int, centerHz: Double) = HfCore.rxNew(rateIn, centerHz)
        override fun rxFeed(h: Long, pcm: ShortArray, n: Int) = HfCore.rxFeed(h, pcm, n)
        override fun rxSpectrum(h: Long) = HfCore.rxSpectrum(h)
        override fun rxFree(h: Long) = HfCore.rxFree(h)
    }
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
) {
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
    @Volatile private var running = false
    @Volatile private var paused = false
    private var thread: Thread? = null

    // ---- transfer bookkeeping (rx thread + store thread), guarded by `book` ----
    private val book = Any()
    private class Track(var t: ActiveTransfer, var snrSum: Double = 0.0, var snrN: Int = 0)
    private val tracks = LinkedHashMap<String, Track>()
    private val tidToKey = HashMap<Int, String>()
    private var pendingSnr: Double? = null

    val isListening: Boolean get() = running

    @Synchronized
    fun start() {
        if (running) return
        running = true
        paused = false
        _state.value = ListenState.STARTING
        thread = Thread({ loop() }, "rx").apply { isDaemon = true; start() }
    }

    /** Stops listening and frees the receiver. Returns quickly; the thread ends after its current read. */
    @Synchronized
    fun stop() {
        if (!running) return
        running = false
        paused = false
        synchronized(pauseLock) { pauseLock.notifyAll() }
        val t = thread
        thread = null
        if (t != null && t !== Thread.currentThread()) t.join(1500)
    }

    /** Stops feeding audio (capture stopped) but keeps the receiver handle. */
    fun pause() {
        if (!running) return
        paused = true
    }

    fun resume() {
        if (!running) return
        paused = false
        synchronized(pauseLock) { pauseLock.notifyAll() }
    }

    private fun loop() {
        var src: PcmSource? = null
        var h = 0L
        try {
            val problem = modeCheck()
            if (problem != null) {
                onMessage(problem)
                return
            }
            src = openSource()
            if (src == null) {
                onMessage("No USB audio input found. Plug in the Digirig or PMR-171 and allow its USB access.")
                return
            }
            h = core.rxNew(RATE, centerHz())
            val block = ShortArray(BLOCK)
            src.start()
            _state.value = ListenState.LISTENING
            var lastSweep = now()
            while (running) {
                if (paused) {
                    src.stop()
                    _state.value = ListenState.PAUSED
                    synchronized(pauseLock) { while (paused && running) pauseLock.wait(500) }
                    if (!running) break
                    src.start()
                    _state.value = ListenState.LISTENING
                    continue
                }
                val n = src.read(block)
                if (n <= 0) {
                    if (n < 0) Thread.sleep(20) // device error: don't spin
                    continue
                }
                val json = try {
                    core.rxFeed(h, block, n)
                } catch (e: Exception) {
                    // A panic inside rxFeed poisons the receiver: replace it and keep listening.
                    Log.e(TAG, "rxFeed failed; new receiver", e)
                    try { core.rxFree(h) } catch (_: Exception) {}
                    h = 0L // so the finally block never frees the old handle twice if rxNew throws
                    h = core.rxNew(RATE, centerHz())
                    restarts++
                    resetTransfers()
                    continue
                }
                val events = try {
                    RxEvent.parseAll(json)
                } catch (e: Exception) {
                    Log.e(TAG, "bad event JSON: ${json.take(200)}", e)
                    emptyList()
                }
                for (ev in events) handle(ev)
                val spec = try { core.rxSpectrum(h) } catch (e: Exception) {
                    Log.e(TAG, "rxSpectrum failed", e); ByteArray(0)
                }
                if (spec.isNotEmpty()) {
                    waterfall.write(spec)
                    _waterfallVersion.value = waterfall.version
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
            try { if (h != 0L) core.rxFree(h) } catch (_: Exception) {}
            running = false
            paused = false
            resetTransfers()
            _state.value = ListenState.OFF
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
                        if (r.picture.complete || !running) {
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
            } catch (e: Exception) {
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
    }
}
