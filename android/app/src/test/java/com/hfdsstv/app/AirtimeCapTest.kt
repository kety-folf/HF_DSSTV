package com.hfdsstv.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AirtimeCapTest {
    @Test fun underOrAtTheCapIsAllowed() {
        assertNull(AirtimeCap.problem(30.0))
        assertNull(AirtimeCap.problem(AirtimeCap.MAX_AIRTIME_S))
        assertFalse(AirtimeCap.isOver(AirtimeCap.MAX_AIRTIME_S))
    }

    @Test fun unknownAirtimeIsLeftToTheCore() {
        assertNull(AirtimeCap.problem(null))
        assertFalse(AirtimeCap.isOver(null))
    }

    @Test fun overTheCapIsRefusedWithAClearMessage() {
        val s = 27 * 60.0 + 5 // a QVGA photo on ROBUST
        assertTrue(AirtimeCap.isOver(s))
        assertEquals(
            "Too long on air (28 min, at most 20 min): use a faster profile or a smaller size.",
            AirtimeCap.problem(s),
        )
    }

    @Test fun capIsTwentyMinutesLikeTheCore() {
        assertEquals(1200.0, AirtimeCap.MAX_AIRTIME_S, 0.0) // = api::MAX_AIRTIME_S
    }
}
