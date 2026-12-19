import java.util.Properties

plugins {
    id("com.android.application")
}

// Release signing: android/keystore.properties (gitignored) names the
// keystore and its passwords; see README. Without it the release APK is
// built unsigned.
val keystoreProperties = rootProject.file("keystore.properties").takeIf { it.exists() }?.let { file ->
    Properties().apply { file.inputStream().use { load(it) } }
}

// Must match `[lib] name` in crates/anemo-android/Cargo.toml.
val nativeLibraryName = "anemo_android"

android {
    namespace = "im.anemo.app"
    compileSdk = 36

    defaultConfig {
        applicationId = "im.anemo.app"
        minSdk = 26 // Vulkan 1.0 is available from API 26.
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        manifestPlaceholders["nativeLibraryName"] = nativeLibraryName
    }

    signingConfigs {
        if (keystoreProperties != null) {
            create("release") {
                storeFile = rootProject.file(keystoreProperties.getProperty("storeFile"))
                storePassword = keystoreProperties.getProperty("storePassword")
                keyAlias = keystoreProperties.getProperty("keyAlias")
                keyPassword = keystoreProperties.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        debug {
            isJniDebuggable = true
        }
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("release")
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
