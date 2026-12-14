package com.hfdsstv.app.store

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import com.hfdsstv.app.picture.SizePreset
import com.hfdsstv.app.radio.AudioRoute
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class SettingsTest {
    private fun fresh(): Settings {
        val ctx = ApplicationProvider.getApplicationContext<Context>()
        val prefs = ctx.getSharedPreferences("settings-test", Context.MODE_PRIVATE)
        prefs.edit().clear().commit()
        return Settings(prefs)
    }

    @Test fun audioRouteDefaultsToUsbAndIsKept() {
        val s = fresh()
        assertEquals(AudioRoute.USB, s.audioRoute)
        s.audioRoute = AudioRoute.BLUETOOTH
        assertEquals(AudioRoute.BLUETOOTH, s.audioRoute)
        val ctx = ApplicationProvider.getApplicationContext<Context>()
        val prefs = ctx.getSharedPreferences("settings-test", Context.MODE_PRIVATE)
        assertEquals(AudioRoute.BLUETOOTH, Settings(prefs).audioRoute)
        prefs.edit().putString("audio_route", "NONSENSE").commit()
        assertEquals(AudioRoute.USB, Settings(prefs).audioRoute)
    }

    @Test fun callsignIsNormalised() {
        assertEquals("ZL4DOG", Settings.normalizeCallsign("zl4dog "))
        val s = fresh()
        assertEquals("ZL4DOG", s.setCallsign("zl4dog "))
        assertEquals("ZL4DOG", s.callsign)
        assertEquals("VK2/ZL4DOG", Settings.normalizeCallsign(" vk2/zl4dog"))
    }

    @Test fun badCallsignsAreRejected() {
        val s = fresh()
        assertThrows(IllegalArgumentException::class.java) { s.setCallsign("bad call!") }
        assertThrows(IllegalArgumentException::class.java) { Settings.normalizeCallsign("") }
        assertThrows(IllegalArgumentException::class.java) { Settings.normalizeCallsign("ABCDEFGHIJK") } // 11
        assertNotNull(Settings.callsignError("bad call!"))
        assertNull(Settings.callsignError("zl4dog"))
        assertEquals("", s.callsign) // nothing stored
    }

    @Test fun transmitIsRefusedWithNoCallsign() {
        val s = fresh()
        assertNotNull(s.transmitProblem())
        s.setCallsign("ZL4DOG")
        assertNull(s.transmitProblem())
    }

    @Test fun defaultsAndRanges() {
        val s = fresh()
        assertEquals(1500.0, s.centerHz, 0.0)
        assertEquals(SizePreset.QVGA, s.sizePreset)
        assertEquals(Profile.STANDARD, s.profile)
        assertEquals(60, s.quality)
        assertEquals(25, s.redundancyPct)
        assertEquals(16, s.stripRows)
        s.centerHz = 1800.0
        assertEquals(1800.0, s.centerHz, 0.0)
        assertThrows(IllegalArgumentException::class.java) { s.centerHz = 3500.0 }
        assertThrows(IllegalArgumentException::class.java) { s.stripRows = 0 }
        assertThrows(IllegalArgumentException::class.java) { s.quality = 101 }
        s.profile = Profile.QAM32
        val again = Settings(
            ApplicationProvider.getApplicationContext<Context>().getSharedPreferences("settings-test", Context.MODE_PRIVATE),
        )
        assertEquals(Profile.QAM32, again.profile) // persisted
    }
}
