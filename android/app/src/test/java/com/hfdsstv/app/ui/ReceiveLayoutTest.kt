package com.hfdsstv.app.ui

import androidx.compose.material3.MaterialTheme
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import com.hfdsstv.app.radio.FrameInfo
import com.hfdsstv.app.radio.ListenState
import com.hfdsstv.app.radio.WaterfallBuffer
import kotlinx.coroutines.flow.MutableStateFlow
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [34])
class ReceiveLayoutTest {
    @get:Rule val compose = createComposeRule()

    private fun feed(): SignalFeed {
        val wf = WaterfallBuffer(16).also { it.write(ByteArray(256 * 4) { 120 }) }
        return SignalFeed(
            wf, MutableStateFlow(wf.version),
            MutableStateFlow(floatArrayOf(0.7f, 0.7f, -0.7f, 0.7f, 0.7f, -0.7f, -0.7f, -0.7f)),
            MutableStateFlow(FrameInfo(9.5, -1.0, "STANDARD", 2, 2)),
        )
    }

    private fun show(layout: ReceiveLayout) {
        val f = feed()
        compose.setContent {
            MaterialTheme {
                ReceiveScreen(layout, ListenState.LISTENING, emptyList(), emptyList(), f, 1500.0, {}, {})
            }
        }
    }

    private fun exists(tag: String) = compose.onNodeWithTag(tag).assertExists()
    private fun absent(tag: String) = compose.onNodeWithTag(tag).assertDoesNotExist()

    @Test fun chooseByWindowSize() {
        assertEquals(ReceiveLayout.UPRIGHT, ReceiveLayout.choose(411, 891))
        assertEquals(ReceiveLayout.SIDEWAYS, ReceiveLayout.choose(891, 411))
        assertEquals(ReceiveLayout.LARGE, ReceiveLayout.choose(1280, 800))
        assertEquals(ReceiveLayout.LARGE, ReceiveLayout.choose(800, 1280))
        assertEquals(ReceiveLayout.LARGE, ReceiveLayout.choose(600, 480))
        assertEquals(ReceiveLayout.UPRIGHT, ReceiveLayout.choose(599, 900))
        assertEquals(ReceiveLayout.SIDEWAYS, ReceiveLayout.choose(1280, 479))
    }

    @Test fun uprightShowsPicturesOnly() {
        show(ReceiveLayout.UPRIGHT)
        exists("gallery")
        exists("picture")
        absent("waterfall")
        absent("constellation")
    }

    @Test fun sidewaysShowsConstellationBesidePictureNoWaterfall() {
        show(ReceiveLayout.SIDEWAYS)
        exists("constellation")
        exists("picture")
        absent("waterfall")
    }

    @Test fun largeShowsAllThree() {
        show(ReceiveLayout.LARGE)
        exists("waterfall")
        exists("constellation")
        exists("picture")
    }

    @Test fun signalTabHasWaterfallAndConstellation() {
        val f = feed()
        compose.setContent { MaterialTheme { SignalScreen(f, 1500.0, listening = true) } }
        exists("waterfall")
        exists("constellation")
        exists("lastFrame")
    }
}
