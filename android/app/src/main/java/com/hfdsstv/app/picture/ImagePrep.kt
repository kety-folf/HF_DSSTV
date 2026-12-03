package com.hfdsstv.app.picture

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Matrix
import android.net.Uri
import android.os.Build
import androidx.exifinterface.media.ExifInterface
import java.io.ByteArrayOutputStream
import java.io.InputStream

/** Port of hf_dsstv/picture/compress.py: load any picture upright as opaque RGB, fit to a preset, WebP. */
object ImagePrep {
    /** ORIGINAL preset: pictures up to this size are kept, larger ones are fitted inside it. */
    val MAX_ORIGINAL = 640 to 496

    /** Decoding stops halving once the longer side would drop below this (enough for any preset). */
    internal const val DECODE_TARGET_LONG_SIDE = 1280

    /** Loads the picture at [uri]: EXIF orientation applied, alpha composited on black, size bounded. */
    fun load(context: Context, uri: Uri): Bitmap {
        val resolver = context.contentResolver
        return decode(
            open = { resolver.openInputStream(uri) ?: throw IllegalArgumentException("cannot open $uri") },
        )
    }

    /** [open] is called up to three times (bounds, orientation, pixels); each returns a fresh stream. */
    internal fun decode(open: () -> InputStream): Bitmap {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        open().use { BitmapFactory.decodeStream(it, null, bounds) }
        val w = bounds.outWidth
        val h = bounds.outHeight
        require(w > 0 && h > 0) { "not a decodable picture" }

        val orientation = try {
            open().use { ExifInterface(it).getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL) }
        } catch (_: Exception) {
            ExifInterface.ORIENTATION_NORMAL
        }

