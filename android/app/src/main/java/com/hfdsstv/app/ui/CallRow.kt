package com.hfdsstv.app.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Button
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

/**
 * "Connected call" on the Send tab: a call to one station with the picture on the tab. [onCall]
 * validates and places the call (it posts any problem itself).
 */
@Composable
fun ConnectedCallRow(enabled: Boolean, onCall: (String) -> Unit) {
    var on by remember { mutableStateOf(false) }
    var peer by remember { mutableStateOf("") }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Switch(checked = on, onCheckedChange = { on = it }, enabled = enabled)
            Spacer(Modifier.width(8.dp))
            Text(if (on) "Connected call to" else "Broadcast")
        }
        if (on) {
            OutlinedTextField(
                value = peer,
                onValueChange = { peer = it },
                label = { Text("Callsign") },
                singleLine = true,
                enabled = enabled,
            )
            Button(onClick = { onCall(peer) }, enabled = enabled && peer.isNotBlank()) { Text("Call") }
        }
    }
}
