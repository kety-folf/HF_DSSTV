package com.hfdsstv.app.store

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** A received picture on disk: [png] plus its JSON sidecar [json]. */
data class StoredPicture(
    val png: File,
    val json: File,
    val from: String,
    val tid: Int,
    val width: Int,
    val height: Int,
    val timeMs: Long,
    val snrDb: Double?,
    val profileName: String,
    /** 0 = whole picture; else the number of bands. */
    val stripCount: Int,
    /** Bands received so far (striped pictures; 0 for whole pictures). */
    val bandsReceived: Int,
    /** WebP bytes received. */
    val bytes: Int,
    /** The PNG's modification time, read off the main thread (the gallery reloads a tile when it changes). */
    val pngModifiedMs: Long = 0L,
) {
    val complete: Boolean get() = stripCount == 0 || bandsReceived >= stripCount
}

/**
 * Received pictures in [dir] (`files/received`): `<CALL>_<tid>_<yyyyMMdd-HHmmss>.png` and a
 * `.json` sidecar with sender, size, SNR and time. A striped picture is one composite per
 * (sender, base id), drawn band by band (missing bands black) and rewritten in place as bands
 * arrive, as `StripAssembler` does on the desktop. Thread-safe.
 */
class PictureStore(val dir: File, private val now: () -> Long = System::currentTimeMillis) {
    private class Composite(
        val bitmap: Bitmap, val png: File, val json: File, val timeMs: Long,
        val stripCount: Int, val rows: Int, val width: Int,
        val bands: MutableSet<Int> = sortedSetOf(), var bytes: Int = 0,
    )

    /** In-progress / recent striped pictures by "CALL/baseTid", oldest first (small LRU). */
    private val composites = LinkedHashMap<String, Composite>()

    /** Result of [saveBand]: the stored picture and a private copy of the composite to show. */
    class BandResult(val picture: StoredPicture, val composite: Bitmap)

    @Synchronized
    fun saveWhole(from: String, tid: Int, webp: ByteArray, snrDb: Double?, profileName: String): StoredPicture {
        val bmp = decode(webp)
        try {
            val t = now()
            val (png, json) = newFiles(from, tid, t)
            writePng(bmp, png)
            val p = StoredPicture(
                png, json, from, tid, bmp.width, bmp.height, t, snrDb, profileName, 0, 0, webp.size, png.lastModified(),
            )
            writeSidecar(p, emptySet())
            return p
        } finally {
            bmp.recycle()
        }
    }

    /**
     * Adds band [stripIndex] (of [stripCount], [rows] tall, picture [width] wide) to the composite
     * for ([from], [baseTid]), creating it (all black) if needed, and rewrites its PNG.
     */
    @Synchronized
    fun saveBand(
        from: String, baseTid: Int, stripIndex: Int, stripCount: Int, rows: Int, width: Int,
        webp: ByteArray, snrDb: Double?, profileName: String,
    ): BandResult {
        require(stripCount in 1..255 && stripIndex in 0 until stripCount) { "bad strip $stripIndex/$stripCount" }
        require(rows > 0 && width > 0) { "bad band size ${width}x$rows" }
        checkSize(width, rows * stripCount)
        val band = decode(webp)
        try {
            // A band of another size would overdraw its neighbours (or mean a corrupt header).
            require(band.width == width && band.height == rows) {
                "band $stripIndex is ${band.width}x${band.height}, expected ${width}x$rows"
            }
            val key = "$from/$baseTid"
            var c = composites[key]
            // A different layout, or a band we already have, means a new picture with the same id.
            if (c != null && (c.stripCount != stripCount || c.rows != rows || c.width != width || stripIndex in c.bands)) {
                composites.remove(key)
                c = null
            }
            if (c == null) {
                val t = now()
                val (png, json) = newFiles(from, baseTid, t)
                val bmp = Bitmap.createBitmap(width, rows * stripCount, Bitmap.Config.ARGB_8888)
                bmp.eraseColor(Color.BLACK)
                bmp.setHasAlpha(false)
                c = Composite(bmp, png, json, t, stripCount, rows, width)
                composites[key] = c
                while (composites.size > MAX_OPEN_COMPOSITES) {
                    val oldest = composites.keys.first()
                    composites.remove(oldest)?.bitmap?.recycle()
                }
            } else {
                // keep LRU order: most recently updated last
                composites.remove(key)
                composites[key] = c
            }
            Canvas(c.bitmap).drawBitmap(band, 0f, (stripIndex * rows).toFloat(), null)
            c.bands += stripIndex
            c.bytes += webp.size
            writePng(c.bitmap, c.png)
            val p = StoredPicture(
                c.png, c.json, from, baseTid, width, rows * stripCount, c.timeMs, snrDb, profileName,
                stripCount, c.bands.size, c.bytes, c.png.lastModified(),
            )
            writeSidecar(p, c.bands)
            val snapshot = c.bitmap.copy(Bitmap.Config.ARGB_8888, false)
            if (p.complete) composites.remove(key)?.bitmap?.recycle()
            return BandResult(p, snapshot)
        } finally {
            band.recycle()
        }
    }

