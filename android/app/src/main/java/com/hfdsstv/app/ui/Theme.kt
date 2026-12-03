package com.hfdsstv.app.ui

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext

private val LightColors = lightColorScheme(
    primary = Color(0xFF00658E),
    secondary = Color(0xFF4F616E),
    tertiary = Color(0xFF8A5100),
)

private val DarkColors = darkColorScheme(
    primary = Color(0xFF86CFFF),
    secondary = Color(0xFFB6C9D8),
    tertiary = Color(0xFFFFB870),
)

/** Material 3 with dynamic colour (Android 12+), dark theme following the system. */
@Composable
fun HfTheme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) {
    val colors = when {
        Build.VERSION.SDK_INT >= 31 -> {
            val ctx = LocalContext.current
            if (dark) dynamicDarkColorScheme(ctx) else dynamicLightColorScheme(ctx)
        }
        dark -> DarkColors
        else -> LightColors
    }
    MaterialTheme(colorScheme = colors, content = content)
}

/** Transmit red, used for the on-air indicator and the Abort button. */
val OnAirRed = Color(0xFFD32F2F)
/** Receive green for the listening indicator. */
val ListenGreen = Color(0xFF2E7D32)
