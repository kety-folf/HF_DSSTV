plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.hfdsstv.app"
    compileSdk = 34
    ndkVersion = "26.3.11579264"

    defaultConfig {
        applicationId = "com.hfdsstv.app"
        minSdk = 24
        targetSdk = 34
        versionCode = 1
        versionName = "0.2-dev"
        ndk {
            // arm64-v8a: the phones; x86_64: the emulator.
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    compileOptions {
        // Kotlin on this JDK 22 setup targets 21, so Java must match it.
        sourceCompatibility = JavaVersion.VERSION_21
        targetCompatibility = JavaVersion.VERSION_21
    }

    testOptions {
        // Robolectric needs the merged resources/manifest on the test classpath.
        unitTests.isIncludeAndroidResources = true
    }

    buildFeatures {
        compose = true
        // BuildConfig.DEBUG gates the "rx: X ms per s of audio" timing log (ReceiveController).
        buildConfig = true
    }
    composeOptions {
        // Compose compiler for Kotlin 1.9.24.
        kotlinCompilerExtensionVersion = "1.5.14"
    }
    packaging {
        resources.excludes += "/META-INF/{AL2.0,LGPL2.1}"
    }
}

dependencies {
    // Jetpack Compose + Material 3 (BOM 2024.06.00 = Compose 1.6.8, Material3 1.2.1; compileSdk 34).
    val composeBom = platform("androidx.compose:compose-bom:2024.06.00")
    implementation(composeBom)
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.9.0")
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.7.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.7.0")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.7.0")
    debugImplementation("androidx.compose.ui:ui-tooling")
    // Compose UI tests on the JVM (Robolectric); the manifest artifact supplies the test activity.
    testImplementation(composeBom)
    testImplementation("androidx.compose.ui:ui-test-junit4")
    debugImplementation("androidx.compose.ui:ui-test-manifest")

    // USB serial for the Digirig's CP210x chip (PTT over RTS).
    implementation("com.github.mik3y:usb-serial-for-android:3.8.1")
    // EXIF orientation of photos (ImagePrep.load).
    implementation("androidx.exifinterface:exifinterface:1.3.7")
    testImplementation("junit:junit:4.13.2")
    // Real Bitmap/WebP behaviour on the JVM (@GraphicsMode(NATIVE)) for the picture tests.
    testImplementation("org.robolectric:robolectric:4.13")
    testImplementation("androidx.test:core:1.5.0")
    // android.jar's org.json is a stub on the JVM; the real one for RxEvent parsing tests.
    testImplementation("org.json:json:20231013")
}

// ---- Rust core (hfcore) -> app/src/main/jniLibs/<abi>/libhfcore.so --------------------------
// Runs `cargo ndk` in ../core before every build. Where cargo is found (first match):
//   1. Gradle property  -Pcargo.bin=<dir containing cargo>   (or in ~/.gradle/gradle.properties)
//   2. env CARGO_HOME\bin
//   3. ~/.cargo/bin   (rustup's default; used when the IDE/daemon PATH lacks it)
//   4. otherwise plain "cargo" from PATH
// The NDK is taken from env ANDROID_NDK_HOME, else the NDK Gradle resolved (ndkVersion above).
// Needs `cargo install cargo-ndk` and `rustup target add aarch64-linux-android x86_64-linux-android`.
val coreDir = rootProject.layout.projectDirectory.dir("core")
val jniLibsDir = layout.projectDirectory.dir("src/main/jniLibs")

val cargoNdkBuild by tasks.registering(Exec::class) {
    group = "build"
    description = "Builds the Rust core for arm64-v8a and x86_64 into src/main/jniLibs"

    val isWindows = System.getProperty("os.name").lowercase().contains("windows")
    val exeName = if (isWindows) "cargo.exe" else "cargo"
    val cargoBinProp = providers.gradleProperty("cargo.bin").orNull
    val cargoHome = System.getenv("CARGO_HOME")
    val userHome = System.getProperty("user.home")
    val candidates = listOfNotNull(
        cargoBinProp,
        cargoHome?.let { "$it/bin" },
        "$userHome/.cargo/bin",
    )
    val cargoBinDir: String? = candidates.firstOrNull { File(it, exeName).isFile }
    val ndkDir: String = System.getenv("ANDROID_NDK_HOME")?.takeIf { it.isNotBlank() }
        ?: android.ndkDirectory.absolutePath

    workingDir = coreDir.asFile
    executable = cargoBinDir?.let { File(it, exeName).absolutePath } ?: "cargo"
    args(
        "ndk", "-t", "arm64-v8a", "-t", "x86_64",
        "-o", jniLibsDir.asFile.absolutePath,
        "build", "--release",
    )
    environment("ANDROID_NDK_HOME", ndkDir)
    if (cargoBinDir != null) {
        val pathKey = System.getenv().keys.firstOrNull { it.equals("PATH", ignoreCase = true) } ?: "PATH"
        environment(pathKey, cargoBinDir + File.pathSeparator + (System.getenv(pathKey) ?: ""))
    }

    inputs.files(fileTree(coreDir) { include("src/**", "Cargo.toml", "Cargo.lock", ".cargo/**") })
    outputs.dir(jniLibsDir)
}

tasks.named("preBuild") { dependsOn(cargoNdkBuild) }
