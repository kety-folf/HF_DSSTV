package com.hfdsstv.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.flow.StateFlow

private const val HISTORY = 4
private val FADE = floatArrayOf(1f, 0.5f, 0.25f, 0.12f)
/** Axis range: unit-power constellations stay inside +/- 1.6. */
private const val RANGE = 1.6f

/**
 * Scatter of the last decoded frames' equalised cells (flat [re, im, ...]), the newest frame
 * solid and older ones fading. Drawn point by point on a Canvas (no per-frame allocation).
 */
@Composable
fun Constellation(cells: StateFlow<FloatArray?>, modifier: Modifier = Modifier) {
    val history = remember { ArrayDeque<FloatArray>(HISTORY + 1) }
    val tick = remember { mutableIntStateOf(0) }
    LaunchedEffect(cells) {
        cells.collect { c ->
            if (c != null && history.firstOrNull() !== c) {
                history.addFirst(c)
                while (history.size > HISTORY) history.removeLast()
                tick.intValue++
            }
        }
    }
    val dot = MaterialTheme.colorScheme.primary
    val axis = MaterialTheme.colorScheme.outlineVariant
    val bg = MaterialTheme.colorScheme.surfaceVariant
    Canvas(modifier.testTag("constellation").background(bg)) {
        @Suppress("UNUSED_VARIABLE") val t = tick.intValue
        val cx = size.width / 2
        val cy = size.height / 2
        val scale = minOf(size.width, size.height) / 2 / RANGE
        drawLine(axis, Offset(0f, cy), Offset(size.width, cy))
        drawLine(axis, Offset(cx, 0f), Offset(cx, size.height))
        val r = 2.dp.toPx()
        // oldest first so the newest frame is on top
        for (i in history.indices.reversed()) {
            val c = history[i]
            val col = dot.copy(alpha = FADE[i])
            var k = 0
            while (k + 1 < c.size) {
                drawCircle(col, r, Offset(cx + c[k] * scale, cy - c[k + 1] * scale))
                k += 2
            }
        }
    }
}
