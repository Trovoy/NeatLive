# libmpv

The player loads `libmpv-2.dll` at runtime. It is not committed to the
repository.

The DLL in use (about 17 MB) is built from source by
[`tools/build-libmpv.sh`](../../tools/build-libmpv.sh) in an MSYS2 UCRT64
shell. It keeps only what live streaming needs: H.264/HEVC/AAC/MP3 decoding,
FLV/HLS/MPEG-TS/MP4 demuxing, HTTPS through Windows schannel (so no
`cacert.pem` is needed), D3D11/DXVA2/NVDEC hardware decoding and OpenGL
output. Everything else (FFmpeg, libplacebo, libass, FreeType, HarfBuzz,
FriBidi) is linked statically into the one DLL. There is no Lua, so mpv
options that rely on scripts (such as `osc`) do nothing.

The script writes `libmpv-2.dll` and `libmpv.dll.a` into this folder;
`include/` holds the matching headers. Release builds pack the DLL (deflate)
into the executable, which unpacks it to `%LOCALAPPDATA%\NeatLive\mpv\<hash>\`
on first run and checks its SHA-256 before every load (see
`crates/app/src/bundled_mpv.rs`); debug builds copy it next
to the executable.

Licenses of the bundled components are listed in
[THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md).
