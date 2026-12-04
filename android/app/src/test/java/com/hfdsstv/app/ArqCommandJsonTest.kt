package com.hfdsstv.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

// Samples have the exact shape of arq.rs / jni.rs encode_command output.
class ArqCommandJsonTest {
    @Test fun parsesEveryCommandKind() {
        val json = """[
          {"type":"play","overId":12,"rate":48000,"kind":"data","samples":96000},
          {"type":"stop_tx"},
          {"type":"state","state":"TRANSFERRING","detail":"12/40"},
          {"type":"progress","received":12,"needed":40},
          {"type":"completed","header":{"fromCall":"K1ABC","toCall":"K2DEF","transferId":7,"profileId":1,
            "width":320,"height":240,"length":5000,"stripIndex":0,"stripCount":0}},
          {"type":"failed","reason":"no answer"},
          {"type":"incoming","from":"K1ABC"},
          {"type":"log","message":"hello"},
          {"type":"received","header":{"fromCall":"K1ABC","toCall":"K2DEF","transferId":7,"profileId":1,
            "width":8,"height":8,"length":3,"stripIndex":0,"stripCount":0},"webp":"AAH/"},
          {"type":"future_thing","x":1}
        ]"""
        val cmds = ArqCommand.parseAll(json)
        assertEquals(9, cmds.size) // unknown type skipped

        val p = cmds[0] as ArqCommand.Play
        assertEquals(12L, p.overId)
        assertEquals(48000, p.rate)
        assertEquals("data", p.kind)
        assertEquals(96000, p.samples)

        assertTrue(cmds[1] is ArqCommand.StopTx)
        assertEquals(ArqCommand.State("TRANSFERRING", "12/40"), cmds[2])
        assertEquals(ArqCommand.Progress(12, 40), cmds[3])

        val c = cmds[4] as ArqCommand.Completed
        assertEquals("K1ABC", c.header.fromCall)
        assertEquals(7, c.header.transferId)
        assertEquals(5000L, c.header.length)

        assertEquals(ArqCommand.Failed("no answer"), cmds[5])
        assertEquals(ArqCommand.Incoming("K1ABC"), cmds[6])
        assertEquals(ArqCommand.Log("hello"), cmds[7])

        val r = cmds[8] as ArqCommand.Received
        assertEquals(8, r.header.width)
        assertArrayEquals(byteArrayOf(0, 1, -1), r.webp)
    }

    @Test fun emptyArrayIsNoCommands() {
        assertTrue(ArqCommand.parseAll("[]").isEmpty())
    }
}
