package com.hfdsstv.app.radio

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

@RunWith(RobolectricTestRunner::class) // android.util.Log in the error paths
@Config(sdk = [34])
class TransmitControllerTest {
    /** Records every PTT change; optionally throws on release. */
    class FakePtt(var failRelease: Boolean = false, var failKey: Boolean = false) : Ptt {
        val calls = mutableListOf<Boolean>()
        @Volatile var pttDown = false
        override val label = "fake"
        override val isOpen = true
        override fun open(onResult: (Boolean) -> Unit) = onResult(true)
        override fun setKeyed(on: Boolean) {
            calls += on
            if (on && failKey) { pttDown = true; throw java.io.IOException("half-keyed") }
            if (!on && failRelease) throw java.io.IOException("USB gone")
            pttDown = on
        }
        override fun close() {}
    }

    open class FakeTrack : AudioTrackLike {
        var written = 0
        var played = false
        var released = false
        var flushed = false
        var onWrite: (Int) -> Unit = {}
        override fun play() { played = true }
        override fun write(pcm: ShortArray, off: Int, len: Int): Int {
            onWrite(written)
            written += len
            return len
        }
        override val playbackHeadPosition: Int get() = written
        override fun pause() {}
        override fun flush() { flushed = true }
        override fun stop() {}
        override fun release() { released = true }
    }

    class FakeClock : TxClock {
        var t = 0L
        override fun nowMs() = t
        override fun sleep(ms: Long) { t += ms }
    }

    private val pcm = ShortArray(48000) { (it % 100).toShort() } // 1 s at 48 kHz

    @Test fun keyedThenReleasedOnSuccess() {
        val ptt = FakePtt()
        val track = FakeTrack()
        val tx = TransmitController({ ptt }, { track }, FakeClock())
        assertTrue(tx.transmit(pcm, 48000))
        assertEquals(listOf(true, false), ptt.calls)
        assertFalse(ptt.pttDown)
        assertEquals(pcm.size, track.written)
        assertTrue(track.released)
        assertEquals(TxState.Done, tx.state.value)
        assertFalse(tx.isBusy)
    }

    @Test fun releasedWhenAudioWriteThrows() {
        val ptt = FakePtt()
        val track = object : FakeTrack() {
            override fun write(pcm: ShortArray, off: Int, len: Int): Int = throw IllegalStateException("device gone")
        }
        val tx = TransmitController({ ptt }, { track }, FakeClock())
        assertFalse(tx.transmit(pcm, 48000))
        assertEquals(listOf(true, false), ptt.calls)
        assertFalse(ptt.pttDown)
        assertTrue(track.released)
        val s = tx.state.value
        assertTrue(s is TxState.Error && s.message.contains("device gone"))
    }

    @Test fun releasedWhenKeyingThrowsHalfWay() {
        val ptt = FakePtt(failKey = true)
        val tx = TransmitController({ ptt }, { FakeTrack() }, FakeClock())
        assertFalse(tx.transmit(pcm, 48000))
        assertEquals(listOf(true, false), ptt.calls)
        assertFalse(ptt.pttDown)
    }

    @Test fun releasedOnAbortDuringTransmission() {
        val ptt = FakePtt()
        val track = FakeTrack()
        lateinit var tx: TransmitController
        track.onWrite = { written -> if (written >= 9600) tx.abort() } // abort on the 3rd chunk
        tx = TransmitController({ ptt }, { track }, FakeClock())
        assertFalse(tx.transmit(pcm, 48000))
        assertFalse(ptt.pttDown)
        assertEquals(true, ptt.calls.first())
        assertEquals(false, ptt.calls.last())
        assertTrue(track.written < pcm.size)
        assertTrue(track.flushed)
        assertEquals(TxState.Error(TransmitController.ABORTED), tx.state.value)
    }

    @Test fun abortFromAnotherThreadReleasesWithoutWaitingForTheTxThread() {
        val ptt = FakePtt()
        val onAir = CountDownLatch(1)
        val release = CountDownLatch(1)
        val track = object : FakeTrack() {
            override fun write(pcm: ShortArray, off: Int, len: Int): Int {
                onAir.countDown()
                release.await(5, TimeUnit.SECONDS) // a stuck audio write
                return 0
            }
        }
        val tx = TransmitController({ ptt }, { track }, FakeClock())
        val t = Thread { tx.transmit(pcm, 48000) }.also { it.start() }
        assertTrue(onAir.await(5, TimeUnit.SECONDS))
        assertTrue(ptt.pttDown)
        tx.abort() // as onStop / USB detach does
        waitFor("PTT released while the TX thread is still stuck") { !ptt.pttDown }
        assertTrue(t.isAlive) // released without the TX thread's help
        release.countDown()
        t.join(5000)
        assertFalse(t.isAlive)
        assertFalse(ptt.pttDown)
        assertEquals(TxState.Error(TransmitController.ABORTED), tx.state.value)
    }

