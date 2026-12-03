package com.hfdsstv.app.radio

import com.hfdsstv.app.radio.TransmitControllerTest.FakePtt
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock

@RunWith(RobolectricTestRunner::class) // android.util.Log in the failure path
@Config(sdk = [34])
class PttCrashGuardTest {
    /** Records what the previous (Android's) handler was given. */
    private class Previous : Thread.UncaughtExceptionHandler {
        var thread: Thread? = null
        var error: Throwable? = null
        val order = mutableListOf<String>()
        override fun uncaughtException(t: Thread, e: Throwable) { thread = t; error = e; order += "previous" }
    }

    @Test fun crashUnkeysThenChainsToThePreviousHandler() {
        val ptt = FakePtt()
        ptt.setKeyed(true)
        val prev = Previous()
        val h = PttCrashGuard.Handler({ prev.order += "unkey"; ptt.setKeyed(false) }, prev)
        val boom = IllegalStateException("compose bug")
        h.uncaughtException(Thread.currentThread(), boom)
        assertFalse(ptt.pttDown)
        assertEquals(listOf("unkey", "previous"), prev.order)
        assertSame(boom, prev.error)
        assertSame(Thread.currentThread(), prev.thread)
    }

    @Test fun aFailingUnkeyStillChainsToThePreviousHandler() {
        val prev = Previous()
        val h = PttCrashGuard.Handler({ throw java.io.IOException("USB gone") }, prev)
        val oom = OutOfMemoryError("preview")
        h.uncaughtException(Thread.currentThread(), oom)
        assertSame(oom, prev.error)
    }

    @Test fun noPreviousHandlerIsFine() {
        var unkeyed = false
        PttCrashGuard.Handler({ unkeyed = true }, null).uncaughtException(Thread.currentThread(), RuntimeException())
        assertTrue(unkeyed)
    }

    @Test fun registerInstallsTheHandlerOnceAndUnregisterForgetsTheAction() {
        val before = Thread.getDefaultUncaughtExceptionHandler()
        try {
            var a = 0
            var b = 0
            val ua: () -> Unit = { a++ }
            val ub: () -> Unit = { b++ }
            PttCrashGuard.register(ua)
            val installed = Thread.getDefaultUncaughtExceptionHandler()
            assertTrue(installed is PttCrashGuard.Handler)
            installed as PttCrashGuard.Handler
            PttCrashGuard.register(ub) // a second AppState: same handler, new action
            assertSame(installed, Thread.getDefaultUncaughtExceptionHandler())
            PttCrashGuard.unregister(ua) // not current: ignored
            val t = Thread {}
            try { installed.uncaughtException(t, RuntimeException("x")) } catch (_: Throwable) {}
            assertEquals(0, a)
            assertEquals(1, b)
            PttCrashGuard.unregister(ub)
            try { installed.uncaughtException(t, RuntimeException("y")) } catch (_: Throwable) {}
            assertEquals(1, b)
        } finally {
            Thread.setDefaultUncaughtExceptionHandler(before)
        }
    }

    @Test fun emergencyUnkeyReleasesWhenThePortLockIsFree() {
        val ptt = FakePtt()
        ptt.setKeyed(true)
        assertTrue(RadioLink.unkeyWithin(ReentrantLock(), ptt, 300))
        assertFalse(ptt.pttDown)
    }

    @Test fun emergencyUnkeyOnTheThreadHoldingTheLockStillReleases() {
        val ptt = FakePtt()
        ptt.setKeyed(true)
        val lock = ReentrantLock()
        lock.lock() // the crash happened inside a keyed section on this thread
        try {
            assertTrue(RadioLink.unkeyWithin(lock, ptt, 300))
        } finally {
            lock.unlock()
        }
        assertFalse(ptt.pttDown)
    }

    @Test fun emergencyUnkeyGivesUpBehindAStuckHolder() {
        val ptt = FakePtt()
        ptt.setKeyed(true)
        val lock = ReentrantLock()
        val held = CountDownLatch(1)
        val done = CountDownLatch(1)
        val holder = Thread { lock.lock(); held.countDown(); done.await(5, TimeUnit.SECONDS); lock.unlock() }
        holder.start()
        assertTrue(held.await(5, TimeUnit.SECONDS))
        val t0 = System.nanoTime()
        assertFalse(RadioLink.unkeyWithin(lock, ptt, 100))
        val ms = (System.nanoTime() - t0) / 1_000_000
        assertTrue("waited $ms ms", ms in 90..2000)
        assertTrue(ptt.pttDown) // not touched without the lock
        done.countDown()
        holder.join(5000)
    }

    @Test fun emergencyUnkeyNeverThrows() {
        assertFalse(RadioLink.unkeyWithin(ReentrantLock(), null, 300))
        val lock = ReentrantLock()
        assertFalse(RadioLink.unkeyWithin(lock, FakePtt(failRelease = true), 300))
        assertFalse(lock.isLocked) // released after the failure
    }
}
