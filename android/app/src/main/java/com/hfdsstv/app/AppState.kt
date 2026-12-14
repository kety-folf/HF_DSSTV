package com.hfdsstv.app

import android.app.Application
import android.graphics.Bitmap
import android.media.AudioManager
import android.net.Uri
import android.util.Log
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.hfdsstv.app.picture.ImagePrep
import com.hfdsstv.app.picture.SizePreset
import com.hfdsstv.app.picture.StripEncoder
import com.hfdsstv.app.radio.AudioRecordSource
import com.hfdsstv.app.radio.ListenState
import com.hfdsstv.app.radio.PttCrashGuard
import com.hfdsstv.app.radio.RadioLink
import com.hfdsstv.app.radio.ArqCore
import com.hfdsstv.app.radio.ConnectedController
import com.hfdsstv.app.radio.ReceiveController
import com.hfdsstv.app.ui.ConnectedPrefs
import com.hfdsstv.app.ui.connectedCallProblem
import org.json.JSONObject
import com.hfdsstv.app.radio.RxCore
import com.hfdsstv.app.radio.TransmitController
import com.hfdsstv.app.radio.TxClock
import com.hfdsstv.app.radio.TxResult
import com.hfdsstv.app.radio.TxState
import com.hfdsstv.app.radio.AudioRoute
import com.hfdsstv.app.radio.RadioAudio
import com.hfdsstv.app.store.PictureStore
import com.hfdsstv.app.store.Profile
import com.hfdsstv.app.store.Settings
import com.hfdsstv.app.store.StoredPicture
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.util.concurrent.Executors

/** Send tab choices (start from the Settings defaults). */
data class SendOptions(
    val preset: SizePreset,
    val profile: Profile,
    val quality: Int,
    val redundancyPct: Int,
    val strips: Boolean,
    val stripRows: Int,
)

/** What will be sent: the prepared picture and its WebP part(s). */
data class SendPlan(
    val preview: Bitmap,
    val width: Int,
    val height: Int,
    /** One WebP, or the band WebPs top to bottom. */
    val parts: List<ByteArray>,
    /** 0 = whole picture. */
    val stripRows: Int,
    val bytes: Int,
    val airtimeS: Double?,
)

data class SendUi(
    val source: Uri? = null,
    val preparing: Boolean = false,
    val plan: SendPlan? = null,
    val error: String? = null,
)

/**
 * Everything the screens show and do. Threads: "rx" (ReceiveController), "tx" (build + play),
 * "store" (PNG writes), "radio-io" (USB serial status); the main thread only draws.
 */
class AppState(app: Application) : AndroidViewModel(app) {
    val settings = Settings(app)
    val store = PictureStore(File(app.filesDir, "received"))
    val link = RadioLink(app)
    private val audio = app.getSystemService(AudioManager::class.java)
    private val storeExecutor = Executors.newSingleThreadExecutor { r -> Thread(r, "store").apply { isDaemon = true } }
    private val txExecutor = Executors.newSingleThreadExecutor { r -> Thread(r, "tx").apply { isDaemon = true } }

    private val _message = MutableStateFlow<String?>(null)
    /** One-shot user message (snackbar); cleared by [messageShown]. */
    val message: StateFlow<String?> = _message.asStateFlow()

    val rx = ReceiveController(
        core = RxCore.Native,
        openSource = { RadioAudio.openCapture(audio, settings.audioRoute, minBufferMs = 1000)?.let(::AudioRecordSource) },
        store = store,
        centerHz = { settings.centerHz },
        storeExecutor = storeExecutor,
        modeCheck = link::modeProblem,
        onMessage = ::post,
    )

    val tx = TransmitController(
        ptt = { link.ptt },
        audioOut = { rate -> RadioAudio.openTx(audio, settings.audioRoute, rate) },
        clock = TxClock.System,
        modeCheck = link::modeProblem,
    )

    /** Connected mode: one call to one station. Its PTT goes only through [tx]. */
    val connected = ConnectedController(
        core = ArqCore.Native,
        rx = rx,
        tx = tx,
        onReceived = { r -> storeExecutor.execute { saveConnected(r) } },
        onStatus = ::post,
        config = ::connectedConfigJson,
    )

    private fun connectedConfigJson(): String = JSONObject()
        .put("myCall", settings.callsign)
        .put("autoAccept", settings.autoAccept)
        .put("cwId", settings.cwId)
        .put("cwWpm", settings.cwWpm)
        .put("txLevel", TX_PEAK)
        .put("centerHz", settings.centerHz)
        .put("rate", RadioAudio.RATE)
        .toString()

