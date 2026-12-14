package com.hfdsstv.app.radio

import android.annotation.SuppressLint
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaRecorder
import android.os.Build
import android.os.SystemClock
import android.util.Log

/** Where the radio's audio comes from and goes to. */
enum class AudioRoute(val label: String) {
    /** The Digirig's or the radio's USB sound card. */
    USB("USB sound card"),
    /** A radio paired with the phone as a Bluetooth headset (HFP, 16 kHz mSBC on most phones). */
    BLUETOOTH("Bluetooth headset"),
}

// The radio's audio is a separate device from the phone's own mic and speaker. Pick it
// explicitly so the app never uses the phone's built-in audio.
object RadioAudio {
    const val RATE = 48000
    private const val TAG = "HF_DSSTV"

    private fun isUsb(d: AudioDeviceInfo) =
        d.type == AudioDeviceInfo.TYPE_USB_DEVICE || d.type == AudioDeviceInfo.TYPE_USB_HEADSET

    private fun isSco(d: AudioDeviceInfo) = d.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO

    fun findInput(am: AudioManager, route: AudioRoute): AudioDeviceInfo? =
        am.getDevices(AudioManager.GET_DEVICES_INPUTS).firstOrNull(if (route == AudioRoute.USB) ::isUsb else ::isSco)

    fun findOutput(am: AudioManager, route: AudioRoute): AudioDeviceInfo? =
        am.getDevices(AudioManager.GET_DEVICES_OUTPUTS).firstOrNull(if (route == AudioRoute.USB) ::isUsb else ::isSco)

