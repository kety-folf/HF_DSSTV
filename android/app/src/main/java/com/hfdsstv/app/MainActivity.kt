package com.hfdsstv.app

import android.Manifest
import android.content.pm.PackageManager
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.TextButton
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import com.hfdsstv.app.store.StoredPicture
import com.hfdsstv.app.ui.HfTheme
import com.hfdsstv.app.ui.CHIP_LINGER_MS
import com.hfdsstv.app.ui.pendingSecondsLeft
import com.hfdsstv.app.ui.abortVisible
import com.hfdsstv.app.ui.connectionChip
import com.hfdsstv.app.ui.incomingCallText
import com.hfdsstv.app.ui.PictureViewer
import com.hfdsstv.app.ui.ReceiveLayout
import com.hfdsstv.app.ui.ReceiveScreen
import com.hfdsstv.app.ui.SendScreen
import com.hfdsstv.app.ui.SettingsScreen
import com.hfdsstv.app.ui.SignalFeed
import com.hfdsstv.app.ui.SignalScreen
import com.hfdsstv.app.ui.StatusBar
import kotlinx.coroutines.launch

/**
 * Single activity. Screen-on only: the screen is kept on while listening or transmitting, and
 * leaving the foreground (onStop) aborts a transmission (PTT released) and stops listening.
 */
class MainActivity : ComponentActivity() {
    private val state: AppState by viewModels()

