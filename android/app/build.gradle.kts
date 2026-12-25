import com.android.build.api.variant.ApplicationAndroidComponentsExtension
import javax.inject.Inject
import org.gradle.process.ExecOperations

plugins {
    id("com.android.application")
}

val minApi = 26

android {
    namespace = "org.trueopenseat.ipcam"
    compileSdk = 36
    buildToolsVersion = "36.0.0"
    ndkVersion = "30.0.16248370"

    defaultConfig {
        applicationId = "org.trueopenseat.ipcam"
        minSdk = minApi
        targetSdk = 36
        versionCode = 4
        versionName = "0.1.3"
    }

    // Signing data comes from the environment only; without it the APK is unsigned.
    val store = System.getenv("OPEN_IPCAM_KEYSTORE")
    if (store != null) {
        signingConfigs.create("release") {
            storeFile = file(store)
            storePassword = System.getenv("OPEN_IPCAM_KEYSTORE_PASSWORD")
            keyAlias = System.getenv("OPEN_IPCAM_KEY_ALIAS")
            keyPassword = System.getenv("OPEN_IPCAM_KEY_PASSWORD")
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.findByName("release")
            // Would tie the APK to a git state and break reproducible builds.
            vcsInfo.include = false
        }
    }
    // An encrypted block only Google can read; F-Droid rejects it.
    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    testOptions.unitTests.isIncludeAndroidResources = true
    lint {
        warningsAsErrors = true
        abortOnError = true
        // These depend on the day of the build, not on the code.
        disable += setOf("AndroidGradlePluginVersion", "GradleDependency", "NewerVersionAvailable", "OldTargetApi")
    }
}

/** The Android that ScreenTest runs on (its sdk and Robolectric's version decide which). */
val simulatedAndroid = configurations.create("simulatedAndroid") { isTransitive = false }

dependencies {
    simulatedAndroid("org.robolectric:android-all-instrumented:14-robolectric-10818077-i7")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20250517")
    testImplementation("org.robolectric:robolectric:4.16")
}

// Robolectric would download it during the tests, without retries or a cache.
val collectAndroid = tasks.register<Sync>("collectSimulatedAndroid") {
    from(simulatedAndroid)
    into(layout.buildDirectory.dir("simulated-android"))
}
tasks.withType<Test>().configureEach {
    dependsOn(collectAndroid)
    systemProperty("robolectric.offline", "true")
    systemProperty("robolectric.dependency.dir", layout.buildDirectory.dir("simulated-android").get().asFile.path)
}

/** Builds libopen_ipcam.so for every ABI with cargo and the NDK's clang as linker. */
abstract class CargoBuild @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:Internal
    abstract val ndk: DirectoryProperty

    @get:Internal
    abstract val repo: DirectoryProperty

    @get:Input
    abstract val api: Property<Int>

    @get:Input
    abstract val locked: Property<Boolean>

    @get:OutputDirectory
    abstract val output: DirectoryProperty

    @TaskAction
    fun build() {
        val root = repo.get().asFile
        val target = System.getenv("CARGO_TARGET_DIR")?.let(::File) ?: root.resolve("target-android")
        val cargoHome = System.getenv("CARGO_HOME") ?: (System.getProperty("user.home") + "/.cargo")
        val bin = ndk.get().asFile.resolve("toolchains/llvm/prebuilt").listFiles()!!.first().resolve("bin")
        val triples = mapOf(
            "arm64-v8a" to ("aarch64-linux-android" to "aarch64-linux-android"),
            "armeabi-v7a" to ("armv7-linux-androideabi" to "armv7a-linux-androideabi"),
            "x86_64" to ("x86_64-linux-android" to "x86_64-linux-android"),
        )
        for ((abi, names) in triples) {
            val (triple, clang) = names
            val linker = bin.resolve("$clang${api.get()}-clang").path
            val key = triple.replace('-', '_')
            exec.exec {
                workingDir = root
                commandLine(
                    listOf("cargo", "build", "--release", "-p", "ipcam-android", "--lib", "--target", triple) +
                        if (locked.get()) listOf("--locked") else emptyList(),
                )
                environment("CARGO_TARGET_DIR", target.path)
                environment("CARGO_TARGET_${key.uppercase()}_LINKER", linker)
                environment("CC_$key", linker)
                environment("AR_$key", bin.resolve("llvm-ar").path)
                // 16 KB pages for Android 15+, and no build paths in the binary.
                environment(
                    "CARGO_ENCODED_RUSTFLAGS",
                    listOf(
                        "-Clink-arg=-Wl,-z,max-page-size=16384",
                        "-Clink-arg=-Wl,--build-id=none",
                        "--remap-path-prefix=${root.path}=/src",
                        "--remap-path-prefix=$cargoHome=/cargo",
                    ).joinToString("\u001f"),
                )
            }
            target.resolve("$triple/release/libopen_ipcam.so")
                .copyTo(output.get().asFile.resolve("$abi/libopen_ipcam.so"), overwrite = true)
        }
    }
}

extensions.configure<ApplicationAndroidComponentsExtension> {
    onVariants { variant ->
        val name = variant.name.replaceFirstChar(Char::uppercase)
        val task = tasks.register<CargoBuild>("cargoBuild$name") {
            group = "build"
            description = "Builds the Rust library for all ABIs."
            ndk = sdkComponents.ndkDirectory
            repo = rootProject.layout.projectDirectory.dir("..")
            api = minApi
            locked = variant.buildType == "release"
            // Cargo knows best what changed.
            outputs.upToDateWhen { false }
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(task, CargoBuild::output)
    }
}
