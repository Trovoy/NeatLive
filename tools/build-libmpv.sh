#!/usr/bin/env bash
# Build a slim, self-contained libmpv-2.dll for SimpleLive (Windows x64).
#
# Keeps only what live streaming needs: H.264/HEVC/AAC/MP3 decoding,
# FLV/HLS/MPEG-TS/MP4 demuxing, HTTP(S) via Windows schannel, D3D11/DXVA2/
# NVDEC hardware decoding and OpenGL output. Everything is linked statically
# into one DLL.
#
# Run inside an MSYS2 UCRT64 shell:
#   MSYSTEM=UCRT64 C:/msys64/usr/bin/bash.exe -lc "bash tools/build-libmpv.sh"
# Needs: git make diffutils and mingw-w64-ucrt-x86_64-{gcc,meson,ninja,
# pkgconf,nasm,cmake,python,python-jinja,ffnvcodec-headers}.
set -euo pipefail

ROOT=${ROOT:-/d/Build/mpvlite}
SRC=$ROOT/src
BUILD=$ROOT/build
P=$ROOT/prefix
OUT=${OUT:-$(cd "$(dirname "$0")/.." && pwd)/third_party/mpv}
J=$(nproc)

MPV_TAG=v0.42.0
PLACEBO_TAG=v7.387.0
LIBASS_TAG=0.17.5
FRIBIDI_TAG=v1.0.18
HARFBUZZ_TAG=15.2.0
FREETYPE_TAG=VER-2-15-0
FFMPEG_TAG=${FFMPEG_TAG:-n9.1}

export HOME=${HOME:-$ROOT}
# meson (Python) finds the home directory through USERPROFILE on Windows.
export USERPROFILE=${USERPROFILE:-$(cygpath -w "$HOME")}
mkdir -p "$SRC" "$BUILD" "$P"
export PKG_CONFIG_PATH=$P/lib/pkgconfig
export PKG_CONFIG="pkgconf --static"
# -ffile-prefix-map: keep the build folder's location (and so the builder's
# drive and user name) out of the DLL's embedded file names.
export CFLAGS="-O2 -ffunction-sections -fdata-sections -ffile-prefix-map=$ROOT=/build -ffile-prefix-map=$(cygpath -m "$ROOT")=/build"
export CXXFLAGS="$CFLAGS"

clone() { # repo dir tag
  [ -d "$SRC/$2/.git" ] || git clone -q --depth 1 --branch "$3" --recurse-submodules --shallow-submodules \
    "https://github.com/$1.git" "$SRC/$2"
}

meson_lib() { # name src-dir [options...]
  local name=$1 dir=$2; shift 2
  [ -f "$BUILD/$name.done" ] && return
  echo "== $name"
  rm -rf "$BUILD/$name"
  meson setup "$BUILD/$name" "$SRC/$dir" --prefix="$P" --libdir=lib --buildtype=release \
    --default-library=static --prefer-static -Db_ndebug=true "$@" >"$BUILD/$name.log" 2>&1 \
    || { tail -30 "$BUILD/$name.log"; exit 1; }
  ninja -C "$BUILD/$name" -j"$J" install >>"$BUILD/$name.log" 2>&1 || { tail -30 "$BUILD/$name.log"; exit 1; }
  touch "$BUILD/$name.done"
}

clone freetype/freetype freetype "$FREETYPE_TAG"
clone fribidi/fribidi fribidi "$FRIBIDI_TAG"
clone harfbuzz/harfbuzz harfbuzz "$HARFBUZZ_TAG"
clone libass/libass libass "$LIBASS_TAG"
clone haasn/libplacebo libplacebo "$PLACEBO_TAG"
clone FFmpeg/FFmpeg ffmpeg "$FFMPEG_TAG"
clone mpv-player/mpv mpv "$MPV_TAG"

meson_lib freetype freetype -Dbrotli=disabled -Dbzip2=disabled -Dharfbuzz=disabled \
  -Dpng=disabled -Dzlib=disabled -Dmmap=enabled
meson_lib fribidi fribidi -Ddocs=false -Dbin=false -Dtests=false
meson_lib harfbuzz harfbuzz -Dglib=disabled -Dgobject=disabled -Dcairo=disabled -Dicu=disabled \
  -Dfreetype=enabled -Dgraphite2=disabled -Dchafa=disabled -Dtests=disabled -Ddocs=disabled \
  -Dutilities=disabled -Dintrospection=disabled -Dbenchmark=disabled -Dpng=disabled -Dzlib=disabled
meson_lib libass libass -Dfontconfig=disabled -Ddirectwrite=enabled -Dlibunibreak=disabled \
  -Dtest=disabled -Dcompare=disabled -Dprofile=disabled -Dfuzz=disabled -Dcheckasm=disabled
meson_lib libplacebo libplacebo -Dvulkan=disabled -Dopengl=enabled -Dd3d11=disabled \
  -Dshaderc=disabled -Dglslang=disabled -Dlcms=disabled -Dlibdovi=disabled -Dxxhash=disabled \
  -Dunwind=disabled -Ddemos=false -Dtests=false -Dbench=false -Dfuzz=false

