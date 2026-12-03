package com.hfdsstv.app.store

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import com.hfdsstv.app.picture.ImagePrep
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import kotlin.math.abs

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [34])
class PictureStoreTest {
    @get:Rule val tmp = TemporaryFolder()

    private fun webp(w: Int, h: Int, color: Int): ByteArray =
        ImagePrep.webp(Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888).also { it.eraseColor(color) }, 90)

    private fun near(expected: Int, got: Int) {
        val ok = abs(Color.red(expected) - Color.red(got)) < 24 &&
            abs(Color.green(expected) - Color.green(got)) < 24 &&
            abs(Color.blue(expected) - Color.blue(got)) < 24
        assertTrue("expected ~${Integer.toHexString(expected)}, got ${Integer.toHexString(got)}", ok)
    }

    @Test fun wholePictureSavesPngAndSidecar() {
        val store = PictureStore(tmp.newFolder("received"))
        val p = store.saveWhole("ZL4DOG", 42, webp(160, 120, Color.RED), 12.34, "STANDARD")
        assertTrue(p.png.name, Regex("""ZL4DOG_42_\d{8}-\d{6}\.png""").matches(p.png.name))
        assertEquals(p.png.name.removeSuffix(".png") + ".json", p.json.name)
        assertTrue(p.png.isFile && p.json.isFile)
        val bmp = BitmapFactory.decodeFile(p.png.path)
        assertEquals(160, bmp.width); assertEquals(120, bmp.height)
        near(Color.RED, bmp.getPixel(80, 60))
        val side = JSONObject(p.json.readText())
        assertEquals("ZL4DOG", side.getString("from"))
        assertEquals(42, side.getInt("tid"))
        assertEquals(160, side.getInt("width"))
        assertEquals(120, side.getInt("height"))
        assertEquals(12.3, side.getDouble("snr_db"), 1e-9)
        assertTrue(side.has("time"))
        assertEquals(listOf(p.png), store.list().map { it.png })
    }

    @Test fun portableCallsignInFileName() {
        val store = PictureStore(tmp.newFolder("received"))
        val p = store.saveWhole("VK2/ZL4DOG", 7, webp(16, 16, Color.BLUE), null, "ROBUST")
        assertTrue(p.png.name, p.png.name.startsWith("VK2-ZL4DOG_7_"))
        assertEquals("VK2/ZL4DOG", store.list().single().from)
    }

    @Test fun threeOfEightBandsMakeOneCompositeWithFiveBlackBands() {
        var t = 1_700_000_000_000L
        val store = PictureStore(tmp.newFolder("received")) { t }
        val colours = mapOf(0 to Color.RED, 3 to Color.GREEN, 7 to Color.BLUE)
        var first: StoredPicture? = null
        for ((i, c) in colours) {
            val r = store.saveBand("ZL4DOG", 100, i, 8, 16, 64, webp(64, 16, c), 10.0, "FAST")
            t += 5_000 // later bands must not create new files
            if (first == null) first = r.picture
            assertEquals(first!!.png, r.picture.png) // updated in place
            assertEquals(64, r.composite.width); assertEquals(128, r.composite.height)
        }
        val pics = store.list()
        assertEquals(1, pics.size)
        val p = pics.single()
        assertEquals(8, p.stripCount)
        assertEquals(3, p.bandsReceived)
        assertFalse(p.complete)
        assertEquals(64, p.width); assertEquals(128, p.height)
        val bmp = BitmapFactory.decodeFile(p.png.path)
        assertEquals(64, bmp.width); assertEquals(128, bmp.height)
        for (band in 0 until 8) {
            val expected = colours[band] ?: Color.BLACK
            near(expected, bmp.getPixel(32, band * 16 + 8))
        }
        assertEquals(5, (0 until 8).count { colours[it] == null })
        assertTrue(Regex("""ZL4DOG_100_\d{8}-\d{6}\.png""").matches(p.png.name))
    }

    @Test fun repeatedBandStartsANewPicture() {
        var t = 1_700_000_000_000L
        val store = PictureStore(tmp.newFolder("received")) { t }
        val a = store.saveBand("ZL4DOG", 5, 0, 2, 16, 32, webp(32, 16, Color.RED), null, "FAST").picture
        t += 1000
        val b = store.saveBand("ZL4DOG", 5, 0, 2, 16, 32, webp(32, 16, Color.GREEN), null, "FAST").picture
        assertTrue(a.png != b.png)
        assertEquals(2, store.list().size)
        assertEquals(b.png, store.list().first().png) // newest first
    }

    @Test fun oversizedHeaderIsRejectedWithoutAllocating() {
        val dir = tmp.newFolder("received")
        val store = PictureStore(dir)
        val band = webp(64, 16, Color.RED)
        // u16 width and 255 bands of 65535 rows: would be a multi-GB bitmap.
        assertThrows(IllegalArgumentException::class.java) {
            store.saveBand("ZL4DOG", 1, 0, 255, 65535, 65535, band, null, "FAST")
        }
        // 64 wide, 128 bands of 16 rows = 2048 rows: over the 1024 side cap.
        assertThrows(IllegalArgumentException::class.java) {
            store.saveBand("ZL4DOG", 1, 0, 128, 16, 64, band, null, "FAST")
        }
        // A whole WebP that declares a side over the cap.
        assertThrows(IllegalArgumentException::class.java) {
            store.saveWhole("ZL4DOG", 2, webp(1025, 8, Color.RED), null, "FAST")
        }
        assertTrue(store.list().isEmpty())
        assertTrue(dir.listFiles()!!.isEmpty())
    }

    @Test fun capsAreOneMegapixel() {
        assertEquals(1024, PictureStore.MAX_SIDE)
        assertEquals(1024L * 1024, PictureStore.MAX_PIXELS)
        // The largest real traffic (640x496, as 31 bands of 16 rows) still fits.
        val store = PictureStore(tmp.newFolder("received"))
        val r = store.saveBand("ZL4DOG", 9, 0, 31, 16, 640, webp(640, 16, Color.RED), null, "FAST")
        assertEquals(496, r.composite.height)
    }

    @Test fun listCarriesThePngModifiedTime() {
        val store = PictureStore(tmp.newFolder("received"))
        val p = store.saveWhole("ZL4DOG", 1, webp(16, 16, Color.RED), null, "FAST")
        assertEquals(p.png.lastModified(), p.pngModifiedMs)
        val listed = store.list().single()
        assertTrue(listed.pngModifiedMs > 0)
        assertEquals(p.png.lastModified(), listed.pngModifiedMs)
    }

    @Test fun bandOfTheWrongSizeIsRejected() {
        val dir = tmp.newFolder("received")
        val store = PictureStore(dir)
        // Header says 16 rows, the band is 20 tall: it would overdraw the next band.
        assertThrows(IllegalArgumentException::class.java) {
            store.saveBand("ZL4DOG", 3, 0, 4, 16, 64, webp(64, 20, Color.RED), null, "FAST")
        }
        assertThrows(IllegalArgumentException::class.java) {
            store.saveBand("ZL4DOG", 3, 0, 4, 16, 64, webp(32, 16, Color.RED), null, "FAST")
        }
        assertTrue(dir.listFiles()!!.isEmpty())
        // The right size still works afterwards.
        store.saveBand("ZL4DOG", 3, 0, 4, 16, 64, webp(64, 16, Color.RED), null, "FAST")
        assertEquals(1, store.list().size)
    }

    @Test fun deleteRemovesPngAndSidecar() {
        val store = PictureStore(tmp.newFolder("received"))
        val p = store.saveWhole("ZL4DOG", 1, webp(32, 32, Color.WHITE), 5.0, "ROBUST")
        assertTrue(store.delete(p))
        assertFalse(p.png.exists())
        assertFalse(p.json.exists())
        assertTrue(store.list().isEmpty())
    }
}
