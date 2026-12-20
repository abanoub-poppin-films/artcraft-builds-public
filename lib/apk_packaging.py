#!/usr/bin/env python3
"""Report, and optionally gate on, what an APK is actually made of.

The size of a built APK is decided by three things that a build log never shows: whether the
large entries are DEFLATED or STORED, whether a stored native library sits on a page boundary,
and whether assets no Android code path reads are still inside. This script reads the archive's
own central directory and local headers and prints those facts, so a packaging change is proven
by the artifact instead of by the configuration that was supposed to produce it.

    python3 lib/apk_packaging.py --check output/app.apk
    ARTCRAFT_APK_CHECK=strict python3 lib/apk_packaging.py --check output/app.apk

Exit status is 0 in the default (warn) mode, and 1 in strict mode when a check fails.

Measured baseline this was written against: a 198,210,804-byte APK whose
lib/arm64-v8a/libvectorcraft_android.so (186,060,592 bytes) and classes.dex (5,738,336 bytes)
were both STORED, and whose assets still carried 4,314,912 bytes of macOS, Windows and Linux
icons. Deflating those two entries alone is 114,023,770 bytes off the download.
"""

import argparse
import json
import os
import struct
import sys
import zipfile

STORED = 0
DEFLATED = 8
MIB = 1024 * 1024

# The resource table has to stay stored and 4-byte aligned: the platform maps it straight out of
# the APK. Everything else over a megabyte is a packaging mistake when it is stored.
ALWAYS_STORED = ("resources.arsc",)

# A stored native library has to start on a page boundary to be loaded straight out of the APK.
# 16 KiB is the page size Android 15 devices can use; 4 KiB is the classic one.
PAGE_16K = 16384
PAGE_4K = 4096

# Assets that no Android code path opens: the launcher icon set is res/mipmap-*, and these are
# the desktop formats beside it.
DEAD_ASSET_SUFFIXES = (".icns", ".ico", ".desktop")
DEAD_ASSET_PARTS = ("assets/app-icon/", "/hicolor/")


def _data_offset(handle, info):
    """Where an entry's bytes start in the file, from its own local header.

    The central directory repeats the name and extra lengths but the local extra field may be a
    different one, so the local header is read rather than assumed.
    """
    handle.seek(info.header_offset)
    header = handle.read(30)
    if len(header) < 30 or header[:4] != b"PK\x03\x04":
        return None
    name_len, extra_len = struct.unpack("<HH", header[26:30])
    return info.header_offset + 30 + name_len + extra_len


def read_entries(path):
    """Every entry in the archive with the facts the checks need."""
    entries = []
    with open(path, "rb") as handle, zipfile.ZipFile(path) as archive:
        for info in archive.infolist():
            entries.append(
                {
                    "name": info.filename,
                    "method": info.compress_type,
                    "stored_size": info.compress_size,
                    "size": info.file_size,
                    "offset": _data_offset(handle, info),
                }
            )
    return entries


def _stored(entry):
    return entry["method"] == STORED


def check(entries, apk_bytes, baseline_bytes):
    """The report: a list of findings, each (level, code, message)."""
    findings = []

    def add(level, code, message):
        findings.append({"level": level, "code": code, "message": message})

    # 1. A big entry that is stored instead of deflated.
    for entry in entries:
        if not _stored(entry) or entry["size"] < MIB:
            continue
        if entry["name"] in ALWAYS_STORED:
            continue
        add(
            "error",
            "stored-large-entry",
            f"{entry['name']} is STORED at {entry['size']:,} bytes; deflating it is worth about "
            f"{entry['size'] - int(entry['size'] * 0.41):,} bytes on the download",
        )

    # 2. A stored native library that is not on a page boundary, and how the libraries are packed.
    libraries = [entry for entry in entries if entry["name"].startswith("lib/") and entry["name"].endswith(".so")]
    for entry in libraries:
        if not _stored(entry):
            continue
        offset = entry["offset"]
        if offset is None:
            add("warning", "unreadable-header", f"{entry['name']}: local header could not be read, alignment unknown")
        elif offset % PAGE_16K:
            add(
                "error",
                "unaligned-native-library",
                f"{entry['name']} is STORED at offset {offset:,}, which is not a 16 KiB page "
                f"boundary ({offset % PAGE_16K} past one) and not a 4 KiB one either"
                if offset % PAGE_4K
                else f"{entry['name']} is STORED at offset {offset:,}: 4 KiB aligned, not 16 KiB",
            )
    if not libraries:
        add("warning", "no-native-library", "the APK carries no lib/<abi>/*.so at all")

    # 3. Dex that is stored.
    for entry in entries:
        if entry["name"].startswith("classes") and entry["name"].endswith(".dex") and _stored(entry):
            add(
                "error",
                "stored-dex",
                f"{entry['name']} is STORED at {entry['size']:,} bytes; a deflated dex is about "
                f"{int(entry['size'] * 0.35):,} bytes",
            )

    # 4. Assets no Android build reads.
    dead = [
        entry
        for entry in entries
        if entry["name"].endswith(DEAD_ASSET_SUFFIXES) or any(part in entry["name"] for part in DEAD_ASSET_PARTS)
    ]
    if dead:
        add(
            "warning",
            "dead-desktop-assets",
            f"{len(dead)} desktop icon file(s), {sum(entry['size'] for entry in dead):,} bytes, are still in "
            f"assets/ (first: {dead[0]['name']})",
        )

    # 5. The size itself, against the last delivered build.
    if baseline_bytes and apk_bytes >= baseline_bytes:
        add(
            "error",
            "no-size-change",
            f"the APK is {apk_bytes:,} bytes, not smaller than the {baseline_bytes:,}-byte baseline",
        )
    return findings


