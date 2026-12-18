#!/usr/bin/env bash
# Records aw's demo and makes every asset from it (scripts/README.md):
#
#   scripts/demo.sh
#
# Run it from anywhere in the repository after a release, with that release
# of aw on your PATH and ANTHROPIC_API_KEY set. It records two takes, dark
# and light, of scripts/demo/steps.tape, then writes:
#
#   docs/assets/demo.gif                the README's GIF (dark), under 10 MB
#   scripts/out/web/demo-dark.mp4       H.264, faststart, no audio, under 3 MB
#   scripts/out/web/demo-dark.webm      VP9, no audio, under 3 MB
#   scripts/out/web/demo-dark-poster.png  the "Apply?" frame
#   scripts/out/web/demo-light.*        the same for the light take
#
# and checks each against those limits and its background colour. Written for
# bash 3.2, as macOS ships it.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

raw=scripts/out/raw
web=scripts/out/web
gif=docs/assets/demo.gif
web_limit=$((3 * 1024 * 1024))
gif_limit=$((10 * 1024 * 1024))

need() {
  command -v "$1" > /dev/null || { echo "demo.sh: $1 is not installed: $2" >&2; exit 1; }
}
need vhs "brew install vhs"
need ffmpeg "brew install ffmpeg"
need ffprobe "brew install ffmpeg"
need gifsicle "brew install gifsicle"
need aw "curl --proto '=https' --tlsv1.2 -fsSL https://prettysmart.dev/install/aw.sh | sh"
need cargo "install Rust from https://rustup.rs"
[ -n "${ANTHROPIC_API_KEY:-}" ] || { echo "demo.sh: set ANTHROPIC_API_KEY first" >&2; exit 1; }
echo "Recording with $(aw --version) and $(vhs --version | head -n 1)"

rm -rf scripts/out
mkdir -p "$raw" "$web" "$(dirname "$gif")"

# Each take runs the agent for real, so the model's answers differ a little
# between them. A take that meets an unexpected prompt fails on a timeout.
for theme in dark light; do
  echo
  echo "Recording the $theme take (a few minutes)..."
  # A new directory for the take's throwaway project (scripts/demo/setup.sh),
  # never a fixed path under /tmp, which someone else could have made first.
  # Kept when the take fails, for its log.
  AW_DEMO_DIR=$(mktemp -d /tmp/aw-demo.XXXXXX)
  export AW_DEMO_DIR
  vhs "scripts/demo/$theme.tape" || {
    echo "demo.sh: the $theme take failed. If it timed out waiting for \"aw demo: ready\", setup failed: read $AW_DEMO_DIR/warm.log" >&2
    exit 1
  }
  rm -rf "$AW_DEMO_DIR"
  mv "$raw/poster.png" "$web/demo-$theme-poster.png"
  # Copied, not re-encoded: faststart moves the index to the front so the
  # video starts playing before it has downloaded; -an drops any audio.
  ffmpeg -loglevel error -y -i "$raw/$theme.mp4" -c copy -an -movflags +faststart "$web/demo-$theme.mp4"
  ffmpeg -loglevel error -y -i "$raw/$theme.webm" -c copy -an "$web/demo-$theme.webm"
done
gifsicle -O3 --lossy=80 "$raw/dark.gif" -o "$gif"

# --- checks -------------------------------------------------------------------

problems=0
fail() { echo "  ✗ $*" >&2; problems=$((problems + 1)); }

size_at_most() { # file limit
  local size
  size=$(($(wc -c < "$1")))
  [ "$size" -le "$2" ] || fail "$1 is $((size / 1024)) KiB, over $(($2 / 1024)) KiB"
}

codec_is() { # file codec
  local found
  found=$(ffprobe -v error -select_streams v:0 -show_entries stream=codec_name -of csv=p=0 "$1")
  [ "$found" = "$2" ] || fail "$1 is $found, not $2"
  [ -z "$(ffprobe -v error -select_streams a -show_entries stream=index -of csv=p=0 "$1")" ] ||
    fail "$1 has an audio track"
}

background_is() { # file hex [seconds into a video]
  local file=$1 hex=$2 seek=${3:-0} got want i d
  # The pixel at (4, 4) is padding, so always background. An image has one
  # frame, so it is read from the start. The frame becomes RGB before the
  # crop: in a video's 4:2:0 colour, crop rounds a 1-pixel width down to 0.
  # A read that fails leaves got empty, which fails the check rather than
  # stopping the script.
  case $file in *.png) seek=0 ;; esac
  got=($(ffmpeg -loglevel error -ss "$seek" -i "$file" -frames:v 1 -vf format=rgb24,crop=1:1:4:4 \
    -f rawvideo -pix_fmt rgb24 - | od -An -tu1 || true))
  want=($((16#${hex:0:2})) $((16#${hex:2:2})) $((16#${hex:4:2})))
  for i in 0 1 2; do
    d=$((${got[i]:-999} - want[i]))
    if [ "${d#-}" -gt 2 ]; then
      fail "$file's background is rgb(${got[*]}), not #$hex (rgb(${want[*]})) within ±2"
      return
    fi
  done
}

echo
echo "Checking..."
for theme in dark light; do
  if [ "$theme" = dark ]; then bg=1b1f22; else bg=f5f6f3; fi
  codec_is "$web/demo-$theme.mp4" h264
  codec_is "$web/demo-$theme.webm" vp9
  for file in "$web/demo-$theme.mp4" "$web/demo-$theme.webm" "$web/demo-$theme-poster.png"; do
    size_at_most "$file" "$web_limit"
  done
  background_is "$web/demo-$theme.mp4" "$bg" 1
  background_is "$web/demo-$theme.webm" "$bg" 1
  background_is "$web/demo-$theme-poster.png" "$bg"
done
size_at_most "$gif" "$gif_limit"

echo
ls -lh "$gif" "$web"/* | awk '{ print "  " $5 "\t" $NF }'
if [ "$problems" -gt 0 ]; then
  echo "demo.sh: $problems check(s) failed, listed above" >&2
  exit 1
fi
echo "All assets are ready. Watch both takes before you use them (scripts/README.md)."
