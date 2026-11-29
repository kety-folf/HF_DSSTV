package com.hfdsstv.poc

import android.Manifest
import android.app.Activity
import android.content.pm.PackageManager
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.os.Bundle
import android.widget.Button
import android.widget.TextView
import com.chaquo.python.PyObject
import com.chaquo.python.Python
import com.chaquo.python.android.AndroidPlatform
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder

// Proof of concept: Digirig PTT over USB serial, Digirig audio in and out through
// Android's USB audio devices, and the desktop modem's Python receiver.
class MainActivity : Activity() {
    private lateinit var output: TextView
    private lateinit var ptt: DigirigPtt
    private lateinit var audioManager: AudioManager
    private lateinit var bridge: PyObject

    @Volatile private var listening = false
    @Volatile private var transmitting = false
    private var listenThread: Thread? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (!Python.isStarted()) Python.start(AndroidPlatform(this))
        setContentView(R.layout.activity_main)

        output = findViewById(R.id.output)
        ptt = DigirigPtt(this)
        audioManager = getSystemService(AUDIO_SERVICE) as AudioManager
        bridge = Python.getInstance().getModule("hf_bridge")

        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 1)
        }

        findViewById<Button>(R.id.connect).setOnClickListener {
            say("Requesting Digirig serial permission...")
            ptt.open { ok -> say(if (ok) "Digirig PTT ready." else "No Digirig serial port found, or permission denied.") }
        }
        findViewById<Button>(R.id.listen).setOnClickListener {
            if (listening) stopListening() else startListening()
        }
        findViewById<Button>(R.id.transmit).setOnClickListener { transmitSampleFile() }
        findViewById<Button>(R.id.decode).setOnClickListener { decodeSampleFile() }
    }

    override fun onDestroy() {
        stopListening()
        ptt.close()
        super.onDestroy()
    }

    private fun say(text: String) = runOnUiThread { output.text = text }

    // ---- Receive: Digirig USB audio -> Python live receiver ----

    private fun startListening() {
        val rec = UsbAudio.openCapture(audioManager)
        if (rec == null) {
            say("No USB audio input found. Plug the Digirig in and check its USB permission.")
            return
        }
        listening = true
        listenThread = Thread {
            val rx = bridge.callAttr("LiveReceiver", UsbAudio.RATE)
            val block = ShortArray(4800) // 0.1 s at 48 kHz
            rec.startRecording()
            say("Listening on the Digirig input...")
            while (listening) {
                val n = rec.read(block, 0, block.size)
                if (n <= 0) continue
                val bytes = ByteBuffer.allocate(n * 2).order(ByteOrder.LITTLE_ENDIAN)
                for (i in 0 until n) bytes.putShort(block[i])
                val frames = rx.callAttr("feed_pcm16", bytes.array()).asList()
                if (frames.isNotEmpty()) {
                    val snrs = frames.joinToString { it.toString() }
                    say("Frames decoded so far: $snrs")
                }
            }
            rec.stop()
            rec.release()
        }.also { it.start() }
        findViewById<Button>(R.id.listen).text = "Stop listening"
    }

    private fun stopListening() {
        listening = false
        listenThread?.join(2000)
        listenThread = null
        findViewById<Button>(R.id.listen).text = "Listen on Digirig"
    }

    // ---- Transmit: WAV -> Digirig USB audio, with PTT keyed around it ----

    private fun transmitSampleFile() {
        if (transmitting) return
        if (!ptt.isOpen) {
            say("Connect the Digirig first.")
            return
        }
        val file = File(getExternalFilesDir(null), "sample_tx.wav")
        if (!file.exists()) {
            say("Put sample_tx.wav (mono 16-bit, made on the desktop) in the app's external files folder.")
            return
        }
        // Receiving stops while we key up, so our own audio is not decoded.
        val wasListening = listening
        if (wasListening) stopListening()
        transmitting = true
        Thread {
            try {
                val info = bridge.callAttr("tx_wav_pcm16", file.absolutePath)
                val rate = info.get("rate")!!.toInt()
                val pcm = info.get("pcm")!!.toJava(ByteArray::class.java)
                val track: AudioTrack? = UsbAudio.openPlayback(audioManager, rate)
                if (track == null) {
                    say("No USB audio output found.")
                    return@Thread
                }
                say("Transmitting...")
                ptt.setKeyed(true)
                Thread.sleep(300) // let the radio key up before audio starts
                track.play()
                track.write(pcm, 0, pcm.size) // blocks until the audio has been queued
                Thread.sleep(300) // let the tail play out before unkeying
                track.stop()
                track.release()
                say("Transmit done.")
            } catch (e: Exception) {
                say("Transmit error: ${e.message}")
            } finally {
                ptt.setKeyed(false)
                transmitting = false
                if (wasListening) runOnUiThread { startListening() }
            }
        }.start()
    }

    // ---- Decode a saved WAV (from the file picker-free workflow) ----

    private fun decodeSampleFile() {
        val file = File(getExternalFilesDir(null), "sample.wav")
        say("Decoding...")
        Thread {
            val text = try {
                val frames = bridge.callAttr("decode_wav", file.absolutePath).asList()
                "Frames decoded: ${frames.size}\n${frames.joinToString("\n")}"
            } catch (e: Exception) {
                "Error: ${e.message}"
            }
            say(text)
        }.start()
    }
}