    @Test fun abortReturnsPromptlyWhileTheReleaseBlocks() {
        // A release that blocks (PMR-171: write timeout + echo read, or the port lock held by a status read).
        val releaseGate = CountDownLatch(1)
        val ptt = object : Ptt {
            @Volatile var down = false
            override val label = "slow"
            override val isOpen = true
            override fun open(onResult: (Boolean) -> Unit) = onResult(true)
            override fun setKeyed(on: Boolean) {
                if (!on) releaseGate.await(5, TimeUnit.SECONDS)
                down = on
            }
            override fun close() {}
        }
        val onAir = CountDownLatch(1)
        val unstick = CountDownLatch(1)
        val track = object : FakeTrack() {
            override fun write(pcm: ShortArray, off: Int, len: Int): Int {
                onAir.countDown()
                unstick.await(5, TimeUnit.SECONDS)
                return 0
            }
        }
        val tx = TransmitController({ ptt }, { track }, FakeClock())
        val t = Thread { tx.transmit(pcm, 48000) }.also { it.start() }
        assertTrue(onAir.await(5, TimeUnit.SECONDS))
        val t0 = System.nanoTime()
        tx.abort()
        val ms = (System.nanoTime() - t0) / 1_000_000
        assertTrue("abort() took $ms ms", ms < 100)
        assertTrue(ptt.down) // release still in progress
        releaseGate.countDown()
        waitFor("PTT released") { !ptt.down }
        unstick.countDown()
        t.join(5000)
        assertFalse(t.isAlive)
        assertFalse(ptt.down)
    }

    @Test fun abortBetweenModeCheckAndKeyingNeverKeys() {
        val ptt = FakePtt()
        lateinit var tx: TransmitController
        tx = TransmitController({ ptt }, { FakeTrack() }, FakeClock(), modeCheck = { tx.abort(); null })
        assertFalse(tx.transmit(pcm, 48000))
        Thread.sleep(50) // let the queued release run (nothing to release)
        assertTrue(ptt.calls.isEmpty())
        assertEquals(TxState.Error(TransmitController.ABORTED), tx.state.value)
    }

    private fun waitFor(what: String, ms: Long = 5000, cond: () -> Boolean) {
        val end = System.currentTimeMillis() + ms
        while (!cond()) {
            if (System.currentTimeMillis() > end) throw AssertionError("timed out waiting for $what")
            Thread.sleep(5)
        }
    }

    @Test fun abortWhileBuildingNeverKeys() {
        val ptt = FakePtt()
        val tx = TransmitController({ ptt }, { FakeTrack() }, FakeClock())
        assertTrue(tx.begin())
        assertFalse(tx.begin()) // busy
        tx.abort()
        assertTrue(tx.isAborted)
        assertFalse(tx.transmit(pcm, 48000, afterBegin = true))
        assertTrue(ptt.calls.isEmpty())
        assertFalse(tx.isBusy)
    }

    @Test fun aStandaloneSendNeverTakesOverAClaimBeingBuilt() {
        val ptt = FakePtt()
        val tx = TransmitController({ ptt }, { FakeTrack() }, FakeClock())
        assertTrue(tx.begin()) // the Send tab is building its broadcast
        assertEquals(TxResult.NOT_STARTED, tx.send(pcm, 48000)) // a connected over arrives
        assertTrue(ptt.calls.isEmpty())
        assertEquals(TxState.Building, tx.state.value) // the broadcast's claim is untouched
        assertEquals(TxResult.SENT, tx.send(pcm, 48000, afterBegin = true)) // and it goes out
        assertEquals(listOf(true, false), ptt.calls)
    }

    @Test fun afterBeginWithoutAClaimDoesNothing() {
        val ptt = FakePtt()
        val tx = TransmitController({ ptt }, { FakeTrack() }, FakeClock())
        assertEquals(TxResult.NOT_STARTED, tx.send(pcm, 48000, afterBegin = true))
        assertTrue(ptt.calls.isEmpty())
        assertFalse(tx.isBusy)
    }

    @Test fun anAbortJustBeforeTheClaimStopsTheSend() {
        // The caller's abort bumps its epoch and then calls tx.abort(), which finds nothing busy.
        // The send that was about to start must see the epoch change and never key.
        val ptt = FakePtt()
        val tx = TransmitController({ ptt }, { FakeTrack() }, FakeClock())
        var epoch = 0L
        val mine = epoch
        epoch++ // abort: the epoch first...
        tx.abort() // ...then the transmitter, which is still idle
        assertEquals(TxResult.NOT_STARTED, tx.send(pcm, 48000, stillWanted = { epoch == mine }))
        assertTrue(ptt.calls.isEmpty())
        assertFalse(tx.isBusy)
    }

