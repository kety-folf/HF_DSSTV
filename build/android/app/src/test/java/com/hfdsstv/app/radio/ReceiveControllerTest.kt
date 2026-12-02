package com.hfdsstv.app.radio

import android.graphics.Bitmap
import android.graphics.Color
import com.hfdsstv.app.picture.ImagePrep
import com.hfdsstv.app.store.PictureStore
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.atomic.AtomicInteger

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [34])
class ReceiveControllerTest {
    @get:Rule val tmp = TemporaryFolder()

    /** Scripted core: each rxFeed returns the next queued JSON (or "[]"); "THROW" throws like a poisoned receiver. */
    class FakeCore : RxCore {
        val script = ConcurrentLinkedQueue<String>()
        val spectrum = ConcurrentLinkedQueue<ByteArray>()
        val news = AtomicInteger()
        val frees = ConcurrentLinkedQueue<Long>()
        val feeds = AtomicInteger()
        @Volatile var feedThread: Thread? = null
        private val next = AtomicInteger(1)
        override fun rxNew(rateIn: Int, centerHz: Double): Long {
            require(rateIn == 48000)
            news.incrementAndGet()
            return next.getAndIncrement().toLong()
        }
        override fun rxFeed(h: Long, pcm: ShortArray, n: Int): String {
            feedThread = Thread.currentThread()
            feeds.incrementAndGet()
            val s = script.poll() ?: "[]"
            if (s == "THROW") throw IllegalStateException("receiver poisoned by an earlier panic")
            return s
        }
        override fun rxSpectrum(h: Long): ByteArray = spectrum.poll() ?: ByteArray(0)
        override fun rxFree(h: Long) { frees += h }
    }

    class FakeSource : PcmSource {
        val starts = AtomicInteger()
        val stops = AtomicInteger()
        @Volatile var released = false
        override fun start() { starts.incrementAndGet() }
        override fun read(buf: ShortArray): Int { Thread.sleep(2); return buf.size }
        override fun stop() { stops.incrementAndGet() }
        override fun release() { released = true }
    }

    private fun waitFor(what: String, ms: Long = 5000, cond: () -> Boolean) {
        val end = System.currentTimeMillis() + ms
        while (!cond()) {
            if (System.currentTimeMillis() > end) throw AssertionError("timed out waiting for $what")
            Thread.sleep(5)
        }
    }

    private fun controller(core: FakeCore, src: FakeSource, store: PictureStore = PictureStore(tmp.newFolder())) =
        ReceiveController(core, { src }, store, { 1500.0 }, { it.run() }, waterfallRows = 8)

    private val frame = """{"type":"frame","snr_db":9.5,"freq_offset_hz":-2.0,"profile":1,"profile_name":"STANDARD",
        "ok":2,"codewords":2,"start":1,"cells":[0.5,-0.5,1.0,0.0]}"""

    @Test fun framesFillConstellationAndWaterfallOnTheReceiveThread() {
        val core = FakeCore()
        core.script += "[$frame]"
        core.spectrum += ByteArray(256 * 3 + 10) { 7 }
        val src = FakeSource()
        val rx = controller(core, src)
        rx.start()
        waitFor("constellation") { rx.constellation.value != null }
        assertArrayEquals(floatArrayOf(0.5f, -0.5f, 1.0f, 0.0f), rx.constellation.value, 1e-6f)
        assertEquals(9.5, rx.lastFrame.value!!.snrDb, 1e-9)
        waitFor("waterfall") { rx.waterfallVersion.value == 3L }
        assertEquals(3, rx.waterfall.rowsNewestFirst().size)
        assertTrue(core.feedThread !== Thread.currentThread())
        rx.stop()
        assertEquals(ListenState.OFF, rx.state.value)
        // M8: the Signal tab does not keep the stopped session's last frame
        assertEquals(null, rx.constellation.value)
        assertEquals(null, rx.lastFrame.value)
        waitFor("receiver freed") { src.released && core.frees.isNotEmpty() }
        assertEquals(listOf(1L), core.frees.toList())
    }

