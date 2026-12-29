import java.util.Properties
import org.gradle.internal.os.OperatingSystem

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

// Optional release signing; without it the release build comes out unsigned.
val keystorePropsFile = rootProject.file("keystore.properties")
val keystoreProps = Properties().apply {
    if (keystorePropsFile.exists()) keystorePropsFile.inputStream().use { load(it) }
}
val hasReleaseKeystore = keystoreProps.getProperty("storeFile") != null

val repoRoot: File = rootProject.projectDir.parentFile.parentFile

// The NDK is pinned: r28 and newer align libraries for 16 KB memory pages by
// default, which new phones need.
val pinnedNdk = "28.2.13676358"
val minAndroid = 24

/**
 * Builds the Rust library for one ABI and leaves it where the APK is packed from.
 *
 * It always runs: cargo knows better than Gradle whether anything changed, and
 * takes well under a second when nothing has.
 */
abstract class CargoBuild : DefaultTask() {
    @get:Internal abstract val workspace: DirectoryProperty
    @get:Internal abstract val ndk: DirectoryProperty
    @get:Input abstract val abi: Property<String>
    @get:Input abstract val target: Property<String>
    @get:Input abstract val api: Property<Int>
    @get:OutputDirectory abstract val jniLibs: DirectoryProperty
    @get:Inject abstract val exec: ExecOperations
    @get:Inject abstract val files: FileSystemOperations

    @TaskAction
    fun build() {
        val os = OperatingSystem.current()
        val host = if (os.isWindows) "windows-x86_64" else if (os.isMacOsX) "darwin-x86_64" else "linux-x86_64"
        val bin = ndk.get().asFile.resolve("toolchains/llvm/prebuilt/$host/bin")
        val clang = bin.resolve("${target.get()}${api.get()}-clang" + if (os.isWindows) ".cmd" else "")
        if (!clang.exists()) {
            throw GradleException("NDK not found: run `sdkmanager \"ndk;${ndk.get().asFile.name}\"`")
        }
        val ar = bin.resolve("llvm-ar" + if (os.isWindows) ".exe" else "")
        val name = target.get().replace('-', '_')
        exec.exec {
            workingDir = workspace.get().asFile
            environment("CC_$name", clang.path)
            environment("AR_$name", ar.path)
            environment("CARGO_TARGET_${name.uppercase()}_LINKER", clang.path)
            commandLine("cargo", "build", "--release", "--locked",
                "--package", "dailybrief-android", "--target", target.get())
        }
        files.sync {
            from(workspace.file("target/${target.get()}/release/libdailybrief_android.so"))
            into(jniLibs.dir(abi.get()))
        }
    }
}

android {
    namespace = "dev.danny.dailybrief"
    compileSdk = 35
    ndkVersion = pinnedNdk

    defaultConfig {
        applicationId = "dev.danny.dailybrief"
        minSdk = minAndroid
        targetSdk = 35
        // versionCode must increase or Android refuses to install the new APK
        // over the old one -- it is the only field the installer compares.
        versionCode = 10
        versionName = "3.0.1"

        // ABIs are declared per flavour below, not here.
    }

    // One APK per ABI, so nobody downloads a library their phone cannot load.
    // Flavours rather than `splits`, so each one knows which library to build.
    flavorDimensions += "abi"
    productFlavors {
        // arm64-v8a: every phone this is built for, including the GrapheneOS one.
        create("arm64") {
            dimension = "abi"
            ndk { abiFilters += "arm64-v8a" }
        }
        // x86_64: the emulator only. Kept because it is what the app is tested on.
        create("x86_64") {
            dimension = "abi"
            ndk { abiFilters += "x86_64" }
        }
    }

    signingConfigs {
        if (hasReleaseKeystore) {
            create("release") {
                storeFile = rootProject.file(keystoreProps.getProperty("storeFile"))
                storePassword = keystoreProps.getProperty("storePassword")
                keyAlias = keystoreProps.getProperty("keyAlias")
                keyPassword = keystoreProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            if (hasReleaseKeystore) signingConfig = signingConfigs.getByName("release")
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    packaging {
        resources { excludes += setOf("/META-INF/{AL2.0,LGPL2.1}") }
    }
}

androidComponents {
    val rustTargets = mapOf("arm64" to ("arm64-v8a" to "aarch64-linux-android"),
        "x86_64" to ("x86_64" to "x86_64-linux-android"))
    onVariants { variant ->
        val (abi, target) = rustTargets.getValue(variant.flavorName!!)
        val cargo = tasks.register<CargoBuild>("cargo${variant.name.replaceFirstChar(Char::uppercase)}") {
            description = "Build the Rust library for $abi."
            workspace.set(repoRoot)
            ndk.set(sdkComponents.sdkDirectory.map { it.dir("ndk/$pinnedNdk") })
            this.abi.set(abi)
            this.target.set(target)
            api.set(minAndroid)
            outputs.upToDateWhen { false }
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargo, CargoBuild::jniLibs)
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")

    implementation(platform("androidx.compose:compose-bom:2024.10.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.material3:material3")
    // material-icons-core only (Place and Refresh): material-icons-extended is
    // several MiB of dex. core is already on the classpath via material3 --
    // named here so that stays true if material3 ever stops pulling it in.
    implementation("androidx.compose.material:material-icons-core")

    implementation("androidx.work:work-runtime-ktx:2.9.1")
}
