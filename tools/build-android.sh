#!/usr/bin/env bash
# Builds the Android APK: cargo-apk compiles the native libraries, then this
# packs them with our own manifest, Java (MainActivity) and icon, which
# cargo-apk can't add.
#
#   tools/build-android.sh [x86_64|arm64|all]     (default: all)
#
# Needs ANDROID_HOME, ANDROID_NDK_ROOT and JAVA_HOME. Signs with
# NEATLIVE_KEYSTORE and its password from NEATLIVE_KEYSTORE_PASS_FILE (a file)
# or NEATLIVE_KEYSTORE_PASS (and NEATLIVE_KEY_ALIAS, default the keystore's
# only key), else with the Android debug key.
set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/.."
root=$PWD
# Windows tools (apksigner, javac) need Windows paths, not Git Bash ones.
home=$HOME; command -v cygpath >/dev/null && { home=$(cygpath -m "$HOME"); root=$(cygpath -m "$PWD"); }

# Paths compiled into the libraries (for panic and assert messages) would
# otherwise include this computer's folders, and with them the user name:
# rewrite them to neutral names, in both slash forms (as build-release.ps1).
maps=()
add_map() {
  local from=$1 to=$2 w m
  [[ -n "$from" && -d "$from" ]] || return 0
  if command -v cygpath >/dev/null; then w=$(cygpath -w "$from"); m=$(cygpath -m "$from"); else w=$from; m=$from; fi
  maps+=("$w=$to" "$m=$to" "$(cd "$from" && pwd)=$to")
}
add_map "${CARGO_HOME:-$HOME/.cargo}" /cargo
add_map "${RUSTUP_HOME:-$HOME/.rustup}" /rustup
add_map "$PWD" /neatlive
add_map "${ANDROID_NDK_ROOT:-}" /ndk
rustflags=() cflags=()
for m in "${maps[@]}"; do rustflags+=("--remap-path-prefix=$m"); cflags+=("-ffile-prefix-map=$m"); done
# 0x1F-separated, so paths with spaces stay whole.
CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f'; echo "${rustflags[*]}")
export CARGO_ENCODED_RUSTFLAGS
unset RUSTFLAGS
# C code built by the cc crate (QuickJS) records its source path the same way.
export CFLAGS="${cflags[*]}"
# What must not be found in what we ship: the user name and this computer's folders.
leaks=("$(basename "$HOME")" "${maps[@]%%=*}")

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
  (cd "$out" && "$JAVA_HOME/bin/jar" xf "$root/target/release/apk/NeatLive.apk" lib)
done

# Java.
"$JAVA_HOME/bin/javac" -nowarn -Xlint:-options -encoding UTF-8 -source 8 -target 8 -bootclasspath "$jar$sep$bt/core-lambda-stubs.jar" -d "$out/classes" \
  $(find $src/android/java -name "*.java")
"$bt/d8$ext" --release --min-api 26 --lib "$jar" --output "$out" $(find "$out/classes" -name '*.class')

# Resources, manifest, and the license texts as assets.
mkdir -p "$out/assets" && cp LICENSE THIRD_PARTY_LICENSES.txt "$out/assets/"
"$bt/aapt2$exe" compile --dir $src/android/res -o "$out/res.zip"
"$bt/aapt2$exe" link -o "$out/base.apk" -I "$jar" --manifest $src/android/AndroidManifest.xml -A "$out/assets" \
  --rename-manifest-package "$package" --min-sdk-version 26 --target-sdk-version 35 \
  --version-code $code --version-name "$version" "$out/res.zip"

# Pack, align, sign.
(cd "$out" && "$bt/aapt$exe" add -0 .so base.apk classes.dex $(find lib -name '*.so') >/dev/null)
"$bt/zipalign$exe" -f -p 4 "$out/base.apk" "$out/aligned.apk"

# Check: nothing of this computer's user folder or paths may remain.
mkdir -p "$out/check" && (cd "$out/check" && "$JAVA_HOME/bin/jar" xf ../aligned.apk)
for s in "${leaks[@]}"; do
  if grep -r -a -q -F -- "$s" "$out/check"; then
    echo "error: the APK still contains \"$s\":" >&2
    grep -r -a -l -F -- "$s" "$out/check" >&2
    exit 1
  fi
done
# Any Windows or MSYS folder path at all (libmpv is built elsewhere).
if grep -r -a -q -E '[A-Za-z]:[\\/][A-Za-z0-9_.-]+[\\/]|/[a-z]/(Build|Code|Users|Android|msys64)/' "$out/check"; then
  echo "error: the APK still contains a path of this computer:" >&2
  grep -r -a -l -E '[A-Za-z]:[\\/][A-Za-z0-9_.-]+[\\/]|/[a-z]/(Build|Code|Users|Android|msys64)/' "$out/check" >&2
  exit 1
fi
rm -rf "$out/check"
apk="$out/NeatLive-$version.apk"
if [[ -n "${NEATLIVE_KEYSTORE:-}" ]]; then
  pass=env:NEATLIVE_KEYSTORE_PASS
  [[ -n "${NEATLIVE_KEYSTORE_PASS_FILE:-}" ]] && pass=file:$NEATLIVE_KEYSTORE_PASS_FILE
  "$bt/apksigner$ext" sign --ks "$NEATLIVE_KEYSTORE" --ks-pass "$pass" \
    ${NEATLIVE_KEY_ALIAS:+--ks-key-alias "$NEATLIVE_KEY_ALIAS"} --out "$apk" "$out/aligned.apk"
else
  "$bt/apksigner$ext" sign --ks "$home/.android/debug.keystore" --ks-pass pass:android --out "$apk" "$out/aligned.apk"
fi
echo "built $apk"
