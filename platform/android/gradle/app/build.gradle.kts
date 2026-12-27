plugins {
    id("com.android.application")
}

val repositoryAndroidTarget = rootProject.layout.projectDirectory.dir("../../../target/android")
layout.buildDirectory = repositoryAndroidTarget.dir("gradle/app")

android {
    namespace = "com.flectar.mail"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.flectar.mail"
        minSdk = 26
        targetSdk = 36
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        versionCode = providers.environmentVariable("FLECTAR_ANDROID_VERSION_CODE")
            .orElse("1").get().toInt()
        versionName = providers.environmentVariable("FLECTAR_ANDROID_VERSION_NAME")
            .orElse("0.1.0").get()
    }

    // Without these, AGP compiles for Java 8, which javac 21 calls obsolete.
    // The release jobs run on JDK 21, so a toolchain would need a JDK 17
    // installed or downloaded as well.
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    sourceSets["main"].jniLibs.srcDir(repositoryAndroidTarget.dir("gradle-jni"))
    // Rust embeds Slint's input view in its own DEX. Compile the same source
    // in the test APK so we can exercise its InputConnection without an account.
    sourceSets["androidTest"].java.srcDir("../../../../crates/i-slint-backend-android-activity/java")
    sourceSets["main"].res.srcDir(layout.buildDirectory.dir("generated/flectar-res"))
    sourceSets["main"].assets.srcDirs(
        "../../assets",
        layout.buildDirectory.dir("generated/flectar-assets"),
    )

    // PDFium is loaded by its absolute installed nativeLibraryDir path. Let the
    // package manager extract and protect it; no temporary executable files.
    packaging.jniLibs.useLegacyPackaging = true

    signingConfigs {
        create("releaseFromEnvironment") {
            val keystore = providers.environmentVariable("FLECTAR_ANDROID_KEYSTORE").orNull
            if (!keystore.isNullOrBlank()) {
                storeFile = file(keystore)
                storePassword = providers.environmentVariable("FLECTAR_ANDROID_KEYSTORE_PASSWORD").get()
                keyAlias = providers.environmentVariable("FLECTAR_ANDROID_KEY_ALIAS").get()
                keyPassword = providers.environmentVariable("FLECTAR_ANDROID_KEY_PASSWORD").get()
            }
        }
    }

    // Lint fails the build on errors. The baseline only keeps the existing
    // warnings out of the report.
    // https://developer.android.com/studio/write/lint#snapshot
    lint {
        baseline = file("lint-baseline.xml")
        abortOnError = true
        // Their messages name the newest versions, so a baseline can't hold
        // them. Keeping versions current is left to dependency updates.
        disable += setOf("GradleDependency", "AndroidGradlePluginVersion")
    }

    buildTypes {
        getByName("release") {
            isDebuggable = false
            // Leaves out what no code reaches of Google's libraries, which is
            // most of the package's Java.
            isMinifyEnabled = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
            testProguardFiles("proguard-test-rules.pro")
            signingConfig = signingConfigs.getByName("releaseFromEnvironment")
        }
        // The release's Java, signed with the debug key as its tests are, so
        // that they run on what people get. It keeps some libraries whole that
        // the tests use too.
        create("shrunk") {
            initWith(getByName("release"))
            proguardFile("proguard-tests-need.pro")
            signingConfig = signingConfigs.getByName("debug")
        }
    }
    // -PtestBuildType=debug tests the debug app, which a debugger can enter.
    testBuildType = providers.gradleProperty("testBuildType").getOrElse("shrunk")
}

val generateFlectarLicenseAssets by tasks.registering(Copy::class) {
    into(layout.buildDirectory.dir("generated/flectar-assets/licenses/flectar-mail"))
    from("../../../../LICENSE")
    from("../../../../THIRD_PARTY_NOTICES.md")
    from("../../../../LICENSES") {
        into("LICENSES")
    }
}

val generatePdfiumLicenseAssets by tasks.registering(Copy::class) {
    into(layout.buildDirectory.dir("generated/flectar-assets/licenses/PDFium"))
    from(repositoryAndroidTarget.dir("gradle-jni")) {
        include("*/pdfium-licenses/**")
    }
}
val verifyNativeLibraries by tasks.registering {
    doLast {
        fileTree(repositoryAndroidTarget.dir("gradle-jni")).matching {
            include("*/libflectar_mail_android.so")
        }.forEach { appLibrary ->
            // Every launcher entry in the manifest names this library, which
            // starts the app's (entry.c).
            check(appLibrary.resolveSibling("libflectar_mail_entry.so").isFile) {
                "Missing the library NativeActivity starts for ${appLibrary.parentFile.name}; run scripts/build-android-libraries.sh."
            }
            check(appLibrary.resolveSibling("libpdfium.so").isFile) {
                "Missing bundled PDFium for ${appLibrary.parentFile.name}; run scripts/stage-pdfium.py for this ABI."
            }
            check(appLibrary.parentFile.resolve("pdfium-licenses/build.json").isFile) {
                "Missing PDFium provenance and license notices."
            }
        }
    }
}
tasks.named("preBuild").configure {
    dependsOn(generateFlectarLicenseAssets, generatePdfiumLicenseAssets, verifyNativeLibraries)
}

dependencies {
    // AuthorizationClient is Google's supported API for authorizing an
    // Android application to Gmail and other Google user data.
    implementation("com.google.android.gms:play-services-auth:21.6.0")
    // Google's code scanner, for pairing devices by QR code (QrScanner).
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")
    androidTestImplementation("androidx.test:runner:1.7.0")
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
}