    /**
     * Mono 16-bit capture from the radio. Returns null if its input is not present (or, for
     * Bluetooth, the headset link could not be started). [minBufferMs] > 0 enlarges the capture
     * buffer so a slow decode step cannot overrun it. Blocking for Bluetooth (link start):
     * call off the main thread.
     */
    @SuppressLint("MissingPermission") // RECORD_AUDIO is requested by the activity
    fun openCapture(am: AudioManager, route: AudioRoute, minBufferMs: Int = 0): AudioRecord? {
        if (route == AudioRoute.BLUETOOTH && !BluetoothLink.start(am)) return null
        val dev = findInput(am, route) ?: return null
        val minBuf = maxOf(
            AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT),
            (RATE.toLong() * 2 * minBufferMs / 2000).toInt(), // x2 below
        )
        val rec = AudioRecord.Builder()
            // VOICE_RECOGNITION: no echo cancelling, noise suppression or AGC (Android CDD), which
            // would damage the modem signal; MIC on the Bluetooth link may get voice-call processing.
            .setAudioSource(if (route == AudioRoute.USB) MediaRecorder.AudioSource.MIC else MediaRecorder.AudioSource.VOICE_RECOGNITION)
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(RATE)
                    .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                    .build()
            )
            .setBufferSizeInBytes(minBuf * 2)
            .build()
        rec.setPreferredDevice(dev)
        return rec
    }

    /**
     * The transmitter's output. On the Bluetooth route the radio's music (A2DP) link is used when
     * it has one, as FT8CN does for the PMR-171: the headset link is dropped for the over and
     * brought back afterwards so listening goes on. Blocking (link changes): call on the TX thread.
     */
    fun openTx(am: AudioManager, route: AudioRoute, rate: Int): AudioTrackLike? {
        if (route == AudioRoute.BLUETOOTH) {
            val a2dp = am.getDevices(AudioManager.GET_DEVICES_OUTPUTS).firstOrNull(::isA2dp)
            if (a2dp != null) {
                val wasUp = BluetoothLink.isStarted
                BluetoothLink.stop(am)
                val t = buildTrack(rate, AudioAttributes.USAGE_MEDIA, a2dp)
                return AndroidAudioTrack(t) { if (wasUp) BluetoothLink.start(am) }
            }
        }
        return openPlayback(am, route, rate)?.let { AndroidAudioTrack(it) }
    }

    private fun isA2dp(d: AudioDeviceInfo) = d.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP

    /** Mono 16-bit playback to the radio at the given rate. Blocking for Bluetooth (link start). */
    fun openPlayback(am: AudioManager, route: AudioRoute, rate: Int): AudioTrack? {
        if (route == AudioRoute.BLUETOOTH && !BluetoothLink.start(am)) return null
        val dev = findOutput(am, route) ?: return null
        // Voice-call usage is what Android sends over the Bluetooth headset link.
        return buildTrack(rate, if (route == AudioRoute.USB) AudioAttributes.USAGE_MEDIA else AudioAttributes.USAGE_VOICE_COMMUNICATION, dev)
    }

    private fun buildTrack(rate: Int, usage: Int, dev: AudioDeviceInfo): AudioTrack {
        val minBuf = AudioTrack.getMinBufferSize(
            rate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT
        )
        val track = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(usage)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build()
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(rate)
                    .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                    .build()
            )
            .setBufferSizeInBytes(minBuf * 2)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .build()
        track.setPreferredDevice(dev)
        return track
    }

    /** Why the route's audio is missing, for the user. */
    fun missing(route: AudioRoute, output: Boolean): String = when (route) {
        AudioRoute.USB -> if (output) "No USB audio output found."
            else "No USB audio input found. Plug in the Digirig or PMR-171 and allow its USB access."
        AudioRoute.BLUETOOTH -> "No Bluetooth headset audio. Pair the radio with the phone as a headset " +
            "(PMR-171: its \"-BT\" device) and connect it, or set Radio audio to USB in Settings."
    }

    /**
     * The Bluetooth headset (SCO) audio link: Android carries audio to and from a headset only
     * while it is up. Started on first use and kept up until [stop] (route change, app in the
     * background), so RX and TX share it.
     */
    object BluetoothLink {
        @Volatile private var started = false
        val isStarted: Boolean get() = started
        private var startedAt = 0L
        private var oldMode = AudioManager.MODE_NORMAL

        /** True once the link is up (waits up to [WAIT_MS]). Blocking. */
        @Synchronized
        fun start(am: AudioManager): Boolean {
            try {
                if (!started) {
                    if (Build.VERSION.SDK_INT >= 31) {
                        if (am.availableCommunicationDevices.none(::isSco)) return false
                    } else if (!am.isBluetoothScoAvailableOffCall) return false
                    oldMode = am.mode
                    am.mode = AudioManager.MODE_IN_COMMUNICATION
                    if (Build.VERSION.SDK_INT >= 31) {
                        val dev = am.availableCommunicationDevices.firstOrNull(::isSco)
                        if (dev == null || !am.setCommunicationDevice(dev)) {
                            am.mode = oldMode
                            return false
                        }
                    } else {
                        @Suppress("DEPRECATION")
                        am.startBluetoothSco()
                        @Suppress("DEPRECATION")
                        am.isBluetoothScoOn = true
                    }
                    started = true
                    startedAt = SystemClock.elapsedRealtime()
                }
                // The link takes about a second to come up after it is requested.
                val deadline = startedAt + WAIT_MS
                while (!isUp(am) && SystemClock.elapsedRealtime() < deadline) Thread.sleep(50)
                return isUp(am)
            } catch (e: Exception) { // SecurityException on phones that want Bluetooth permission
                Log.w(TAG, "Bluetooth headset audio failed", e)
                stopLocked(am)
                return false
            }
        }

        private fun isUp(am: AudioManager): Boolean =
            if (Build.VERSION.SDK_INT >= 31) am.communicationDevice?.let(::isSco) == true
            // Older Android has no direct check: give the link a second after the request.
            else SystemClock.elapsedRealtime() - startedAt >= OLD_API_SETTLE_MS

        @Synchronized
        fun stop(am: AudioManager) = stopLocked(am)

        private fun stopLocked(am: AudioManager) {
            if (!started) return
            started = false
            try {
                if (Build.VERSION.SDK_INT >= 31) am.clearCommunicationDevice()
                else {
                    @Suppress("DEPRECATION")
                    am.isBluetoothScoOn = false
                    @Suppress("DEPRECATION")
                    am.stopBluetoothSco()
                }
                am.mode = oldMode
            } catch (e: Exception) {
                Log.w(TAG, "Bluetooth headset audio stop failed", e)
            }
        }

        private const val WAIT_MS = 4000L
        private const val OLD_API_SETTLE_MS = 1500L
    }
}