if [ ! -f "$BUILD/ffmpeg.done" ]; then
  echo "== ffmpeg"
  rm -rf "$BUILD/ffmpeg" && mkdir -p "$BUILD/ffmpeg" && cd "$BUILD/ffmpeg"
  "$SRC/ffmpeg/configure" --prefix="$P" --target-os=mingw32 --arch=x86_64 \
    --enable-static --disable-shared --disable-programs --disable-doc --disable-debug \
    --disable-autodetect --disable-everything \
    --enable-network --enable-schannel \
    --enable-avfilter --enable-avdevice --enable-swresample --enable-swscale \
    --enable-protocol=file,http,https,tcp,tls,crypto,httpproxy,data \
    --enable-demuxer=flv,live_flv,hls,mpegts,mov,aac,mp3,h264,hevc \
    --enable-decoder=h264,hevc,aac,aac_latm,mp3,mp3float \
    --enable-parser=h264,hevc,aac,aac_latm,mpegaudio \
    --enable-bsf=h264_mp4toannexb,hevc_mp4toannexb,aac_adtstoasc,extract_extradata,null \
    --enable-d3d11va --enable-dxva2 --enable-ffnvcodec --enable-nvdec \
    --enable-hwaccel=h264_d3d11va,h264_d3d11va2,hevc_d3d11va,hevc_d3d11va2,h264_dxva2,hevc_dxva2,h264_nvdec,hevc_nvdec \
    --enable-filter=abuffer,abuffersink,buffer,buffersink,aformat,format,anull,null,aresample,scale,volume \
    --extra-cflags="$CFLAGS" >"$BUILD/ffmpeg.log" 2>&1 || { tail -30 "$BUILD/ffmpeg.log"; exit 1; }
  # FFmpeg records its configure line (with this computer's folders) in
  # every library; nothing needs it.
  sed -i 's/^#define FFMPEG_CONFIGURATION .*/#define FFMPEG_CONFIGURATION ""/' config.h
  make -j"$J" install >>"$BUILD/ffmpeg.log" 2>&1 || { tail -30 "$BUILD/ffmpeg.log"; exit 1; }
  touch "$BUILD/ffmpeg.done"
fi

echo "== mpv"
# mpv 0.42 builds vf_d3d11vpp (d3d-hwaccel) without the d3d11_helpers.c it
# calls unless the D3D11 renderer is enabled too. Compile the helpers then.
if ! grep -q "simplelive: d3d11 helpers" "$SRC/mpv/meson.build"; then
  python - "$SRC/mpv/meson.build" <<'PY'
import sys
p = sys.argv[1]
s = open(p, encoding="utf-8").read()
old = "                     'video/filter/vf_d3d11vpp.c')\n"
new = old + ("    # simplelive: d3d11 helpers\n"
             "    if not (features['d3d11'] or features['egl-angle-win32'] or (features['vulkan'] and win32))\n"
             "        sources += files('video/out/gpu/d3d11_helpers.c')\n"
             "    endif\n")
assert s.count(old) == 1, "vf_d3d11vpp anchor not found"
open(p, "w", encoding="utf-8").write(s.replace(old, new))
PY
fi
rm -rf "$BUILD/mpv"
meson setup "$BUILD/mpv" "$SRC/mpv" --prefix="$P" --libdir=lib --buildtype=release \
  --default-library=shared --prefer-static -Db_ndebug=true \
  -Dlibmpv=true -Dcplayer=false -Dtests=false -Dfuzzers=false \
  -Dlua=disabled -Djavascript=disabled -Dlibarchive=disabled -Dlibbluray=disabled \
  -Ddvdnav=disabled -Dcdda=disabled -Duchardet=disabled -Drubberband=disabled -Dzimg=disabled \
  -Dlcms2=disabled -Dvapoursynth=disabled -Dvulkan=disabled -Dshaderc=disabled \
  -Dspirv-cross=disabled -Dd3d11=disabled -Djpeg=disabled -Dsdl2-audio=disabled \
  -Dsdl2-video=disabled -Dsdl2-gamepad=disabled -Dopenal=disabled -Diconv=disabled \
  -Dzlib=disabled -Dmanpage-build=disabled -Dhtml-build=disabled -Dpdf-build=disabled \
  -Dgl=enabled -Dgl-win32=enabled -Dgl-dxinterop=enabled -Dd3d-hwaccel=enabled \
  -Dcuda-hwaccel=enabled -Dcuda-interop=enabled -Dwasapi=enabled -Dlibavdevice=enabled \
  -Dlibcurl=disabled -Dc_args="$CFLAGS -DHAVE_DXGI_DEBUG_D3D11=1" \
  -Dc_link_args="-static -Wl,--gc-sections -s -lstdc++" >"$BUILD/mpv.log" 2>&1 \
  || { tail -40 "$BUILD/mpv.log"; exit 1; }
# mpv records its meson options the same way.
sed -i 's/^#define CONFIGURATION .*/#define CONFIGURATION ""/' "$BUILD/mpv/config.h"
ninja -C "$BUILD/mpv" -j"$J" >>"$BUILD/mpv.log" 2>&1 || { tail -40 "$BUILD/mpv.log"; exit 1; }

dll=$(ls "$BUILD"/mpv/libmpv-2.dll)
mkdir -p "$OUT"
cp "$dll" "$OUT/libmpv-2.dll"
echo "== done: $(du -h "$OUT/libmpv-2.dll" | cut -f1) -> $OUT/libmpv-2.dll"
echo "DLL imports:"; objdump -p "$OUT/libmpv-2.dll" | grep "DLL Name" | sort -u
