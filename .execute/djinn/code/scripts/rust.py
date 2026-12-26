# Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
"""Enter an audited Rust project and replace this process with locked Cargo."""

import os
from pathlib import Path
import stat
import sys


def main():
    root, action, *args = sys.argv[1:]
    if action not in ("build", "check", "test", "run") or (args and action != "run"):
        raise SystemExit("djinn rust: unsupported action or options")
    try:
        root = Path(root)
        if not root.is_absolute() or root.resolve(strict=True) != root:
            raise SystemExit("djinn rust: expected an unlinked project directory")
        for name in ("Cargo.toml", "Cargo.lock"):
            path = root / name
            if not path.is_file() or not stat.S_ISREG(path.lstat().st_mode):
                raise SystemExit(f"djinn rust: expected a regular root {name}")
        managed = root / ".execute"
        if not stat.S_ISDIR(managed.lstat().st_mode):
            raise SystemExit("djinn rust: unsafe .execute directory")
        for part in ("djinn-void", "cargo-target"):
            managed /= part
            managed.mkdir(mode=0o700, exist_ok=True)
            if not stat.S_ISDIR(managed.lstat().st_mode):
                raise SystemExit("djinn rust: unsafe managed target directory")
        os.chdir(root)
        # Use one managed location for final artifacts and intermediate files,
        # including with newer Cargo versions that allow separate build dirs.
        os.environ["CARGO_TARGET_DIR"] = str(managed)
        os.environ["CARGO_BUILD_BUILD_DIR"] = str(managed)
        command = ["cargo", action, "--locked", "--manifest-path", str(root / "Cargo.toml"),
                   "--target-dir", str(managed)]
        if action == "run":
            command.extend(["--", *args])
        os.execvp("cargo", command)
    except (OSError, RuntimeError):
        raise SystemExit("djinn rust: check the project paths and Cargo installation") from None
