package com.hfdsstv.app.ui

import com.hfdsstv.app.radio.SessionView
import com.hfdsstv.app.store.Settings

/** The connected-call settings the Settings screen edits (family: 0 = A, 1 = B). */
data class ConnectedPrefs(val autoAccept: Boolean, val cwId: Boolean, val cwWpm: Int, val family: Int)

/** How long a finished session's chip stays up, ms (as the desktop chip). */
const val CHIP_LINGER_MS = 10_000L

enum class ChipKind { ACTIVE, DONE, FAILED }

data class Chip(val text: String, val kind: ChipKind)

/**
 * The status-bar chip for a connected session: shown while it runs, and for [CHIP_LINGER_MS]
 * after it ended ([sinceEndMs]). Null when there is nothing to show.
 */
fun connectionChip(view: SessionView?, sinceEndMs: Long?): Chip? {
    val v = view ?: return null
    val peer = v.peer.ifEmpty { "the other station" }
    if (v.state == "DONE" || v.state == "FAILED") {
        if (sinceEndMs == null || sinceEndMs > CHIP_LINGER_MS) return null
        return if (v.state == "DONE") Chip("Delivered", ChipKind.DONE)
        else Chip("Failed: lost contact with $peer", ChipKind.FAILED)
    }
    val text = when {
        v.role == "sender" && v.state == "CONNECTING" -> "Calling $peer"
        v.role == "sender" -> "Sending to $peer"
        v.role == "receiver" && v.state == "PENDING_USER" -> "Waiting for $peer"
        v.role == "receiver" -> "Receiving from $peer"
        else -> return null
    }
    return Chip(text, ChipKind.ACTIVE)
}

/** The incoming-call question, shown only while the callee waits for the operator. */
fun incomingCallText(view: SessionView?): String? {
    val v = view ?: return null
    return if (v.role == "receiver" && v.state == "PENDING_USER") "${v.peer} wants to send you a picture" else null
}

/** The core's accept timeout for an incoming call (receiver `pending_s`, default 50 s). */
const val PENDING_TOTAL_S = 50

/** Whole seconds left to answer an incoming call that started at [startMs], at [nowMs]. */
fun pendingSecondsLeft(startMs: Long, nowMs: Long, totalS: Int = PENDING_TOTAL_S): Int =
    (totalS - (nowMs - startMs).coerceAtLeast(0L) / 1000).coerceIn(0L, totalS.toLong()).toInt()

/** Abort is reachable for the whole of a session (and its chip), not only while transmitting. */
fun abortVisible(view: SessionView?): Boolean = view != null

/** Why [typed] cannot be the other station of a connected call from [own], or null when it can. */
fun connectedCallProblem(own: String, typed: String): String? {
    Settings.callsignError(typed)?.let { return it }
    val peer = Settings.normalizeCallsign(typed)
    if (own.isNotEmpty() && Settings.normalizeCallsign(own) == peer) return "You cannot call your own callsign."
    return null
}
