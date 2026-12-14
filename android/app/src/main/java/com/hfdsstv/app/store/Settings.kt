package com.hfdsstv.app.store

import android.content.Context
import android.content.SharedPreferences
import com.hfdsstv.app.picture.SizePreset
import com.hfdsstv.app.radio.AudioRoute

/** Modem profiles by id (params.rs PROFILES). */
enum class Profile(val id: Int) { ROBUST(0), STANDARD(1), FAST(2), HYPER(3), PSK8(4), QAM32(5) }

/** User settings in SharedPreferences: callsign, centre frequency and the Send tab defaults. */
class Settings(private val prefs: SharedPreferences) {
    constructor(context: Context) : this(context.getSharedPreferences("settings", Context.MODE_PRIVATE))

    /** Normalised callsign, or "" if none is set. */
    val callsign: String get() = prefs.getString(K_CALL, "") ?: ""

    /** Stores a callsign; returns the normalised form, or throws [IllegalArgumentException]. */
    fun setCallsign(raw: String): String {
        val call = normalizeCallsign(raw)
        prefs.edit().putString(K_CALL, call).apply()
        return call
    }

    var centerHz: Double
        get() = prefs.getFloat(K_CENTER, DEFAULT_CENTER_HZ.toFloat()).toDouble()
        set(v) {
            require(v in CENTER_RANGE) { "Centre frequency must be ${CENTER_RANGE.start.toInt()}-${CENTER_RANGE.endInclusive.toInt()} Hz" }
            prefs.edit().putFloat(K_CENTER, v.toFloat()).apply()
        }

    var sizePreset: SizePreset
        get() = enumOr(prefs.getString(K_SIZE, null), SizePreset.QVGA)
        set(v) = prefs.edit().putString(K_SIZE, v.name).apply()

    var profile: Profile
        get() = enumOr(prefs.getString(K_PROFILE, null), Profile.STANDARD)
        set(v) = prefs.edit().putString(K_PROFILE, v.name).apply()

    var quality: Int
        get() = prefs.getInt(K_QUALITY, DEFAULT_QUALITY).coerceIn(1, 100)
        set(v) {
            require(v in 1..100) { "Quality must be 1-100" }
            prefs.edit().putInt(K_QUALITY, v).apply()
        }

    var redundancyPct: Int
        get() = prefs.getInt(K_REDUNDANCY, DEFAULT_REDUNDANCY).coerceIn(0, 100)
        set(v) {
            require(v in 0..100) { "Redundancy must be 0-100 %" }
            prefs.edit().putInt(K_REDUNDANCY, v).apply()
        }

    var strips: Boolean
        get() = prefs.getBoolean(K_STRIPS, false)
        set(v) = prefs.edit().putBoolean(K_STRIPS, v).apply()

    var stripRows: Int
        get() = prefs.getInt(K_ROWS, DEFAULT_STRIP_ROWS).coerceIn(1, 255)
        set(v) {
            require(v in 1..255) { "Band height must be 1-255 rows" }
            prefs.edit().putInt(K_ROWS, v).apply()
        }

    /** Connected mode: answer incoming calls without asking. */
    var autoAccept: Boolean
        get() = prefs.getBoolean(K_AUTO, false)
        set(v) = prefs.edit().putBoolean(K_AUTO, v).apply()

    /** Connected mode: send a CW ID after each over. */
    var cwId: Boolean
        get() = prefs.getBoolean(K_CWID, true)
        set(v) = prefs.edit().putBoolean(K_CWID, v).apply()

    /** Connected mode: CW ID speed. */
    var cwWpm: Int
        get() = prefs.getInt(K_CWWPM, DEFAULT_CW_WPM).coerceIn(5, 40)
        set(v) {
            require(v in 5..40) { "CW speed must be 5-40 WPM" }
            prefs.edit().putInt(K_CWWPM, v).apply()
        }

    /** Connected mode: the picture family offered on a call, 0 = A (ROBUST..PSK8), 1 = B (FAST..QAM32). */
    var family: Int
        get() = prefs.getInt(K_FAMILY, 1).coerceIn(0, 1)
        set(v) {
            require(v in 0..1) { "Family must be 0 (A) or 1 (B)" }
            prefs.edit().putInt(K_FAMILY, v).apply()
        }

    /** Where the radio's audio comes from and goes to. */
    var audioRoute: AudioRoute
        get() = enumOr(prefs.getString(K_ROUTE, null), AudioRoute.USB)
        set(v) = prefs.edit().putString(K_ROUTE, v.name).apply()

    /** Bluetooth address of the PMR-171 last connected over Bluetooth, or "" if none. */
    var btRadioAddress: String
        get() = prefs.getString(K_BT_ADDR, "") ?: ""
        set(v) = prefs.edit().putString(K_BT_ADDR, v).apply()

    /** Why a transmission must not start, or null if the settings allow it. */
    fun transmitProblem(): String? = transmitProblem(callsign)

    companion object {
        const val DEFAULT_CENTER_HZ = 1500.0
        val CENTER_RANGE = 300.0..2700.0 // as the desktop's tools/settings
        const val DEFAULT_QUALITY = 60
        const val DEFAULT_REDUNDANCY = 25
        const val DEFAULT_STRIP_ROWS = 16

        private const val K_CALL = "callsign"
        private const val K_CENTER = "center_hz"
        private const val K_SIZE = "size"
        private const val K_PROFILE = "profile"
        private const val K_QUALITY = "quality"
        private const val K_REDUNDANCY = "redundancy"
        private const val K_STRIPS = "strips"
        private const val K_ROWS = "strip_rows"
        private const val K_AUTO = "auto_accept"
        private const val K_CWID = "cw_id"
        private const val K_CWWPM = "cw_wpm"
        private const val K_FAMILY = "family"
        private const val K_ROUTE = "audio_route"
        private const val K_BT_ADDR = "bt_radio_address"
        const val DEFAULT_CW_WPM = 20

        private val VALID = Regex("[A-Z0-9/]{1,10}")

        /** Port of link/callsign.py normalize_callsign: strip, upper-case, [A-Z0-9/]{1,10}. */
        fun normalizeCallsign(s: String): String {
            val cleaned = s.trim().uppercase(java.util.Locale.ROOT)
            require(VALID.matches(cleaned)) { "invalid callsign: '$s'" }
            return cleaned
        }

        /** Null if [s] is a valid callsign, else a short reason for the Settings field. */
        fun callsignError(s: String): String? =
            try { normalizeCallsign(s); null } catch (_: IllegalArgumentException) {
                "Letters, digits and / only, 1-10 characters"
            }

        fun transmitProblem(callsign: String): String? =
            if (callsign.isBlank()) "Set your callsign in Settings before transmitting." else null

        private inline fun <reified E : Enum<E>> enumOr(name: String?, default: E): E =
            name?.let { n -> enumValues<E>().firstOrNull { it.name == n } } ?: default
    }
}
