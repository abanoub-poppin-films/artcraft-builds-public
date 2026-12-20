#!/usr/bin/env python3
"""Measure the bottom bar's touch targets from a screenshot, and fail if any is under 48 dp.

Why this exists: the first build shipped an action bar whose cells were 21.8 dp squares - a face
floating in a 70 dp slot, drawn at 48 x 48 px on a 352 dpi screen. Nothing in the build could see
that, and it took the user asking "are those buttons I could actually use?" to catch it. This reads
the capture and reports the real number, so the next one cannot pass on an impression.

    python3 .ci/measure_targets.py screenshots/1-start.png --density 352

Exit codes: 0 every target is at least 48 dp in both directions; 1 a target is smaller;
2 the bar could not be found (which is also a failure - it means the capture is not the app).
"""

import argparse
import sys
from collections import Counter

MIN_DP = 48.0


def load_rgb(path):
    try:
        from PIL import Image
    except ImportError:
        raise SystemExit("Pillow is required: pip install pillow")
    im = Image.open(path).convert("RGB")
    return im.width, im.height, im.load()


def most_common(px, x0, x1, y0, y1, step=3):
    c = Counter()
    for y in range(y0, y1, step):
        for x in range(x0, x1, step):
            c[px[x, y]] += 1
    return c.most_common(1)[0][0] if c else (0, 0, 0)


def near(a, b, tol=3):
    return abs(a[0] - b[0]) <= tol and abs(a[1] - b[1]) <= tol and abs(a[2] - b[2]) <= tol


def system_ui_visible(px, w, h):
    """Whether the system's own bar is drawn over the bottom of the capture.

    A run that is not immersive shows the taskbar or the navigation bar at the bottom edge, and the
    band finder below cannot tell it from the app's bar: one capture measured the taskbar as the bar
    and reported seven 8.6 dp strips, which is a gate passing on the wrong rect. A capture with the
    system UI on it is not evidence about the app, so it is refused here instead.
    """
    for y in (h - 3, h - 16, h - 32, h - 60):
        if y < 0:
            continue
        sample = [px[x, y] for x in range(0, w, 8)]
        bright = sum(1 for c in sample if min(c) >= 200)
        if bright / max(1, len(sample)) > 0.5:
            return True
    return False


