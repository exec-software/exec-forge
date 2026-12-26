#!/usr/bin/env python3
# Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
"""Measure native Forge operations on a disposable repository of unique files.

Build from Forge with cargo +stable build --release --offline --locked.
Run python3 bench.py /path/to/target/release/exec-forge.
Times include CLI startup and exclude file generation and result validation.
The replica is a local metadata copy. No remote or Git transport is exercised.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time


def benchmark(binary: Path, count: int) -> dict:
    binary = binary.resolve(strict=True)
    times = {}

    def timed(name, function, *args, **kwargs):
        start = time.perf_counter()
        result = function(*args, **kwargs)
        times[name] = round(time.perf_counter() - start, 6)
        return result

    with tempfile.TemporaryDirectory(prefix="forge-bench-") as scratch:
        scratch = Path(scratch)
        source, copy, output = scratch / "source", scratch / "replica", scratch / "export"
        home = scratch / "home"
        for directory in (home, source, copy):
            directory.mkdir()

        env = {"HOME": str(home), "PATH": os.defpath}

        def run(cwd, *args):
            result = subprocess.run([str(binary), *args], env=env, cwd=cwd,
                                    capture_output=True, text=True)
            if result.returncode:
                raise RuntimeError(f"Forge {args[0]} failed: {result.stderr.strip()}")
            return result.stdout.strip()

        def forge(name, cwd, *args):
            return json.loads(timed(name, run, cwd, *args, "--json"))

        version = run(source, "--version")
        forge("init", source, "init")
        expected = {}
        for i in range(count):
            name = f"group-{i // 100:04d}/file-{i % 100:03d}.txt"
            data = f"synthetic {i:010d}".ljust(31).encode("ascii") + b"\n"
            path = source / name
            if i % 100 == 0:
                path.parent.mkdir()
            path.write_bytes(data)
            expected[name] = data

        forge("add", source, "add", "--all")
        revision = forge("commit", source, "commit", "-m", "Synthetic files",
                         "--author", "Fixture", "--email", "benchmark@example.invalid")["revision"]
        times["add_and_commit"] = round(times["add"] + times["commit"], 6)
        # One object per unique file and directory, plus root tree and commit.
        objects = count + (count + 99) // 100 + 2
        clean = {"reachable": objects, "unreachable": 0, "removed": 0}
        gc = forge("gc_verify", source, "gc")
        prune = forge("gc_prune", source, "gc", "--prune", "--retain-days", "0")
        if gc != clean or prune != clean:
            raise RuntimeError(f"Unexpected GC results: {gc}, {prune}; expected {clean}")

        timed("local_metadata_copy", shutil.copytree, source / ".exec", copy / ".exec")
        fsck = forge("replica_fsck", copy, "fsck")
        if fsck != clean:
            raise RuntimeError(f"Unexpected replica integrity result: {fsck}")
        forge("export", copy, "export", str(output), "--revision", revision)
        actual = {p.relative_to(output).as_posix(): p.read_bytes()
                  for p in output.rglob("*") if p.is_file()}
        if actual != expected:
            raise RuntimeError("Exported paths or bytes differ from the fixture")
        return {"version": version, "files": count, "bytes": count * 32,
                "directories": (count + 99) // 100, "objects": objects,
                "verified_export_files": len(actual), "seconds": times}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="release-mode exec-forge executable")
    parser.add_argument("--files", type=int, default=10_000)
    args = parser.parse_args()
    if not 1 <= args.files <= 1_000_000:
        parser.error("--files must be between 1 and 1,000,000")
    print(json.dumps(benchmark(args.binary, args.files), indent=2))


if __name__ == "__main__":
    main()