def report(path, entries, findings, apk_bytes, baseline_bytes, strict):
    """Print the table, the findings and the summary; return the exit status."""
    errors = [finding for finding in findings if finding["level"] == "error"]
    warnings = [finding for finding in findings if finding["level"] == "warning"]

    lines = [f"APK packaging: {path}", f"  size: {apk_bytes:,} bytes ({apk_bytes / MIB:.1f} MiB)"]
    if baseline_bytes:
        delta = baseline_bytes - apk_bytes
        word = "smaller" if delta > 0 else "larger"
        lines.append(f"  against the {baseline_bytes:,}-byte baseline: {abs(delta):,} bytes {word}")
    lines.append("")
    lines.append(f"  {'entry':58} {'method':9} {'in APK':>14} {'unpacked':>14}")
    large = sorted((entry for entry in entries if entry["size"] >= MIB), key=lambda entry: -entry["size"])
    for entry in large:
        method = "stored" if _stored(entry) else ("deflate" if entry["method"] == DEFLATED else str(entry["method"]))
        lines.append(f"  {entry['name'][:58]:58} {method:9} {entry['stored_size']:>14,} {entry['size']:>14,}")
    if not large:
        lines.append("  (no entry is over 1 MiB)")
    rest = apk_bytes - sum(entry["stored_size"] for entry in large)
    lines.append(f"  {'everything else':58} {'':9} {rest:>14,}")
    lines.append("")

    for finding in findings:
        lines.append(f"  {finding['level'].upper():7} [{finding['code']}] {finding['message']}")
    if not findings:
        lines.append("  OK: every entry over 1 MiB is deflated, no stored native library is misaligned, "
                     "no desktop icon set is inside")
    lines.append("")
    lines.append(
        f"  {len(errors)} error(s), {len(warnings)} warning(s)"
        + ("; failing the build (strict)" if strict and errors else "; reporting only (warn mode)")
    )

    text = "\n".join(lines)
    print(text)

    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as handle:
            handle.write("### APK packaging\n\n```text\n" + text + "\n```\n")

    return 1 if strict and errors else 0


def main(argv):
    parser = argparse.ArgumentParser(description="Report an APK's compression, alignment and dead assets.")
    parser.add_argument("apk", nargs="+", help="APK file(s) to check")
    parser.add_argument("--check", action="store_true", help="report and gate (the only mode; kept for readability)")
    parser.add_argument("--json", action="store_true", help="print the findings as JSON")
    parser.add_argument(
        "--baseline-bytes",
        type=int,
        default=int(os.environ.get("ARTCRAFT_APK_BASELINE_BYTES", "198210804")),
        help="the last delivered APK's size, to report the change against (0 to skip)",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        default=os.environ.get("ARTCRAFT_APK_CHECK", "warn").strip().lower() == "strict",
        help="exit non-zero on an error (or set ARTCRAFT_APK_CHECK=strict)",
    )
    args = parser.parse_args(argv[1:])

    status = 0
    for path in args.apk:
        try:
            entries = read_entries(path)
        except (OSError, zipfile.BadZipFile) as error:
            print(f"APK packaging: {path}: cannot read the archive: {error}", file=sys.stderr)
            return 1
        apk_bytes = os.path.getsize(path)
        findings = check(entries, apk_bytes, args.baseline_bytes)
        if args.json:
            print(
                json.dumps(
                    {
                        "apk": path,
                        "bytes": apk_bytes,
                        "baseline_bytes": args.baseline_bytes,
                        "entries": entries,
                        "findings": findings,
                        "strict": args.strict,
                    },
                    indent=2,
                )
            )
            status = max(status, 1 if args.strict and any(f["level"] == "error" for f in findings) else 0)
        else:
            status = max(status, report(path, entries, findings, apk_bytes, args.baseline_bytes, args.strict))
    return status


if __name__ == "__main__":
    sys.exit(main(sys.argv))
