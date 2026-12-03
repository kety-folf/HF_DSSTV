package com.hfdsstv.app

import kotlin.math.ceil

/**
 * The longest transmission the app builds. Checked before the build starts, so a slow profile
 * with a big picture never tries to allocate hundreds of MB of audio. The core refuses the same
 * limit (`api::MAX_AIRTIME_S` in Rust), so a missing estimate cannot get past it either.
 */
object AirtimeCap {
    /** 20 minutes of frames (57.6 M samples at 48 kHz). Keep equal to `api::MAX_AIRTIME_S`. */
    const val MAX_AIRTIME_S = 20.0 * 60.0

    fun isOver(airtimeS: Double?): Boolean = airtimeS != null && airtimeS > MAX_AIRTIME_S

    /** The message for the user if [airtimeS] is over the cap, else null (also when unknown). */
    fun problem(airtimeS: Double?): String? =
        if (!isOver(airtimeS)) null
        else "Too long on air (${ceil(airtimeS!! / 60.0).toInt()} min, at most ${(MAX_AIRTIME_S / 60).toInt()} min): " +
            "use a faster profile or a smaller size."
}
