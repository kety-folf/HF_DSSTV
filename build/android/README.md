# HF_DSSTV Android

Kotlin app (`com.hfdsstv.app`) over the Rust modem core `core/` (crate `hfcore`, JNI surface in
`core/src/jni.rs`, Kotlin side `HfCore.kt` / `RxEvent.kt`). No Python. The UI is a placeholder
until Task 13; the design is in `docs/superpowers/specs/2026-12-03-android-rust-kotlin-design.md`.

## Layout
- `core/`: Rust crate (cdylib + rlib). `core-py/`: PyO3 wrapper used only by the desktop test suite.
- `app/src/main/java/com/hfdsstv/app/`: `HfCore` (JNI), `RxEvent` (event JSON), `MainActivity`.
- `app/src/main/java/com/hfdsstv/app/radio/`: `UsbAudio`, `UsbSerialOpener`, `DigirigPtt`,
  `Pmr171Ptt`, `Ptt` (PTT is RTS for the Digirig, CAT `0x07` for the PMR-171).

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

Rust tests: `cd core; cargo test`.

## Git
`build/android/` is committed; generated files (`app/build/`, `.gradle/`, `local.properties`,
`app/src/main/jniLibs/`, `core/target/`) are ignored.
