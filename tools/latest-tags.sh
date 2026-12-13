#!/usr/bin/env bash
for r in mpv-player/mpv haasn/libplacebo libass/libass fribidi/fribidi harfbuzz/harfbuzz freetype/freetype FFmpeg/FFmpeg; do
  t=$(git ls-remote --tags --refs "https://github.com/$r.git" 2>/dev/null | awk -F/ '{print $3}' \
      | grep -E '^(v|n|VER-)?[0-9][0-9._-]*$' | sort -V | tail -1)
  echo "$r $t"
done
