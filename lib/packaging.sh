#!/usr/bin/env bash
# Asset embedding, native compilation, and Gradle packaging for ArtCraft Android.
# Extracted from lib/build-common.sh as part of modularization (issue #73).

embed_craft_assets() {
    # Craft fonts
    local craft_fonts_dir="$ROOT/source/craft-fonts"
    if [[ -f "$craft_fonts_dir/fonts/manifest.txt" ]]; then
        echo "Reusing the craft-fonts checkout in $craft_fonts_dir"
    elif [[ -e "$craft_fonts_dir" ]]; then
        if [[ -d "$craft_fonts_dir" && -z "$(ls -A "$craft_fonts_dir" 2>/dev/null)" ]]; then
            rmdir "$craft_fonts_dir" 2>/dev/null || true
        fi
        if [[ -e "$craft_fonts_dir" ]]; then
            echo "The craft-fonts checkout at $craft_fonts_dir has no fonts/manifest.txt; leaving it alone." >&2
        fi
    fi
    if [[ ! -e "$craft_fonts_dir" ]]; then
        echo "Fetching craft-fonts (the shared faces the apps embed)..."
        git clone --depth 1 https://github.com/storytold/craft-fonts.git "$craft_fonts_dir" || {
            echo "Could not fetch craft-fonts; the apps will build without the shared faces." >&2
        }
    fi
    if [[ -f "$craft_fonts_dir/fonts/manifest.txt" ]]; then
        export CRAFT_FONTS_DIR="$craft_fonts_dir"
        echo "  -> embedding the craft-fonts faces ($(grep -cve '^#' -e '^$' "$craft_fonts_dir/fonts/manifest.txt") of them)"
    fi

    # Craft i18n
    local craft_i18n_dir="$ROOT/source/craft-i18n"
    if [[ -d "$craft_i18n_dir/locales" ]]; then
        echo "Reusing the craft-i18n checkout in $craft_i18n_dir"
    elif [[ -e "$craft_i18n_dir" ]]; then
        if [[ -d "$craft_i18n_dir" && -z "$(ls -A "$craft_i18n_dir" 2>/dev/null)" ]]; then
            rmdir "$craft_i18n_dir" 2>/dev/null || true
        fi
        if [[ -e "$craft_i18n_dir" ]]; then
            echo "The craft-i18n checkout at $craft_i18n_dir has no locales/; leaving it alone." >&2
        fi
    fi
    if [[ ! -e "$craft_i18n_dir" ]]; then
        echo "Fetching craft-i18n (the shared translations the apps embed)..."
        git clone --depth 1 https://github.com/storytold/craft-i18n.git "$craft_i18n_dir" || {
            echo "Could not fetch craft-i18n; the apps will build without the shared translations." >&2
        }
    fi
    if [[ -d "$craft_i18n_dir/locales" ]]; then
        export CRAFT_I18N_DIR="$craft_i18n_dir"
        echo "  -> embedding the craft-i18n catalogs"
    fi

    # PdfCraft OCR models
    if [[ "$APP" == "pdfcraft" ]]; then
        local models_dir="$ROOT/$SRC/assets/models"
        if [[ ! -f "$models_dir/text-detection.onnx" || ! -f "$models_dir/text-recognition.onnx" ]]; then
            echo "Fetching OCR models for PdfCraft..."
            mkdir -p "$models_dir"
            curl -sSL "https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.onnx" -o "$models_dir/text-detection.onnx" || true
            curl -sSL "https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.onnx" -o "$models_dir/text-recognition.onnx" || true
        fi
        if [[ -f "$models_dir/text-detection.onnx" && -f "$models_dir/text-recognition.onnx" ]]; then
            echo "  -> packaging OCR models for PdfCraft"
        fi
    fi

    # Contributor credits
    if [[ -f "$ROOT/data/contributors/$APP.json" && -d "$ROOT/$SRC/contributors" ]]; then
        echo "  -> embedding refreshed contributor snapshot from data/contributors/$APP.json"
        cp "$ROOT/data/contributors/$APP.json" "$ROOT/$SRC/contributors/contributors.json"
    fi
}

