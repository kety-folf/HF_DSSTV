package com.hfdsstv.app.picture

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.net.Uri
import androidx.exifinterface.media.ExifInterface
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.io.File
import java.io.FileOutputStream

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [34])
class ImagePrepTest {
    @get:Rule val tmp = TemporaryFolder()

    private fun solid(w: Int, h: Int, color: Int): Bitmap =
        Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888).also { it.eraseColor(color) }

    private fun rgb(p: Int) = Triple(Color.red(p), Color.green(p), Color.blue(p))

    private fun writeFile(name: String, bmp: Bitmap, fmt: Bitmap.CompressFormat, q: Int = 95): File {
        val f = tmp.newFile(name)
        FileOutputStream(f).use { assertTrue(bmp.compress(fmt, q, it)) }
        return f
    }

    private fun load(f: File): Bitmap =
        ImagePrep.load(ApplicationProvider.getApplicationContext(), Uri.fromFile(f))

    @Test fun hugePhotoToSmallFillsBox() {
        val out = ImagePrep.prepare(solid(4000, 3000, Color.RED), SizePreset.SMALL)
        assertEquals(160, out.width); assertEquals(120, out.height)
        assertEquals(Triple(255, 0, 0), rgb(out.getPixel(0, 0)))
        assertEquals(Triple(255, 0, 0), rgb(out.getPixel(159, 119)))
        assertEquals(Triple(255, 0, 0), rgb(out.getPixel(80, 60)))
    }

    @Test fun portraitIsLetterboxedCentredOnBlack() {
        val out = ImagePrep.prepare(solid(300, 600, Color.WHITE), SizePreset.QVGA)
        assertEquals(320, out.width); assertEquals(240, out.height)
        // picture is 120x240 at x = 100..219
        assertEquals(Triple(0, 0, 0), rgb(out.getPixel(99, 120)))
        assertEquals(Triple(255, 255, 255), rgb(out.getPixel(100, 120)))
        assertEquals(Triple(255, 255, 255), rgb(out.getPixel(219, 0)))
        assertEquals(Triple(0, 0, 0), rgb(out.getPixel(220, 120)))
        assertEquals(Triple(0, 0, 0), rgb(out.getPixel(0, 0)))
        assertEquals(255, Color.alpha(out.getPixel(0, 0)))
    }

    @Test fun transparentPixelBecomesBlack() {
        val src = solid(40, 40, Color.WHITE)
        src.setPixel(5, 5, 0x00FFFFFF)
        val out = ImagePrep.prepare(src, SizePreset.ORIGINAL)
        assertEquals(Triple(0, 0, 0), rgb(out.getPixel(5, 5)))
        assertEquals(255, Color.alpha(out.getPixel(5, 5)))
        assertEquals(Triple(255, 255, 255), rgb(out.getPixel(6, 5)))
    }

    @Test fun pngWithTransparencyLoadsCompositedOnBlack() {
        val src = solid(20, 20, Color.GREEN)
        for (x in 0 until 10) for (y in 0 until 20) src.setPixel(x, y, Color.TRANSPARENT)
        val out = load(writeFile("t.png", src, Bitmap.CompressFormat.PNG))
        assertEquals(Triple(0, 0, 0), rgb(out.getPixel(2, 2)))
        assertEquals(255, Color.alpha(out.getPixel(2, 2)))
        assertEquals(Triple(0, 255, 0), rgb(out.getPixel(15, 2)))
    }

    @Test fun originalLargeFitsInside640x496() {
        val out = ImagePrep.prepare(solid(1000, 500, Color.BLUE), SizePreset.ORIGINAL)
        assertEquals(640, out.width); assertEquals(320, out.height)
        // tall one is limited by height
        val tall = ImagePrep.prepare(solid(500, 1000, Color.BLUE), SizePreset.ORIGINAL)
        assertEquals(248, tall.width); assertEquals(496, tall.height)
    }

    @Test fun originalSmallUnchanged() {
        val out = ImagePrep.prepare(solid(200, 100, Color.BLUE), SizePreset.ORIGINAL)
        assertEquals(200, out.width); assertEquals(100, out.height)
        assertEquals(Triple(0, 0, 255), rgb(out.getPixel(100, 50)))
    }

    @Test fun originalAtLimitUnchanged() {
        val out = ImagePrep.prepare(solid(640, 496, Color.BLUE), SizePreset.ORIGINAL)
        assertEquals(640, out.width); assertEquals(496, out.height)
    }

    @Test fun tinyImageIsUpscaledAndCentred() {
        val out = ImagePrep.prepare(solid(1, 1, Color.WHITE), SizePreset.SMALL)
        assertEquals(160, out.width); assertEquals(120, out.height)
        assertEquals(Triple(255, 255, 255), rgb(out.getPixel(80, 60)))
        assertEquals(Triple(0, 0, 0), rgb(out.getPixel(10, 60)))
    }

    @Test fun stripsOf160x120At16RowsAreEightBandsEachDecodable() {
        val strips = StripEncoder.encode(solid(160, 120, Color.RED), 60, 16)
        assertEquals(8, strips.size)
        for (s in strips) {
            val d = BitmapFactory.decodeByteArray(s, 0, s.size)
            assertEquals(160, d.width); assertEquals(16, d.height)
        }
    }

    @Test fun lastBandIsPaddedWithBlack() {
        val strips = StripEncoder.encode(solid(160, 100, Color.WHITE), 90, 16)
        assertEquals(7, strips.size) // 100 rows = 6 full bands + 4 rows, padded to 112
        val last = BitmapFactory.decodeByteArray(strips[6], 0, strips[6].size)
        assertEquals(16, last.height)
        val top = rgb(last.getPixel(80, 1))
        val bottom = rgb(last.getPixel(80, 14))
        assertTrue("top of last band stays white: $top", top.first > 200)
        assertTrue("padding is black: $bottom", bottom.first < 40)
    }

    @Test fun stripCountRoundsUp() {
        assertEquals(1, StripEncoder.stripCount(1))
        assertEquals(1, StripEncoder.stripCount(16))
        assertEquals(2, StripEncoder.stripCount(17))
        assertEquals(31, StripEncoder.stripCount(496))
    }

    @Test fun webpRejectsBadQuality() {
        val b = solid(16, 16, Color.RED)
        for (q in intArrayOf(0, 101, -1)) {
            try { ImagePrep.webp(b, q); throw AssertionError("quality $q accepted") }
            catch (_: IllegalArgumentException) {}
        }
        val bytes = ImagePrep.webp(b, 50)
        assertEquals('R'.code.toByte(), bytes[0]) // RIFF....WEBP
        assertEquals('W'.code.toByte(), bytes[8])
    }

    @Test fun exifOrientation6SwapsWidthAndHeightAndRotates() {
        val src = solid(200, 100, Color.BLUE)
        for (x in 0 until 100) for (y in 0 until 100) src.setPixel(x, y, Color.RED) // left half red
        val f = writeFile("o6.jpg", src, Bitmap.CompressFormat.JPEG)
        ExifInterface(f.absolutePath).apply {
            setAttribute(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_ROTATE_90.toString())
            saveAttributes()
        }
        val out = load(f)
        assertEquals(100, out.width); assertEquals(200, out.height)
        // rotated 90 degrees clockwise: the left half ends up on top
        assertTrue(Color.red(out.getPixel(50, 10)) > 200 && Color.blue(out.getPixel(50, 10)) < 80)
        assertTrue(Color.blue(out.getPixel(50, 190)) > 200 && Color.red(out.getPixel(50, 190)) < 80)
    }

    /** Bitmap holding exact (unpremultiplied) ARGB values, so colour under alpha 0 survives PNG encoding. */
    private fun unpremul(w: Int, h: Int, fill: Int): Bitmap =
        Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888).also {
            it.setPremultiplied(false)
            for (y in 0 until h) for (x in 0 until w) it.setPixel(x, y, fill)
        }

    @Test fun allZeroAlphaPngKeepsItsColours() {
        val src = unpremul(16, 16, Color.argb(0, 200, 100, 50))
        val out = load(writeFile("z.png", src, Bitmap.CompressFormat.PNG))
        assertEquals(Triple(200, 100, 50), rgb(out.getPixel(8, 8)))
        assertEquals(255, Color.alpha(out.getPixel(8, 8)))
    }

    @Test fun allZeroAlpha32BitBmpKeepsItsColours() {
        // 2x2, 32 bpp BI_RGB, every pixel B=50 G=100 R=200 A=0 (what MMSSTV writes)
        val w = 2; val h = 2
        val bb = java.nio.ByteBuffer.allocate(54 + w * h * 4).order(java.nio.ByteOrder.LITTLE_ENDIAN)
        bb.put('B'.code.toByte()).put('M'.code.toByte()).putInt(54 + w * h * 4).putInt(0).putInt(54)
        bb.putInt(40).putInt(w).putInt(h).putShort(1).putShort(32).putInt(0).putInt(w * h * 4)
        bb.putInt(2835).putInt(2835).putInt(0).putInt(0)
        repeat(w * h) { bb.put(50).put(100).put(200.toByte()).put(0) }
        val f = tmp.newFile("z.bmp").also { it.writeBytes(bb.array()) }
        val out = load(f)
        assertEquals(Triple(200, 100, 50), rgb(out.getPixel(1, 1)))
        assertEquals(255, Color.alpha(out.getPixel(1, 1)))
    }

    @Test fun semiTransparentPixelCompositesToHalfOnBlack() {
        val src = unpremul(16, 16, Color.argb(255, 40, 40, 40))
        src.setPixel(3, 3, Color.argb(128, 255, 200, 100))
        val out = load(writeFile("s.png", src, Bitmap.CompressFormat.PNG))
        val (r, g, b) = rgb(out.getPixel(3, 3))
        assertEquals(128.0, r.toDouble(), 2.0)
        assertEquals(100.0, g.toDouble(), 2.0)
        assertEquals(50.0, b.toDouble(), 2.0)
        assertEquals(Triple(40, 40, 40), rgb(out.getPixel(4, 3)))
    }

    @Test fun transparentPixelInOpaqueImageIsBlackKeepingColourUnderneathOut() {
        val src = unpremul(16, 16, Color.argb(255, 40, 40, 40))
        src.setPixel(3, 3, Color.argb(0, 255, 255, 255))
        val out = load(writeFile("t0.png", src, Bitmap.CompressFormat.PNG))
        assertEquals(Triple(0, 0, 0), rgb(out.getPixel(3, 3)))
        assertEquals(Triple(40, 40, 40), rgb(out.getPixel(9, 9)))
    }

    @Test fun allEightExifOrientationsPlaceCornersCorrectly() {
        val w = 64; val h = 32
        val tl = Color.RED; val tr = Color.GREEN; val bl = Color.BLUE; val br = Color.YELLOW
        val src = solid(w, h, Color.GRAY)
        fun block(x0: Int, y0: Int, c: Int) { for (y in y0 until y0 + 16) for (x in x0 until x0 + 16) src.setPixel(x, y, c) }
        block(0, 0, tl); block(w - 16, 0, tr); block(0, h - 16, bl); block(w - 16, h - 16, br)
        // source corner-block centres -> where each lands, per EXIF orientation
        val corners = listOf(8 to 8 to tl, (w - 9) to 8 to tr, 8 to (h - 9) to bl, (w - 9) to (h - 9) to br)
        fun map(o: Int, x: Int, y: Int): Pair<Int, Int> = when (o) {
            1 -> x to y
            2 -> (w - 1 - x) to y
            3 -> (w - 1 - x) to (h - 1 - y)
            4 -> x to (h - 1 - y)
            5 -> y to x
            6 -> (h - 1 - y) to x
            7 -> (h - 1 - y) to (w - 1 - x)
            else -> y to (w - 1 - x)
        }
        val named = mapOf(tl to "red", tr to "green", bl to "blue", br to "yellow")
        fun nearest(p: Int): Int = named.keys.minBy {
            val dr = Color.red(p) - Color.red(it); val dg = Color.green(p) - Color.green(it); val db = Color.blue(p) - Color.blue(it)
            dr * dr + dg * dg + db * db
        }
        for (o in 1..8) {
            val f = writeFile("o$o.jpg", src, Bitmap.CompressFormat.JPEG, 100)
            ExifInterface(f.absolutePath).apply {
                setAttribute(ExifInterface.TAG_ORIENTATION, o.toString())
                saveAttributes()
            }
            val out = load(f)
            val swapped = o >= 5
            assertEquals("orientation $o width", if (swapped) h else w, out.width)
            assertEquals("orientation $o height", if (swapped) w else h, out.height)
            for ((xy, c) in corners) {
                val (dx, dy) = map(o, xy.first, xy.second)
                assertEquals("orientation $o: ${named[c]} corner at ($dx,$dy)", named[c], named[nearest(out.getPixel(dx, dy))])
            }
        }
    }

    @Test fun noExifKeepsOrientation() {
        val out = load(writeFile("n.jpg", solid(200, 100, Color.GREEN), Bitmap.CompressFormat.JPEG))
        assertEquals(200, out.width); assertEquals(100, out.height)
    }

    @Test fun hugeSourceIsDecodedSubsampledAndBounded() {
        val f = tmp.newFile("huge.jpg")
        val big = solid(5000, 4000, Color.rgb(10, 200, 30))
        FileOutputStream(f).use { assertTrue(big.compress(Bitmap.CompressFormat.JPEG, 80, it)) }
        big.recycle()
        val out = load(f)
        assertTrue("long side ${out.width}x${out.height}", maxOf(out.width, out.height) in 1280..2559)
        assertEquals(5.0 / 4.0, out.width.toDouble() / out.height, 0.01)
        assertTrue(out.byteCount < 25_000_000)
    }

    @Test fun sampleSizeIsPowerOfTwoKeepingEnoughPixels() {
        assertEquals(1, ImagePrep.sampleSize(640, 480))
        assertEquals(1, ImagePrep.sampleSize(2559, 100))
        assertEquals(2, ImagePrep.sampleSize(2560, 100))
        assertEquals(4, ImagePrep.sampleSize(5120, 3000))
        assertEquals(8, ImagePrep.sampleSize(12000, 9000))
    }
}