        val opts = BitmapFactory.Options().apply {
            inSampleSize = sampleSize(w, h)
            inPreferredConfig = Bitmap.Config.ARGB_8888
            inPremultiplied = false
        }
        val raw = open().use { BitmapFactory.decodeStream(it, null, opts) }
            ?: throw IllegalArgumentException("decode failed")
        val flat = flattenOnBlack(raw)
        if (flat !== raw) raw.recycle()
        val upright = applyOrientation(flat, orientation)
        if (upright !== flat) flat.recycle()
        return upright
    }

    /** Largest power-of-two sample size that keeps the longer side at least [DECODE_TARGET_LONG_SIDE]. */
    internal fun sampleSize(w: Int, h: Int): Int {
        var s = 1
        val longSide = maxOf(w, h)
        while (longSide / (s * 2) >= DECODE_TARGET_LONG_SIDE) s *= 2
        return s
    }

    /**
     * Opaque ARGB copy of [src], which must be decoded with inPremultiplied = false so colour under
     * alpha 0 survives. Like load_image in Python: an image whose alpha is entirely 0 (32-bit BMPs
     * from MMSSTV) is taken as opaque with its colours kept; otherwise each pixel is composited on
     * black, c * a / 255 per channel (rounded, as Pillow's alpha_composite does).
     */
    private fun flattenOnBlack(src: Bitmap): Bitmap {
        if (!src.hasAlpha()) return src
        val w = src.width
        val h = src.height
        val row = IntArray(w)
        var anyAlpha = false
        scan@ for (y in 0 until h) {
            src.getPixels(row, 0, w, 0, y, w, 1)
            for (p in row) if (p ushr 24 != 0) { anyAlpha = true; break@scan }
        }
        val out = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
        for (y in 0 until h) {
            src.getPixels(row, 0, w, 0, y, w, 1)
            for (x in 0 until w) {
                val p = row[x]
                val a = p ushr 24
                row[x] = when {
                    !anyAlpha -> p or (0xFF shl 24)
                    a == 255 -> p
                    else -> {
                        val r = (((p shr 16) and 0xFF) * a + 127) / 255
                        val g = (((p shr 8) and 0xFF) * a + 127) / 255
                        val b = ((p and 0xFF) * a + 127) / 255
                        (0xFF shl 24) or (r shl 16) or (g shl 8) or b
                    }
                }
            }
            out.setPixels(row, 0, w, 0, y, w, 1)
        }
        out.setHasAlpha(false)
        return out
    }
    private fun applyOrientation(src: Bitmap, orientation: Int): Bitmap {
        val m = Matrix()
        when (orientation) {
            ExifInterface.ORIENTATION_FLIP_HORIZONTAL -> m.setScale(-1f, 1f)
            ExifInterface.ORIENTATION_ROTATE_180 -> m.setRotate(180f)
            ExifInterface.ORIENTATION_FLIP_VERTICAL -> m.setScale(1f, -1f)
            ExifInterface.ORIENTATION_TRANSPOSE -> { m.setRotate(90f); m.postScale(-1f, 1f) }
            ExifInterface.ORIENTATION_ROTATE_90 -> m.setRotate(90f)
            ExifInterface.ORIENTATION_TRANSVERSE -> { m.setRotate(-90f); m.postScale(-1f, 1f) }
            ExifInterface.ORIENTATION_ROTATE_270 -> m.setRotate(270f)
            else -> return src
        }
        return Bitmap.createBitmap(src, 0, 0, src.width, src.height, m, true)
    }

    /** Aspect-preserving size inside [box]; never zero, never above the box (Python round() is half-even, so rint). */
    private fun fitSize(w: Int, h: Int, box: Pair<Int, Int>): Pair<Int, Int> {
        val scale = minOf(box.first.toDouble() / w, box.second.toDouble() / h)
        val nw = maxOf(1, minOf(box.first, Math.rint(w * scale).toInt()))
        val nh = maxOf(1, minOf(box.second, Math.rint(h * scale).toInt()))
        return nw to nh
    }

    /** Scales to nw x nh; big reductions halve first so bilinear filtering does not alias. */
    private fun resize(src: Bitmap, nw: Int, nh: Int): Bitmap {
        var cur = src
        while (cur.width >= nw * 2 && cur.height >= nh * 2) {
            val next = Bitmap.createScaledBitmap(cur, cur.width / 2, cur.height / 2, true)
            if (cur !== src) cur.recycle()
            cur = next
        }
        val out = Bitmap.createScaledBitmap(cur, nw, nh, true)
        if (cur !== src && cur !== out) cur.recycle()
        return out
    }

    private fun opaque(src: Bitmap): Bitmap {
        if (src.config == Bitmap.Config.ARGB_8888 && !src.hasAlpha()) return src
        val out = Bitmap.createBitmap(src.width, src.height, Bitmap.Config.ARGB_8888)
        Canvas(out).apply {
            drawColor(Color.BLACK)
            drawBitmap(src, 0f, 0f, null)
        }
        out.setHasAlpha(false)
        return out
    }

    /** `prepare_image`: fit inside the preset box, centred on black; ORIGINAL keeps up to [MAX_ORIGINAL]. */
    fun prepare(src: Bitmap, preset: SizePreset): Bitmap {
        val img = opaque(src)
        val box = preset.box
        if (box == null) {
            if (img.width <= MAX_ORIGINAL.first && img.height <= MAX_ORIGINAL.second) return img
            val (nw, nh) = fitSize(img.width, img.height, MAX_ORIGINAL)
            return resize(img, nw, nh).also { it.setHasAlpha(false) }
        }
        val (nw, nh) = fitSize(img.width, img.height, box)
        val fitted = if (nw == img.width && nh == img.height) img else resize(img, nw, nh)
        val canvas = Bitmap.createBitmap(box.first, box.second, Bitmap.Config.ARGB_8888)
        Canvas(canvas).apply {
            drawColor(Color.BLACK)
            drawBitmap(fitted, ((box.first - nw) / 2).toFloat(), ((box.second - nh) / 2).toFloat(), null)
        }
        canvas.setHasAlpha(false)
        return canvas
    }

    /** Lossy WebP. Android's encoder is not libwebp-with-method-6, so the bytes differ from Pillow's. */
    fun webp(bmp: Bitmap, quality: Int): ByteArray {
        require(quality in 1..100) { "quality must be an int in 1..100, got $quality" }
        val rgb = opaque(bmp)
        val format = if (Build.VERSION.SDK_INT >= 30) Bitmap.CompressFormat.WEBP_LOSSY
        else @Suppress("DEPRECATION") Bitmap.CompressFormat.WEBP
        val out = ByteArrayOutputStream()
        check(rgb.compress(format, quality, out)) { "WebP encode failed" }
        return out.toByteArray()
    }
}
