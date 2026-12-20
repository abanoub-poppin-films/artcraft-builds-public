# The screenshot checklist

What a build's screenshot must show before the APK is handed over. Every line is a measurement
that can be taken from the PNG itself, not an impression.

## How to read the numbers

His phone is a Xiaomi 11T: 1080 x 2400 px at density 352, with the app's UI Scaling at 1.5.

| unit | value |
| --- | --- |
| 1 dp | 352 / 160 = **2.2 px** |
| 1 pt (the app's layout unit) | 1.5 dp = **3.3 px** |
| 1 pt of text | 3.3 px of line box |

So a band of 30 pt is 99 px, 33 pt is 109 px, 41 pt is 135 px, and a 17 pt line box is 56 px.
Anything measured in the screenshot divides by 3.3 to give points, which is the unit the code
uses. If a number below disagrees with the theme tokens, the token wins and the checklist is
wrong: report it rather than pass it.

## 1. Labels

- [ ] Every label's ink is inside its own container: the top and bottom of the glyphs sit inside
      the button's rounded face with at least 2 pt (7 px) of face above and below them.
- [ ] No label's ink touches, crosses or ends on a container edge, a band edge or the screen edge.
- [ ] The Menu button's face is at least as tall as its own label's line box plus the button's
      vertical padding; the word "Menu" is whole, with its descender inside the face.
- [ ] Every label is complete. Nothing reads "Und", "Duplicat" or "Grou".
- [ ] Band heights, measured: the bottom bar's band is at least the label's line box (17 pt =
      56 px) plus twice the button's vertical padding. The title band is at least the Menu
      button's natural height. Neither band is a number chosen in code; both come from the
      content or from a theme token.
- [ ] At the app's own scale the cells are at least 48 dp (106 px) wide and 48 dp (106 px) tall,
      so a finger can hit them.

- [ ] Every interactive target is at least 48 x 48 dp, measured from the capture, not assumed.
      The bottom bar's cells are measured by `.ci/measure_targets.py <png> --density 352`, which
      prints each cell's width x height in dp and fails the run when any is under 48. A cell that
      only hugs its label is the defect this line exists for: the build of 20 December shipped
      21.8 x 21.4 dp cells, and it took the user asking "are those buttons I could actually use?"
      to catch it.

## 2. The reserved bands

- [ ] The top safe inset (status bar and camera cutout) is an empty band: no button, no label and
      no canvas content is drawn inside it. It is roughly the top 100-130 px on this phone.
- [ ] The bottom inset (the gesture pill's band) is empty too. The pill is drawn by the system at
      about y = 2295-2325; nothing of ours may be under it.
- [ ] The canvas ends above the bottom bar rather than behind it: no part of the canvas or of an
      app control shows through the bar's band.
- [ ] No control is drawn over another. A floating element (the menu window, a sheet) is the only
      thing allowed on top, and it is closed in the first screenshot.

## 3. The named actions

Every action he asked for by name is either on the bar or visible in the sheet with its whole
label. Count them in the screenshot:

- [ ] Undo — on the bar.
- [ ] Redo — on the bar.
- [ ] Save — on the bar.
- [ ] Fit to screen — on the bar, reachable without opening the sheet.
- [ ] Group / Ungroup — on the bar or in the sheet, labelled with whichever the selection allows.
- [ ] Duplicate — one tap, or in the sheet with the whole word "Duplicate".
- [ ] Delete — in the sheet, and it asks before it deletes.
- [ ] Copy — in the sheet.
- [ ] Cut — in the sheet.
- [ ] Ctrl, Shift and Alt — all three visible at once, each drawn as a key, and each one shows it
      is latched when tapped (a fill, a ring or a tick). Tapping Ctrl and then tapping the canvas
      must perform Ctrl+tap: on the canvas the selection adds to the selection instead of
      replacing it.
- [ ] Nothing he asked for is missing because it did not fit. If something is in the sheet, the
      sheet is one tap away and its label is whole.

## 4. The rail

- [ ] The tool rail's visible slots are counted and recorded, e.g. "rail shows 12 of 36 tools".
- [ ] The rail's icons are all inside their own cells: no dot, marker or chevron floats outside an
      icon's box.
- [ ] The rail's first slot is not a bare grip or hatch pattern with nothing labelling it.
- [ ] The rail's column does not overlap the canvas's scrollbar, and the canvas's scrollbar, if
      drawn, sits at the canvas's own right edge with a track.

## 5. The start screen

- [ ] The start screen fits the width: no element is cut by the left or right edge.
- [ ] There is no stray vertical line, box or rule that belongs to nothing.
- [ ] The document name in the title band is either whole or ends in an ellipsis; it is never
      clipped by the modifier keys.

## 6. The verdict

Record one line per section, with the numbers measured:

```
labels:      pass | fail  - what and where
bands:       pass | fail  - band heights in px and pt
insets:      pass | fail  - the empty bands' heights
actions:     pass | fail  - which of the ten are visible, and where
rail:        pass | fail  - visible/total slots
start:       pass | fail
```

A build ships only when all six lines read pass. A fail line names the element, the measured
number and the number it should have been.
