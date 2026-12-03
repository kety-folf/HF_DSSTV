package com.hfdsstv.app.ui

import android.graphics.Bitmap
import androidx.compose.foundation.Canvas
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import com.hfdsstv.app.radio.WaterfallBuffer
import kotlinx.coroutines.flow.StateFlow

/** Byte (-100..0 dB -> 0..255) to colour, as the desktop's ui/waterfall.py colour(): dark blue, red, yellow. */
private val PALETTE = IntArray(256) { b ->
    // Stretch the useful range (about -80..-13 dB) over the colour ramp.
    val t = ((b - 50) / 170.0).coerceIn(0.0, 1.0)
    val r = (255 * minOf(1.0, 2 * t)).toInt()
    val g = (255 * maxOf(0.0, 2 * t - 1.0)).toInt()
    val bl = (255 * maxOf(0.0, 1.0 - 2 * t) * 0.6 + if (t > 0) 40 else 0).toInt().coerceAtMost(255)
    (0xFF shl 24) or (r shl 16) or (g shl 8) or bl
}
private const val EMPTY = 0xFF000000.toInt()
private const val PASSBAND_HALF_HZ = 200.0 // 16 carriers x 25 Hz

/**
 * Scrolling spectrogram (newest row at the top) from the receive thread's [WaterfallBuffer],
 * with the modem band (centre +/- 200 Hz) marked. Draws one ring-buffer Bitmap; nothing is
 * allocated per frame (pixels and Bitmap are reused; the version read only invalidates drawing).
 */
@Composable
fun Waterfall(buffer: WaterfallBuffer, version: StateFlow<Long>, centerHz: Double, modifier: Modifier = Modifier) {
    val v = version.collectAsState()
    val bmp = remember(buffer) { Bitmap.createBitmap(WaterfallBuffer.BINS, buffer.rows, Bitmap.Config.ARGB_8888) }
    val pixels = remember(buffer) { IntArray(WaterfallBuffer.BINS * buffer.rows) }
    val image = remember(bmp) { bmp.asImageBitmap() }
    val srcSize = remember(buffer) { IntSize(WaterfallBuffer.BINS, buffer.rows) }
    val dash = remember { PathEffect.dashPathEffect(floatArrayOf(8f, 8f)) }
    Canvas(modifier.testTag("waterfall")) {
        @Suppress("UNUSED_VARIABLE") val tick = v.value // redraw when rows arrive
        buffer.render(pixels, PALETTE, EMPTY)
        bmp.setPixels(pixels, 0, WaterfallBuffer.BINS, 0, 0, WaterfallBuffer.BINS, buffer.rows)
        drawImage(
            image, IntOffset.Zero, srcSize, IntOffset.Zero,
            IntSize(size.width.toInt().coerceAtLeast(1), size.height.toInt().coerceAtLeast(1)),
            filterQuality = FilterQuality.Low,
        )
        val xLo = ((centerHz - PASSBAND_HALF_HZ) / WaterfallBuffer.MAX_HZ * size.width).toFloat()
        val xHi = ((centerHz + PASSBAND_HALF_HZ) / WaterfallBuffer.MAX_HZ * size.width).toFloat()
        val xC = (centerHz / WaterfallBuffer.MAX_HZ * size.width).toFloat()
        drawRect(Color.White.copy(alpha = 0.10f), Offset(xLo, 0f), androidx.compose.ui.geometry.Size(xHi - xLo, size.height))
        drawLine(Color.White, Offset(xLo, 0f), Offset(xLo, size.height), strokeWidth = 2f)
        drawLine(Color.White, Offset(xHi, 0f), Offset(xHi, size.height), strokeWidth = 2f)
        drawLine(Color.White.copy(alpha = 0.6f), Offset(xC, 0f), Offset(xC, size.height), strokeWidth = 1f, pathEffect = dash)
    }
}