    /** Saves a picture finished in a connected session (store thread). */
    private fun saveConnected(r: com.hfdsstv.app.ArqCommand.Received) {
        if (r.header.stripCount > 0) {
            post("A striped connected picture was received; striped saves are not supported yet.")
            return
        }
        try {
            val profile = Profile.entries.firstOrNull { it.id == r.header.profileId }?.name ?: "UNKNOWN"
            store.saveWhole(r.header.fromCall, r.header.transferId, r.webp, null, profile)
            viewModelScope.launch { reloadGallery() }
        } catch (e: Exception) {
            Log.e("HF_DSSTV", "saving a connected picture failed", e)
            post("Could not save the received picture: ${e.message}")
        }
    }

    private val _callsign = MutableStateFlow(settings.callsign)
    val callsign: StateFlow<String> = _callsign.asStateFlow()

    /** A paired radio to pick for Bluetooth CAT (name, address), shown as a dialog; null = none. */
    private val _btChoices = MutableStateFlow<List<Pair<String, String>>?>(null)
    val btChoices: StateFlow<List<Pair<String, String>>?> = _btChoices.asStateFlow()

    private val _audioRoute = MutableStateFlow(settings.audioRoute)
    val audioRoute: StateFlow<AudioRoute> = _audioRoute.asStateFlow()

    private val _centerHz = MutableStateFlow(settings.centerHz)
    val centerHz: StateFlow<Double> = _centerHz.asStateFlow()

    private val _gallery = MutableStateFlow<List<StoredPicture>>(emptyList())
    val gallery: StateFlow<List<StoredPicture>> = _gallery.asStateFlow()

    private val _sendOptions = MutableStateFlow(defaultsFromSettings())
    val sendOptions: StateFlow<SendOptions> = _sendOptions.asStateFlow()

    private val _send = MutableStateFlow(SendUi())
    val send: StateFlow<SendUi> = _send.asStateFlow()

    /** Keep the screen on while listening or transmitting (screen-on only, no background work). */
    val keepScreenOn: StateFlow<Boolean> = combine(rx.state, tx.state, tx.busyState) { r, t, busy ->
        r != ListenState.OFF || busy || t is TxState.Building || t is TxState.Keying || t is TxState.OnAir
    }.stateIn(viewModelScope, SharingStarted.Eagerly, false)

    private var prepareJob: Job? = null
    /** The last loaded source picture, keyed by its Uri (a stale load never replaces a newer pick). */
    @Volatile private var sourceCache: Pair<Uri, Bitmap>? = null

    /** Crash backstop: an uncaught exception anywhere first tries to un-key the radio. */
    private val emergencyUnkey: () -> Unit = { link.emergencyUnkey() }

    init {
        PttCrashGuard.register(emergencyUnkey)
        rx.missingInput = { RadioAudio.missing(settings.audioRoute, output = false) }
        tx.missingOutput = { RadioAudio.missing(settings.audioRoute, output = true) }
        link.onMessage = ::post
        link.onLost = {
            // The Bluetooth CAT link dropped: never leave a send going with no PTT control.
            if (tx.isBusy) tx.abort()
            connected.stop(if (connected.session.value != null) "Radio link lost: connected call ended." else "")
        }
        link.onDetach = {
            // A USB device went: never leave PTT keyed, and never fall back to the phone's own mic.
            if (tx.isBusy) {
                tx.abort()
                post("USB device unplugged: transmission aborted.")
            }
            connected.stop(if (connected.session.value != null) "USB device unplugged: connected call ended." else "")
            if (rx.isListening) {
                rx.stop()
                post("USB device unplugged: listening stopped.")
            }
        }
        viewModelScope.launch { rx.galleryVersion.collect { reloadGallery() } }
    }

    fun post(msg: String) {
        Log.i("HF_DSSTV", msg)
        _message.value = msg
    }

    fun messageShown() { _message.value = null }

    // ---- receive ----

    fun toggleListen() {
        if (rx.isListening) {
            connected.release("Connected call ended: listening stopped.")
            rx.stop()
        } else if (tx.isBusy) {
            post("Wait for the transmission to finish.")
        } else {
            rx.start()
            connected.listen()?.let(::post) // incoming connected calls are heard while listening
        }
    }

