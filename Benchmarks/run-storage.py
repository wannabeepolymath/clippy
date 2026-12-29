"""Run from checkout on macOS: python3 -u Benchmarks/run-storage.py"""
import os
import shutil
import subprocess
import sys
import tempfile
from collections import defaultdict
from pathlib import Path
from statistics import median

here = Path(__file__).resolve().parent
bridge = here / "corebridge"
tasks = ["200", "999", "1MiB", "list", "16", "64", "repeat16", "paste"]


def space():
    if shutil.disk_usage("/System/Volumes/Data").free < 6 * 1024**3:
        sys.exit("Stopped: less than 6 GiB free")


def build(root):
    lib = root / "target/release/libcorebridge.a"
    main = root / "main.swift"
    main.symlink_to(here / "Storage.swift")
    subprocess.run(["cargo", "build", "--release", "--locked", "--manifest-path",
                    bridge / "Cargo.toml"], check=True)
    subprocess.run(["strip", "-S", "-x", "-o", root / "stripped.a", lib], check=True)
    swift = ["swiftc", "-O", "-swift-version", "6", "-D", "CORE_BENCH", main, here / "Comparison.swift"]
    subprocess.run(swift + ["-o", root / "mac"], check=True)
    subprocess.run(swift + ["-D", "BRIDGE", "-import-objc-header", bridge / "bridge.h",
                            lib, "-o", root / "rust"], check=True)
    for file in ["stripped.a", "mac", "rust"]:
        print(file, (root / file).stat().st_size, "bytes")


def summary(samples):
    wall, cpu, rss = zip(*samples)
    return median(wall), sorted(wall)[int(.95 * len(wall))], median(cpu), max(rss) / 2**20


def compare(root, mode, task):
    # The static archive exports bundled sqlite3 symbols. Always use the
    # unlinked executable for Apple SQLite and SwiftData.
    exe = root / ("rust" if mode in ("core", "matched") else "mac")

    def trial(action, folder):
        space()
        args = [exe, mode, task, action, folder]
        if action == "probe":
            args += ["-com.apple.CoreData.SQLDebug", "1"]
        result = subprocess.run(args, capture_output=True, text=True)
        if result.returncode:
            print("FAILED", task, mode, action, result.stderr[-1200:])
            result.check_returncode()
        if action == "probe":
            print(mode, result.stdout.strip())
        return result.stdout.splitlines()

    if task == "probe":
        with tempfile.TemporaryDirectory(dir=root) as path:
            trial("probe", path)
        return

    pooled, repeats = defaultdict(list), defaultdict(list)
    with tempfile.TemporaryDirectory(dir=root) as seed:
        trial("seed", seed)
        for run in range(3):
            start = os.getloadavg()[0]
            batch, copies = defaultdict(list), set()
            for _ in range(1 if task in ("200", "999", "1MiB") else 21):
                with tempfile.TemporaryDirectory(dir=root) as dest:
                    if task != "list":
                        shutil.copytree(seed, dest, dirs_exist_ok=True)
                    lines = trial("run", seed if task == "list" else dest)
                for line in lines:
                    if line.startswith("time "):
                        _, op, *values = line.split()
                        batch[op].append(tuple(map(float, values)))
                    elif line.startswith("copies "):
                        copies.add(line)
            if task == "list":
                trial("verify", seed)
            end = os.getloadavg()[0]
            assert batch
            for op, samples in batch.items():
                pooled[op].extend(samples)
                repeats[op].append(summary(samples)[0])
            print("pass", task, mode, run + 1, "%.2f %.2f" % (start, end),
                  {op: round(ms[-1], 4) for op, ms in repeats.items()}, sorted(copies))
            if run == 0:
                busy = max(start, end) > 8
            elif not busy and max(start, end) <= 8 and all(
                    max(ms) <= 1.15 * min(ms) for ms in repeats.values()):
                break
        for op, samples in pooled.items():
            spread = max(repeats[op]) / min(repeats[op]) - 1
            print("result", task, mode, op, len(samples), "%.4f %.4f %.4f %.1f" % summary(samples),
                  "spread %.1f%%" % (100 * spread))


def run(root):
    for task in ["probe", *(sys.argv[1:] or tasks)]:
        for mode in ["single", "sqlite", "core", "matched", "split"]:
            if mode != "split" or task in ("200", "999", "1MiB", "16", "64"):
                compare(root, mode, task)


if __name__ == "__main__":
    space()
    with tempfile.TemporaryDirectory(dir=here) as scratch:
        root = Path(scratch)
        for key, name in [("TMPDIR", "tmp"), ("CARGO_TARGET_DIR", "target"),
                          ("CLANG_MODULE_CACHE_PATH", "clang"), ("SWIFT_MODULE_CACHE_PATH", "swift")]:
            os.environ[key] = str(root / name)
        (root / "tmp").mkdir()
        build(root)
        run(root)
