package com.hfdsstv.app.ui

import android.content.Context
import android.content.Intent
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.core.content.FileProvider
import com.hfdsstv.app.store.StoredPicture
import java.util.Locale

/** Full-screen view of a received picture: sender, time, SNR, size; share and delete. */
@Composable
fun PictureViewer(p: StoredPicture, onClose: () -> Unit, onDelete: (StoredPicture) -> Unit) {
    val ctx = LocalContext.current
    var confirm by remember { mutableStateOf(false) }
    Dialog(onDismissRequest = onClose, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Column(Modifier.fillMaxSize().background(Color.Black)) {
            Row(Modifier.fillMaxWidth().padding(4.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = onClose) { Icon(Icons.Default.Close, "Close", tint = Color.White) }
                Text(p.from, color = Color.White, style = MaterialTheme.typography.titleLarge, modifier = Modifier.weight(1f))
                IconButton(onClick = { share(ctx, p) }) { Icon(Icons.Default.Share, "Share", tint = Color.White) }
                IconButton(onClick = { confirm = true }) { Icon(Icons.Default.Delete, "Delete", tint = Color.White) }
            }
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                val img = rememberPicture(p, maxSide = 2048)
                if (img != null) Image(img, "Picture from ${p.from}", Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
                else CircularProgressIndicator()
            }
            Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                val info = buildList {
                    add("${p.width}x${p.height}")
                    if (p.profileName.isNotEmpty()) add(p.profileName)
                    p.snrDb?.let { add(String.format(Locale.US, "SNR %.1f dB", it)) }
                    add("${p.bytes} bytes")
                    if (p.stripCount > 0) add("bands ${p.bandsReceived}/${p.stripCount}")
                }
                Text(info.joinToString(" · "), color = Color.White)
                Text("${timeText(p.timeMs)} · id ${p.tid} · ${p.png.name}", color = Color.LightGray,
                    style = MaterialTheme.typography.bodySmall)
                Row(horizontalArrangement = Arrangement.spacedBy(12.dp), modifier = Modifier.padding(top = 8.dp)) {
                    FilledTonalButton(onClick = { share(ctx, p) }) { Text("Share") }
                    FilledTonalButton(onClick = { confirm = true }) { Text("Delete") }
                }
            }
        }
    }
    if (confirm) {
        AlertDialog(
            onDismissRequest = { confirm = false },
            title = { Text("Delete this picture?") },
            text = { Text("The picture from ${p.from} is removed from the phone. This cannot be undone.") },
            confirmButton = { TextButton(onClick = { confirm = false; onDelete(p); onClose() }) { Text("Delete") } },
            dismissButton = { TextButton(onClick = { confirm = false }) { Text("Cancel") } },
        )
    }
}

private fun share(ctx: Context, p: StoredPicture) {
    val uri = FileProvider.getUriForFile(ctx, ctx.packageName + ".files", p.png)
    val send = Intent(Intent.ACTION_SEND)
        .setType("image/png")
        .putExtra(Intent.EXTRA_STREAM, uri)
        .putExtra(Intent.EXTRA_TEXT, "HF DSSTV picture from ${p.from}")
        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    ctx.startActivity(Intent.createChooser(send, "Share picture"))
}
