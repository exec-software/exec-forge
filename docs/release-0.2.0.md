# Forge 0.2.0 local release qualification

The tested configuration is Linux x86-64 with stable Rust 1.95.0 and a local
filesystem. This release covers standalone history and recovery, plus the
native commands used by Djinn. Git remains the transport. This qualification
does not cover hosted services, cross-platform deployment or production data.

## What changed and how to check it

| Earlier behavior or risk | Mitigation | Regression coverage |
| --- | --- | --- |
| Committing a path could capture a later edit or omit unrelated files | A versioned index stores the base and a complete immutable tree with executable modes. | `tests/workflows.rs` stages before a second edit, preserves siblings and deletes the last path. |
| A branch switch could leave files out of sync with HEAD | Preflight checks, serialized writers and a recovery journal protect affected paths and detect unexpected edits. | `tests/branches.rs` and `tests/workflows.rs` cover dirty paths, interrupted checkout and file to directory transitions. |
| A merge could lose ancestry or silently take one side | Find a single best common ancestor, record both parents and require explicit conflict resolution. | `tests/branches.rs` covers fast-forward, divergent edits, conflicts, resolution and abort. |
| Corrupt or incomplete objects could be reused | Check the compressed frame, size, object type, canonical ID and decoded content. Publish complete objects atomically. | `tests/storage_integrity.rs` exercises invalid data, links and concurrent publication. |
| Collection could delete live history | Check refs, tags, staged trees and parent graphs before pruning. Default to a report, with a 30-day retention period for explicit pruning. | `tests/workflows.rs` protects tag-only roots and checks missing ancestors and unknown refs. |
| Nested changes, annotated tags or settings could disappear | Compare trees recursively, persist tag targets and layer local overrides over global settings. | `tests/diff_trees.rs`, `tests/tag_storage.rs` and `tests/config_layers.rs`. |

## Upgrade an existing repository

1. Save a complete copy including `.exec` and uncommitted files. Test on the copy.
2. Review any 0.1 path-only index. It cannot prove which bytes were staged.
   Save the path list, use `unstage --all` to discard that index and stage
   the intended files again. Never automate that decision for a user.
3. Run `fsck`. Restore missing objects from known-good backups. An old
   annotated tag whose target was never persisted needs a verified target
   before it can be recreated. Do not prune a damaged repository.
4. Export the tip into a new directory. Compare bytes and executable flags
   with the trusted original. A legacy tree cannot recover lost mode bits.
   In Djinn, a fresh snapshot of the correct Git index records those modes
   going forward. Retain the old history.

## Local checks

```sh
export CARGO_TARGET_DIR="$PWD/.execute/djinn-void/qualification"
RUSTUP_TOOLCHAIN=stable scripts/qualify.sh
# For a cached, offline static build
RUSTUP_TOOLCHAIN=stable scripts/release-linux.sh --offline
python3 -I -B scripts/bench.py "$CARGO_TARGET_DIR/x86_64-unknown-linux-gnu/release/exec-forge" --files 10000
```

The qualification script runs formatting, Clippy with warnings denied,
locked release tests including the large binary fixture, a static build,
a check for dynamic library dependencies, and a synthetic recovery test.
It needs rustfmt, Clippy, static system libraries, binutils and Python 3.
Set `CARGO_NET_OFFLINE=true` to require a populated cache throughout.

All 46 native tests passed locally, including a 100 MiB binary round trip.
A separate release run used 10,000 distinct 32-byte files in 100 directories.
Staging took 9.658 s, commit 0.184 s, collection with pruning 0.304 s and
verified export 11.229 s. The copy retained all 10,102 objects. All paths
and bytes matched. These are single-host measurements on generated data.
The replica was a local copy of `.exec`. No network transfer was measured.

## Limits

- Regular files, UTF-8 paths and modes 100644 and 100755. No symlinks,
  submodules, device files or arbitrary filesystem metadata.
- Raw blobs up to 128 MiB, serialized tree and commit metadata up to 16 MiB
  each, and up to 65,536 direct entries per tree. Encoding and verification
  can require several times the file size in memory. Djinn's audit limits
  are stricter and apply to both staged files and native object envelopes.
- Automatic text merging has a 2 MiB input limit. No rename inference,
  semantic merge, image previews or streaming large-object support.
- Use one trusted local workspace. Do not run against directories being
  changed concurrently by untrusted processes. Keep independent backups.
  The qualification does not establish power-loss safety on all filesystems.
- Native network transport, authenticated collaboration, arbitrary branch
  mapping into Git, other operating systems and a full Git cutover remain open.
