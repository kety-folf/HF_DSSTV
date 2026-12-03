package com.hfdsstv.app

import org.json.JSONArray
import org.json.JSONObject

/** Events from `HfCore.rxFeed`. Field names mirror the JSON from the Rust core (api.rs). */
sealed class RxEvent {
    /** A transfer started. [stripCount] 0 = whole picture. */
    data class Header(
        val from: String, val to: String, val tid: Int, val w: Int, val h: Int, val length: Int,
        val stripIndex: Int, val stripCount: Int, val profile: Int, val profileName: String,
    ) : RxEvent()

    data class Progress(val tid: Int, val received: Int, val k: Int) : RxEvent()

    /** One decoded frame; [cells] = equalised data cells, flat [re0, im0, re1, im1, ...] (at most 512 numbers). */
    class Frame(
        val snrDb: Double, val freqOffsetHz: Double, val profile: Int, val profileName: String,
        val ok: Int, val codewords: Int, val start: Long, val cells: FloatArray,
    ) : RxEvent()

    /**
     * A transfer finished. For a striped picture each band is one transfer: [stripCount] > 0,
     * [h] is the band's rows (picture height = h * stripCount), [baseTid] the picture's id.
     */
    class Complete(
        val from: String, val to: String, val tid: Int, val baseTid: Int, val w: Int, val h: Int,
        val length: Int, val stripIndex: Int, val stripCount: Int, val profile: Int,
        val profileName: String, val webp: ByteArray,
    ) : RxEvent()

    /** Two active transfers from different stations share [tid]; [calls] has 2 entries. */
    data class Conflict(val tid: Int, val calls: List<String>) : RxEvent()

    companion object {
        /** Parse the JSON array returned by `rxFeed`. Unknown event types are skipped. */
        fun parseAll(json: String): List<RxEvent> {
            val arr = JSONArray(json)
            val out = ArrayList<RxEvent>(arr.length())
            for (i in 0 until arr.length()) parse(arr.getJSONObject(i))?.let(out::add)
            return out
        }

        private fun parse(o: JSONObject): RxEvent? = when (o.getString("type")) {
            "header" -> Header(
                o.getString("from"), o.getString("to"), o.getInt("tid"), o.getInt("w"), o.getInt("h"),
                o.getInt("length"), o.getInt("strip_index"), o.getInt("strip_count"),
                o.getInt("profile"), o.optString("profile_name"),
            )
            "progress" -> Progress(o.getInt("tid"), o.getInt("received"), o.getInt("k"))
            "frame" -> {
                val c = o.getJSONArray("cells")
                Frame(
                    o.getDouble("snr_db"), o.getDouble("freq_offset_hz"), o.getInt("profile"),
                    o.optString("profile_name"), o.getInt("ok"), o.getInt("codewords"), o.getLong("start"),
                    FloatArray(c.length()) { c.getDouble(it).toFloat() },
                )
            }
            "complete" -> Complete(
                o.getString("from"), o.getString("to"), o.getInt("tid"), o.getInt("base_tid"),
                o.getInt("w"), o.getInt("h"), o.getInt("length"), o.getInt("strip_index"),
                o.getInt("strip_count"), o.getInt("profile"), o.optString("profile_name"),
                decodeBase64(o.getString("webp_b64")),
            )
            "conflict" -> {
                val c = o.getJSONArray("calls")
                Conflict(o.getInt("tid"), List(c.length()) { c.getString(it) })
            }
            else -> null
        }

        /** Standard-alphabet base64 (padded). Pure Kotlin: java.util.Base64 needs API 26, minSdk is 24. */
        internal fun decodeBase64(s: String): ByteArray {
            val out = java.io.ByteArrayOutputStream(s.length * 3 / 4)
            var acc = 0
            var bits = 0
            for (ch in s) {
                val v = when (ch) {
                    in 'A'..'Z' -> ch - 'A'
                    in 'a'..'z' -> ch - 'a' + 26
                    in '0'..'9' -> ch - '0' + 52
                    '+' -> 62
                    '/' -> 63
                    '=' -> break
                    else -> continue // whitespace
                }
                acc = (acc shl 6) or v
                bits += 6
                if (bits >= 8) {
                    bits -= 8
                    out.write((acc shr bits) and 0xFF)
                }
            }
            return out.toByteArray()
        }
    }
}
