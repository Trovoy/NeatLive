#!/usr/bin/env bash
# Build a slim libmpv.so for NeatLive on Android, from Windows, with the NDK.
#
# The same cut-down set as the Windows build (tools/build-libmpv.sh): H.264/
# HEVC/AAC/MP3 decoding, FLV/HLS/MPEG-TS/MP4 demuxing. Differences:
#   * HTTPS through mbedtls (Android has no TLS library a native .so can use)
#   * MediaCodec hardware decoding, shown through AImageReader + EGL
#   * AAudio / OpenSL ES audio, OpenGL ES output
# Everything is linked statically into one libmpv.so; the only libraries it
# needs are the ones every Android device has.
#
# Run inside an MSYS2 UCRT64 shell, once per ABI:
#   NDK=D:/Android/sdk/ndk/<version> ABI=x86_64 bash tools/build-libmpv-android.sh
# ABI is x86_64 (emulator) or arm64-v8a (phones). Needs the same MSYS2
# packages as tools/build-libmpv.sh. Sources are shared with that build.
set -euo pipefail

: "${NDK:?set NDK to the Android NDK folder}"
ABI=${ABI:-x86_64}
API=${API:-26}
ROOT=${ROOT:-/d/Build/mpvlite}
SRC=$ROOT/src
BUILD=$ROOT/android-$ABI/build
# Meson refuses a Windows path as the prefix of an Android build, so every
# library installs to /prefix under DESTDIR, and pkgconf adds DESTDIR back.
DEST=$ROOT/android-$ABI/root
P=$DEST/prefix
OUT=${OUT:-$(cd "$(dirname "$0")/.." && pwd)/third_party/mpv-android/$ABI}
J=$(nproc)

case $ABI in
  x86_64) TRIPLE=x86_64-linux-android; CPU=x86_64; FFARCH=x86_64 ;;
  arm64-v8a) TRIPLE=aarch64-linux-android; CPU=aarch64; FFARCH=aarch64 ;;
  *) echo "unknown ABI $ABI"; exit 1 ;;
esac

MBEDTLS_TAG=v3.6.5

NDK=$(cygpath -m "$NDK")
TC=$NDK/toolchains/llvm/prebuilt/windows-x86_64
CC="$TC/bin/clang.exe"
CXX="$TC/bin/clang++.exe"
TARGET=--target=$TRIPLE$API

export HOME=${HOME:-$ROOT}
export USERPROFILE=${USERPROFILE:-$(cygpath -w "$HOME")}
mkdir -p "$SRC" "$BUILD" "$P"
DESTM=$(cygpath -m "$DEST")
PM=$DESTM/prefix
unset PKG_CONFIG_PATH
export PKG_CONFIG_LIBDIR=$PM/lib/pkgconfig
export PKG_CONFIG_SYSROOT_DIR=$DESTM
export PKG_CONFIG="pkgconf --static"
export DESTDIR=$DESTM
# Keep MSYS2 from turning /prefix into C:/msys64/prefix for native tools.
export MSYS2_ARG_CONV_EXCL="--prefix=;-DCMAKE_INSTALL_PREFIX="
CFLAGS="-O2 -fPIC -ffunction-sections -fdata-sections -ffile-prefix-map=$(cygpath -m "$ROOT")=/build"

clone() { # repo dir tag
  [ -d "$SRC/$2/.git" ] || git clone -q --depth 1 --branch "$3" --recurse-submodules --shallow-submodules \
    "https://github.com/$1.git" "$SRC/$2"
}
clone Mbed-TLS/mbedtls mbedtls "$MBEDTLS_TAG"

CROSS=$BUILD/cross.ini
cat >"$CROSS" <<EOF
[binaries]
c = ['$CC', '$TARGET']
cpp = ['$CXX', '$TARGET']
ar = '$TC/bin/llvm-ar.exe'
strip = '$TC/bin/llvm-strip.exe'
pkg-config = 'pkgconf'

[built-in options]
c_args = [$(printf "'%s'," $CFLAGS)]
cpp_args = [$(printf "'%s'," $CFLAGS)]

[host_machine]
system = 'android'
cpu_family = '$CPU'
cpu = '$CPU'
endian = 'little'
EOF

