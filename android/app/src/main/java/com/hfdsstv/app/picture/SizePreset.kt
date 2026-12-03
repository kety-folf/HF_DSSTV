package com.hfdsstv.app.picture

/** Target picture size. `box` is (width, height); ORIGINAL keeps the size (capped, see [ImagePrep.MAX_ORIGINAL]). */
enum class SizePreset(val box: Pair<Int, Int>?) {
    SMALL(160 to 120),
    QVGA(320 to 240),
    VGA(640 to 480),
    ORIGINAL(null),
}
