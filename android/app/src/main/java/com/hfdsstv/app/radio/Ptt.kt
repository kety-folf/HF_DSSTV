package com.hfdsstv.app.radio

// A way of keying the transmitter: the Digirig's RTS line, or a CAT command (PMR-171, CI-V).
interface Ptt {
    val label: String
    val isOpen: Boolean
    fun open(onResult: (Boolean) -> Unit)
    fun setKeyed(on: Boolean)
    fun close()
}