meson_lib() { # name src-dir [options...]
  local name=$1 dir=$2; shift 2
  [ -f "$BUILD/$name.done" ] && return
  echo "== $name"
  rm -rf "$BUILD/$name"
  meson setup "$BUILD/$name" "$SRC/$dir" --cross-file="$CROSS" --prefix=/prefix --libdir=lib \
    --buildtype=release --default-library=static --prefer-static -Db_ndebug=true "$@" \
    >"$BUILD/$name.log" 2>&1 || { tail -30 "$BUILD/$name.log"; exit 1; }
  ninja -C "$BUILD/$name" -j"$J" install >>"$BUILD/$name.log" 2>&1 || { tail -30 "$BUILD/$name.log"; exit 1; }
  touch "$BUILD/$name.done"
}

if [ ! -f "$BUILD/mbedtls.done" ]; then
  echo "== mbedtls"
  rm -rf "$BUILD/mbedtls"
  cmake -S "$SRC/mbedtls" -B "$BUILD/mbedtls" -G Ninja -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI="$ABI" -DANDROID_PLATFORM="android-$API" \
    -DCMAKE_INSTALL_PREFIX=/prefix -DCMAKE_INSTALL_LIBDIR=lib \
    -DENABLE_PROGRAMS=OFF -DENABLE_TESTING=OFF -DUSE_SHARED_MBEDTLS_LIBRARY=OFF \
    -DCMAKE_C_FLAGS="$CFLAGS" >"$BUILD/mbedtls.log" 2>&1 || { tail -30 "$BUILD/mbedtls.log"; exit 1; }
  ninja -C "$BUILD/mbedtls" -j"$J" install >>"$BUILD/mbedtls.log" 2>&1 || { tail -30 "$BUILD/mbedtls.log"; exit 1; }
  touch "$BUILD/mbedtls.done"
fi

meson_lib freetype freetype -Dbrotli=disabled -Dbzip2=disabled -Dharfbuzz=disabled \
  -Dpng=disabled -Dzlib=disabled -Dmmap=enabled
meson_lib fribidi fribidi -Ddocs=false -Dbin=false -Dtests=false
meson_lib harfbuzz harfbuzz -Dglib=disabled -Dgobject=disabled -Dcairo=disabled -Dicu=disabled \
  -Dfreetype=enabled -Dgraphite2=disabled -Dchafa=disabled -Dtests=disabled -Ddocs=disabled \
  -Dutilities=disabled -Dintrospection=disabled -Dbenchmark=disabled -Dpng=disabled -Dzlib=disabled
meson_lib libass libass -Dfontconfig=disabled -Ddirectwrite=disabled -Dlibunibreak=disabled -Dasm=disabled \
  -Drequire-system-font-provider=false \
  -Dtest=disabled -Dcompare=disabled -Dprofile=disabled -Dfuzz=disabled -Dcheckasm=disabled
meson_lib libplacebo libplacebo -Dvulkan=disabled -Dopengl=enabled -Dd3d11=disabled \
  -Dshaderc=disabled -Dglslang=disabled -Dlcms=disabled -Dlibdovi=disabled -Dxxhash=disabled \
  -Dunwind=disabled -Ddemos=false -Dtests=false -Dbench=false -Dfuzz=false

