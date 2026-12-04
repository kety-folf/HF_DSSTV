package com.hfdsstv.app

import org.json.JSONArray
import org.json.JSONObject

/**
 * One command from the connected-mode driver (`HfCore.arqPoll`). Unknown types are skipped, so a
 * newer core can add commands without crashing an older app.
 */
sealed class ArqCommand {
    /** Key, play the PCM of [overId] (take it with `HfCore.arqTakePcm`), un-key, then `arqOnPlayed`. */
    data class Play(val overId: Long, val rate: Int, val kind: String, val samples: Int) : ArqCommand()
    /** Un-key now. */
    object StopTx : ArqCommand()
    data class State(val state: String, val detail: String) : ArqCommand()
    data class Progress(val received: Int, val needed: Int) : ArqCommand()
    data class Completed(val header: ArqHeader) : ArqCommand()
    data class Failed(val reason: String) : ArqCommand()
    data class Incoming(val from: String) : ArqCommand()
    data class Log(val message: String) : ArqCommand()
    /** The receiver's picture: save it. */
    class Received(val header: ArqHeader, val webp: ByteArray) : ArqCommand()

    companion object {
        fun parseAll(json: String): List<ArqCommand> {
            val arr = JSONArray(json)
            val out = ArrayList<ArqCommand>(arr.length())
            for (i in 0 until arr.length()) {
                val o = arr.getJSONObject(i)
                val cmd = when (o.optString("type")) {
                    "play" -> Play(o.getLong("overId"), o.getInt("rate"), o.getString("kind"), o.getInt("samples"))
                    "stop_tx" -> StopTx
                    "state" -> State(o.getString("state"), o.getString("detail"))
                    "progress" -> Progress(o.getInt("received"), o.getInt("needed"))
                    "completed" -> Completed(ArqHeader.from(o.getJSONObject("header")))
                    "failed" -> Failed(o.getString("reason"))
                    "incoming" -> Incoming(o.getString("from"))
                    "log" -> Log(o.getString("message"))
                    "received" -> Received(ArqHeader.from(o.getJSONObject("header")), RxEvent.decodeBase64(o.getString("webp")))
                    else -> null
                }
                if (cmd != null) out.add(cmd)
            }
            return out
        }
    }
}

/** The CONNECT-side picture header as the core reports it (camelCase JSON). */
data class ArqHeader(
    val fromCall: String,
    val toCall: String,
    val transferId: Int,
    val profileId: Int,
    val width: Int,
    val height: Int,
    val length: Long,
    val stripIndex: Int,
    val stripCount: Int,
) {
    companion object {
        fun from(o: JSONObject) = ArqHeader(
            fromCall = o.getString("fromCall"),
            toCall = o.getString("toCall"),
            transferId = o.getInt("transferId"),
            profileId = o.getInt("profileId"),
            width = o.getInt("width"),
            height = o.getInt("height"),
            length = o.getLong("length"),
            stripIndex = o.getInt("stripIndex"),
            stripCount = o.getInt("stripCount"),
        )
    }
}