    fun deletePicture(p: StoredPicture) {
        viewModelScope.launch(Dispatchers.IO) {
            if (!store.delete(p)) post("Could not delete ${p.png.name}")
            reloadGallery()
        }
    }

    private suspend fun reloadGallery() {
        _gallery.value = withContext(Dispatchers.IO) { store.list() }
    }

    // ---- send ----

    private fun defaultsFromSettings() = SendOptions(
        settings.sizePreset, settings.profile, settings.quality, settings.redundancyPct,
        settings.strips, settings.stripRows,
    )

    fun pickPicture(uri: Uri) {
        _send.value = _send.value.copy(source = uri, plan = null)
        replan()
    }

    fun setSendOptions(o: SendOptions) {
        val old = _sendOptions.value
        _sendOptions.value = o
        if (o.preset != old.preset || o.quality != old.quality || o.strips != old.strips || o.stripRows != old.stripRows) {
            replan()
        } else if (o.profile != old.profile || o.redundancyPct != old.redundancyPct) {
            val plan = _send.value.plan ?: return
            _send.value = _send.value.copy(plan = plan.copy(airtimeS = airtime(plan.parts, o)))
        }
    }

    /** Re-prepares the picture off the main thread (decode, fit, WebP or bands). */
    private fun replan() {
        val uri = _send.value.source ?: return
        val o = _sendOptions.value
        prepareJob?.cancel()
        _send.value = _send.value.copy(preparing = true, error = null)
        prepareJob = viewModelScope.launch {
            try {
                val plan = withContext(Dispatchers.Default) {
                    val cached = sourceCache
                    val src = if (cached != null && cached.first == uri) cached.second
                    else ImagePrep.load(getApplication(), uri).also { if (_send.value.source == uri) sourceCache = uri to it }
                    val prepared = ImagePrep.prepare(src, o.preset)
                    val parts = if (o.strips) {
                        val count = StripEncoder.stripCount(prepared.height, o.stripRows)
                        require(count <= 255) {
                            "$count bands is too many (max 255): use taller bands or a smaller size."
                        }
                        StripEncoder.encode(prepared, o.quality, o.stripRows)
                    } else {
                        listOf(ImagePrep.webp(prepared, o.quality))
                    }
                    SendPlan(
                        prepared, prepared.width, prepared.height, parts, if (o.strips) o.stripRows else 0,
                        parts.sumOf { it.size }, airtime(parts, o),
                    )
                }
                if (_send.value.source != uri) return@launch // the user picked another picture meanwhile
                _send.value = _send.value.copy(preparing = false, plan = plan, error = null)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) { // incl. OutOfMemoryError on a huge photo
                Log.e("HF_DSSTV", "prepare failed", e)
                if (_send.value.source != uri) return@launch
                _send.value = _send.value.copy(preparing = false, plan = null, error = e.message ?: e.toString())
            }
        }
    }

    private fun airtime(parts: List<ByteArray>, o: SendOptions): Double? = try {
        HfCore.estimateAirtime(IntArray(parts.size) { parts[it].size }, o.profile.id, o.redundancyPct)
    } catch (e: Throwable) {
        Log.e("HF_DSSTV", "estimateAirtime failed", e)
        null
    }

    /** Builds the transmission on the tx thread and plays it with PTT keyed; RX pauses meanwhile. */
    fun transmit() {
        settings.transmitProblem()?.let { post(it); return }
        if (link.ptt == null) { post("Connect the radio first (tap the radio chip)."); return }
        val plan = _send.value.plan ?: run { post("Choose a picture first."); return }
        if (_send.value.preparing) { post("Still preparing the picture."); return }
        // Before any build: a slow profile with a big picture would need hundreds of MB of audio.
        AirtimeCap.problem(plan.airtimeS)?.let { post(it); return }
        val o = _sendOptions.value
        val call = settings.callsign
        val center = settings.centerHz
        if (!tx.begin()) { post("Already transmitting."); return }
        try {
            txExecutor.execute { buildAndSend(plan, o, call, center) }
        } catch (e: java.util.concurrent.RejectedExecutionException) {
            tx.fail("Could not start the transmission: ${e.message}")
        }
    }

