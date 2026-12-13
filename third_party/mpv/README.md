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

## Source versions

The `libmpv-2.dll` in NeatLive releases is built from exactly these sources
(MSYS2 UCRT64, GCC 16.2.0). Each project's own license applies to its code;
the corresponding source is at the commit given.

| Project | Tag | Commit |
| --- | --- | --- |
| [mpv](https://github.com/mpv-player/mpv) | v0.42.0 | `b0841e8c4d156b8403dc1876c4cbd9011eb583f3` |
| [FFmpeg](https://github.com/FFmpeg/FFmpeg) | n9.1 | `74e4393595cf2b5857f0da925c4e0dd74ea306e5` |
| [libplacebo](https://github.com/haasn/libplacebo) | v7.387.0 | `275f7dea27924cdd34ab2e6c20e448b6bc4fab65` |
| [libass](https://github.com/libass/libass) | 0.17.5 | `4a05d8127f525943ebf45fdc6497c9e665947f0d` |
| [HarfBuzz](https://github.com/harfbuzz/harfbuzz) | 15.2.0 | `ed51d202cfd0c29372d3ee056eb0dc715688a410` |
| [FreeType](https://github.com/freetype/freetype) | VER-2-15-0 | `37515cf56ba3349656049edbed89ffc6f6466f2d` |
| [FriBidi](https://github.com/fribidi/fribidi) | v1.0.18 | `15393e4937aa95bcf865d92143735746aeb654fa` |

Build options are in [`tools/build-libmpv.sh`](../../tools/build-libmpv.sh).
