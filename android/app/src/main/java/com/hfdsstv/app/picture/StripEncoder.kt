package com.hfdsstv.app.picture

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color

/** Port of strips.py encode_strips: a picture becomes horizontal bands, one WebP each. */
object StripEncoder {
    const val STRIP_ROWS = 16

    fun stripCount(height: Int, rows: Int = STRIP_ROWS): Int {
        require(height > 0 && rows > 0) { "height and rows must be positive" }
        return (height + rows - 1) / rows
    }

    /** WebP bytes for each band, top to bottom; the bottom is padded with black to a multiple of [rows]. */
    fun encode(bmp: Bitmap, quality: Int, rows: Int = STRIP_ROWS): List<ByteArray> {
        val count = stripCount(bmp.height, rows)
        val w = bmp.width
        val padded = if (count * rows == bmp.height) bmp else {
            Bitmap.createBitmap(w, count * rows, Bitmap.Config.ARGB_8888).also {
                Canvas(it).apply {
                    drawColor(Color.BLACK)
                    drawBitmap(bmp, 0f, 0f, null)
                }
                it.setHasAlpha(false)
            }
        }
        val out = List(count) { i ->
            val band = Bitmap.createBitmap(padded, 0, i * rows, w, rows)
            try {
                ImagePrep.webp(band, quality)
            } finally {
                if (band !== padded && band !== bmp) band.recycle()
            }
        }
        if (padded !== bmp) padded.recycle()
        return out
    }
}