    private fun buildAndSend(plan: SendPlan, o: SendOptions, call: String, center: Double) {
        run {
            val pcm = try {
                HfCore.buildBroadcast(
                    plan.parts.toTypedArray(), call, o.profile.id, plan.width, plan.height,
                    plan.stripRows, o.redundancyPct, center, RadioAudio.RATE,
                )
            } catch (e: Throwable) {
                Log.e("HF_DSSTV", "buildBroadcast failed", e)
                tx.fail("Could not build the transmission: ${e.message}")
                return
            }
            if (tx.isAborted) { tx.fail(TransmitController.ABORTED); return }
            rx.pause() // our own audio is not decoded; the receiver handle is kept
            try {
                // afterBegin: this send owns the claim begin() made, so no other over can take it
                if (tx.send(pcm, RadioAudio.RATE, afterBegin = true) == TxResult.NOT_STARTED) {
                    tx.fail("The transmission was not started.")
                }
            } finally {
                rx.resume()
            }
        }
    }

    fun abortTransmit() = tx.abort()

    /**
     * Places a connected call to [typed] with the picture on the Send tab, and starts listening
     * (the caller must hear the Accept). Returns the problem shown to the operator, or null.
     */
    fun placeConnectedCall(typed: String): String? {
        val problem = connectedCallProblem(settings.callsign, typed)
            ?: settings.transmitProblem()
            ?: if (link.ptt == null) "Connect the radio first (tap the radio chip)." else null
        if (problem != null) { post(problem); return problem }
        val plan = _send.value.plan ?: run { post("Choose a picture first."); return "Choose a picture first." }
        if (_sendOptions.value.strips) {
            val msg = "Connected calls send one whole picture: turn strips off."
            post(msg)
            return msg
        }
        val err = connected.connect(
            Settings.normalizeCallsign(typed), plan.parts.first(), plan.width, plan.height, settings.family,
        )
        if (err != null) post(err) else if (!rx.isListening) rx.start()
        return err
    }

    fun acceptIncoming() = connected.accept()

    fun declineIncoming() = connected.decline()

    fun abortConnected() = connected.abort()

    private fun readConnectedPrefs() = ConnectedPrefs(settings.autoAccept, settings.cwId, settings.cwWpm, settings.family)

    private val _connectedPrefs = MutableStateFlow(readConnectedPrefs())
    /** Connected-call settings (auto-accept, CW ID, CW speed, family). */
    val connectedPrefs: StateFlow<ConnectedPrefs> = _connectedPrefs.asStateFlow()

    /** Saves the connected-call settings; values are clamped to the Settings ranges. */
    fun saveConnectedPrefs(p: ConnectedPrefs) {
        settings.autoAccept = p.autoAccept
        settings.cwId = p.cwId
        settings.cwWpm = p.cwWpm.coerceIn(5, 40)
        settings.family = p.family.coerceIn(0, 1)
        _connectedPrefs.value = readConnectedPrefs()
        connected.refreshIfIdle(rx.isListening) // auto-accept and CW ID are driver config
    }

    // ---- settings ----

    /** Returns an error message, or null if saved. */
    fun saveCallsign(raw: String): String? = try {
        _callsign.value = settings.setCallsign(raw)
        connected.refreshIfIdle(rx.isListening) // the driver answers to the new callsign
        null
    } catch (e: IllegalArgumentException) {
        Settings.callsignError(raw)
    }

    fun saveCenterHz(hz: Double): String? = try {
        if (hz in Settings.CENTER_RANGE) coreCenterProblem(hz)?.let { return it }
        settings.centerHz = hz
        _centerHz.value = hz
        connected.refreshIfIdle(rx.isListening)
        if (rx.isListening) post("New centre frequency is used the next time you start listening.")
        null
    } catch (e: IllegalArgumentException) {
        e.message
    }

    /**
     * Asks the core whether [hz] is a usable centre (the carriers must fit; `ofdm_tx::bins` is
     * the authority), so a bad value is refused here and not at listen/transmit time. Probes with
     * a throwaway 8 kHz receiver (no resampler; cheap) through the existing JNI surface.
     */
    private fun coreCenterProblem(hz: Double): String? {
        val h = try {
            HfCore.rxNew(8000, hz)
        } catch (e: IllegalArgumentException) {
            return "The modem cannot use $hz Hz as its centre: ${e.message}"
        } catch (e: Throwable) {
            Log.e("HF_DSSTV", "centre check failed", e)
            return null // the Settings range check still applies
        }
        try { HfCore.rxFree(h) } catch (_: Throwable) {}
        return null
    }

    private val _defaults = MutableStateFlow(defaultsFromSettings())
    /** The Send defaults stored in Settings. */
    val defaults: StateFlow<SendOptions> = _defaults.asStateFlow()