    private val askMic = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) state.toggleListen()
        else state.post("Microphone permission is needed to read the radio's audio input.")
    }

    private val askBluetooth = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) state.connectPmr171Bluetooth()
        else state.post("Bluetooth permission is needed to connect to the PMR-171 over Bluetooth.")
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                state.keepScreenOn.collect { on ->
                    if (on) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                }
            }
        }
        setContent { HfTheme { App(state, ::listen, ::connectBluetooth) } }
    }

    private fun listen() {
        if (state.rx.isListening ||
            ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        ) {
            state.toggleListen()
        } else {
            askMic.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    private fun connectBluetooth() {
        if (android.os.Build.VERSION.SDK_INT < 31 ||
            ContextCompat.checkSelfPermission(this, Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED
        ) {
            state.connectPmr171Bluetooth()
        } else {
            askBluetooth.launch(Manifest.permission.BLUETOOTH_CONNECT)
        }
    }

    override fun onStop() {
        // Rotation does not recreate the activity (configChanges in the manifest), but be safe.
        if (!isChangingConfigurations) state.onStop()
        super.onStop()
    }

    override fun onDestroy() {
        state.abortTransmit() // PTT released; the ViewModel closes the link when cleared
        super.onDestroy()
    }
}

private enum class Tab(val label: String) { RECEIVE("Receive"), SIGNAL("Signal"), SEND("Send"), SETTINGS("Settings") }

@Composable
private fun App(state: AppState, onListen: () -> Unit, onConnectBluetooth: () -> Unit) {
    val link by state.link.state.collectAsStateWithLifecycle()
    val listen by state.rx.state.collectAsStateWithLifecycle()
    val tx by state.tx.state.collectAsStateWithLifecycle()
    val callsign by state.callsign.collectAsStateWithLifecycle()
    val transfers by state.rx.transfers.collectAsStateWithLifecycle()
    val gallery by state.gallery.collectAsStateWithLifecycle()
    val centerHz by state.centerHz.collectAsStateWithLifecycle()
    val send by state.send.collectAsStateWithLifecycle()
    val options by state.sendOptions.collectAsStateWithLifecycle()
    val defaults by state.defaults.collectAsStateWithLifecycle()
    val message by state.message.collectAsStateWithLifecycle()
    val session by state.connected.session.collectAsStateWithLifecycle()
    val ended by state.connected.ended.collectAsStateWithLifecycle()
    val connPrefs by state.connectedPrefs.collectAsStateWithLifecycle()
    val audioRoute by state.audioRoute.collectAsStateWithLifecycle()
    val btChoices by state.btChoices.collectAsStateWithLifecycle()
    LaunchedEffect(ended) {
        if (ended != null) {
            kotlinx.coroutines.delay(CHIP_LINGER_MS)
            state.connected.clearEnded()
        }
    }
    // Ask mode countdown: starts when the call first waits for the operator, ticks each second.
    val awaiting = incomingCallText(session) != null
    var awaitStart by remember { mutableLongStateOf(0L) }
    var tick by remember { mutableLongStateOf(0L) }
    LaunchedEffect(awaiting) {
        if (awaiting) {
            awaitStart = android.os.SystemClock.elapsedRealtime()
            while (true) {
                tick = android.os.SystemClock.elapsedRealtime()
                kotlinx.coroutines.delay(1000)
            }
        }
    }
    val txClaimed by state.tx.busyState.collectAsStateWithLifecycle()
    val txBusy = txClaimed || tx is com.hfdsstv.app.radio.TxState.Building ||
        tx is com.hfdsstv.app.radio.TxState.Keying || tx is com.hfdsstv.app.radio.TxState.OnAir

    var tab by rememberSaveable { mutableStateOf(Tab.RECEIVE) }
    var viewing by remember { mutableStateOf<StoredPicture?>(null) }
    val feed = remember(state) { SignalFeed.of(state.rx) }
    val snackbar = remember { SnackbarHostState() }
    LaunchedEffect(message) {
        message?.let {
            state.messageShown()
            snackbar.showSnackbar(it)
        }
    }
    val cfg = LocalConfiguration.current
    val layout = ReceiveLayout.choose(cfg.screenWidthDp, cfg.screenHeightDp)

    Scaffold(
        topBar = {
            StatusBar(
                link, listen, tx, txBusy, callsign,
                onConnectDigirig = state::connectDigirig,
                onConnectPmr171 = state::connectPmr171,
                onConnectCiv = state::connectCiv,
                onConnectVox = state::connectVox,
                onConnectPmr171Bt = onConnectBluetooth,
                onRefresh = { state.link.refreshStatus() },
                onDisconnect = state::disconnect,
                chip = connectionChip(session ?: ended, if (ended != null) 0L else null),
                abortShown = abortVisible(session),
                onAbort = state::abortConnected,
            )
        },
        bottomBar = {
            NavigationBar {
                Tab.entries.forEach { t ->
                    NavigationBarItem(
                        selected = tab == t,
                        onClick = { tab = t },
                        icon = {
                            Icon(
                                when (t) {
                                    Tab.RECEIVE -> Icons.AutoMirrored.Filled.List
                                    Tab.SIGNAL -> Icons.Default.Info
                                    Tab.SEND -> Icons.AutoMirrored.Filled.Send
                                    Tab.SETTINGS -> Icons.Default.Settings
                                },
                                null,
                            )
                        },
                        label = { Text(t.label) },
                    )
                }
            }
        },
        snackbarHost = { SnackbarHost(snackbar) },
    ) { pad ->
        Box(Modifier.padding(pad)) {
            when (tab) {
                Tab.RECEIVE -> ReceiveScreen(
                    layout, listen, transfers, gallery, feed, centerHz,
                    onListen = onListen, onOpen = { viewing = it },
                )
                Tab.SIGNAL -> SignalScreen(feed, centerHz, listen != com.hfdsstv.app.radio.ListenState.OFF)
                Tab.SEND -> SendScreen(
                    send, options, tx, txBusy,
                    onPick = state::pickPicture,
                    onOptions = state::setSendOptions,
                    onTransmit = state::transmit,
                    onAbort = state::abortTransmit,
                    onCall = { state.placeConnectedCall(it) },
                )
                Tab.SETTINGS -> SettingsScreen(
                    callsign, centerHz, defaults,
                    onCallsign = state::saveCallsign,
                    onCenterHz = state::saveCenterHz,
                    onDefaults = state::saveDefaults,
                    connected = connPrefs,
                    onConnected = state::saveConnectedPrefs,
                    audioRoute = audioRoute,
                    onAudioRoute = state::saveAudioRoute,
                )
            }
        }
    }
    btChoices?.let { choices ->
        AlertDialog(
            onDismissRequest = state::dismissBtChoices,
            title = { Text("Which radio is the PMR-171?") },
            text = {
                androidx.compose.foundation.layout.Column {
                    choices.forEach { (name, address) ->
                        TextButton(onClick = { state.connectPmr171Bluetooth(address) }) { Text(name) }
                    }
                }
            },
            confirmButton = {},
            dismissButton = { TextButton(onClick = state::dismissBtChoices) { Text("Cancel") } },
        )
    }
    viewing?.let { p ->
        PictureViewer(p, onClose = { viewing = null }, onDelete = state::deletePicture)
    }
    // Ask mode: the callee waits here for the operator. The dialog only shows while pending.
    incomingCallText(session)?.let { text ->
        val left = pendingSecondsLeft(awaitStart, tick)
        AlertDialog(
            onDismissRequest = {},
            title = { Text("Incoming call") },
            text = { Text("$text. Answer within ${left} s.") },
            confirmButton = { TextButton(onClick = state::acceptIncoming) { Text("Accept") } },
            dismissButton = { TextButton(onClick = state::declineIncoming) { Text("Decline") } },
        )
    }
}
