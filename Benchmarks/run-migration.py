#!/usr/bin/env python3
"""macOS only. Rehearse in a new private directory, never against app data."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile


def rehearse(root):
    here = Path(__file__).resolve().parent
    mac = root / "mac"
    subprocess.run(["swiftc", "-swift-version", "6", "-j", "2", here / "Migration.swift",
                    "-o", mac], check=True)
    seed = subprocess.check_output([mac, "seed"], cwd=root)
    target = root / "target"
    clean = root / "success"
    clean.mkdir()
    current = subprocess.check_output(
        ["cargo", "run", "--locked", "-j", "2", "--manifest-path", here.parent / "core/Cargo.toml",
         "--example", "migration"], cwd=clean, input=seed,
        env=dict(os.environ, CARGO_TARGET_DIR=str(target)))
    rust = target / "debug/examples/migration"
    stage = root / "stage.sqlite"
    for suffix in ("", "-wal", "-shm", "-journal"):
        output = root / (stage.name + suffix)
        output.write_bytes(b"occupied")
        occupied = subprocess.run([rust], input=seed, cwd=root, capture_output=True)
        assert occupied.returncode and b"occupied" in occupied.stderr
        assert output.read_bytes() == b"occupied"
        output.unlink()
        assert not stage.exists()

    interrupted = subprocess.run([rust, "interrupt"], input=seed, cwd=root, capture_output=True)
    assert interrupted.returncode == 42 and not interrupted.stdout
    with sqlite3.connect(stage.as_uri() + "?mode=ro", uri=True) as db:
        assert db.execute("PRAGMA user_version").fetchone() == (1,)
        for table in ("items", "contents"):
            assert db.execute(f"SELECT count(*) FROM {table}").fetchone() == (0,)
        assert not db.execute("SELECT name FROM sqlite_master WHERE name LIKE 'mac_%'").fetchall()
    db.close()

    snapshots = json.dumps([json.loads(seed), json.loads(current)]).encode()
    subprocess.run([mac, "restore"], cwd=root, input=snapshots, check=True)


if __name__ == "__main__":
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="clippy-migration-") as directory:
        rehearse(Path(directory))
