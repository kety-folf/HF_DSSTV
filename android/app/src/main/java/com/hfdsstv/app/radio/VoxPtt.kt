package com.hfdsstv.app.radio

// No PTT line: the radio's VOX keys it on the transmitted audio (e.g. a radio on Bluetooth
// headset audio with no cable). Keying is a no-op; the radio un-keys when the audio stops,
// so an abort cannot drop the carrier any sooner than the radio's VOX hang time.
class VoxPtt : Ptt {
    @Volatile private var open = false
    override val label = "VOX"
    override val isOpen: Boolean get() = open
    override fun open(onResult: (Boolean) -> Unit) { open = true; onResult(true) }
    override fun setKeyed(on: Boolean) {}
    override fun close() { open = false }
}
