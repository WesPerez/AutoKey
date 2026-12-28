"""Compare the local engine with 482e1e6 on extracted frames. Windows, offline only."""

import argparse
import csv
import ctypes as ct
from ctypes import wintypes as win
import json
import os
from pathlib import Path
import re
import shutil
import subprocess as sp
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
BASE = "482e1e6"
VERSIONS = (BASE, "worktree")
NAMES = ("avg", "p50", "p95", "p99", "total")


def image_library():
    # Let Cargo choose the exact image rlib, even with multiple cached profiles.
    raw = sp.check_output(
        ["cargo", "build", "--release", "--locked", "--offline", "--message-format=json"],
        cwd=ROOT,
    )
    for line in raw.splitlines():
        item = json.loads(line)
        if item.get("target", {}).get("name") == "image":
            for path in item.get("filenames", []):
                if path.endswith(".rlib"):
                    return Path(path)
    raise RuntimeError("Release image library not found")


def compile_engine(tmp, version, image):
    def read(name):
        path = "src/mushroom/" + name
        if version == BASE:
            return sp.check_output(["git", "show", BASE + ":" + path], cwd=ROOT).decode().replace("\r\n", "\n")
        return (ROOT / path).read_text(encoding="utf-8")

    dest = tmp / version
    module = dest / "mushroom"
    (module / "tracker").mkdir(parents=True)
    for filename in ("tracker.rs", "vision.rs", "tracker/spotlight.rs"):
        if version == BASE and "/" in filename:
            continue
        (module / filename).write_text(read(filename), encoding="utf-8")
    # Exclude desktop, UI and input code. Both versions expose step() in test mode.
    source = read("mod.rs")
    engine = source[source.index("use tracker::"):source.index("#[derive(Clone)]\npub(super) struct Snapshot")]
    prelude = "mod tracker;\nmod vision;\nuse std::time::Duration;\nuse image::RgbaImage;\n"
    (module / "mod.rs").write_text(prelude + engine, encoding="utf-8")
    shutil.copyfile(ROOT / "scripts/mushroom-replay.rs", dest / "main.rs")
    exe = dest / "replay.exe"
    sp.run([
        "rustc", "--edition=2021", "-O", "-C", "lto=thin", "--cfg", "test",
        "-A", "dead_code", "-L", f"dependency={image.parent}", "--extern", f"image={image}",
        str(dest / "main.rs"), "-o", str(exe),
    ], check=True, cwd=ROOT)
    return exe


class Counters(ct.Structure):
    _fields_ = [("cb", win.DWORD), ("faults", win.DWORD)] + [
        (key, ct.c_size_t) for key in (
            "peak_ws", "ws", "peak_paged", "paged", "peak_nonpaged", "nonpaged", "commit", "peak_commit"
        )
    ]


def measure(exe, folder):
    kernel = ct.WinDLL("kernel32", use_last_error=True)
    peaks = [0, 0, 0]
    counters = Counters()
    counters.cb = ct.sizeof(counters)
    handles = win.DWORD()
    start = time.perf_counter()
    with sp.Popen([exe, folder], stdout=sp.PIPE, text=True, creationflags=sp.CREATE_NO_WINDOW) as child:
        handle = win.HANDLE(int(child._handle))
        while True:
            finished = child.poll() is not None
            if kernel.K32GetProcessMemoryInfo(handle, ct.byref(counters), counters.cb):
                peaks[0] = max(peaks[0], counters.peak_ws)
                peaks[1] = max(peaks[1], counters.peak_commit)
            if kernel.GetProcessHandleCount(handle, ct.byref(handles)):
                peaks[2] = max(peaks[2], handles.value)
            if finished:
                break
            time.sleep(0.01)
        elapsed = time.perf_counter() - start
        times = [win.FILETIME() for _ in range(4)]
        if not kernel.GetProcessTimes(handle, *map(ct.byref, times)):
            raise ct.WinError(ct.get_last_error())
        raw = child.stdout.read()
        if child.returncode or not all(peaks):
            raise RuntimeError(f"Process measurement failed ({child.returncode}) {raw}")
    cpu = sum((t.dwHighDateTime << 32) + t.dwLowDateTime for t in times[2:]) / 1e4
    return dict(wall_ms=round(elapsed * 1000, 4), cpu_ms=cpu,
                peak_working_set_MiB=round(peaks[0] / 2**20, 6),
                peak_commit_MiB=round(peaks[1] / 2**20, 6),
                sampled_peak_handles=peaks[2]), raw


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fps30", type=Path)
    parser.add_argument("fps60", type=Path)
    parser.add_argument("--pairs", type=int, default=3)
    parser.add_argument("--output", type=Path, default=ROOT / "target/mushroom-replay.csv")
    args = parser.parse_args()
    if args.pairs < 1 or os.name != "nt":
        parser.error("Use Windows and at least one measurement pair")
    folders = {"30fps": args.fps30.resolve(), "60fps": args.fps60.resolve()}
    for folder in folders.values():
        for clip in ("mogu_full", "mogu_18s"):
            if not (folder / clip / "manifest.csv").is_file():
                parser.error(f"Missing manifest for {folder / clip}")
    image = image_library()
    rows = []
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
        binaries = {v: compile_engine(Path(scratch), v, image) for v in VERSIONS}
        for fps, folder in folders.items():
            for i in range(args.pairs):
                for version in VERSIONS[::(-1 if i % 2 else 1)]:
                    print(fps, i + 1, version, flush=True)
                    stats, raw = measure(binaries[version], folder)
                    print(raw, end="", flush=True)
                    row = dict(group="replay", test=fps, pair=i + 1, version=version, **stats)
                    for clip, prefix, expected in (("mogu_full", "full", [4, 2, 1, 2]), ("mogu_18s", "short", [4, 2, 1])):
                        line = next(s for s in raw.splitlines() if s.startswith(clip + " "))
                        if version == "worktree" and (f"answers={expected}" not in line or not re.search(r"lock=Some\(\(\d+, 3\)\)", line)):
                            raise RuntimeError(line)
                        values = re.findall(r"(?:avg|p50|p95|p99|sum)=([\d.]+)", line)
                        if len(values) != len(NAMES):
                            raise ValueError(line)
                        row.update({f"{prefix}_{name}_ms": value for name, value in zip(NAMES, values)})
                    rows.append(row)
    with args.output.open("w", encoding="utf-8", newline="") as file:
        writer = csv.DictWriter(file, fieldnames=list(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


if __name__ == "__main__":
    main()
