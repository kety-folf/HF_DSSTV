plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("com.chaquo.python")
}

android {
    namespace = "com.hfdsstv.poc"
    compileSdk = 34

    defaultConfig {
        applicationId = "com.hfdsstv.poc"
        minSdk = 24
        targetSdk = 34
        versionCode = 1
        versionName = "0.1-poc"
        ndk {
            // Chaquopy's numpy/scipy wheels cover these ABIs.
            // x86_64 is for the Intel emulator; the phones use arm64-v8a / armeabi-v7a.
            abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        }
    }

    compileOptions {
        // Kotlin on this JDK 22 setup targets 21, so Java must match it.
        sourceCompatibility = JavaVersion.VERSION_21
        targetCompatibility = JavaVersion.VERSION_21
    }
}

dependencies {
    // USB serial for the Digirig's CP210x chip (PTT over RTS).
    implementation("com.github.mik3y:usb-serial-for-android:3.8.1")
    testImplementation("junit:junit:4.13.2")
}

chaquopy {
    defaultConfig {
        // Must be a Python version Chaquopy 15 ships. Check its package list
        // for numpy/scipy versions before changing these pins.
        // Chaquopy only hosts scipy wheels up to 1.6.3, and only for Python 3.9 (not 3.11).
        // So this uses 3.9 and the matching pins. Do not unpin: pip would then build scipy
        // from source and fail on Android.
        version = "3.9"
        pip {
            install("numpy==1.20.3")  // newest numpy Chaquopy ships that scipy 1.6.3 accepts
            install("scipy==1.6.3")
        }
    }
}
