package com.hfdsstv.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.AssistChip
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.hfdsstv.app.radio.CivRadio
import com.hfdsstv.app.radio.LinkKind
import com.hfdsstv.app.radio.LinkState
import com.hfdsstv.app.radio.ListenState
import com.hfdsstv.app.radio.TxState

/** Top bar: radio link chip (tap to connect), PMR-171 mode/frequency, RX/TX indicator, callsign. */
@Composable
fun StatusBar(
    link: LinkState,
    listen: ListenState,
    tx: TxState,
    txBusy: Boolean,
    callsign: String,
    onConnectDigirig: () -> Unit,
    onConnectPmr171: () -> Unit,
    onConnectCiv: (CivRadio) -> Unit,
    onConnectVox: () -> Unit,
    onConnectPmr171Bt: () -> Unit,
    onRefresh: () -> Unit,
    onDisconnect: () -> Unit,
    /** The connected-session chip, or null when no session is shown. */
    chip: Chip? = null,
    /** Abort is shown for the whole of a connected session. */
    abortShown: Boolean = false,
    onAbort: () -> Unit = {},
) {
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, tonalElevation = 2.dp) {
        Row(
            Modifier.fillMaxWidth().statusBarsPadding().padding(horizontal = 12.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text("HF DSSTV", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
            chip?.let { c ->
                AssistChip(onClick = {}, label = { Text(c.text, maxLines = 1) })
            }
            if (abortShown) {
                TextButton(onClick = onAbort) { Text("Abort") }
            }
            var menu by remember { mutableStateOf(false) }
            Box {
                val label = when {
                    link.connecting -> "Connecting..."
                    link.kind == LinkKind.DIGIRIG -> "Digirig"
                    link.kind == LinkKind.VOX -> "VOX"
                    link.kind == LinkKind.PMR171 || link.kind == LinkKind.CIV ->
                        (link.label ?: "Radio") + (link.radio?.let { " $it" } ?: "")
                    else -> "No radio"
                }
                AssistChip(
                    onClick = { menu = true },
                    label = { Text(label, maxLines = 1) },
                    leadingIcon = {
                        Dot(
                            when {
                                link.kind == LinkKind.NONE -> MaterialTheme.colorScheme.outline
                                link.modeProblem != null -> MaterialTheme.colorScheme.error
                                else -> ListenGreen
                            },
                        )
                    },
                )
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                    DropdownMenuItem(text = { Text("Connect Digirig") }, enabled = !txBusy, onClick = { menu = false; onConnectDigirig() })
                    DropdownMenuItem(text = { Text("Connect PMR-171 (USB)") }, enabled = !txBusy, onClick = { menu = false; onConnectPmr171() })
                    DropdownMenuItem(text = { Text("Connect PMR-171 (Bluetooth)") }, enabled = !txBusy, onClick = { menu = false; onConnectPmr171Bt() })
                    CivRadio.entries.forEach { r ->
                        DropdownMenuItem(text = { Text("Connect ${r.label}") }, enabled = !txBusy, onClick = { menu = false; onConnectCiv(r) })
                    }
                    DropdownMenuItem(text = { Text("Use VOX (no PTT cable)") }, enabled = !txBusy, onClick = { menu = false; onConnectVox() })
                    if (link.kind == LinkKind.PMR171 || link.kind == LinkKind.CIV) {
                        DropdownMenuItem(text = { Text("Read mode / frequency") }, enabled = !txBusy, onClick = { menu = false; onRefresh() })
                    }
                    if (link.kind != LinkKind.NONE) {
                        DropdownMenuItem(text = { Text("Disconnect") }, enabled = !txBusy, onClick = { menu = false; onDisconnect() })
                    }
                }
            }
            Spacer(Modifier.weight(1f))
            val onAir = tx is TxState.Keying || tx is TxState.OnAir
            when {
                onAir -> Indicator("TX", OnAirRed)
                txBusy -> Indicator("TX...", MaterialTheme.colorScheme.tertiary)
                listen == ListenState.LISTENING -> Indicator("RX", ListenGreen)
                listen == ListenState.PAUSED -> Indicator("RX paused", MaterialTheme.colorScheme.outline)
                listen == ListenState.STARTING -> Indicator("RX...", MaterialTheme.colorScheme.outline)
            }
            Text(
                callsign.ifEmpty { "No callsign" },
                style = MaterialTheme.typography.labelLarge,
                color = if (callsign.isEmpty()) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface,
            )
        }
    }
}

@Composable
private fun Dot(color: Color) = Box(Modifier.size(10.dp).clip(CircleShape).background(color))

@Composable
private fun Indicator(text: String, color: Color) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Dot(color)
        Spacer(Modifier.width(4.dp))
        Text(text, style = MaterialTheme.typography.labelLarge, color = color)
    }
}
