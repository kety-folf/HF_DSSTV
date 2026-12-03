package com.hfdsstv.app.ui

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.hfdsstv.app.radio.ActiveTransfer
import com.hfdsstv.app.radio.ListenState
import com.hfdsstv.app.store.StoredPicture
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * The Receive tab, arranged by [layout] (see [ReceiveLayout]): Listen/Stop, the picture as it
 * comes in with its transfer card(s), and the gallery (newest first). Sideways adds the
 * constellation beside the picture; large adds waterfall + constellation on the left.
 */
@Composable
fun ReceiveScreen(
    layout: ReceiveLayout,
    listen: ListenState,
    transfers: List<ActiveTransfer>,
    gallery: List<StoredPicture>,
    feed: SignalFeed,
    centerHz: Double,
    onListen: () -> Unit,
    onOpen: (StoredPicture) -> Unit,
    modifier: Modifier = Modifier,
) {
    val minCell = if (layout == ReceiveLayout.UPRIGHT) 110.dp else 140.dp
    LazyVerticalGrid(
        GridCells.Adaptive(minCell),
        modifier.fillMaxSize().testTag("gallery"),
        contentPadding = androidx.compose.foundation.layout.PaddingValues(12.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        item(span = { GridItemSpan(maxLineSpan) }, key = "listen") { ListenBar(listen, onListen) }
        item(span = { GridItemSpan(maxLineSpan) }, key = "live") {
            when (layout) {
                ReceiveLayout.UPRIGHT -> InProgress(transfers, listen, Modifier.fillMaxWidth())
                ReceiveLayout.SIDEWAYS -> Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Column(Modifier.weight(0.4f)) {
                        Constellation(feed.constellation, Modifier.fillMaxWidth().aspectRatio(1f).clip(RoundedCornerShape(8.dp)))
                        LastFrameText(feed.lastFrame, Modifier.padding(top = 4.dp))
                    }
                    InProgress(transfers, listen, Modifier.weight(0.6f))
                }
                ReceiveLayout.LARGE -> Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Column(Modifier.weight(0.4f), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Waterfall(feed.waterfall, feed.waterfallVersion, centerHz,
                            Modifier.fillMaxWidth().height(220.dp).clip(RoundedCornerShape(8.dp)))
                        Constellation(feed.constellation,
                            Modifier.fillMaxWidth(0.7f).aspectRatio(1f).align(Alignment.CenterHorizontally).clip(RoundedCornerShape(8.dp)))
                        LastFrameText(feed.lastFrame)
                    }
                    InProgress(transfers, listen, Modifier.weight(0.6f))
                }
            }
        }
        item(span = { GridItemSpan(maxLineSpan) }, key = "galleryTitle") {
            Text(
                if (gallery.isEmpty()) "No pictures received yet" else "Received (${gallery.size})",
                style = MaterialTheme.typography.titleMedium,
                modifier = Modifier.padding(top = 8.dp),
            )
        }
        items(gallery, key = { it.png.path }) { p -> GalleryCell(p, onOpen) }
    }
}

@Composable
private fun ListenBar(listen: ListenState, onListen: () -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        val on = listen != ListenState.OFF
        Button(
            onClick = onListen,
            modifier = Modifier.heightIn(min = 56.dp).width(160.dp),
            colors = if (on) ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error)
            else ButtonDefaults.buttonColors(),
        ) { Text(if (on) "Stop" else "Listen", style = MaterialTheme.typography.titleMedium) }
        Text(
            when (listen) {
                ListenState.OFF -> "Not listening"
                ListenState.STARTING -> "Starting..."
                ListenState.LISTENING -> "Listening on the USB audio input"
                ListenState.PAUSED -> "Paused while transmitting"
            },
            style = MaterialTheme.typography.bodyMedium,
        )
    }
}