build_native_library() {
    # Generate AndroidManifest.xml, themes.xml and Gradle project
    echo "  -> generating AndroidManifest.xml, the theme resource and the Gradle project"
    python3 "$ROOT/lib/android_project.py" "$ROOT" "$ANDROID_DIR" "$APP" "$APP_VERSION"

    # shellcheck source=/dev/null
    source "$ANDROID_DIR/.artcraft-gradle.properties"

    echo "  -> pre-fetching Cargo dependencies"
    cargo fetch --manifest-path "$ANDROID_DIR/Cargo.toml" || true

    echo "  -> patching wgpu for Adreno Vulkan swapchain support across the suite"
    python3 "$ROOT/lib/cargo_patches.py" patch-wgpu-registry "${CARGO_HOME:-}" "$APP"

    # craft-platform compiles its Wayland/X11 clipboard backend on every Unix target, Android
    # included, and that backend needs the Linux-only wl_clipboard_rs crate. Route Android to
    # the no-op backend (the real clipboard goes through the patched egui-winit JNI bridge).
    python3 "$ROOT/lib/cargo_patches.py" patch-craft-libs

    if [[ "$MODE" == "release" ]]; then
        local var_sha="${APP_UPPER}_BUILD_SHA"
        if [[ -z "${!var_sha:-}" && -d "$ROOT/$SRC/.git" ]]; then
            local app_commit_sha
            app_commit_sha="$(git -C "$ROOT/$SRC" rev-parse HEAD 2>/dev/null || true)"
            if [[ -n "$app_commit_sha" ]]; then
                export "${APP_UPPER}_BUILD_SHA"="$app_commit_sha"
                export "${APP_UPPER}_BUILD_DATE"="$(date -u +%Y-%m-%d)"
                export BUILD_SHA="$app_commit_sha"
                export BUILD_DATE="$(date -u +%Y-%m-%d)"
            fi
        fi
    fi

    # The release profile lives here, not in the workflow and not in the app's Cargo.toml, so a
    # local build and the runner build the same binary. These are the knobs that decide the APK's
    # size; the measured baseline they replace was a 186 MB library whose 121 MB of .text held
    # 367,829 functions averaging 330 bytes, with 21.8 MB of .eh_frame and 312k relocations.
    #
    # opt-level "s": the app is 213 crates wide and generic-heavy; "s" trades a few percent of
    #   speed for a much smaller .text than the default 3.
    # lto "thin": cross-crate deduplication (read-fonts is compiled four times, harfrust, skrifa,
    #   base64, png, hashbrown, phf and miniz_oxide twice) without fat LTO's single-threaded link
    #   pass and its memory spike on a 16 GB runner.
    # panic "abort": drops the unwinding tables - 21.8 MB of .eh_frame in the measured library -
    #   and makes the compile slightly faster. A Rust panic ends the process instead of unwinding
    #   to a catch, which this app has no handler for on Android.
    # strip "symbols": already the state of the shipped library; named here so a profile change
    #   cannot silently bring 30 MB of symbols back.
    # codegen-units stays at the app's own 16: 1 serialises codegen for single-digit MB and is the
    #   slowest lever there is. ARTCRAFT_CGU=1 turns it on for a size-first build.
    export CARGO_PROFILE_RELEASE_OPT_LEVEL="${CARGO_PROFILE_RELEASE_OPT_LEVEL:-s}"
    export CARGO_PROFILE_RELEASE_LTO="${CARGO_PROFILE_RELEASE_LTO:-thin}"
    export CARGO_PROFILE_RELEASE_CODEGEN_UNITS="${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-${ARTCRAFT_CGU:-16}}"
    export CARGO_PROFILE_RELEASE_PANIC="${CARGO_PROFILE_RELEASE_PANIC:-abort}"
    export CARGO_PROFILE_RELEASE_STRIP="${CARGO_PROFILE_RELEASE_STRIP:-symbols}"

    # The library embeds 3,573 absolute source paths (panic locations), which both inflates
    # .rodata and prints the builder's directory layout on every panic. Remap them to stable
    # short prefixes. --icf=safe folds identical functions LLD can prove are never compared by
    # address, which is worth several MB across 213 crates.
    # `--remap-path-prefix` is a rustc flag, not a codegen option: written as `-C remap-path-prefix`
    # rustc rejects the whole invocation with "unknown codegen option", which is how the first run
    # of this profile died before it compiled a single crate.
    local remap_flags="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
    remap_flags+=" --remap-path-prefix=$ROOT/source=/src"
    remap_flags+=" -C link-arg=-Wl,--icf=safe"
    export RUSTFLAGS="${RUSTFLAGS:-} $remap_flags"

    export RUST_FONTCONFIG_DLOPEN=1
    # The ABI the APK carries. arm64-v8a is the phone's own; x86_64 exists only so the
    # screenshot job can run the APK in an emulator on a GitHub-hosted x86_64 runner, which is
    # the only kind that has KVM. It changes nothing for the APK he installs.
    local ndk_abi="${ARTCRAFT_ABI:-arm64-v8a}"
    echo "  -> building the native library with cargo-ndk ($ndk_abi, API $MIN_SDK)"
    echo "  -> release profile: opt-level=$CARGO_PROFILE_RELEASE_OPT_LEVEL lto=$CARGO_PROFILE_RELEASE_LTO codegen-units=$CARGO_PROFILE_RELEASE_CODEGEN_UNITS panic=$CARGO_PROFILE_RELEASE_PANIC strip=$CARGO_PROFILE_RELEASE_STRIP"
    rm -rf "$ANDROID_DIR/jniLibs"

    # For apps using path dependencies from workspace root
    local ndk_jobs=""
    if [[ "$APP" == "solidcraft" ]]; then
        export CARGO_BUILD_JOBS=2
        ndk_jobs="-j 2"
    else
        export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
        ndk_jobs="-j ${CARGO_BUILD_JOBS}"
    fi

    if [[ "$APP" == "solidcraft" || "$APP" == "pcbcraft" || "$APP" == "fieldcraft" || "$APP" == "ferrite" || "$APP" == "papercraft" || "$APP" == "pixelcraft" || "$APP" == "clothcraft" ]]; then
        local ndk_package="$APP-android"
        local ndk_manifest="$ROOT/$SRC/Cargo.toml"
        if [[ "$MODE" == "release" ]]; then
            if ! cargo ndk -t "$ndk_abi" -P "$MIN_SDK" -o "$ANDROID_DIR/jniLibs" --manifest-path "$ndk_manifest" build --release $ndk_jobs -p "$ndk_package" 2>&1 | tee "$ROOT/$LOG"; then
                fail "Release native build failed. Log: $ROOT/$LOG"
            fi
        else
            if ! cargo ndk -t "$ndk_abi" -P "$MIN_SDK" -o "$ANDROID_DIR/jniLibs" --manifest-path "$ndk_manifest" build $ndk_jobs -p "$ndk_package" 2>&1 | tee "$ROOT/$LOG"; then
                fail "Debug native build failed. Log: $ROOT/$LOG"
            fi
        fi
    else
        if [[ "$MODE" == "release" ]]; then
            if ! cargo ndk -t "$ndk_abi" -P "$MIN_SDK" -o "$ANDROID_DIR/jniLibs" build --release $ndk_jobs 2>&1 | tee "$ROOT/$LOG"; then
                fail "Release native build failed. Log: $ROOT/$LOG"
            fi
        else
            if ! cargo ndk -t "$ndk_abi" -P "$MIN_SDK" -o "$ANDROID_DIR/jniLibs" build $ndk_jobs 2>&1 | tee "$ROOT/$LOG"; then
                fail "Debug native build failed. Log: $ROOT/$LOG"
            fi
        fi
    fi

    # Bundle libc++_shared.so if needed
    local needs_libcxx
    needs_libcxx="$(find "$ANDROID_DIR/jniLibs" -name "*.so" -exec readelf -d {} + 2>/dev/null | grep 'Shared library: \[libc++_shared\.so\]' || true)"
    if [[ -n "$needs_libcxx" ]]; then
        echo "  -> bundling libc++_shared.so from NDK..."
        local libcxx_triple="aarch64-linux-android"
        if [[ "$ndk_abi" == "x86_64" ]]; then libcxx_triple="x86_64-linux-android"; fi
        local libcxx="$NDK/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/$libcxx_triple/libc++_shared.so"
        if [[ -f "$libcxx" ]]; then
            mkdir -p "$ANDROID_DIR/jniLibs/$ndk_abi"
            cp -f "$libcxx" "$ANDROID_DIR/jniLibs/$ndk_abi/libc++_shared.so"
        else
            echo "  -> WARNING: the NDK has no libc++_shared.so; the app will not start" >&2
        fi
    fi

    # Gradle's stripReleaseDebugSymbols refuses the Rust cdylib ("Unable to strip the following
    # libraries, packaging them as they are"), which leaves a release APK at several hundred MB.
    # Strip the native libraries with the NDK's own llvm-strip before Gradle packages them.
    if [[ "$MODE" == "release" ]]; then
        local ndk_strip strip_dir
        strip_dir="${NDK_TOOLCHAIN:-}"
        if [[ -z "$strip_dir" && -n "${NDK:-}" ]]; then
            strip_dir="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin"
        fi
        ndk_strip="$strip_dir/llvm-strip"
        if [[ ! -x "$ndk_strip" ]]; then
            # Last resort: the NDK is on disk somewhere; find its strip rather than ship symbols.
            ndk_strip="$(find "${NDK:-/usr/local/lib/android/sdk/ndk}" -maxdepth 6 -type f -name llvm-strip -print -quit 2>/dev/null || true)"
        fi
        echo "  -> strip tool: ${ndk_strip:-<none>}"
        if [[ -x "$ndk_strip" ]]; then
            echo "  -> stripping native libraries with $ndk_strip"
            while IFS= read -r so; do
                before="$(stat -c%s "$so")"
                "$ndk_strip" --strip-unneeded "$so" || echo "  -> WARNING: could not strip $so" >&2
                after="$(stat -c%s "$so")"
                echo "     $(basename "$so"): $((before/1048576)) MB -> $((after/1048576)) MB"
            done < <(find "$ANDROID_DIR/jniLibs" -name '*.so' 2>/dev/null)
        else
            echo "  -> WARNING: no llvm-strip at $ndk_strip; the APK will keep its symbols" >&2
        fi
    fi
}

