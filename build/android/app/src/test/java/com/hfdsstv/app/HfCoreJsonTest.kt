package com.hfdsstv.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

// Samples have the exact shape of api.rs's ApiEvent JSON.
class HfCoreJsonTest {
    @Test fun parsesEveryEventType() {
        val json = """[
          {"type":"header","from":"VK2ABC","to":"CQ","tid":7,"w":320,"h":240,"length":5000,
           "strip_index":0,"strip_count":0,"profile":1,"profile_name":"STANDARD"},
          {"type":"progress","tid":7,"received":12,"k":40},
          {"type":"frame","snr_db":7.25,"freq_offset_hz":-1.5,"profile":1,"profile_name":"STANDARD",
           "ok":2,"codewords":2,"start":123456,"cells":[0.5,-0.5,1.0,0.0]},
          {"type":"complete","from":"VK2ABC","to":"CQ","tid":9,"base_tid":7,"w":160,"h":16,"length":3,
           "strip_index":2,"strip_count":10,"profile":3,"profile_name":"HYPER","webp_b64":"AAH/"},
          {"type":"conflict","tid":7,"calls":["VK2ABC","K1XYZ"]},
          {"type":"future_thing","x":1}
        ]"""
        val ev = RxEvent.parseAll(json)
        assertEquals(5, ev.size) // unknown type skipped

        val h = ev[0] as RxEvent.Header
        assertEquals(RxEvent.Header("VK2ABC", "CQ", 7, 320, 240, 5000, 0, 0, 1, "STANDARD"), h)

        assertEquals(RxEvent.Progress(7, 12, 40), ev[1])

        val f = ev[2] as RxEvent.Frame
        assertEquals(7.25, f.snrDb, 0.0)
        assertEquals(-1.5, f.freqOffsetHz, 0.0)
        assertEquals(2, f.ok); assertEquals(2, f.codewords); assertEquals(123456L, f.start)
        assertArrayEquals(floatArrayOf(0.5f, -0.5f, 1.0f, 0.0f), f.cells, 0f)

        val c = ev[3] as RxEvent.Complete
        assertEquals(9, c.tid); assertEquals(7, c.baseTid); assertEquals(16, c.h)
        assertEquals(2, c.stripIndex); assertEquals(10, c.stripCount)
        assertArrayEquals(byteArrayOf(0, 1, -1), c.webp)

        assertEquals(RxEvent.Conflict(7, listOf("VK2ABC", "K1XYZ")), ev[4])
    }

    @Test fun emptyArray() {
        assertTrue(RxEvent.parseAll("[]").isEmpty())
    }

    @Test fun base64Padding() {
        assertArrayEquals("M".toByteArray(), RxEvent.decodeBase64("TQ=="))
        assertArrayEquals("Ma".toByteArray(), RxEvent.decodeBase64("TWE="))
        assertArrayEquals("Man".toByteArray(), RxEvent.decodeBase64("TWFu"))
        assertArrayEquals(ByteArray(0), RxEvent.decodeBase64(""))
    }
}
