# Exec Forge

Forge is a local version control system for Linux. It records the exact
contents and executable mode of each file when you stage it. You can keep
editing, commit the staged version, and export that revision to a separate
directory without disturbing your work.

The `exec-forge` command stores history in `.exec/` and offers text and JSON
output. In projects managed by the [Execute starter kit](https://github.com/exec-software/exec),
Djinn records Forge snapshots and Git carries them between machines.

[Release notes and upgrade guide](docs/release-0.2.0.md) · [Contributing](docs/contributing.md) · [Roadmap](roadmap.md) ·
[Support Execute Software on Ko-fi](https://ko-fi.com/execsoftware)

## Build from source

Use Linux, stable Rust 1.89 or later, Cargo, and a native C toolchain.
From the repository root, build the locked dependencies and put the
executable on your current shell’s search path.

```sh
export CARGO_TARGET_DIR="$PWD/.execute/djinn-void/cargo-target"
cargo build --locked --release
export PATH="$CARGO_TARGET_DIR/release:$PATH"
exec-forge --version
```

The binary reports `exec-forge 0.2.0`. Add `--offline` to the Cargo command
if the dependencies are already cached.

## Save one draft while editing the next

Try this in a temporary directory, separate from the Forge source checkout.
The two configuration commands set the author for this demo repository only.

```sh
cd "$(mktemp -d)"
exec-forge init demo
cd demo
exec-forge config set user.name "Example Developer"
exec-forge config set user.email dev@example.invalid
printf 'First draft\n' > note.txt
exec-forge add -- note.txt
printf 'Second draft\n' > note.txt
exec-forge commit -m "Save the first draft"
exec-forge export ../saved
cat ../saved/note.txt note.txt
exec-forge status
exec-forge --json fsck
```

The last three commands show the exported file, the working file, the
unstaged edit, and the result of checking the object store.

```text
First draft
Second draft
 M "note.txt"
{"reachable":3,"removed":0,"unreachable":0}
```

The three reachable objects are the file contents, the directory tree, and
the commit. To save the second draft, run `exec-forge add -- note.txt`
followed by `exec-forge commit -m "Revise the draft"`.

## Everyday commands

Prefix each command with `exec-forge`. Use `--repo DIR` to start repository
discovery in another directory. File arguments are relative to that location.
Run `exec-forge COMMAND --help` for the full syntax.

| Command | Purpose |
| --- | --- |
| `status` | Compare the current commit, staged changes, and working files. |
| `add -- PATH`, `add --all` | Stage selected paths or all visible changes, including deletions. |
| `unstage --all` | Clear staging while keeping working files intact. |
| `log --graph --oneline --count 20` | Follow all parents. Omit `--graph` for first-parent history. |
| `show REV`, `diff OLD [NEW]` | Inspect a revision or compare two trees. Binary changes have a summary. |
| `branch`, `branch NAME`, `branch -d NAME` | List branches, create one at HEAD, or delete a merged, inactive branch. |
| `checkout NAME`, `merge NAME` | Switch branches or integrate changes by fast-forward or three-way merge. |
| `tag -l`, `tag NAME [REV] [-m MESSAGE]`, `tag -d NAME` | List, create, or remove tags. A message creates an annotated tag. |
| `config [--global] get KEY`, `config [--global] set KEY VALUE` | Read or set `user.name`, `user.email`, `branch.default`, or `core.compression`. Local values take precedence. |
| `fsck`, `export DIR [--revision REV]` | Verify the object store or restore a commit into a new directory. |

Bulk staging honors `.forgeignore` and `.gitignore` for new files and excludes
`.exec` and `.git`. Reserve `add --snapshot` for Djinn’s isolated, audited
export of the Git index. It includes ignored files.

## Resolve a merge

Use `exec-forge --json status` to inspect `conflicts` and `merging`. A merge
conflict exits with status 2. Argument errors can also exit with status 2,
so check the result and diagnostics on standard error before automating a
response.

1. Resolve text markers in the affected files. When conflicting versions
   contain binary data or exceed the 2 MiB text merge limit, Forge keeps
   the local version for review. Use `exec-forge export ../incoming --revision NAME`
   to inspect the other branch in a new directory.
2. Stage each decision with `exec-forge add -- PATH`, then finish with
   `exec-forge commit -m "Resolve merge"`.

To abandon the merge, **save new edits elsewhere first**, then run
`exec-forge merge --abort`. Forge refuses to overwrite unexpected edits.
Unrelated histories and multiple best merge bases require manual reconciliation.

## Recovery and limits

**Back up the working files and the entire `.exec/` directory** before an
upgrade, recovery, or deletion. For an interrupted checkout or merge, run
`exec-forge recover` followed by `exec-forge fsck`. Recovery checks the
journal against the recorded trees and metadata. If either command reports
an unexpected state, stop and inspect the copy before making further changes.

`exec-forge gc` reports unreachable objects. Only `exec-forge gc --prune`
deletes eligible objects. The default retention period is 30 days, which you
can specify with `--retain-days 30`. Never prune a damaged repository.
For older repositories, review the [0.1 index and tag upgrade steps](docs/release-0.2.0.md#upgrade-an-existing-repository)
before restaging files.

Forge 0.2.0 supports regular files up to 128 MiB with UTF-8 paths and Unix
modes `100644` or `100755`. It excludes symlinks, submodules, and device
files. Use trusted local directories and keep independent backups. Hashing
and compression provide neither encryption nor author authentication.
Forge has no native network transport, access control, or secret scanner.

## Develop with the Execute starter kit

Run `cargo test --locked` from the source checkout for the standard Rust
tests. For the managed build, review the [contributor guide](docs/contributing.md)
first. The bundled Djinn requires x86-64 Linux with glibc 2.38 or later,
Git, Python 3.9 or later, and the runtime dependencies listed there.

```sh
./setup.sh
.execute/djinn.an check
.execute/djinn.an test
.execute/djinn-runtime/bin/exec-forge --version
```

Setup builds Forge from this checkout. To install the optional local Git
pre-commit audit, run `./setup.sh --install-hook`.

In a managed checkout, use `.execute/djinn.an vcs`. Git manages staging,
branches, and transport. Djinn records snapshots on Forge’s `main` branch,
verifies their contents, and audits the proposed Git index. A Git-carried
store accepts only supported references and reachable objects. Keep native
branch operations and maintenance in separate standalone repositories.
Keep private data out of public history and test fixtures.

[Contributors](contributors.md) · [MIT License](license) · [Third-party notices](notice.md)