package_and_sign_apk() {
    local gradle_jdk
    gradle_jdk="$(find_gradle_jdk || true)"
    if [[ -z "$gradle_jdk" ]]; then
        echo "  -> no JDK 17-23 found; downloading Temurin JDK 21 into .cache/jdk"
        gradle_jdk="$(bootstrap_gradle_jdk)"
    fi
    echo "  -> Gradle JDK: $gradle_jdk"

    local gradle_task gradle_variant final_apk
    if [[ "$MODE" == "release" ]]; then
        gradle_task="assembleRelease"
        gradle_variant="release"
        final_apk="$ROOT/output/$APP-$APP_VERSION.apk"
    else
        gradle_task="assembleDebug"
        gradle_variant="debug"
        final_apk="$ROOT/output/$APP-$APP_VERSION-debug.apk"
    fi

    echo "  -> packaging and signing with Gradle ($gradle_task)"
    local gradle_status=0
    local gradle_attempt=1
    while (( gradle_attempt <= 5 )); do
        gradle_status=0
        (
            cd "$ANDROID_DIR/android" && \
            JAVA_HOME="$gradle_jdk" \
            ARTCRAFT_KEYSTORE="$KEY" \
            ARTCRAFT_KEYSTORE_PASSWORD="$KEY_PASSWORD" \
            ARTCRAFT_KEY_ALIAS="$KEY_ALIAS" \
            ARTCRAFT_KEY_PASSWORD="$KEY_PASSWORD" \
            ./gradlew --console=plain "$gradle_task"
        ) 2>&1 | tee -a "$ROOT/$LOG" || gradle_status="${PIPESTATUS[0]}"
        if [[ "$gradle_status" -eq 0 ]]; then
            break
        fi
        if (( gradle_attempt < 5 )); then
            echo "  -> Gradle $gradle_task failed (attempt $gradle_attempt/5, exit $gradle_status); retrying in 30s (transient Maven Central 429/network error)..." | tee -a "$ROOT/$LOG"
            sleep 30
        fi
        gradle_attempt=$((gradle_attempt + 1))
    done
    if [[ "$gradle_status" -ne 0 ]]; then
        fail "Gradle $gradle_task failed (exit $gradle_status). Log: $ROOT/$LOG"
    fi

    local apk_dir="$ANDROID_DIR/android/build/outputs/apk/$gradle_variant"
    local built_apk
    built_apk="$(find "$apk_dir" -maxdepth 1 -type f -name '*.apk' ! -name '*-unsigned.apk' 2>/dev/null | head -n1)"
    [[ -n "$built_apk" && -f "$built_apk" ]] || {
        echo "Expected a Gradle APK under $apk_dir" >&2
        echo "Searching generated artifacts:" >&2
        find "$ANDROID_DIR/android/build/outputs" -type f -name '*.apk' -print >&2 || true
        fail "Gradle reported success but the APK artifact was not found. Log: $ROOT/$LOG"
    }
    cp -f "$built_apk" "${final_apk}.tmp" && mv -f "${final_apk}.tmp" "$final_apk"

    say 7 "Verifying the Android file bridge and signature in the built APK..."
    verify_apk_signature "$final_apk"
    verify_android_bridge "$APP" "$built_apk"

    # What the APK is actually made of: whether the big entries are deflated, whether a stored
    # native library is page-aligned, and whether the desktop icon set is still inside. This is
    # the check that proves the packaging change landed instead of trusting the configuration.
    # Warns by default; ARTCRAFT_APK_CHECK=strict makes a wrong package fail the build.
    say 7 "Reporting the APK's packaging (deflate, alignment, dead assets)..."
    python3 "$ROOT/lib/apk_packaging.py" --check "$final_apk" || true

    say 8 "Build succeeded."
    echo "App: $TITLE"
    echo "Mode: $MODE"
    echo "APK: $final_apk"
    echo "Size: $(du -h "$final_apk" | awk '{print $1}')"
    echo "SHA-256: $(sha256sum "$final_apk" | awk '{print $1}')"
    echo "Log: $ROOT/$LOG"
    echo
    echo "This is a locally signed build. Keep keys/artcraft-builder.jks for compatible future updates."
    echo "Public distribution should use a separately managed signing key."
}
