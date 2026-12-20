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
# The screen the gate is about: 1080 x 2400 at 352 dpi, which is 491 x 1091 dp. Set here, before the
# app is installed or launched. The emulator's own default is 160 dpi, and at that density the app
# lays out on a 1080 x 2400 dp surface - more than twice the phone this stands in for - so every dp
# number taken from such a capture is wrong by the same factor. The next line is the one the verdict
# quotes.
adb shell wm size 1080x2400
adb shell wm density 352
echo "capture density: $(adb shell wm density | tr -d '\r' | tr '\n' ' ')"
# Immersive, forced from the shell as well as asked for by the app. A run that loses it draws the
# system taskbar or the navigation bar over the bottom of the screen, and the capture then shows
# the system bar where the app's bar is: the measurer read that taskbar as the bar and reported
# seven 8.6 dp strips. The app asks for this itself; setting it here means the capture is the app's
# own pixels even on a run where that request does not land.
adb shell settings put global policy_control "immersive.full=$PKG" || true

# The screen geometry, measured rather than assumed: the ANR dialog and the bar's cells are both
# placed from it.
size="$(adb shell wm size | tr -d '\r' | tail -n1 | awk '{print $NF}')"
W0="${size%x*}"
H0="${size#*x}"
echo "capture geometry: ${W0}x${H0}"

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
# The emulator's software GPU makes the first frame slow enough to trip Android's "isn't
# responding" dialog, and that dialog swallows every tap that follows. Dismiss it (Wait) if it
# is up, then give the app a moment to finish drawing.
launch_anr=0
for _ in 1 2 3; do
  if adb shell dumpsys window 2>/dev/null | grep -qi 'not responding'; then
    launch_anr=$((launch_anr + 1))
    echo "dismissing the ANR dialog (Wait) at $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    adb shell input tap $((W0 * 26 / 100)) $((H0 * 49 / 100))
    sleep 5
  else
    break
  fi
done
# Not fatal, but never silent: a launch-time ANR is the emulator on its first frame, and the
# result says it happened, with the time, every run. A run where it appears for the first time is
# the app and not the rig, which only shows if the line is always there to compare.
echo "launch ANR dismissed ${launch_anr} time(s) at $(date -u +%Y-%m-%dT%H:%M:%SZ)" | tee "$OUT/launch-anr.txt"
sleep 4
adb exec-out screencap -p > "$OUT/1-start.png"

# What the platform reports about keyboards: the app hides the on-screen Ctrl/Shift/Alt row when
# a hardware keyboard is attached, and an emulator usually claims one.
adb shell dumpsys input 2>/dev/null | grep -i 'keyboardtype' | head -3 || true

# The bar's geometry, measured from the screen rather than assumed: the two rows sit at the
# bottom, so the action row (where More is) is about 190 px above the bottom edge and the
# modifier row about 55 px. More is the last cell, so it is near the right edge.
# The app's own log for this one tap: cleared immediately before it and dumped immediately after,
# so a failure in the sheet can be read instead of guessed at.
adb logcat -c
adb shell input tap $((W0 - 80)) $((H0 - 100))
sleep 3
# A first tap on More must open the sheet. If Android raised "isn't responding" instead, that is
# the failure this gate exists to catch: photograph it, keep the logcat, and stop the run. It is
# never dismissed and retried - a second tap that worked would only show that the app recovers
# from a hang the person holding the phone would have seen.
if adb shell dumpsys window 2>/dev/null | grep -qi 'not responding'; then
  adb exec-out screencap -p > "$OUT/2-more-sheet.png"
  adb logcat -d > "$OUT/logcat.txt" || true
  echo "::error::tapping More raised an isn-t-responding dialog: the sheet did not open on the first tap"
  exit 1
fi
adb logcat -d > "$OUT/more-logcat.txt" || true
adb exec-out screencap -p > "$OUT/2-more-sheet.png"

# Close the sheet with its own X (top-right of the sheet), not BACK: BACK on the root screen
# closes the app, which is how an earlier run photographed the launcher instead of the editor.
adb shell input tap $((W0 - 30)) $((H0 * 87 / 100))
sleep 2
adb shell input tap $((W0 / 6)) $((H0 - 100))
sleep 1
adb exec-out screencap -p > "$OUT/3-ctrl-latched.png"
adb shell input tap $((W0 / 2)) $((H0 / 2))
sleep 2
adb exec-out screencap -p > "$OUT/4-ctrl-tap.png"

adb logcat -d > "$OUT/logcat.txt" || true
adb shell wm size reset || true
adb shell wm density reset || true
