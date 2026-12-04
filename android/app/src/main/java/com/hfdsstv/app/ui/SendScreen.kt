package com.hfdsstv.app.ui

import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.hfdsstv.app.AirtimeCap
import com.hfdsstv.app.SendOptions
import com.hfdsstv.app.SendUi
import com.hfdsstv.app.picture.SizePreset
import com.hfdsstv.app.radio.TxState
import com.hfdsstv.app.store.Profile
import java.util.Locale

/**
 * Send tab: choose a picture (photo picker, no storage permission), preview exactly what will be
 * sent, size/profile/quality/redundancy/strips, byte count and airtime, Transmit/Abort, progress.
 */
@Composable
fun SendScreen(
    send: SendUi,
    options: SendOptions,
    tx: TxState,
    txBusy: Boolean,
    onPick: (Uri) -> Unit,
    onOptions: (SendOptions) -> Unit,
    onTransmit: () -> Unit,
    onAbort: () -> Unit,
    onCall: (String) -> Unit = {},
    modifier: Modifier = Modifier,
) {
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
        if (uri != null) onPick(uri)
    }
    Column(
        modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        OutlinedButton(
            onClick = { picker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) },
            enabled = !txBusy,
            modifier = Modifier.heightIn(min = 48.dp),
        ) { Text(if (send.source == null) "Choose picture" else "Choose another picture") }

        ConnectedCallRow(enabled = !txBusy, onCall = onCall)

        val plan = send.plan
        Box(
            Modifier.fillMaxWidth().aspectRatio(
                if (plan != null) plan.width.toFloat() / plan.height else 4f / 3f,
            ).clip(RoundedCornerShape(8.dp)).background(Color.Black),
            contentAlignment = Alignment.Center,
        ) {
            when {
                plan != null -> {
                    val img = remember(plan.preview) { plan.preview.asImageBitmap() }
                    Image(img, "What will be sent", Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
                }
                send.preparing -> CircularProgressIndicator()
                else -> Text("No picture chosen", color = Color.LightGray)
            }
            if (send.preparing && plan != null) CircularProgressIndicator()
        }
        send.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        if (plan != null) {
            val bands = if (plan.stripRows > 0) " · ${plan.parts.size} bands" else ""
            val air = plan.airtimeS?.let { String.format(Locale.US, " · about %.0f s on air", it) } ?: ""
            val tooLong = AirtimeCap.isOver(plan.airtimeS)
            Text(
                "${plan.width}x${plan.height} · ${plan.bytes} bytes$bands$air",
                style = MaterialTheme.typography.titleSmall,
                color = if (tooLong) MaterialTheme.colorScheme.error else Color.Unspecified,
            )
            AirtimeCap.problem(plan.airtimeS)?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        }

        Label("Size")
        Chips(SizePreset.entries, options.preset, { presetText(it) }, !txBusy) { onOptions(options.copy(preset = it)) }
        Label("Profile")
        Chips(Profile.entries, options.profile, { it.name }, !txBusy) { onOptions(options.copy(profile = it)) }

        // Sliders commit when released, so dragging does not re-encode the picture at every step.
        var quality by remember(options.quality) { mutableFloatStateOf(options.quality.toFloat()) }
        Label("Quality ${quality.toInt()}")
        Slider(
            value = quality, valueRange = 1f..100f, enabled = !txBusy,
            onValueChange = { quality = it },
            onValueChangeFinished = { onOptions(options.copy(quality = quality.toInt().coerceIn(1, 100))) },
        )
        var redundancy by remember(options.redundancyPct) { mutableFloatStateOf(options.redundancyPct.toFloat()) }
        Label("Redundancy ${redundancy.toInt()} %")
        Slider(
            value = redundancy, valueRange = 0f..100f, enabled = !txBusy,
            onValueChange = { redundancy = it },
            onValueChangeFinished = { onOptions(options.copy(redundancyPct = redundancy.toInt().coerceIn(0, 100))) },
        )
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Switch(checked = options.strips, enabled = !txBusy, onCheckedChange = { onOptions(options.copy(strips = it)) })
            Text("Send as strips", Modifier.weight(1f))
            if (options.strips) RowsField(options.stripRows, !txBusy) { onOptions(options.copy(stripRows = it)) }
        }

        TxStatus(tx, txBusy)
        if (txBusy) {
            Button(
                onClick = onAbort,
                colors = ButtonDefaults.buttonColors(containerColor = OnAirRed, contentColor = Color.White),
                modifier = Modifier.fillMaxWidth().heightIn(min = 64.dp),
            ) { Text("Abort", style = MaterialTheme.typography.titleLarge) }
        } else {
            Button(
                onClick = onTransmit,
                enabled = plan != null && !send.preparing,
                modifier = Modifier.fillMaxWidth().heightIn(min = 64.dp),
            ) { Text("Transmit", style = MaterialTheme.typography.titleLarge) }
        }
    }
}

@Composable
private fun TxStatus(tx: TxState, busy: Boolean) {
    when (tx) {
        TxState.Idle -> {}
        TxState.Building -> Row(verticalAlignment = Alignment.CenterVertically) {
            CircularProgressIndicator(Modifier.width(20.dp)); Text("  Building the transmission...")
        }
        TxState.Keying -> Text("Keying the radio...", color = OnAirRed)
        is TxState.OnAir -> Column {
            Text(String.format(Locale.US, "ON AIR  %.0f %%", tx.progress * 100), color = OnAirRed,
                style = MaterialTheme.typography.titleMedium)
            LinearProgressIndicator(progress = { tx.progress }, modifier = Modifier.fillMaxWidth(), color = OnAirRed)
        }
        TxState.Done -> Text("Sent.", color = ListenGreen)
        is TxState.Error -> Text(tx.message, color = MaterialTheme.colorScheme.error)
    }
    if (busy && tx is TxState.Error) Text("Stopping...")
}

@Composable
private fun RowsField(rows: Int, enabled: Boolean, onRows: (Int) -> Unit) {
    var text by remember(rows) { mutableStateOf(rows.toString()) }
    val v = text.toIntOrNull()
    OutlinedTextField(
        value = text,
        onValueChange = { t ->
            text = t.filter(Char::isDigit).take(3)
            text.toIntOrNull()?.takeIf { it in 1..255 }?.let(onRows)
        },
        enabled = enabled,
        label = { Text("Rows") },
        isError = v == null || v !in 1..255,
        singleLine = true,
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
        modifier = Modifier.width(96.dp),
    )
}

@Composable
private fun Label(text: String) = Text(text, style = MaterialTheme.typography.labelLarge)

@Composable
fun <T> Chips(values: List<T>, selected: T, label: (T) -> String, enabled: Boolean, onSelect: (T) -> Unit) {
    Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        values.forEach { v ->
            FilterChip(selected = v == selected, onClick = { onSelect(v) }, label = { Text(label(v)) }, enabled = enabled)
        }
    }
}

fun presetText(p: SizePreset): String = when (p) {
    SizePreset.SMALL -> "SMALL 160x120"
    SizePreset.QVGA -> "QVGA 320x240"
    SizePreset.VGA -> "VGA 640x480"
    SizePreset.ORIGINAL -> "ORIGINAL"
}