    @Test fun aStoppedSessionNeverWritesTheWaterfall() {
        val core = FakeCore()
        val blocked = java.util.concurrent.CountDownLatch(1)
        val gate = java.util.concurrent.CountDownLatch(1)
        val block = java.util.concurrent.atomic.AtomicBoolean(false)
        val src = object : PcmSource {
            override fun start() {}
            override fun read(buf: ShortArray): Int {
                if (block.get()) { blocked.countDown(); gate.await(5, java.util.concurrent.TimeUnit.SECONDS) } else Thread.sleep(2)
                return buf.size
            }
            override fun stop() {}
            override fun release() {}
        }
        val rx = ReceiveController(core, { src }, PictureStore(tmp.newFolder()), { 1500.0 }, { it.run() }, waterfallRows = 8)
        rx.start()
        waitFor("listening") { rx.state.value == ListenState.LISTENING && core.feeds.get() > 0 }
        block.set(true)
        assertTrue(blocked.await(5, java.util.concurrent.TimeUnit.SECONDS)) // the rx thread is inside read()
        rx.stop()
        val version = rx.waterfallVersion.value
        core.spectrum += ByteArray(256 * 2) { 9 } // rows the old receiver would hand out
        gate.countDown() // the old thread returns from read, feeds once more, and exits
        waitFor("old receiver freed") { core.frees.isNotEmpty() }
        assertEquals(version, rx.waterfallVersion.value)
        assertEquals(1, core.spectrum.size) // rxSpectrum was not even called
    }

    @Test fun timingLogReportsMsPerSecondOfAudio() {
        val core = FakeCore()
        val lines = ConcurrentLinkedQueue<String>()
        val rx = ReceiveController(core, { FakeSource() }, PictureStore(tmp.newFolder()), { 1500.0 }, { it.run() },
            waterfallRows = 8, timingLog = { lines += it })
        rx.start()
        // FakeSource returns 0.1 s blocks: a report after 100 feeds (10 s of audio).
        waitFor("timing line", 10_000) { lines.isNotEmpty() }
        rx.stop()
        assertTrue(lines.first(), Regex("""rx: \d+ ms per s of audio""").matches(lines.first()))
        assertTrue(core.feeds.get() >= 100)
    }

    @Test fun rxTimingAveragesOverTenSecondsOfAudio() {
        val t = RxTiming(48000)
        repeat(99) { assertEquals(null, t.add(5_000_000, 4800)) } // 5 ms per 0.1 s block
        assertEquals(50L, t.add(5_000_000, 4800)) // 10 s of audio: 50 ms per s
        assertEquals(null, t.add(1_000_000, 4800)) // starts over
        assertEquals("rx: 50 ms per s of audio", RxTiming.line(50))
    }

    @Test fun poisonedReceiverIsReplacedAndListeningContinues() {
        val core = FakeCore()
        core.script += "THROW"
        core.script += "not json at all"
        core.script += "[$frame]"
        val rx = controller(core, FakeSource())
        rx.start()
        waitFor("frame after restart") { rx.lastFrame.value != null }
        assertEquals(2, core.news.get())
        assertEquals(1, rx.restarts)
        assertTrue(core.frees.contains(1L))
        assertTrue(rx.isListening)
        rx.stop()
        waitFor("new receiver freed") { core.frees.contains(2L) }
    }

    @Test fun pauseKeepsTheReceiverHandle() {
        val core = FakeCore()
        val src = FakeSource()
        val rx = controller(core, src)
        rx.start()
        waitFor("listening") { rx.state.value == ListenState.LISTENING }
        rx.pause()
        waitFor("paused") { rx.state.value == ListenState.PAUSED }
        assertEquals(1, src.stops.get())
        val fed = core.feeds.get()
        Thread.sleep(50)
        assertEquals(fed, core.feeds.get()) // no audio fed while paused
        rx.resume()
        waitFor("feeding again") { core.feeds.get() > fed }
        assertEquals(1, core.news.get())
        assertTrue(core.frees.isEmpty())
        rx.stop()
        waitFor("receiver freed") { core.frees.isNotEmpty() }
        assertEquals(listOf(1L), core.frees.toList())
    }