def find_band(px, w, h, canvas):
    """The bottom bar: the block of rows at the bottom of the screen that is not the canvas."""
    def not_canvas_share(y):
        hits = sum(1 for x in range(0, w, 4) if not near(px[x, y], canvas))
        return hits / max(1, (w // 4))

    bottom = None
    for y in range(h - 1, int(h * 0.70), -1):
        if not_canvas_share(y) > 0.25:
            bottom = y
            break
    if bottom is None:
        return None
    top = bottom
    while top > 0 and not_canvas_share(top - 1) > 0.25:
        top -= 1
    return top, bottom


def segment(px, w, top, bottom, face_colour):
    """Rectangles of `face_colour` inside the band, merged down the rows.

    The label's ink punches holes in a face and does not matter, because a hole is not a gap.
    """
    rects = []
    for y in range(top, bottom + 1):
        run = None
        for x in range(w):
            if near(px[x, y], face_colour, tol=6):
                if run is None:
                    run = x
            elif run is not None:
                if x - run > 8:
                    rects.append([run, x - 1, y, y])
                run = None
        if run is not None and w - run > 8:
            rects.append([run, w - 1, y, y])

    merged = []
    for r in rects:
        for m in merged:
            # Same column, and the next rows of the same face: a label's ink can cut a face's rows in
            # two (a descender spanning the face's width), which is a hole, not a gap.
            overlap = min(r[1], m[1]) - max(r[0], m[0])
            if overlap > 0.5 * min(r[1] - r[0], m[1] - m[0]) and r[2] - m[3] <= 14:
                m[0] = min(m[0], r[0])
                m[1] = max(m[1], r[1])
                m[2] = min(m[2], r[2])
                m[3] = max(m[3], r[3])
                break
        else:
            merged.append(r)
    return [tuple(m) for m in merged if (m[1] - m[0]) >= 12 and (m[3] - m[2]) >= 12]


def plausible(cells, w):
    """The rects that could be cells: not a strip of the whole band, not a gap between two of them."""
    return [c for c in cells if 12 <= (c[1] - c[0]) <= 0.4 * w]


def faces(px, w, top, bottom, bar):
    """Cell rectangles, choosing which colour is the face rather than assuming.

    On the first builds the bar's background was the band's dominant colour and the faces were the
    minority, so "the colour that is not the bar" found them. On the build where the faces fill the
    band it is the other way round: the dominant colour IS the face, the minority colour is the gap
    between two cells, and the old rule segmented the gaps into two phantom cells 6.8 dp tall and
    failed a bar that was 71 dp. Both are tried and the colour that yields more cell-shaped
    rectangles wins; two strips cannot outscore seven cells.
    """
    counts = Counter()
    for y in range(top, bottom + 1, 2):
        for x in range(0, w, 2):
            counts[px[x, y]] += 1
    if not counts:
        return []
    best = []
    for colour, seen in counts.most_common(3):
        if seen < 200:
            continue
        cells = plausible(segment(px, w, top, bottom, colour), w)
        if len(cells) > len(best):
            best = cells
    return best


def main(argv):
    ap = argparse.ArgumentParser(description="Measure the bottom bar's touch targets in dp.")
    ap.add_argument("png")
    ap.add_argument("--density", type=float, default=352.0, help="screen density in dpi (default 352)")
    ap.add_argument("--min-dp", type=float, default=MIN_DP)
    args = ap.parse_args(argv[1:])

    w, h, px = load_rgb(args.png)
    if system_ui_visible(px, w, h):
        print(
            f"FAIL: the system bar is drawn over the bottom of {args.png}. The capture is not the "
            "app's own pixels, so the band below it would be measured against the taskbar. Run the "
            "capture immersive and measure again."
        )
        return 2
    canvas = most_common(px, 0, w, 0, h)
    band = find_band(px, w, h, canvas)
    if not band:
        print(f"FAIL: no bottom bar found in {args.png} - is this the app's screen?")
        return 2
    top, bottom = band
    # The bar's own colour: what the band is mostly made of, ignoring the canvas behind it.
    bar = most_common(px, 0, w, top, bottom + 1, step=2)
    if near(bar, canvas):
        bar = canvas
    scale = args.density / 160.0
    print(f"{args.png}: {w}x{h}, density {args.density:g} dpi -> {scale:g} px/dp")
    print(f"bar: rows {top}..{bottom} ({(bottom - top + 1) / scale:.1f} dp tall), bar colour {bar}")

    cells = faces(px, w, top, bottom, bar)
    if not cells:
        print("FAIL: no cells found inside the bar")
        return 2

    worst = None
    for i, (a, b, y0, y1) in enumerate(cells, 1):
        cw = (b - a + 1) / scale
        ch = (y1 - y0 + 1) / scale
        verdict = "ok" if (cw >= args.min_dp and ch >= args.min_dp) else "UNDER"
        print(f"  cell {i}: x {a}..{b}  {cw:.1f} dp wide x {ch:.1f} dp tall  [{verdict}]")
        if worst is None or min(cw, ch) < min(worst[0], worst[1]):
            worst = (cw, ch)

    print(f"targets: {len(cells)}; smallest {worst[0]:.1f} x {worst[1]:.1f} dp; minimum is {args.min_dp:g} x {args.min_dp:g} dp")
    if any(min((b - a + 1) / scale, (y1 - y0 + 1) / scale) < args.min_dp for a, b, y0, y1 in cells):
        print("FAIL: at least one target is under the minimum")
        return 1
    print("PASS: every target is at least the minimum in both directions")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