/** The picture as it comes in (most recent transfer) and a card per active transfer. */
@Composable
fun InProgress(transfers: List<ActiveTransfer>, listen: ListenState, modifier: Modifier = Modifier) {
    Column(modifier.testTag("picture"), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        val current = transfers.firstOrNull()
        if (current == null) {
            Box(
                Modifier.fillMaxWidth().aspectRatio(4f / 3f).clip(RoundedCornerShape(8.dp))
                    .background(MaterialTheme.colorScheme.surfaceVariant),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    if (listen == ListenState.OFF) "Tap Listen to receive pictures" else "Waiting for a picture...",
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        } else {
            LivePicture(current)
        }
        transfers.forEach { TransferCard(it) }
    }
}

@Composable
private fun LivePicture(t: ActiveTransfer) {
    val ratio = if (t.width > 0 && t.height > 0) t.width.toFloat() / t.height else 4f / 3f
    Box(
        Modifier.fillMaxWidth().aspectRatio(ratio).clip(RoundedCornerShape(8.dp)).background(Color.Black),
        contentAlignment = Alignment.Center,
    ) {
        val preview = t.preview
        if (preview != null) {
            // Striped: drawn band by band, missing bands black.
            val img = androidx.compose.runtime.remember(preview) { preview.asImageBitmap() }
            Image(img, "Picture from ${t.from}", Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
        } else {
            // Whole picture: progress over a placeholder until the fountain completes.
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text("Receiving from ${t.from}", color = Color.White)
                Spacer(Modifier.height(8.dp))
                LinearProgressIndicator(
                    progress = { if (t.k > 0) (t.received.toFloat() / t.k).coerceIn(0f, 1f) else 0f },
                    modifier = Modifier.width(200.dp),
                )
            }
        }
    }
}

@Composable
fun TransferCard(t: ActiveTransfer) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(t.from, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)
                Spacer(Modifier.width(8.dp))
                Text("${t.width}x${t.height} · ${t.profileName}", style = MaterialTheme.typography.bodyMedium)
            }
            val frac = if (t.k > 0) (t.received.toFloat() / t.k).coerceIn(0f, 1f) else 0f
            LinearProgressIndicator(progress = { frac }, modifier = Modifier.fillMaxWidth())
            val parts = buildList {
                if (t.stripCount > 0) add("band ${t.bandsDone}/${t.stripCount}")
                if (t.k > 0) add("packets ${t.received}/${t.k}")
                t.meanSnr?.let { add(String.format(Locale.US, "SNR %.1f dB", it)) }
            }
            Text(parts.joinToString(" · "), style = MaterialTheme.typography.bodySmall)
        }
    }
}

@Composable
private fun GalleryCell(p: StoredPicture, onOpen: (StoredPicture) -> Unit) {
    Column(Modifier.clickable { onOpen(p) }) {
        Box(
            Modifier.fillMaxWidth().aspectRatio(4f / 3f).clip(RoundedCornerShape(6.dp)).background(Color.Black),
            contentAlignment = Alignment.Center,
        ) {
            val thumb = rememberPicture(p, maxSide = 320)
            if (thumb != null) Image(thumb, p.from, Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
            else CircularProgressIndicator(Modifier.size(24.dp))
        }
        Text(p.from, style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Text(
            timeText(p.timeMs) + if (!p.complete) " · ${p.bandsReceived}/${p.stripCount}" else "",
            style = MaterialTheme.typography.labelSmall, maxLines = 1,
        )
    }
}

fun timeText(ms: Long): String = SimpleDateFormat("d MMM HH:mm", Locale.getDefault()).format(Date(ms))

/** Loads [p]'s PNG off the main thread, subsampled to about [maxSide]; reloads when the file changes. */
@Composable
fun rememberPicture(p: StoredPicture, maxSide: Int): ImageBitmap? {
    // pngModifiedMs is read by store.list() on IO: no file stat on the main thread here.
    val stamp = p.pngModifiedMs xor p.bandsReceived.toLong()
    val img by produceState<ImageBitmap?>(null, p.png.path, stamp, maxSide) {
        value = withContext(Dispatchers.IO) { decodeSampled(p.png.path, maxSide)?.asImageBitmap() }
    }
    return img
}

private fun decodeSampled(path: String, maxSide: Int): Bitmap? = try {
    val b = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeFile(path, b)
    var s = 1
    while (maxOf(b.outWidth, b.outHeight) / (s * 2) >= maxSide) s *= 2
    BitmapFactory.decodeFile(path, BitmapFactory.Options().apply { inSampleSize = s })
} catch (_: Throwable) { // incl. OutOfMemoryError: a bad file must not crash the gallery
    null
}
