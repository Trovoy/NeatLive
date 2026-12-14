#!/usr/bin/env bash
# Builds the Android APK: cargo-apk compiles the native libraries, then this
# packs them with our own manifest, Java (MainActivity) and icon, which
# cargo-apk can't add.
#
#   tools/build-android.sh [x86_64|arm64|all]     (default: all)
#
# Needs ANDROID_HOME, ANDROID_NDK_ROOT and JAVA_HOME. Signs with
# NEATLIVE_KEYSTORE / NEATLIVE_KEYSTORE_PASS (and NEATLIVE_KEY_ALIAS, default
# the keystore's only key), else with the Android debug key.
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/.."
root=$PWD
# Windows tools (apksigner, javac) need Windows paths, not Git Bash ones.
home=$HOME; command -v cygpath >/dev/null && { home=$(cygpath -m "$HOME"); root=$(cygpath -m "$PWD"); }
which=${1:-all}
case $which in
  x86_64) targets=(x86_64-linux-android) ;;
  arm64) targets=(aarch64-linux-android) ;;
  all) targets=(x86_64-linux-android aarch64-linux-android) ;;
  *) echo "usage: $0 [x86_64|arm64|all]"; exit 2 ;;
esac

bt=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
jar=$(ls -d "$ANDROID_HOME"/platforms/android-* | sort -V | tail -1)/android.jar
ext=; [[ -f "$bt/d8.bat" ]] && ext=.bat
exe=; sep=:; [[ -f "$bt/aapt2.exe" ]] && { exe=.exe; sep=";"; }

src=crates/android-poc
package=$(sed -n 's/^package = "\(.*\)"/\1/p' $src/Cargo.toml)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
IFS=. read -r ma mi pa <<<"$version"
# Same scheme as cargo-apk used, so installed builds update in place.
code=$((0x1000000 + ma * 65536 + mi * 256 + pa))

# Native libraries, signed with the debug key here; only the .so files are used.
export CARGO_APK_RELEASE_KEYSTORE=${CARGO_APK_RELEASE_KEYSTORE:-$home/.android/debug.keystore}
export CARGO_APK_RELEASE_KEYSTORE_PASSWORD=${CARGO_APK_RELEASE_KEYSTORE_PASSWORD:-android}
out=target/android
rm -rf "$out" && mkdir -p "$out/classes"
for t in "${targets[@]}"; do
  cargo apk build -p neat-live-android --release --target "$t"
  (cd "$out" && "$JAVA_HOME/bin/jar" xf "$root/target/release/apk/NeatLivePoC.apk" lib)
done

# Java.
"$JAVA_HOME/bin/javac" -nowarn -Xlint:-options -encoding UTF-8 -source 8 -target 8 -bootclasspath "$jar$sep$bt/core-lambda-stubs.jar" -d "$out/classes" \
  $(find $src/android/java -name "*.java")
"$bt/d8$ext" --release --min-api 26 --lib "$jar" --output "$out" $(find "$out/classes" -name '*.class')

# Resources and manifest.
"$bt/aapt2$exe" compile --dir $src/android/res -o "$out/res.zip"
"$bt/aapt2$exe" link -o "$out/base.apk" -I "$jar" --manifest $src/android/AndroidManifest.xml \
  --rename-manifest-package "$package" --min-sdk-version 26 --target-sdk-version 35 \
  --version-code $code --version-name "$version" "$out/res.zip"

# Pack, align, sign.
(cd "$out" && "$bt/aapt$exe" add -0 .so base.apk classes.dex $(find lib -name '*.so') >/dev/null)
"$bt/zipalign$exe" -f -p 4 "$out/base.apk" "$out/aligned.apk"
apk="$out/NeatLive-$version.apk"
if [[ -n "${NEATLIVE_KEYSTORE:-}" ]]; then
  "$bt/apksigner$ext" sign --ks "$NEATLIVE_KEYSTORE" --ks-pass env:NEATLIVE_KEYSTORE_PASS \
    ${NEATLIVE_KEY_ALIAS:+--ks-key-alias "$NEATLIVE_KEY_ALIAS"} --out "$apk" "$out/aligned.apk"
else
  "$bt/apksigner$ext" sign --ks "$home/.android/debug.keystore" --ks-pass pass:android --out "$apk" "$out/aligned.apk"
fi
echo "built $apk"