    /** All stored pictures, newest first. Entries whose PNG is missing are skipped. */
    @Synchronized
    fun list(): List<StoredPicture> {
        val files = dir.listFiles { f -> f.isFile && f.name.endsWith(".json") } ?: return emptyList()
        return files.mapNotNull { j -> readSidecar(j) }
            .sortedWith(compareByDescending<StoredPicture> { it.timeMs }.thenByDescending { it.png.name })
    }

    /** Deletes the PNG and its sidecar. True if both are gone afterwards. */
    @Synchronized
    fun delete(p: StoredPicture): Boolean {
        composites.entries.removeAll { (_, c) -> (c.png == p.png).also { if (it) c.bitmap.recycle() } }
        p.png.delete()
        p.json.delete()
        return !p.png.exists() && !p.json.exists()
    }

    /** Decodes a received WebP after checking its declared size against the caps (no huge allocations). */
    private fun decode(webp: ByteArray): Bitmap {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(webp, 0, webp.size, bounds)
        require(bounds.outWidth > 0 && bounds.outHeight > 0) {
            "received picture is not a decodable WebP (${webp.size} bytes)"
        }
        checkSize(bounds.outWidth, bounds.outHeight)
        return BitmapFactory.decodeByteArray(webp, 0, webp.size)
            ?: throw IllegalArgumentException("received picture is not a decodable WebP (${webp.size} bytes)")
    }

    /** Rejects pictures over [MAX_SIDE] per side or [MAX_PIXELS] in all (header sizes are u16). */
    private fun checkSize(w: Int, h: Int) {
        require(w in 1..MAX_SIDE && h in 1..MAX_SIDE && w.toLong() * h <= MAX_PIXELS) {
            "received picture is too large (${w}x$h; at most $MAX_SIDE per side, $MAX_PIXELS pixels)"
        }
    }

    private fun newFiles(from: String, tid: Int, t: Long): Pair<File, File> {
        dir.mkdirs()
        val stamp = SimpleDateFormat("yyyyMMdd-HHmmss", Locale.US).format(Date(t))
        val base = "${safeName(from)}_${tid}_$stamp"
        var name = base
        var n = 2
        while (File(dir, "$name.png").exists() || File(dir, "$name.json").exists()) name = "$base-${n++}"
        return File(dir, "$name.png") to File(dir, "$name.json")
    }

    private fun writePng(bmp: Bitmap, target: File) =
        writeAtomic(target) { out -> check(bmp.compress(Bitmap.CompressFormat.PNG, 100, out)) { "PNG encode failed" } }

    private fun writeSidecar(p: StoredPicture, bands: Set<Int>) {
        val o = JSONObject()
            .put("from", p.from)
            .put("tid", p.tid)
            .put("width", p.width)
            .put("height", p.height)
            .put("time_ms", p.timeMs)
            .put("time", SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.US).format(Date(p.timeMs)))
            .put("profile", p.profileName)
            .put("strip_count", p.stripCount)
            .put("bands", JSONArray(bands.sorted()))
            .put("bytes", p.bytes)
        if (p.snrDb != null && !p.snrDb.isNaN()) o.put("snr_db", Math.round(p.snrDb * 10) / 10.0)
        writeAtomic(p.json) { it.write(o.toString(2).toByteArray(Charsets.UTF_8)) }
    }

    private fun readSidecar(j: File): StoredPicture? = try {
        val o = JSONObject(j.readText(Charsets.UTF_8))
        val png = File(j.parentFile, j.name.removeSuffix(".json") + ".png")
        if (!png.isFile) null else StoredPicture(
            png, j, o.getString("from"), o.getInt("tid"), o.getInt("width"), o.getInt("height"),
            o.getLong("time_ms"), if (o.has("snr_db")) o.getDouble("snr_db") else null,
            o.optString("profile"), o.optInt("strip_count"), o.optJSONArray("bands")?.length() ?: 0,
            o.optInt("bytes"), png.lastModified(),
        )
    } catch (_: Exception) {
        null
    }

    /** Write to a temp file then rename, so a reader never sees a half-written file. */
    private fun writeAtomic(target: File, body: (FileOutputStream) -> Unit) {
        val tmp = File(target.parentFile, target.name + ".tmp")
        FileOutputStream(tmp).use(body)
        if (!tmp.renameTo(target)) {
            target.delete() // rename over an existing file fails on some file systems (Windows tests)
            check(tmp.renameTo(target)) { "could not write $target" }
        }
    }

    companion object {
        const val MAX_OPEN_COMPOSITES = 6
        /**
         * Real traffic is at most 640x496. 1 Mpixel (4 MB ARGB) per picture keeps the open
         * composites plus their snapshots well inside the heap even with hostile headers.
         */
        const val MAX_SIDE = 1024
        const val MAX_PIXELS = 1024L * 1024

        /** File-name-safe callsign ('/' is legal in callsigns). */
        fun safeName(call: String): String = call.replace('/', '-').ifEmpty { "UNKNOWN" }
    }
}
