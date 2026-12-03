package com.hfdsstv.app.radio

import android.util.Log

/**
 * Backstop for a crash while keyed: a default uncaught-exception handler that first tries to
 * un-key the radio ([RadioLink.emergencyUnkey]), then hands the crash on to the handler that
 * was installed before it (Android's, which kills the process). Installed once per process;
 * [register] points it at the current link.
 */
object PttCrashGuard {
    @Volatile private var unkey: (() -> Unit)? = null
    private var installed = false

    /** Makes [u] the un-key action run on an uncaught exception, installing the handler once. */
    @Synchronized
    fun register(u: () -> Unit) {
        unkey = u
        if (!installed) {
            installed = true
            Thread.setDefaultUncaughtExceptionHandler(Handler({ unkey?.invoke() }, Thread.getDefaultUncaughtExceptionHandler()))
        }
    }

    /** Forgets [u] if it is still the registered action (its link was shut down). */
    @Synchronized
    fun unregister(u: () -> Unit) {
        if (unkey === u) unkey = null
    }

    /** Runs [unkey] (best effort: anything it throws is swallowed), then chains to [previous]. */
    class Handler(
        private val unkey: () -> Unit,
        private val previous: Thread.UncaughtExceptionHandler?,
    ) : Thread.UncaughtExceptionHandler {
        override fun uncaughtException(t: Thread, e: Throwable) {
            try {
                unkey()
            } catch (x: Throwable) {
                try { Log.e("HF_DSSTV", "emergency PTT release failed", x) } catch (_: Throwable) {}
            }
            previous?.uncaughtException(t, e)
        }
    }
}
