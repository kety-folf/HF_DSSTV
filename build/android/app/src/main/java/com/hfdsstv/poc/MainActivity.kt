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

// Proof of concept: PTT from a Digirig (RTS) or a PMR-171 (CAT over its USB port), audio in
// and out through Android's USB audio device (the Digirig's or the PMR-171's own sound card),
// and the desktop modem's Python receiver.
class MainActivity : Activity() {
    private lateinit var output: TextView
    private var ptt: Ptt? = null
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
        audioManager = getSystemService(AUDIO_SERVICE) as AudioManager
        bridge = Python.getInstance().getModule("hf_bridge")

        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 1)
        }

        findViewById<Button>(R.id.connect).setOnClickListener { connect(DigirigPtt(this)) }
        findViewById<Button>(R.id.connect_pmr171).setOnClickListener { connect(Pmr171Ptt(this)) }
        findViewById<Button>(R.id.listen).setOnClickListener {
            if (listening) stopListening() else startListening()
        }
        findViewById<Button>(R.id.transmit).setOnClickListener { transmitSampleFile() }
        findViewById<Button>(R.id.decode).setOnClickListener { decodeSampleFile() }
    }

    override fun onDestroy() {
        stopListening()
        try { ptt?.close() } catch (_: Exception) {}
        super.onDestroy()
    }

    private fun say(text: String) = runOnUiThread { output.text = text }

    // Why the radio's mode stops RX/TX, or null if it is USB/LSB or cannot be checked
    // (the Digirig has no CAT here, so set that radio's mode by hand).
    private fun modeProblem(): String? {
        val pmr = ptt as? Pmr171Ptt ?: return null
        val code = pmr.readMode() ?: return "Could not read the PMR-171's mode. Check the USB cable."
        return if (Pmr171Ptt.isSideband(code)) null
        else "The PMR-171 is in ${Pmr171Ptt.modeName(code)} mode. Set it to USB or LSB first."
    }

    private fun connect(next: Ptt) {
        if (transmitting) {
            say("Wait for the transmission to finish.")
            return
        }
        try { ptt?.close() } catch (_: Exception) {}
        ptt = null
        say("Requesting ${next.label} USB permission...")
        try {
            next.open { ok ->
                if (ok) ptt = next
                say(if (ok) "${next.label} PTT ready." else "No ${next.label} USB serial port found, or permission denied.")
            }
        } catch (e: Exception) {
            say("Could not open the ${next.label}: ${e.message}")
        }
    }

    // ---- Receive: Digirig USB audio -> Python live receiver ----

    private fun startListening() {
        val rec = UsbAudio.openCapture(audioManager)
        if (rec == null) {
            say("No USB audio input found. Plug the Digirig or PMR-171 in and check its USB permission.")
            return
        }
        listening = true
        listenThread = Thread {
            val problem = modeProblem()
            if (problem != null) {
                say(problem)
                listening = false
                rec.release()
                runOnUiThread { findViewById<Button>(R.id.listen).text = "Listen" }
                return@Thread
            }
            val rx = bridge.callAttr("LiveReceiver", UsbAudio.RATE)
            val block = ShortArray(4800) // 0.1 s at 48 kHz
            rec.startRecording()
            say("Listening on the USB audio input...")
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
        findViewById<Button>(R.id.listen).text = "Listen"
    }

    // ---- Transmit: WAV -> Digirig USB audio, with PTT keyed around it ----

    private fun transmitSampleFile() {
        if (transmitting) return
        val key = ptt
        if (key == null || !key.isOpen) {
            say("Connect the Digirig or the PMR-171 first.")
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
                val problem = modeProblem()
                if (problem != null) {
                    say(problem)
                    return@Thread
                }
                val info = bridge.callAttr("tx_wav_pcm16", file.absolutePath)
                // PyObject.get() reads attributes; a Python dict needs __getitem__.
                val rate = info.callAttr("__getitem__", "rate").toInt()
                val pcm = info.callAttr("__getitem__", "pcm").toJava(ByteArray::class.java)
                val track: AudioTrack? = UsbAudio.openPlayback(audioManager, rate)
                if (track == null) {
                    say("No USB audio output found.")
                    return@Thread
                }
                say("Transmitting with ${key.label} PTT...")
                key.setKeyed(true)
                Thread.sleep(300) // let the radio key up before audio starts
                track.play()
                track.write(pcm, 0, pcm.size) // blocks until the audio has been queued
                Thread.sleep(300) // let the tail play out before unkeying
                track.stop()
                track.release()
                say("Transmit done.")
            } catch (e: Exception) {
                android.util.Log.e("HF_DSSTV", "transmit failed", e)
                say("Transmit error: ${e.javaClass.simpleName}: ${e.message}")
            } finally {
                try { key.setKeyed(false) } catch (e: Exception) {
                    say("Could not release PTT (${e.message}). Un-key the radio by hand.")
                }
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
