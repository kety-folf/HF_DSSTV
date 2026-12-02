package com.hfdsstv.app

import android.app.Activity
import android.os.Bundle
import android.widget.TextView

/** Placeholder: proves libhfcore loads. Replaced by the Compose UI in Task 13. */
class MainActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val text = try {
            val s = HfCore.estimateAirtime(intArrayOf(4000), 1, 25)
            "hfcore loaded: 4000 bytes, STANDARD, 25 % redundancy = %.1f s on air".format(s)
        } catch (t: Throwable) {
            "hfcore failed: $t"
        }
        setContentView(TextView(this).apply { this.text = text; textSize = 18f; setPadding(32, 64, 32, 32) })
    }
}
