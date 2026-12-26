#!/usr/bin/env -S python3 -I
# Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
"""Build the local Forge sources without cloning this repository recursively."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile


SCRIPTS = Path(__file__).absolute().parent
EXECUTE = SCRIPTS.parents[2]
ROOT = EXECUTE.parent
VERSION = "0.2.0"


class InstallError(Exception):
    pass


def require(condition, message):
    if not condition:
        raise InstallError(message)


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def package_digest(destination=None):
    # Hash exactly the files Cargo will see, including names and file boundaries.
    # Build a private copy without Git metadata, build scripts or checkout filters.
    require(stat.S_ISDIR((ROOT / "src").lstat().st_mode), "expected the local source tree")
    paths = [ROOT / "Cargo.toml", ROOT / "Cargo.lock"]
    for path in sorted((ROOT / "src").rglob("*")):
        info = path.lstat()
        if stat.S_ISDIR(info.st_mode):
            continue
        require(stat.S_ISREG(info.st_mode) and path.suffix == ".rs", "unexpected source entry")
        paths.append(path)
    digest = hashlib.sha256()
    for path in paths:
        name = path.relative_to(ROOT)
        info = path.lstat()
        require(stat.S_ISREG(info.st_mode) and info.st_size < 16 * 1024 * 1024,
                "expected bounded, regular package inputs")
        content = path.read_bytes()
        digest.update(bytes(name) + b"\0" + len(content).to_bytes(8, "big") + content)
        if destination:
            pending = destination / name
            pending.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            with pending.open("xb") as output:
                output.write(content)
    return digest.hexdigest()


def provenance(executable, sources):
    return {"schema": "djinn.forge.checkout.v1", "version": VERSION,
            "sha256": digest(executable), "sourcesSha256": sources}


def reusable(binary, metadata):
    for path in (binary, metadata):
        if os.path.lexists(path):
            info = path.lstat()
            require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1,
                    "refusing an unsafe runtime file or link")
    if not binary.exists() or not metadata.exists() or not os.access(binary, os.X_OK):
        return False
    if metadata.stat().st_size > 8192:
        return False
    try:
        record = json.loads(metadata.read_bytes())
    except (ValueError, RecursionError):
        return False
    return isinstance(record, dict) and record == provenance(binary, package_digest())


def build(work, package, offline):
    manifest = package / "Cargo.toml"
    target = work / "target"
    command = [
        "cargo", "build", "--release", "--locked", "--bin", "exec-forge",
        "--manifest-path", manifest, "--target-dir", target,
    ]
    if offline:
        command.append("--offline")
    try:
        # Cargo searches for .cargo/config above its working directory. Keep
        # project-local overrides out of this installation's compiler invocation.
        with tempfile.TemporaryDirectory(prefix="djinn-cargo-", dir="/tmp") as cwd:
            subprocess.run(command, cwd=cwd, stdin=subprocess.DEVNULL, check=True, timeout=1800)
    except (OSError, subprocess.SubprocessError) as error:
        raise InstallError(
            "locked Forge build failed; check Cargo and the dependency cache"
        ) from error
    binary = target / "release/exec-forge"
    require(binary.is_file() and not binary.is_symlink() and os.access(binary, os.X_OK),
            "Cargo did not produce an executable")
    return binary


def verify(binary, work):
    probe = work / "probe"
    probe.mkdir()
    home = work / "probe-home"
    home.mkdir(mode=0o700)

    def run(*args):
        return subprocess.run(
            [binary, *args], cwd=probe, stdin=subprocess.DEVNULL,
            env={"HOME": str(home), "PATH": os.defpath},
            capture_output=True, check=True, timeout=20,
        ).stdout.strip()

    try:
        require(run("--version") == f"exec-forge {VERSION}".encode(),
                "unexpected Forge executable version")
        run("init")
        require(run("status") == b"working tree clean", "Forge failed a clean project check")
    except (OSError, subprocess.SubprocessError) as error:
        raise InstallError("Forge executable verification failed") from error


def install(args, folder, void):
    binary = folder / "exec-forge"
    metadata = folder / "exec-forge.json"
    if reusable(binary, metadata):
        print(f"Forge {VERSION} verified against the checkout")
        return
    print(f"Building Forge {VERSION} from this checkout", flush=True)
    with tempfile.TemporaryDirectory(prefix="forge-", dir=void) as temporary:
        work = Path(temporary)
        package = work / "package"
        sources = package_digest(package)
        artifact = build(work, package, args.offline)
        require(package_digest() == sources, "source changed during installation")
        # Publish only the verified copy, on the same filesystem as its destination.
        with tempfile.TemporaryDirectory(prefix=".forge-", dir=folder) as pending:
            staged = Path(pending) / binary.name
            record = Path(pending) / metadata.name
            shutil.copyfile(artifact, staged)
            staged.chmod(0o755)
            verify(staged, work)
            record.write_text(json.dumps(provenance(staged, sources), indent=2) + "\n", encoding="utf-8")
            record.chmod(0o644)
            os.replace(staged, binary)
            os.replace(record, metadata)
    print(f"Installed exec-forge {VERSION} in .execute/djinn-runtime/bin")


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--offline", action="store_true", help="use the local Cargo cache only")
    args = parser.parse_args()
    # A cached native executable alone cannot support Djinn's object gate.
    require(sys.version_info >= (3, 9), "Python 3.9 or later is required")
    try:
        import ctypes
        import yaml
        ctypes.CDLL("libzstd.so.1")
    except (ImportError, OSError) as error:
        raise InstallError("Forge object checks require PyYAML in python3 -I and libzstd.so.1") from error
    void = EXECUTE / "djinn-void"
    runtime = EXECUTE / "djinn-runtime"
    folder = runtime / "bin"
    require(EXECUTE.resolve() == EXECUTE and EXECUTE.is_dir(), "unsafe project path")
    for path in (void, runtime, folder):
        path.mkdir(mode=0o700, exist_ok=True)
        require(stat.S_ISDIR(path.lstat().st_mode), "runtime and void must be real directories")
    fd = os.open(folder, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        install(args, folder, void)
    finally:
        os.close(fd)


if __name__ == "__main__":
    try:
        main()
    except InstallError as error:
        sys.exit(f"install-forge: {error}")
    except OSError as error:
        sys.exit(f"install-forge: local file operation failed ({error.strerror})")
