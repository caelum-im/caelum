plugins {
    id("com.android.application")
}

// Must match `[lib] name` in crates/conflux-android/Cargo.toml.
val nativeLibraryName = "conflux_android"

android {
    namespace = "rocks.conflux.app"
    compileSdk = 36

    defaultConfig {
        applicationId = "rocks.conflux.app"
        minSdk = 26 // Vulkan 1.0 is available from API 26.
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        manifestPlaceholders["nativeLibraryName"] = nativeLibraryName
    }

    buildTypes {
        debug {
            isJniDebuggable = true
        }
        release {
            isMinifyEnabled = false
            // Sign release builds with your own key; see README.
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    sourceSets {
        getByName("main") {
            jniLibs.directories.add("src/main/jniLibs")
        }
    }

    packaging {
        jniLibs {
            // cargo already strips release builds; keep debug symbols intact.
            keepDebugSymbols += listOf("*/*/lib$nativeLibraryName.so")
        }
    }

    lint {
        abortOnError = false
    }
}

dependencies {
    // UnifiedPush: wakes the app for Matrix notifications through the push
    // service the user chose (https://unifiedpush.org).
    implementation("org.unifiedpush.android:connector:3.3.6")
}
