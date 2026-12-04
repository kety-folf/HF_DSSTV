package com.hfdsstv.app.radio

import com.hfdsstv.app.ArqCommand
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.util.Collections

@RunWith(RobolectricTestRunner::class) // android.util.Log in the error paths
@Config(sdk = [34])
class ConnectedControllerTest {
    /** Scripted driver: polls return the queued JSON, plays hand out their PCM. */
    class FakeArq : ArqCore {
        val calls: MutableList<String> = Collections.synchronizedList(mutableListOf())
        private val polls = ArrayDeque<String>()
        var pollError: RuntimeException? = null
        val pcm = mutableMapOf<Long, ShortArray>()

        fun script(json: String) = synchronized(polls) { polls.addLast(json) }

        override fun arqNew(configJson: String): Long { calls += "new"; return 1L }
        override fun arqConnect(h: Long, call: String, webp: ByteArray, width: Int, height: Int, family: Int, nowMs: Double) {
            calls += "connect:$call"
        }
        override fun arqOnRx(h: Long, rx: Long, nowMs: Double) { calls += "onRx" }
        override fun arqOnPlayed(h: Long, overId: Long, nowMs: Double) { calls += "played:$overId" }
        override fun arqAccept(h: Long, nowMs: Double) { calls += "accept" }
        override fun arqDecline(h: Long, nowMs: Double) { calls += "decline" }
        override fun arqAbort(h: Long, nowMs: Double) { calls += "abort" }
        override fun arqPoll(h: Long, nowMs: Double): String {
            pollError?.let { throw it }
            return synchronized(polls) { if (polls.isEmpty()) "[]" else polls.removeFirst() }
        }
        override fun arqTakePcm(h: Long, overId: Long): ShortArray = pcm.remove(overId) ?: ShortArray(0)
        @Volatile var stateJson = "null"
        override fun arqState(h: Long) = stateJson
        override fun arqFree(h: Long) { calls += "free" }
    }

    class FakeRx : RxControl {
        @Volatile override var driverRx: Long = 7L
        @Volatile var pauses = 0
        @Volatile var resumes = 0
        @Volatile var paused = false
        override fun pause() { pauses++; paused = true }
        override fun resume() { resumes++; paused = false }
    }

    /** Records every PTT change. */
    class FakePtt : Ptt {
        val calls: MutableList<Boolean> = Collections.synchronizedList(mutableListOf())
        @Volatile var pttDown = false
        override val label = "fake"
        override val isOpen = true
        override fun open(onResult: (Boolean) -> Unit) = onResult(true)
        override fun setKeyed(on: Boolean) { calls += on; pttDown = on }
        override fun close() {}
    }

    /** Accepts writes at once, or never while [stalled] (the over stays on the air). */
    class FakeTrack : AudioTrackLike {
        @Volatile var written = 0
        @Volatile var writes = 0
        @Volatile var stalled = false
        override fun play() {}
        override fun write(pcm: ShortArray, off: Int, len: Int): Int {
            writes++
            if (stalled) return 0
            written += len
            return len
        }
        override val playbackHeadPosition: Int get() = written
        override fun pause() {}
        override fun flush() {}
        override fun stop() {}
        override fun release() {}
    }

    /** Time that advances on sleep; sleeps briefly for real so a stalled over is still on the air when StopTx arrives. */
    class FakeClock(private val realMs: Long = 0) : TxClock {
        @Volatile var t = 0L
        override fun nowMs() = t
        override fun sleep(ms: Long) {
            t += ms
            if (realMs > 0) Thread.sleep(realMs)
        }
    }

    private class Rig(
        val arq: FakeArq = FakeArq(),
        val rx: FakeRx = FakeRx(),
        val ptt: FakePtt = FakePtt(),
        val track: FakeTrack = FakeTrack(),
        clock: TxClock = FakeClock(),
        modeCheck: () -> String? = { null },
    ) {
        val received = Collections.synchronizedList(mutableListOf<ArqCommand.Received>())
        val status = Collections.synchronizedList(mutableListOf<String>())
        val tx = TransmitController({ ptt }, { track }, clock, modeCheck = modeCheck)
        val controller = ConnectedController(
            core = arq,
            rx = rx,
            tx = tx,
            onReceived = { received += it },
            onStatus = { status += it },
            config = { "{}" },
            nowMs = { 0L },
            pollMs = 5L,
        )
    }

    private val pcm = ShortArray(4800) { (it % 50).toShort() } // 0.1 s at 48 kHz

    private fun script(arq: FakeArq, overId: Long) {
        arq.pcm[overId] = pcm
        arq.script("""[{"type":"play","overId":$overId,"rate":48000,"kind":"data","samples":${pcm.size}}]""")
    }

