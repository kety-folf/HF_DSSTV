package com.hfdsstv.app.ui

/**
 * How the Receive tab is arranged, from the window size (not "is it a tablet"):
 * - [UPRIGHT]: compact width (phone upright): pictures only; waterfall and constellation on the Signal tab.
 * - [SIDEWAYS]: compact height (< 480 dp, phone sideways): constellation beside the picture, no waterfall.
 * - [LARGE]: expanded width (>= 840 dp), or >= 600 dp wide with >= 480 dp height (tablet, open
 *   foldable): waterfall and constellation stacked on the left (~40 %), picture on the right.
 * The Signal tab exists in every layout.
 */
enum class ReceiveLayout {
    UPRIGHT, SIDEWAYS, LARGE;

    companion object {
        const val COMPACT_HEIGHT_DP = 480
        const val MEDIUM_WIDTH_DP = 600
        const val EXPANDED_WIDTH_DP = 840

        fun choose(widthDp: Int, heightDp: Int): ReceiveLayout = when {
            heightDp < COMPACT_HEIGHT_DP -> SIDEWAYS
            widthDp >= EXPANDED_WIDTH_DP -> LARGE
            widthDp >= MEDIUM_WIDTH_DP -> LARGE // height >= 480 here
            else -> UPRIGHT
        }
    }
}
