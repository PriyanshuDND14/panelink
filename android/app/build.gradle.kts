plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.panelink"
    compileSdk = 35
    ndkVersion = "27.2.12479018"
    defaultConfig {
        applicationId = "dev.panelink"
        minSdk = 33 // Android 13
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
    }
    // The keystore stays outside the repository; see docs/DEVELOPMENT.md.
    val store = providers.gradleProperty("panelinkStoreFile").orNull
    if (store != null) {
        signingConfigs.create("release") {
            storeFile = file(store)
            storePassword = providers.gradleProperty("panelinkStorePassword").get()
            keyAlias = providers.gradleProperty("panelinkKeyAlias").get()
            keyPassword = providers.gradleProperty("panelinkKeyPassword").get()
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.findByName("release")
        }
    }
    sourceSets["main"].jniLibs.srcDir(layout.buildDirectory.dir("jniLibs"))
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}

// Builds crates/jni for the device. Needs cargo-ndk and the Android targets.
val cargoNdk = tasks.register<Exec>("cargoNdk") {
    workingDir = rootDir.parentFile
    environment("ANDROID_NDK_HOME", android.ndkDirectory)
    val out = layout.buildDirectory.dir("jniLibs").get().asFile
    commandLine(
        "cargo", "ndk", "--platform", "33",
        "-t", "arm64-v8a", "-t", "armeabi-v7a", "-t", "x86_64",
        "-o", out, "build", "--release", "-p", "panelink-jni",
    )
}
tasks.named("preBuild") { dependsOn(cargoNdk) }