    private fun waitFor(timeoutMs: Long = 3000, cond: () -> Boolean): Boolean {
        val end = System.currentTimeMillis() + timeoutMs
        while (System.currentTimeMillis() < end) {
            if (cond()) return true
            Thread.sleep(5)
        }
        return cond()
    }

    @Test fun pttOnlyThroughTransmitController() {
        val r = Rig()
        script(r.arq, 1)
        assertNull(r.controller.connect("K2DEF", byteArrayOf(1, 2), 8, 8, 1))
        assertTrue(waitFor { r.arq.calls.contains("played:1") })
        // keyed and released once, by the transmit controller, and only for the over
        assertEquals(listOf(true, false), r.ptt.calls)
        assertFalse(r.ptt.pttDown)
        assertEquals(pcm.size, r.track.written)
        r.controller.stop("")
    }

    @Test fun modeProblemBlocksConnectedOver() {
        val r = Rig(modeCheck = { "Set the PMR-171 to USB first." })
        script(r.arq, 1)
        r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1)
        assertTrue(waitFor { r.arq.calls.contains("played:1") })
        assertTrue(r.ptt.calls.isEmpty()) // never keyed
        assertTrue(r.status.any { it.contains("PMR-171") })
        assertTrue(r.tx.state.value is TxState.Error)
        r.controller.stop("")
    }

    @Test fun driverExceptionReleasesPttAndEndsSession() {
        val r = Rig()
        script(r.arq, 1)
        r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1)
        assertTrue(waitFor { r.arq.calls.contains("played:1") })
        r.arq.pollError = IllegalStateException("boom")
        assertTrue(waitFor { r.arq.calls.contains("free") })
        assertTrue(r.arq.calls.contains("abort"))
        assertFalse(r.ptt.pttDown)
        assertTrue(r.status.any { it.contains("Connected session ended") })
    }

    @Test fun usbDetachDuringSessionAbortsAndUnkeys() {
        val r = Rig()
        r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1)
        r.controller.stop("USB detached: connected session ended.")
        assertTrue(waitFor { r.arq.calls.contains("free") })
        assertTrue(r.arq.calls.contains("abort"))
        assertTrue(r.status.any { it.contains("USB detached") })
        assertFalse(r.ptt.pttDown)
    }

    @Test fun appStopAbortsSession() {
        // The driver's abort drops its Transmits, so no Disconnect goes out on app stop.
        val r = Rig()
        r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1)
        r.controller.stop("App stopped.")
        assertTrue(waitFor { r.arq.calls.contains("free") })
        assertTrue(r.arq.calls.contains("abort"))
    }

    @Test fun rxResumesAfterEachOver() {
        val r = Rig()
        script(r.arq, 1)
        r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1)
        assertTrue(waitFor { r.arq.calls.contains("played:1") })
        assertTrue(waitFor { r.rx.resumes == 1 })
        assertEquals(1, r.rx.pauses)
        assertFalse(r.rx.paused)
        r.controller.stop("")
    }

    @Test fun stopTxCutsPlayingOver() {
        val r = Rig(clock = FakeClock(realMs = 1))
        r.track.stalled = true // the over never gets out of the buffer
        script(r.arq, 1)
        r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1)
        assertTrue(waitFor { r.track.writes > 2 }) // the over is on the air
        assertTrue(r.ptt.pttDown)
        r.arq.script("""[{"type":"stop_tx"}]""")
        assertTrue(waitFor { !r.ptt.pttDown && r.arq.calls.contains("played:1") })
        assertEquals(listOf(true, false), r.ptt.calls)
        r.controller.stop("")
    }

    @Test fun receivedPictureIsSaved() {
        val r = Rig()
        r.arq.script(
            """[{"type":"received","header":{"fromCall":"K1ABC","toCall":"K2DEF","transferId":7,"profileId":1,
            "width":8,"height":8,"length":3,"stripIndex":0,"stripCount":0},"webp":"AAH/"}]""",
        )
        r.controller.connect("K1ABC", byteArrayOf(1), 8, 8, 1)
        assertTrue(waitFor { r.received.isNotEmpty() })
        assertEquals("K1ABC", r.received[0].header.fromCall)
        assertEquals(3, r.received[0].webp.size)
        r.controller.stop("")
    }

    @Test fun endedSessionIsKeptForTheChipUntilCleared() {
        val r = Rig()
        r.arq.stateJson = """{"role":"sender","state":"SENDING","peer":"K2DEF"}"""
        assertNull(r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1))
        assertTrue(waitFor { r.controller.session.value != null })
        r.arq.stateJson = "null" // the driver closed the session in this poll
        r.arq.script("""[{"type":"state","state":"DONE","detail":""}]""")
        assertTrue(waitFor { r.controller.ended.value != null })
        assertEquals("DONE", r.controller.ended.value?.state)
        assertEquals("K2DEF", r.controller.ended.value?.peer)
        r.controller.clearEnded()
        assertNull(r.controller.ended.value)
        r.controller.stop("")
    }

    @Test fun busyTransmitterHoldsTheOver() {
        val r = Rig()
        assertNull(r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1))
        r.tx.begin() // the Send tab starts building a transmission after the call is placed
        script(r.arq, 1)
        Thread.sleep(200)
        assertFalse(r.arq.calls.contains("played:1")) // held, not dropped
        r.tx.fail("send finished") // the transmitter is free again
        assertTrue(waitFor { r.arq.calls.contains("played:1") })
        assertEquals(listOf(true, false), r.ptt.calls) // the held over went out
        r.controller.stop("")
    }

    @Test fun stopThenReconnectStartsAFreshSession() {
        val r = Rig()
        r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1)
        r.controller.stop("")
        // straight back in while the stopped loop may still be winding down
        assertNull(r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1))
        script(r.arq, 2)
        assertTrue(waitFor { r.arq.calls.contains("played:2") })
        Thread.sleep(100)
        // the list is written by the poll thread: count it under its lock
        val (news, frees) = synchronized(r.arq.calls) {
            r.arq.calls.count { it == "new" } to r.arq.calls.count { it == "free" }
        }
        assertEquals(2, news) // the stopped handle was freed, a new one made
        assertEquals(1, frees) // only stop() freed; the new session keeps its handle
        r.controller.stop("")
    }

    @Test fun connectWhileTransmittingIsRefused() {
        val r = Rig()
        r.tx.begin() // a send is being built
        assertNotNull(r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1))
        r.tx.fail("done")
    }

    /** The callee role: with no call placed, listening alone must run the driver. */
    @Test fun listeningRunsTheDriverSoIncomingCallsAreHeard() {
        val r = Rig()
        r.arq.script("""[{"type":"incoming","from":"K1ABC"}]""")
        assertNull(r.controller.listen())
        assertTrue(waitFor { r.status.any { it.contains("Incoming call from K1ABC") } })
        assertTrue(r.arq.calls.contains("onRx")) // receive audio and frames reach the driver
        r.controller.stop("")
    }

    @Test fun callAfterListeningReusesTheDriver() {
        val r = Rig()
        assertNull(r.controller.listen())
        assertNull(r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1))
        assertEquals(1, synchronized(r.arq.calls) { r.arq.calls.count { it == "new" } })
        r.controller.stop("")
    }

    /** Stopping listening with no session frees the driver but never cuts a broadcast. */
    @Test fun releaseWhileIdleLeavesTheBroadcastAlone() {
        val r = Rig()
        assertNull(r.controller.listen())
        assertTrue(waitFor { r.arq.calls.contains("onRx") })
        r.tx.begin() // a broadcast is being sent from the Send tab
        r.controller.release("listening stopped")
        assertTrue(r.arq.calls.contains("free"))
        assertFalse(r.arq.calls.contains("abort"))
        assertTrue(r.tx.isBusy)
        assertTrue(r.status.isEmpty())
        r.tx.fail("done")
    }

    @Test fun releaseDuringASessionEndsIt() {
        val r = Rig()
        r.arq.stateJson = """{"role":"receiver","state":"RECEIVING","peer":"K1ABC"}"""
        assertNull(r.controller.listen())
        assertTrue(waitFor { r.controller.session.value != null })
        r.controller.release("Connected call ended: listening stopped.")
        assertTrue(r.arq.calls.contains("abort"))
        assertTrue(r.arq.calls.contains("free"))
        assertNull(r.controller.session.value)
        assertTrue(r.status.contains("Connected call ended: listening stopped."))
    }

    /** Callsign or auto-accept changed while idle: the driver is rebuilt with the new config. */
    @Test fun settingsChangeRebuildsAnIdleDriver() {
        val r = Rig()
        assertNull(r.controller.listen())
        r.controller.refreshIfIdle(listening = true)
        assertTrue(waitFor { synchronized(r.arq.calls) { r.arq.calls.count { it == "new" } } == 2 })
        assertTrue(r.arq.calls.contains("free"))
        r.controller.stop("")
    }

    @Test fun settingsChangeLeavesARunningSessionAlone() {
        val r = Rig()
        r.arq.stateJson = """{"role":"sender","state":"SENDING","peer":"K2DEF"}"""
        assertNull(r.controller.connect("K2DEF", byteArrayOf(1), 8, 8, 1))
        assertTrue(waitFor { r.controller.session.value != null })
        r.controller.refreshIfIdle(listening = true)
        assertFalse(r.arq.calls.contains("free"))
        assertEquals(1, synchronized(r.arq.calls) { r.arq.calls.count { it == "new" } })
        r.controller.stop("")
    }
}
