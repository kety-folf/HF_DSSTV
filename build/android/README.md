# HF_DSSTV Android

Kotlin app (`com.hfdsstv.app`) over the Rust modem core `core/` (crate `hfcore`, JNI surface in
`core/src/jni.rs`, Kotlin side `HfCore.kt` / `RxEvent.kt`). No Python. Single-activity Jetpack Compose +
Material 3 UI; the design is in `docs/superpowers/specs/2026-12-03-android-rust-kotlin-design.md`.

Broadcast only: it sends pictures (whole or in strips) and receives them, with the screen on. It
talks to the same signal as the desktop app in both directions. Android 7.0 (API 24) or newer.

## Install

Download `HF_DSSTV-android-debug.apk` from a beta release, or from the artifacts of the latest
**Android build** run in the Actions tab, and open it on the phone (allow installs from that app).
CI builds are signed with the CI's debug key: if an APK you built yourself is installed, uninstall it
first (Android refuses an update signed with a different key).

## Radio connection

A USB-C OTG adapter to either:
- a **Digirig** (CP210x serial + USB sound card): PTT on RTS, audio through its sound card;
- a **Guohe PMR-171** (USB CAT + USB audio): PTT by CAT command `0x07`. On Connect the app reads the
  radio's mode and warns unless it is USB, LSB or a data sideband mode.

Android asks once per device whether HF DSSTV may use it. The button at the top shows the radio
(grey "No radio", green when connected); tap it for Connect Digirig, Connect PMR-171, Read mode /
frequency (PMR-171) and Disconnect.

## Screens

- **Receive:** Listen / Stop, the picture building up band by band with the sender's callsign, size,
  profile, packets and SNR, and the list of received pictures (tap one to view, share or delete).
  How it lays out depends on the screen:
  - phone upright: just the pictures (the waterfall and constellation are on the Signal tab);
  - phone sideways: the constellation next to the picture as it comes in;
  - tablet or large window: waterfall and constellation on the left, the picture on the right.
- **Signal:** waterfall (0-4 kHz, with the signal's band marked), the constellation of the last frame,
  and SNR, frequency offset and profile.
- **Send:** pick a photo, choose the size, profile, strips or whole, and see the airtime before you
  transmit. Abort releases PTT at once.
- **Settings:** callsign (needed to send), audio centre frequency (default 1500 Hz) and the send
  defaults used when the app starts (size, profile, quality, redundancy, strips and band height).

Received pictures are saved in the app's own storage; use Share to copy one elsewhere.

## Layout
- `core/`: Rust crate (cdylib + rlib). `core-py/`: PyO3 wrapper used only by the desktop test suite.
- `app/src/main/java/com/hfdsstv/app/`: `HfCore` (JNI), `RxEvent` (event JSON), `MainActivity` (Compose,
  tabs Receive / Signal / Send / Settings), `AppState` (ViewModel wiring the controllers).
- `ui/`: screens, `Waterfall`, `Constellation`, `ReceiveLayout` (upright / sideways / large by window size).
- `store/`: `PictureStore` (`files/received/<CALL>_<tid>_<yyyyMMdd-HHmmss>.png` + JSON sidecar), `Settings`.
- `picture/`: `ImagePrep`, `StripEncoder`.
- `app/src/main/java/com/hfdsstv/app/radio/`: `UsbAudio`, `UsbSerialOpener`, `DigirigPtt`,
  `Pmr171Ptt`, `Ptt` (PTT is RTS for the Digirig, CAT `0x07` for the PMR-171), `RadioLink` (connect, PMR-171
  mode check, USB detach), `ReceiveController` (rx thread: capture + `rxFeed` + `rxSpectrum`),
  `TransmitController` (PTT keyed around playback, released in `finally` / on abort).

## Build
Needs: Android SDK + NDK 26.3.11579264, JDK (set `JAVA_HOME`), Rust with
`rustup target add aarch64-linux-android x86_64-linux-android` and `cargo install cargo-ndk`.

    cd build/android
    .\gradlew.bat testDebugUnitTest assembleDebug

`preBuild` runs the `cargoNdkBuild` task (`cargo ndk -t arm64-v8a -t x86_64 build --release`
in `core/`, output to `app/src/main/jniLibs/`, git-ignored). It finds cargo via `-Pcargo.bin=<dir>`,
`CARGO_HOME\bin`, or `~/.cargo/bin` (so an IDE whose PATH lacks cargo still works), and the NDK
via `ANDROID_NDK_HOME` or the NDK Gradle resolved. `core/.cargo/config.toml` links the `.so` with
16 KB max page size (Android 15+). The release profile must keep `panic = "unwind"`
(the JNI layer relies on `catch_unwind`).

Rust tests: `cd core; cargo test --release`.

CI (`.github/workflows/android.yml`, Ubuntu) does the same on every push or pull request touching
`build/android/`: installs NDK 26.3.11579264, the two Rust targets and cargo-ndk 4.1.2, runs
`cargo test --release`, then `./gradlew testDebugUnitTest assembleDebug`, and uploads
`HF_DSSTV-android-debug.apk` as a run artifact. The beta release workflow calls it and attaches the
APK to the release.

## On-air notes (Task 14 and later)
- **Turn on the radio's TX time-out timer (TOT).** The app releases PTT in `finally`, on abort, on
  USB detach, on `onStop`/`onDestroy`, and from an uncaught-exception handler (`PttCrashGuard`), but
  a killed process or a hung USB port can still leave the radio keyed; the TOT is the hardware backstop.
- Tapping Connect while already connected closes the port and opens it again (old port closed first).
- Opening the photo picker or Share puts the app in the background, which stops listening (spec:
  `onStop` stops listening); a message says so when you come back. Tap Listen again.
- A transmission longer than 20 minutes on air is refused (Send tab shows it in red): use a faster
  profile or a smaller size. The core refuses the same limit before building any audio.
- Debug builds log `rx: X ms per s of audio` (tag `HF_DSSTV`) about every 10 s of audio while
  listening: the decode time per second of audio (target under 300 ms on the phone).

## Git
`build/android/` is committed; generated files (`app/build/`, `.gradle/`, `local.properties`,
`app/src/main/jniLibs/`, `core/target/`) are ignored.