    @Test fun headerProgressAndCompleteMakeACardThenAPicture() {
        val core = FakeCore()
        val bmp = Bitmap.createBitmap(32, 16, Bitmap.Config.ARGB_8888).also { it.eraseColor(Color.RED) }
        val b64 = java.util.Base64.getEncoder().encodeToString(ImagePrep.webp(bmp, 80))
        core.script += """[$frame,{"type":"header","from":"ZL4DOG","to":"CQ","tid":9,"w":32,"h":16,"length":100,
            "strip_index":0,"strip_count":0,"profile":1,"profile_name":"STANDARD"}]"""
        core.script += """[{"type":"progress","tid":9,"received":3,"k":5}]"""
        val store = PictureStore(tmp.newFolder())
        val rx = controller(core, FakeSource(), store)
        rx.start()
        waitFor("progress card") { rx.transfers.value.firstOrNull()?.received == 3 }
        val card = rx.transfers.value.single()
        assertEquals("ZL4DOG", card.from)
        assertEquals(5, card.k)
        assertEquals(9.5, card.meanSnr!!, 1e-9)
        core.script += """[{"type":"complete","from":"ZL4DOG","to":"CQ","tid":9,"base_tid":9,"w":32,"h":16,
            "length":100,"strip_index":0,"strip_count":0,"profile":1,"profile_name":"STANDARD","webp_b64":"$b64"}]"""
        waitFor("saved") { rx.galleryVersion.value == 1 }
        assertTrue(rx.transfers.value.isEmpty())
        val p = store.list().single()
        assertEquals("ZL4DOG", p.from)
        assertEquals(9.5, p.snrDb!!, 1e-9)
        rx.stop()
    }

    @Test fun stripedBandsShowAPreviewCard() {
        val core = FakeCore()
        val bmp = Bitmap.createBitmap(32, 16, Bitmap.Config.ARGB_8888).also { it.eraseColor(Color.GREEN) }
        val b64 = java.util.Base64.getEncoder().encodeToString(ImagePrep.webp(bmp, 80))
        core.script += """[{"type":"header","from":"ZL4DOG","to":"CQ","tid":12,"w":32,"h":16,"length":100,
            "strip_index":2,"strip_count":4,"profile":2,"profile_name":"FAST"}]"""
        core.script += """[{"type":"complete","from":"ZL4DOG","to":"CQ","tid":12,"base_tid":10,"w":32,"h":16,
            "length":100,"strip_index":2,"strip_count":4,"profile":2,"profile_name":"FAST","webp_b64":"$b64"}]"""
        val rx = controller(core, FakeSource())
        rx.start()
        waitFor("band preview") { rx.transfers.value.firstOrNull()?.preview != null }
        val card = rx.transfers.value.single()
        assertEquals(10, card.id)
        assertEquals(64, card.height)
        assertEquals(1, card.bandsDone)
        assertEquals(Color.BLACK, card.preview!!.getPixel(5, 5))
        rx.stop()
    }

    @Test fun stopReturnsAtOnceAndStopThenStartKeepsTheNewSession() {
        val core = FakeCore()
        val gate = java.util.concurrent.CountDownLatch(1)
        val first = object : PcmSource {
            override fun start() {}
            // A read that is slow to return after stop (the old thread lingers).
            override fun read(buf: ShortArray): Int { gate.await(5, java.util.concurrent.TimeUnit.SECONDS); return buf.size }
            override fun stop() {}
            override fun release() {}
        }
        val second = FakeSource()
        var opens = 0
        val rx = ReceiveController(core, { if (opens++ == 0) first else second }, PictureStore(tmp.newFolder()),
            { 1500.0 }, { it.run() }, waterfallRows = 8)
        rx.start()
        waitFor("first session listening") { rx.state.value == ListenState.LISTENING }
        val t0 = System.nanoTime()
        rx.stop()
        assertTrue("stop() must not join", (System.nanoTime() - t0) / 1_000_000 < 100)
        rx.start() // immediately, while the old thread is still stuck in read()
        gate.countDown() // the old thread now exits and runs its finally
        waitFor("old receiver freed") { core.frees.contains(1L) }
        waitFor("new session listening") { rx.state.value == ListenState.LISTENING && second.starts.get() > 0 }
        Thread.sleep(100)
        assertEquals(ListenState.LISTENING, rx.state.value) // not reset by the old thread
        assertTrue(rx.isListening)
        assertEquals(2, core.news.get())
        rx.stop()
        waitFor("new receiver freed") { core.frees.contains(2L) }
    }

    @Test fun persistentReadErrorsStopListening() {
        val core = FakeCore()
        val broken = object : PcmSource {
            override fun start() {}
            override fun read(buf: ShortArray): Int { Thread.sleep(1); return -3 } // ERROR_DEAD_OBJECT-like
            override fun stop() {}
            override fun release() {}
        }
        val messages = ConcurrentLinkedQueue<String>()
        val rx = ReceiveController(core, { broken }, PictureStore(tmp.newFolder()), { 1500.0 }, { it.run() },
            onMessage = { messages += it }, waterfallRows = 8)
        rx.start()
        waitFor("listening stopped") { rx.state.value == ListenState.OFF && core.frees.isNotEmpty() }
        assertTrue(messages.any { it.contains("stopped working") })
        assertTrue(!rx.isListening)
    }
}