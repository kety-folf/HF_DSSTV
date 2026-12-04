package com.hfdsstv.app.ui

import com.hfdsstv.app.radio.SessionView
import com.hfdsstv.app.radio.parseSessionView
import org.junit.Assert.assertEquals
import com.hfdsstv.app.ui.pendingSecondsLeft
import org.junit.Assert.assertNull
import org.junit.Test

class ConnectedUiTest {
    private fun v(role: String, state: String, peer: String = "K1ABC") = SessionView(role, state, peer)

    @Test fun pendingCountdownStartsAtTheTimeoutAndStopsAtZero() {
        assertEquals(50, pendingSecondsLeft(startMs = 1_000L, nowMs = 1_000L))
        assertEquals(40, pendingSecondsLeft(startMs = 1_000L, nowMs = 11_000L))
        assertEquals(40, pendingSecondsLeft(startMs = 1_000L, nowMs = 11_999L)) // whole seconds
        assertEquals(0, pendingSecondsLeft(startMs = 1_000L, nowMs = 60_000L))
        assertEquals(50, pendingSecondsLeft(startMs = 5_000L, nowMs = 1_000L)) // clock went back: no overrun
    }

    @Test fun connectionChipShownForEveryState() {
        assertEquals(Chip("Calling K1ABC", ChipKind.ACTIVE), connectionChip(v("sender", "CONNECTING"), null))
        assertEquals(Chip("Sending to K1ABC", ChipKind.ACTIVE), connectionChip(v("sender", "SENDING"), null))
        assertEquals(Chip("Sending to K1ABC", ChipKind.ACTIVE), connectionChip(v("sender", "WAIT_ACK"), null))
        assertEquals(Chip("Waiting for K1ABC", ChipKind.ACTIVE), connectionChip(v("receiver", "PENDING_USER"), null))
        assertEquals(Chip("Receiving from K1ABC", ChipKind.ACTIVE), connectionChip(v("receiver", "RECEIVING"), null))
        assertEquals(Chip("Receiving from K1ABC", ChipKind.ACTIVE), connectionChip(v("receiver", "ACCEPTING"), null))
        assertEquals(Chip("Delivered", ChipKind.DONE), connectionChip(v("sender", "DONE"), 1_000L))
        assertEquals(
            Chip("Failed: lost contact with K1ABC", ChipKind.FAILED),
            connectionChip(v("receiver", "FAILED"), 1_000L),
        )
    }

    @Test fun endedSessionChipLingersThenGoes() {
        assertNull(connectionChip(v("sender", "DONE"), null)) // not ended yet
        assertEquals(Chip("Delivered", ChipKind.DONE), connectionChip(v("sender", "DONE"), CHIP_LINGER_MS))
        assertNull(connectionChip(v("sender", "DONE"), CHIP_LINGER_MS + 1))
        assertNull(connectionChip(null, null))
    }

    @Test fun incomingDialogOnlyWhilePending() {
        assertEquals("K1ABC wants to send you a picture", incomingCallText(v("receiver", "PENDING_USER")))
        assertNull(incomingCallText(v("receiver", "ACCEPTING")))
        assertNull(incomingCallText(v("receiver", "RECEIVING")))
        assertNull(incomingCallText(v("sender", "PENDING_USER")))
        assertNull(incomingCallText(null))
    }

    @Test fun connectedCallRequiresValidCallsign() {
        assertNull(connectedCallProblem("K2DEF", "K1ABC"))
        assertNull(connectedCallProblem("K2DEF", "k1abc")) // normalised
        assertEquals("You cannot call your own callsign.", connectedCallProblem("K2DEF", "k2def"))
        assertEquals(false, connectedCallProblem("K2DEF", "bad call!") == null)
        assertEquals(false, connectedCallProblem("K2DEF", "") == null)
    }

    @Test fun abortVisibleDuringSession() {
        assertEquals(true, abortVisible(v("sender", "SENDING")))
        assertEquals(false, abortVisible(null))
    }

    @Test fun sessionJsonParses() {
        assertNull(parseSessionView("null"))
        assertEquals(v("receiver", "PENDING_USER", "K1ABC"), parseSessionView("""{"role":"receiver","state":"PENDING_USER","peer":"K1ABC"}"""))
    }
}