if [ ! -f "$BUILD/ffmpeg.done" ]; then
  echo "== ffmpeg"
  rm -rf "$BUILD/ffmpeg" && mkdir -p "$BUILD/ffmpeg" && cd "$BUILD/ffmpeg"
  # mbedtls is Apache-2.0, which FFmpeg only combines with under (L)GPL v3.
  "$SRC/ffmpeg/configure" --prefix=/prefix --target-os=android --arch=$FFARCH \
    --enable-cross-compile --cc="$CC" --cxx="$CXX" --ar="$TC/bin/llvm-ar.exe" \
    --ranlib="$TC/bin/llvm-ranlib.exe" --nm="$TC/bin/llvm-nm.exe" --strip="$TC/bin/llvm-strip.exe" \
    --pkg-config=pkgconf --pkg-config-flags=--static \
    --enable-static --disable-shared --enable-pic --disable-programs --disable-doc --disable-debug \
    --disable-autodetect --disable-everything --enable-version3 \
    --enable-network --enable-mbedtls --enable-jni --enable-mediacodec \
    --enable-avfilter --enable-swresample --enable-swscale \
    --enable-protocol=file,http,https,tcp,tls,crypto,httpproxy,data \
    --enable-demuxer=flv,live_flv,hls,mpegts,mov,aac,mp3,h264,hevc \
    --enable-decoder=h264,hevc,aac,aac_latm,mp3,mp3float,h264_mediacodec,hevc_mediacodec \
    --enable-parser=h264,hevc,aac,aac_latm,mpegaudio \
    --enable-bsf=h264_mp4toannexb,hevc_mp4toannexb,aac_adtstoasc,extract_extradata,null \
    --enable-filter=abuffer,abuffersink,buffer,buffersink,aformat,format,anull,null,aresample,scale,volume \
    --extra-cflags="$TARGET $CFLAGS -I$PM/include" --extra-ldflags="$TARGET -L$PM/lib" \
    >"$BUILD/ffmpeg.log" 2>&1 || { tail -30 "$BUILD/ffmpeg.log"; tail -30 "$BUILD/ffmpeg/ffbuild/config.log"; exit 1; }
  # FFmpeg records its configure line (with this computer's folders) in
  # every library; nothing needs it.
  sed -i 's/^#define FFMPEG_CONFIGURATION .*/#define FFMPEG_CONFIGURATION ""/' config.h
  make -j"$J" install >>"$BUILD/ffmpeg.log" 2>&1 || { tail -30 "$BUILD/ffmpeg.log"; exit 1; }
  touch "$BUILD/ffmpeg.done"
fi

echo "== mpv"
rm -rf "$BUILD/mpv"
# libc++ is linked statically by hand: mpv links with the C driver, which
# ignores -static-libstdc++, while HarfBuzz and libplacebo need it.
# av_jni_set_java_vm: the app hands its Java VM to FFmpeg (MediaCodec needs
# it) through libmpv.so, which otherwise exports only the mpv_* functions.
meson setup "$BUILD/mpv" "$SRC/mpv" --cross-file="$CROSS" --prefix=/prefix --libdir=lib \
  --buildtype=release --default-library=shared --prefer-static -Db_ndebug=true \
  -Dlibmpv=true -Dcplayer=false -Dtests=false -Dfuzzers=false \
  -Dlua=disabled -Djavascript=disabled -Dlibarchive=disabled -Dlibbluray=disabled \
  -Ddvdnav=disabled -Dcdda=disabled -Duchardet=disabled -Drubberband=disabled -Dzimg=disabled \
  -Dlcms2=disabled -Dvapoursynth=disabled -Dvulkan=disabled -Dshaderc=disabled \
  -Dspirv-cross=disabled -Djpeg=disabled -Dsdl2-audio=disabled -Dsdl2-video=disabled \
  -Dsdl2-gamepad=disabled -Dopenal=disabled -Diconv=disabled -Dzlib=disabled \
  -Dmanpage-build=disabled -Dhtml-build=disabled -Dpdf-build=disabled -Dlibcurl=disabled \
  -Dgl=enabled -Degl-android=enabled -Dandroid-media-ndk=enabled \
  -Daaudio=enabled -Dopensles=enabled -Daudiotrack=enabled -Dlibavdevice=disabled \
  -Dc_link_args="-Wl,--gc-sections -s -lc++_static -lc++abi -Wl,--undefined=av_jni_set_java_vm -Wl,--export-dynamic-symbol=av_jni_set_java_vm" \
  >"$BUILD/mpv.log" 2>&1 || { tail -40 "$BUILD/mpv.log"; exit 1; }
# mpv records its meson options the same way.
sed -i 's/^#define CONFIGURATION .*/#define CONFIGURATION ""/' "$BUILD/mpv/config.h"
ninja -C "$BUILD/mpv" -j"$J" >>"$BUILD/mpv.log" 2>&1 || { tail -40 "$BUILD/mpv.log"; exit 1; }

mkdir -p "$OUT"
cp "$BUILD/mpv/libmpv.so" "$OUT/libmpv.so"
echo "== done: $(du -h "$OUT/libmpv.so" | cut -f1) -> $OUT/libmpv.so"
echo "Needs:"; "$TC/bin/llvm-readelf.exe" -d "$OUT/libmpv.so" | grep NEEDED
