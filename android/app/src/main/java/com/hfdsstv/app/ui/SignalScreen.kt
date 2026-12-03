package com.hfdsstv.app.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import com.hfdsstv.app.radio.FrameInfo
import com.hfdsstv.app.radio.ReceiveController
import com.hfdsstv.app.radio.WaterfallBuffer
import kotlinx.coroutines.flow.StateFlow
import java.util.Locale

/** What the waterfall/constellation views read (from [ReceiveController]; fakes in tests). */
class SignalFeed(
    val waterfall: WaterfallBuffer,
    val waterfallVersion: StateFlow<Long>,
    val constellation: StateFlow<FloatArray?>,
    val lastFrame: StateFlow<FrameInfo?>,
) {
    companion object {
        fun of(rx: ReceiveController) = SignalFeed(rx.waterfall, rx.waterfallVersion, rx.constellation, rx.lastFrame)
    }
}

/** "SNR 9.5 dB · offset -2.0 Hz · STANDARD 2/2", or a hint when no frame has decoded yet. */
fun frameText(f: FrameInfo?): String =
    if (f == null) "No frame decoded yet"
    else String.format(
        Locale.US, "SNR %.1f dB · offset %+.1f Hz · %s %d/%d", f.snrDb, f.freqOffsetHz, f.profileName, f.ok, f.codewords,
    )

@Composable
fun LastFrameText(lastFrame: StateFlow<FrameInfo?>, modifier: Modifier = Modifier) {
    val f by lastFrame.collectAsState()
    Text(frameText(f), modifier.testTag("lastFrame"), style = MaterialTheme.typography.bodyMedium)
}

/** The Signal tab (every layout): waterfall on top, constellation below, last frame's SNR/offset. */
@Composable
fun SignalScreen(feed: SignalFeed, centerHz: Double, listening: Boolean, modifier: Modifier = Modifier) {
    BoxWithConstraints(modifier.fillMaxSize().padding(12.dp)) {
        val wide = maxWidth > maxHeight
        val shape = RoundedCornerShape(8.dp)
        if (!wide) {
            Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Waterfall(feed.waterfall, feed.waterfallVersion, centerHz,
                    Modifier.fillMaxWidth().weight(1f).clip(shape))
                Constellation(feed.constellation,
                    Modifier.fillMaxWidth(0.8f).aspectRatio(1f).align(Alignment.CenterHorizontally).clip(shape))
                LastFrameText(feed.lastFrame)
                if (!listening) Text("Not listening: start on the Receive tab.", style = MaterialTheme.typography.bodySmall)
            }
        } else {
            // Short and wide: side by side so neither is squashed.
            Row(Modifier.fillMaxSize(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Waterfall(feed.waterfall, feed.waterfallVersion, centerHz,
                    Modifier.weight(1f).fillMaxHeight().clip(shape))
                Column(Modifier.fillMaxHeight(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Constellation(feed.constellation, Modifier.weight(1f).aspectRatio(1f).clip(shape))
                    LastFrameText(feed.lastFrame)
                    if (!listening) Text("Not listening", style = MaterialTheme.typography.bodySmall)
                }
            }
        }
    }
}
