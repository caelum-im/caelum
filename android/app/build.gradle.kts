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

android {
    // The Java code is the same in every app.
    namespace = "im.caelum.app"
    compileSdk = 36

    defaultConfig {
        minSdk = 26 // Vulkan 1.0 is available from API 26.
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }

    buildFeatures {
        buildConfig = true
        resValues = false
    }

    // The apps. Each has its name, icons and colors, and what else it adds, in
    // apps/<app>/android. The Java code goes by the flavor's name too, for the
    // library to load and what it keeps on the device.
    flavorDimensions += "app"
    productFlavors {
        create("anemo") {
            applicationId = "im.caelum.anemo"
            buildConfigField("String", "NAME", "\"Anemo\"")
            manifestPlaceholders["protocol"] = "Matrix"
        }
        create("vireo") {
            applicationId = "im.caelum.vireo"
            buildConfigField("String", "NAME", "\"Vireo\"")
            manifestPlaceholders["protocol"] = "XMPP"
        }
        configureEach {
            dimension = "app"
            // As scripts/build-android.sh names what apps/<app>/android builds.
            manifestPlaceholders["nativeLibraryName"] = "${name}_android"
        }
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
        for (app in listOf("anemo", "vireo")) {
            getByName(app) {
                val own = "../../apps/$app/android"
                res.directories.add("$own/res")
                if (file("$own/AndroidManifest.xml").exists()) {
                    manifest.srcFile("$own/AndroidManifest.xml")
                }
            }
        }
    }

    packaging {
        jniLibs {
            // cargo already strips release builds; keep debug symbols intact.
            keepDebugSymbols += listOf("*/*/lib*_android.so")
        }
    }

    lint {
        abortOnError = false
    }
}

dependencies {
    // UnifiedPush: wakes the app for new messages through the push
    // service the user chose (https://unifiedpush.org).
    implementation("org.unifiedpush.android:connector:3.3.6")
}
