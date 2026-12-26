# Contributing to Forge

This repository uses the Execute starter for Rust. Keep Cargo's manifest,
lockfile, source and tests at the root. The project manifest is
`djinn.forge.nildata`. Shared rules live in `.execute/djinn-hoard/`.

## Start on Linux

Review the checkout before running tools from it. The bundled Djinn supports
Linux x86-64 with glibc 2.38 or later, libstdc++, procfs, Git, Python 3.9+
with PyYAML available to `python3 -I`, and `libzstd.so.1`.
Use stable Rust 1.89 or later, Cargo and a native C toolchain.

```sh
./setup.sh --install-hook
.execute/djinn.an inspect
.execute/djinn.an check
.execute/djinn.an test
.execute/djinn.an build
.execute/djinn.an run -- --version
```

Setup builds a locked release from this checkout and installs it under
`.execute/djinn-runtime/bin/`. It records the executable and package digests
locally. Rerun setup after editing `src/` or either Cargo file.
`--offline` requires cached dependencies. `--without-forge` skips the native
installation. Hook installation is optional and preserves custom hooks.

The managed debug output is in `.execute/djinn-void/cargo-target/`.
The first managed build records an integrity baseline. After reviewing
intentional changes, run `.execute/djinn.an audit --accept-integrity`.
Run the following for full local qualification with rustfmt, Clippy,
static system libraries and binutils installed.

```sh
RUSTUP_TOOLCHAIN=stable CARGO_TARGET_DIR="$PWD/.execute/djinn-void/qualification" scripts/qualify.sh
for suite in .execute/djinn/code/scripts/test_*.py; do
    python3 -I -B "$suite" || exit 1
done
```

To rebuild the included Djinn bundle, set `NIL_SDK` to a compatible
NIL Framework checkout or SDK and run `.execute/djinn/code/scripts/build.sh`.
Review the new bundle, then refresh the local hook using setup.

## Check before sharing

```sh
.execute/djinn.an vcs status
.execute/djinn.an vcs conflicts
.execute/djinn.an audit --detectors secrets
.execute/djinn.an audit --staged
.execute/djinn.an vcs --backend forge verify
```

The hook pins local copies of the scanner and the Forge object reader.
It scans the whole Git index including decoded Forge objects. It rejects
private file types, tracked links and the top-level `notebook/` and
`notes-private/` directories, even for force-added files. Use only synthetic
fixtures. Never include private work, credentials, keys, runtime logs or
crash reports. Pattern matching cannot establish that a file is safe.

Git carries the repository between machines. To record the staged source as
a portable Forge revision, use `.execute/djinn.an vcs snapshot -m MESSAGE`
and inspect the staged changes before committing them together. These
snapshots include public content and identity metadata. Use a public-safe
Git author address. Native development, branch tests and garbage collection
belong in separate disposable repositories. Use `vcs --backend forge export DIR`
to recover a snapshot into a new directory.