    @Test fun anAbortJustAfterTheClaimCutsTheSend() {
        // The other order: the claim wins, then the abort finds it busy and aborts it.
        val ptt = FakePtt()
        var epoch = 0L
        var aborter: Thread? = null
        lateinit var tx: TransmitController
        // the TX thread waits for the abort before keying, so the order is fixed
        tx = TransmitController({ ptt }, { FakeTrack() }, FakeClock(), modeCheck = { aborter!!.join(); null })
        val mine = epoch
        val r = tx.send(pcm, 48000, stillWanted = {
            val ok = epoch == mine
            // the abort starts right after this check; it blocks on the claim lock until the claim is made
            aborter = Thread { epoch++; tx.abort() }.apply { start() }
            ok
        })
        assertEquals(TxResult.FAILED, r)
        assertTrue(ptt.calls.isEmpty()) // never keyed
        assertEquals(TxState.Error(TransmitController.ABORTED), tx.state.value)
    }

    @Test fun busyIsObservable() {
        val tx = TransmitController({ FakePtt() }, { FakeTrack() }, FakeClock())
        assertFalse(tx.busyState.value)
        tx.begin()
        assertTrue(tx.busyState.value)
        tx.fail("x")
        assertFalse(tx.busyState.value)
    }

    @Test fun modeCheckFailureNeverKeys() {
        val ptt = FakePtt()
        var opened = false
        val tx = TransmitController({ ptt }, { opened = true; FakeTrack() }, FakeClock(), modeCheck = {
            "The PMR-171 is in DMR mode. Set it to USB or LSB first."
        })
        assertFalse(tx.transmit(pcm, 48000))
        assertTrue(ptt.calls.isEmpty())
        assertFalse(opened)
        assertEquals(TxState.Error("The PMR-171 is in DMR mode. Set it to USB or LSB first."), tx.state.value)
    }

    @Test fun noRadioOrNoAudioNeverKeys() {
        val tx1 = TransmitController({ null }, { FakeTrack() }, FakeClock())
        assertFalse(tx1.transmit(pcm, 48000))
        assertTrue((tx1.state.value as TxState.Error).message.contains("Connect"))
        val ptt = FakePtt()
        val tx2 = TransmitController({ ptt }, { null }, FakeClock())
        assertFalse(tx2.transmit(pcm, 48000))
        assertTrue(ptt.calls.isEmpty())
    }

    @Test fun releaseFailureSurfacesUnkeyByHand() {
        val ptt = FakePtt(failRelease = true)
        val tx = TransmitController({ ptt }, { FakeTrack() }, FakeClock())
        assertFalse(tx.transmit(pcm, 48000) && tx.state.value == TxState.Done)
        val s = tx.state.value
        assertTrue(s is TxState.Error)
        assertTrue((s as TxState.Error).message.contains("Could not release PTT"))
        assertTrue(s.message.contains("by hand"))
    }

    /** Holds every queued release until the test runs it (a slow PMR-171 release thread). */
    class HeldExecutor : java.util.concurrent.Executor {
        val held = java.util.Collections.synchronizedList(mutableListOf<Runnable>())
        override fun execute(command: Runnable) { held += command }
        fun runAll() { val r = synchronized(held) { held.toList().also { held.clear() } }; r.forEach { it.run() } }
    }

    /** A track whose writes block until [go] (signalling [onAir] first): a send that stays on the air. */
    private class BlockingTrack : FakeTrack() {
        val onAir = CountDownLatch(1)
        val go = CountDownLatch(1)
        override fun write(pcm: ShortArray, off: Int, len: Int): Int {
            onAir.countDown()
            go.await(5, TimeUnit.SECONDS)
            return super.write(pcm, off, len)
        }
    }

    @Test fun staleReleaseFromAnEarlierAbortNeverUnkeysTheNextTransmission() {
        val ptt = FakePtt()
        val exec = HeldExecutor()
        val tracks = java.util.concurrent.LinkedBlockingQueue(listOf(BlockingTrack(), BlockingTrack()))
        val first = tracks.peek()!!
        val tx = TransmitController({ ptt }, { tracks.poll() }, FakeClock(), exec)

        // TX1 on the air; aborted (button, then onStop): two releases queued but held.
        val t1 = Thread { tx.transmit(pcm, 48000) }.also { it.start() }
        assertTrue(first.onAir.await(5, TimeUnit.SECONDS))
        tx.abort()
        tx.abort()
        assertEquals(2, exec.held.size)
        first.go.countDown()
        t1.join(5000)
        assertFalse(t1.isAlive)
        assertFalse(ptt.pttDown) // TX1's finally released
        assertFalse(tx.isBusy)

        // TX2 keys while the old releases are still queued.
        val second = tracks.peek()!!
        val t2 = Thread { tx.transmit(pcm, 48000) }.also { it.start() }
        assertTrue(second.onAir.await(5, TimeUnit.SECONDS))
        assertTrue(ptt.pttDown)
        val calls = ptt.calls.size
        exec.runAll() // the stale releases finally run
        assertTrue("a stale release un-keyed TX2", ptt.pttDown)
        assertEquals(calls, ptt.calls.size)
        assertTrue(tx.state.value is TxState.OnAir)
        assertFalse(tx.isAborted)
        second.go.countDown()
        t2.join(5000)
        assertFalse(ptt.pttDown)
        assertEquals(TxState.Done, tx.state.value)
    }