    fun saveDefaults(o: SendOptions) {
        _defaults.value = o
        settings.sizePreset = o.preset
        settings.profile = o.profile
        settings.quality = o.quality
        settings.redundancyPct = o.redundancyPct
        settings.strips = o.strips
        settings.stripRows = o.stripRows
        // The Send tab keeps this session's choices (and is never re-encoded mid-transmission);
        // new defaults apply from the next app start.
    }

    // ---- radio link (not while transmitting: PTT must stay under the transmitter's control) ----

    fun connectDigirig() { if (refuseDuringTx()) return; link.connectDigirig() }
    fun connectPmr171() { if (refuseDuringTx()) return; link.connectPmr171() }
    fun connectCiv(radio: com.hfdsstv.app.radio.CivRadio) { if (refuseDuringTx()) return; link.connectCiv(radio) }
    /** Switches the radio audio between the USB sound card and a Bluetooth headset link. */
    fun saveAudioRoute(r: AudioRoute) {
        if (r == settings.audioRoute || refuseDuringTx()) return
        settings.audioRoute = r
        _audioRoute.value = r
        if (r != AudioRoute.BLUETOOTH) txExecutor.execute { RadioAudio.BluetoothLink.stop(audio) }
        if (rx.isListening) post("The new radio audio is used the next time you start listening.")
    }

    /**
     * PMR-171 CAT over Bluetooth serial. Connects to the radio used last time if it is still
     * paired, or the only paired candidate; otherwise asks which ([btChoices]). The caller has
     * the Bluetooth permission (Android 12+).
     */
    fun connectPmr171Bluetooth() {
        if (refuseDuringTx()) return
        val radios = com.hfdsstv.app.radio.BluetoothCatPort.pairedRadios(getApplication())
        if (radios.isEmpty()) {
            post("No paired Bluetooth radio found. Pair the PMR-171 in Android's Bluetooth settings first.")
            return
        }
        val last = radios.firstOrNull { it.address == settings.btRadioAddress }
        when {
            last != null -> connectPmr171Bluetooth(last.address)
            radios.size == 1 -> connectPmr171Bluetooth(radios[0].address)
            else -> _btChoices.value = radios.map { btName(it) to it.address }
        }
    }

    @android.annotation.SuppressLint("MissingPermission") // checked by the caller
    private fun btName(d: android.bluetooth.BluetoothDevice): String =
        try { d.name } catch (_: SecurityException) { null } ?: d.address

    fun connectPmr171Bluetooth(address: String) {
        _btChoices.value = null
        if (refuseDuringTx()) return
        settings.btRadioAddress = address
        link.connectPmr171Bluetooth(address)
    }

    fun dismissBtChoices() { _btChoices.value = null }

    fun connectVox() { if (refuseDuringTx()) return; link.connectVox() }
    fun disconnect() { if (refuseDuringTx()) return; link.disconnect() }

    private fun refuseDuringTx(): Boolean {
        if (!tx.isBusy) return false
        post("Wait for the transmission to finish (or abort it) before changing the radio link.")
        return true
    }

    // ---- lifecycle ----

    /** App left the foreground: abort any transmission (PTT released) and stop listening. */
    fun onStop() {
        tx.abort()
        txExecutor.execute { RadioAudio.BluetoothLink.stop(audio) } // after the aborted send ends
        connected.stop(if (connected.session.value != null) "Connected call ended: the app left the foreground." else "")
        if (rx.isListening) {
            rx.stop()
            // e.g. the photo picker or Share covers the app: say so, it is shown on return.
            post("Listening stopped while the app was in the background. Tap Listen to start again.")
        }
    }

    override fun onCleared() {
        tx.abort()
        connected.stop("")
        connected.close() // its connected-tx thread
        tx.close() // the release queued by abort() still runs; then the ptt-release thread can go
        rx.stop()
        txExecutor.execute { RadioAudio.BluetoothLink.stop(audio) }
        PttCrashGuard.unregister(emergencyUnkey)
        link.shutdown()
        txExecutor.shutdown()
        storeExecutor.shutdown()
    }

    companion object {
        /**
         * Peak level of connected-mode overs: the same as broadcasts (`hfcore::api::PEAK`), so both
         * kinds of transmission drive the radio equally. Set the drive with the radio or USB level.
         */
        const val TX_PEAK = 0.9
    }
}
