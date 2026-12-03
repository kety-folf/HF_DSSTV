package com.hfdsstv.app.radio

import android.annotation.SuppressLint
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaRecorder

// Digirig audio: the Digirig's USB sound codec is a separate device from the phone's own
// mic and speaker. Pick it explicitly so the app never uses the phone's built-in audio.
object UsbAudio {
    const val RATE = 48000

    private fun isUsb(d: AudioDeviceInfo) =
        d.type == AudioDeviceInfo.TYPE_USB_DEVICE || d.type == AudioDeviceInfo.TYPE_USB_HEADSET

    fun findInput(am: AudioManager): AudioDeviceInfo? =
        am.getDevices(AudioManager.GET_DEVICES_INPUTS).firstOrNull(::isUsb)

    fun findOutput(am: AudioManager): AudioDeviceInfo? =
        am.getDevices(AudioManager.GET_DEVICES_OUTPUTS).firstOrNull(::isUsb)

    // Mono 16-bit capture from the Digirig. Returns null if no USB input is present.
    // [minBufferMs] > 0 enlarges the capture buffer so a slow decode step cannot overrun it.
    @SuppressLint("MissingPermission") // RECORD_AUDIO is requested by the activity
    fun openCapture(am: AudioManager, minBufferMs: Int = 0): AudioRecord? {
        val dev = findInput(am) ?: return null
        val minBuf = maxOf(
            AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT),
            (RATE.toLong() * 2 * minBufferMs / 2000).toInt(), // x2 below
        )
        val rec = AudioRecord.Builder()
            .setAudioSource(MediaRecorder.AudioSource.MIC)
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

    // Mono 16-bit playback to the Digirig at the given rate.
    fun openPlayback(am: AudioManager, rate: Int): AudioTrack? {
        val dev = findOutput(am) ?: return null
        val minBuf = AudioTrack.getMinBufferSize(
            rate, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT
        )
        val track = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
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
}