    @Test fun staleReleaseFailureNeverOverwritesTheNextSendsState() {
        val ptt = FakePtt(failRelease = true)
        val exec = HeldExecutor()
        val tx = TransmitController({ ptt }, { FakeTrack() }, FakeClock(), exec)
        assertTrue(tx.begin())
        tx.abort() // queued, held
        tx.fail(TransmitController.ABORTED) // the build saw the abort
        assertTrue(tx.begin()) // the next send is building
        exec.runAll()
        assertEquals(TxState.Building, tx.state.value)
        assertFalse(tx.isAborted)
        assertTrue(ptt.calls.isEmpty())
    }

    @Test fun abortWhileIdleDoesNotAbortTheNextSend() {
        val tx = TransmitController({ FakePtt() }, { FakeTrack() }, FakeClock(), HeldExecutor())
        tx.abort()
        assertTrue(tx.begin())
        assertFalse(tx.isAborted)
    }

    @Test fun beginDoesNotWaitForASlowRelease() {
        // M1: begin() on the main thread must not block behind a release doing serial I/O.
        val releaseGate = CountDownLatch(1)
        val releasing = CountDownLatch(1)
        val ptt = object : Ptt {
            @Volatile var down = false
            override val label = "slow"
            override val isOpen = true
            override fun open(onResult: (Boolean) -> Unit) = onResult(true)
            override fun setKeyed(on: Boolean) {
                if (!on) { releasing.countDown(); releaseGate.await(5, TimeUnit.SECONDS) }
                down = on
            }
            override fun close() {}
        }
        val track = BlockingTrack()
        val tx = TransmitController({ ptt }, { track }, FakeClock())
        val t = Thread { tx.transmit(pcm, 48000) }.also { it.start() }
        assertTrue(track.onAir.await(5, TimeUnit.SECONDS))
        tx.abort()
        track.go.countDown()
        assertTrue(releasing.await(5, TimeUnit.SECONDS)) // a release is now stuck in setKeyed(false)
        val t0 = System.nanoTime()
        assertFalse(tx.begin()) // still busy, but answered at once
        val ms = (System.nanoTime() - t0) / 1_000_000
        assertTrue("begin() took $ms ms", ms < 100)
        releaseGate.countDown()
        t.join(5000)
        assertFalse(t.isAlive)
        assertFalse(ptt.down)
        assertTrue(tx.begin())
    }

    @Test fun releaseThreadTimesOutWhenIdleAndCloseShutsItDown() {
        val e = TransmitController.defaultReleaseExecutor()
        assertTrue(e.allowsCoreThreadTimeOut())
        assertEquals(TransmitController.RELEASE_KEEP_ALIVE_S, e.getKeepAliveTime(TimeUnit.SECONDS))
        assertEquals(1, e.maximumPoolSize)
        val ptt = FakePtt()
        val track = BlockingTrack()
        val tx = TransmitController({ ptt }, { track }, FakeClock(), e)
        val t = Thread { tx.transmit(pcm, 48000) }.also { it.start() }
        assertTrue(track.onAir.await(5, TimeUnit.SECONDS))
        tx.abort()
        tx.close() // as onCleared: the queued release still runs
        waitFor("released by the queued task") { !ptt.pttDown }
        assertTrue(e.awaitTermination(5, TimeUnit.SECONDS))
        tx.abort() // cannot queue any more: logged, never thrown
        track.go.countDown()
        t.join(5000)
        assertFalse(ptt.pttDown)
    }

    @Test fun progressReachesOne() {
        val seen = mutableListOf<Float>()
        lateinit var tx: TransmitController
        val track = FakeTrack()
        track.onWrite = { (tx.state.value as? TxState.OnAir)?.let { seen += it.progress } }
        tx = TransmitController({ FakePtt() }, { track }, FakeClock())
        tx.transmit(pcm, 48000)
        assertEquals(0f, seen.first())
        assertTrue(seen.zipWithNext().all { (a, b) -> b >= a })
        assertEquals(0.9f, seen.last(), 1e-6f) // before the 10th of 10 chunks
    }
}
