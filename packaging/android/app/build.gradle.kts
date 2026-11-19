plugins {
    id("com.android.application")
}

android {
    namespace = "dev.accord.android"
    compileSdk = 35

    defaultConfig {
        applicationId = "dev.accord.Accord"
        // Vulkan and AAudio are there from API 26; the native library targets 31.
        minSdk = 31
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
        ndk {
            // `-Pabis=x86_64` (comma-separated) for an emulator build.
            abiFilters += (project.findProperty("abis") as String? ?: "arm64-v8a").split(",")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // Signed with the debug key unless you configure your own.
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDirs("src/main/jniLibs")
        }
    }

    packaging {
        jniLibs {
            // Old-style packaging: the libraries are extracted, which NativeActivity expects.
            useLegacyPackaging = true
        }
    }

    lint {
        abortOnError = false
        checkReleaseBuilds = false
    }
}

dependencies {
    implementation("androidx.core:core-splashscreen:1.0.1")
}
