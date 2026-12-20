#!/usr/bin/env bash
# Install the built APK on the emulator, photograph the app, and stop with a clear failure
# if the app is not the thing on screen.
#
# The emulator action runs each line of its `script:` on its own, so the logic lives here as a
# file: a multi-line `for` or `case` written inline in the workflow is split and dies with
# "Syntax error: end of file unexpected".
#
#   visual-check.sh <apk> [out-dir]
set -euo pipefail

APK="${1:?the APK to install}"
OUT="${2:-screenshots}"
PKG=com.artcraft.vectorcraft
ACTIVITY="$PKG/.VectorCraftActivity"
mkdir -p "$OUT"

adb wait-for-device
# The boot is complete when this property flips, not when adb answers.
timeout 240 bash -c 'until [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d "\r")" = "1" ]; do sleep 2; done'
adb shell wm size || true
adb shell wm density || true
adb shell settings put system font_scale 1.0
adb shell settings put secure immersive_mode_confirmations confirmed

adb install -r -g "$APK"
# First launch opens the system "All files access" page instead of the editor: the app asks for
# MANAGE_EXTERNAL_STORAGE and Android takes it there. Grant the app op from the shell before
# starting, so the app draws its own UI.
adb shell appops set "$PKG" MANAGE_EXTERNAL_STORAGE allow || true
adb logcat -c
adb shell am start -W -n "$ACTIVITY"

# Wait for the app's own window, not a fixed sleep: the first frame comes after the fonts and the
# theme load, and a settings page can still be on top. If the app never takes focus, stop here
# with what is actually focused instead of uploading a photograph of Android Settings.
focus=""
for _ in $(seq 1 30); do
  focus="$(adb shell dumpsys window 2>/dev/null | grep -m1 mCurrentFocus | tr -d '\r' || true)"
  case "$focus" in
    *"$PKG"*) break ;;
  esac
  sleep 2
done
echo "focus: $focus"
case "$focus" in
  *"$PKG"*) ;;
  *)
    echo "::error::The app never took focus; focused window: $focus"
    adb exec-out screencap -p > "$OUT/0-what-was-on-screen.png" || true
    exit 1
    ;;
esac
sleep 6
adb exec-out screencap -p > "$OUT/1-start.png"

# The bar's geometry, measured from the screen rather than assumed: the two rows sit at the
# bottom, so the action row (where More is) is about 190 px above the bottom edge and the
# modifier row about 55 px. More is the last cell, so it is near the right edge.
size="$(adb shell wm size | tr -d '\r' | tail -n1 | awk '{print $NF}')"
W="${size%x*}"
H="${size#*x}"
echo "capture geometry: ${W}x${H}"

adb shell input tap $((W - 80)) $((H - 190))
sleep 3
adb exec-out screencap -p > "$OUT/2-more-sheet.png"

# Close the sheet, latch Ctrl (bottom row, reading start), then tap the canvas.
adb shell input keyevent KEYCODE_BACK
sleep 1
adb shell input tap 80 $((H - 55))
sleep 1
adb exec-out screencap -p > "$OUT/3-ctrl-latched.png"
adb shell input tap $((W / 2)) $((H / 2))
sleep 2
adb exec-out screencap -p > "$OUT/4-ctrl-tap.png"

adb logcat -d > "$OUT/logcat.txt" || true
adb shell wm size reset || true
adb shell wm density reset || true
