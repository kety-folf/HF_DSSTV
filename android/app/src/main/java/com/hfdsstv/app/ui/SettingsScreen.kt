package com.hfdsstv.app.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.hfdsstv.app.SendOptions
import com.hfdsstv.app.picture.SizePreset
import com.hfdsstv.app.radio.AudioRoute
import com.hfdsstv.app.store.Profile
import com.hfdsstv.app.store.Settings

/** Callsign (required before transmitting), centre frequency, and the Send tab defaults. */
@Composable
fun SettingsScreen(
    callsign: String,
    centerHz: Double,
    defaults: SendOptions,
    onCallsign: (String) -> String?,
    onCenterHz: (Double) -> String?,
    onDefaults: (SendOptions) -> Unit,
    connected: ConnectedPrefs,
    onConnected: (ConnectedPrefs) -> Unit,
    audioRoute: AudioRoute,
    onAudioRoute: (AudioRoute) -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Station", style = MaterialTheme.typography.titleMedium)
        var call by remember(callsign) { mutableStateOf(callsign) }
        var callError by remember { mutableStateOf<String?>(null) }
        var callSaved by remember { mutableStateOf(false) }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(
                value = call,
                onValueChange = { call = it; callError = null; callSaved = false },
                label = { Text("Callsign") },
                isError = callError != null,
                supportingText = {
                    Text(callError ?: if (callSaved) "Saved" else if (callsign.isEmpty()) "Required before transmitting" else "")
                },
                singleLine = true,
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Characters),
                modifier = Modifier.weight(1f),
            )
            Button(onClick = { callError = onCallsign(call); callSaved = callError == null }) { Text("Save") }
        }

        var hz by remember(centerHz) { mutableStateOf(centerHz.toInt().toString()) }
        var hzError by remember { mutableStateOf<String?>(null) }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(
                value = hz,
                onValueChange = { hz = it.filter(Char::isDigit).take(4); hzError = null },
                label = { Text("Centre frequency (Hz)") },
                isError = hzError != null,
                supportingText = {
                    Text(hzError ?: "Audio centre of the signal, ${Settings.CENTER_RANGE.start.toInt()}-${Settings.CENTER_RANGE.endInclusive.toInt()} Hz (default 1500)")
                },
                singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                modifier = Modifier.weight(1f),
            )
            Button(onClick = {
                hzError = hz.toDoubleOrNull()?.let(onCenterHz) ?: if (hz.toDoubleOrNull() == null) "Enter a number" else null
            }) { Text("Save") }
        }

        HorizontalDivider()
        Text("Radio audio", style = MaterialTheme.typography.titleMedium)
        Chips(AudioRoute.entries, audioRoute, { it.label }, true, onAudioRoute)
        Text(
            if (audioRoute == AudioRoute.USB) "The Digirig's or the radio's USB sound card."
            else "Pair the radio with the phone as a Bluetooth headset first (PMR-171: its \"-BT\" device). " +
                "PMR-171: choose \"Connect PMR-171 (Bluetooth)\" in the radio menu for PTT over Bluetooth. " +
                "Other radios: key with a cable, or \"Use VOX\" with VOX on in the radio.",
            style = MaterialTheme.typography.bodySmall,
        )

        HorizontalDivider()
        Text("Connected calls", style = MaterialTheme.typography.titleMedium)
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Switch(checked = connected.autoAccept, onCheckedChange = { onConnected(connected.copy(autoAccept = it)) })
            Text("Accept incoming calls automatically", Modifier.weight(1f))
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Switch(checked = connected.cwId, onCheckedChange = { onConnected(connected.copy(cwId = it)) })
            Text("Send a CW ID after each over", Modifier.weight(1f))
        }
        var wpm by remember(connected.cwWpm) { mutableFloatStateOf(connected.cwWpm.toFloat()) }
        Text("CW speed ${wpm.toInt()} WPM", style = MaterialTheme.typography.labelLarge)
        Slider(wpm, { wpm = it }, valueRange = 5f..40f,
            onValueChangeFinished = { onConnected(connected.copy(cwWpm = wpm.toInt().coerceIn(5, 40))) })
        Text("Offered family", style = MaterialTheme.typography.labelLarge)
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            FilterChip(
                selected = connected.family == 0,
                onClick = { onConnected(connected.copy(family = 0)) },
                label = { Text("A: slow (ROBUST to PSK8)") },
            )
            FilterChip(
                selected = connected.family == 1,
                onClick = { onConnected(connected.copy(family = 1)) },
                label = { Text("B: fast (FAST to QAM32)") },
            )
        }

        HorizontalDivider()
        Text("Send defaults", style = MaterialTheme.typography.titleMedium)
        Text("Used when the app starts; the Send tab keeps its current choices.", style = MaterialTheme.typography.bodySmall)
        Text("Size", style = MaterialTheme.typography.labelLarge)
        Chips(SizePreset.entries, defaults.preset, { presetText(it) }, true) { onDefaults(defaults.copy(preset = it)) }
        Text("Profile", style = MaterialTheme.typography.labelLarge)
        Chips(Profile.entries, defaults.profile, { it.name }, true) { onDefaults(defaults.copy(profile = it)) }
        var q by remember(defaults.quality) { mutableFloatStateOf(defaults.quality.toFloat()) }
        Text("Quality ${q.toInt()}", style = MaterialTheme.typography.labelLarge)
        Slider(q, { q = it }, valueRange = 1f..100f,
            onValueChangeFinished = { onDefaults(defaults.copy(quality = q.toInt().coerceIn(1, 100))) })
        var r by remember(defaults.redundancyPct) { mutableFloatStateOf(defaults.redundancyPct.toFloat()) }
        Text("Redundancy ${r.toInt()} %", style = MaterialTheme.typography.labelLarge)
        Slider(r, { r = it }, valueRange = 0f..100f,
            onValueChangeFinished = { onDefaults(defaults.copy(redundancyPct = r.toInt().coerceIn(0, 100))) })
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Switch(checked = defaults.strips, onCheckedChange = { onDefaults(defaults.copy(strips = it)) })
            Text("Send as strips by default", Modifier.weight(1f))
        }
        var rows by remember(defaults.stripRows) { mutableFloatStateOf(defaults.stripRows.toFloat()) }
        Text("Band height ${rows.toInt()} rows", style = MaterialTheme.typography.labelLarge)
        Slider(rows, { rows = it }, valueRange = 1f..64f,
            onValueChangeFinished = { onDefaults(defaults.copy(stripRows = rows.toInt().coerceIn(1, 255))) })
        Text(
            "Band height is 1-255 rows; set an exact value above 64 on the Send tab.",
            style = MaterialTheme.typography.bodySmall,
            modifier = Modifier.fillMaxWidth(),
        )
    }
}
