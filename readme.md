# Exec Forge

Forge 0.2.0 is a local version control system for regular files on Linux. The
`exec-forge` binary records text, binary data and Unix executable modes in
`.exec/`. Git still carries history between machines in the Execute starter.
The [release notes](docs/release-0.2.0.md) describe the checks and remaining
limits. The [roadmap](roadmap.md) describes future work.

## Build with the Execute starter

The bundled Djinn runs on Linux x86-64 with glibc 2.38 or later. See the
[contributor guide](docs/contributing.md) for dependencies and the local
commit hook. The starter builds this checkout without cloning itself.

```sh
./setup.sh --install-hook
.execute/djinn.an check
.execute/djinn.an test
.execute/djinn-runtime/bin/exec-forge --version
```

## Build with Cargo and try it

Use stable Rust (manifest minimum 1.89), Cargo, a native C toolchain and the
locked dependencies. Add `--offline` if the dependency cache is complete.

```sh
export CARGO_TARGET_DIR="$PWD/.execute/djinn-void/cargo-target"
cargo build --locked --release
export PATH="$CARGO_TARGET_DIR/release:$PATH"
cd "$(mktemp -d)"
exec-forge init demo
cd demo
exec-forge config set user.name "Example Developer"
exec-forge config set user.email dev@example.invalid
printf 'first\n' > greeting.txt
exec-forge add -- greeting.txt
exec-forge commit -m "Add greeting"
exec-forge branch feature/welcome
exec-forge checkout feature/welcome
printf 'second\n' >> greeting.txt
exec-forge add .
exec-forge commit -m "Extend greeting"
exec-forge checkout main
exec-forge merge feature/welcome
exec-forge --json fsck
exec-forge export ../restored
cmp greeting.txt ../restored/greeting.txt
```

`--repo DIR` starts discovery in a chosen directory. Use `--json` for command
results and check the exit status. A merge conflict exits 2. Argument errors
can also exit 2, so check the result before acting. Diagnostics go to stderr.
Run `exec-forge COMMAND --help` for syntax.

## Daily operations

| Command | Behavior |
| --- | --- |
| `status`, `add PATH ...`, `add --all` | Compare HEAD, the index and the working files. Stage exact file bytes, modes and deletions. Later edits stay in the worktree. |
| `unstage --all`, `commit -m MESSAGE` | Clear staging without rewriting files or commit the staged tree. |
| `log --graph --oneline --count 20` | Traverse all parents. Without `--graph`, follow first parents. |
| `show REV`, `diff OLD [NEW]` | Inspect a commit or object, or compare two revisions. Binary changes have a summary. |
| `branch`, `branch NAME`, `branch -d NAME` | List branches, create one at HEAD or remove a merged, inactive branch. |
| `checkout NAME`, `merge NAME` | Switch branches or integrate a branch with a fast-forward or three-way merge. |
| `tag -l`, `tag NAME [REV] [-m MESSAGE]`, `tag -d NAME` | List, create and remove lightweight or annotated tags. |
| `config [--global] get KEY`, `config [--global] set KEY VALUE` | Local settings override the user's settings one key at a time. Keys include `user.name`, `user.email`, `branch.default` and `core.compression`. |
| `fsck`, `export DIR [--revision REV]` | Check the store or recover a verified commit into a new directory. |
| `gc`, `gc --prune --retain-days 30` | Inspect unreachable data. Only `--prune` deletes eligible objects. Back up first. |

Use a separate directory for standalone Forge work. Bulk staging honors
`.forgeignore` and `.gitignore` for new files and excludes `.git` and `.exec`.
Reserve `add --snapshot` for Djinn's isolated, audited index export. It
includes ignored files.

## Resolve conflicts and recover

Read `exec-forge --json status` for `conflicts` and `merging`. Resolve text
markers by editing each file. A conflicting binary or oversized text file
keeps the local side for explicit review. Use `export` on the other revision
to inspect its contents. Stage each decision with `add -- PATH`, then
`commit -m MESSAGE`. To abandon a merge, save any new edits elsewhere before
`merge --abort`. Forge refuses to overwrite unexpected edits. Unrelated
histories and multiple best merge bases require manual reconciliation.

If a worktree transition is interrupted, save a copy of the worktree and
`.exec`, then run `recover` and `fsck`. Recovery checks the journal against
the recorded trees and metadata. Stop and inspect any unexpected state
before modifying files or attempting maintenance.

## Use with Djinn

In a starter checkout, work through `.execute/djinn.an vcs`. Git supplies the
index, branches and transport. Djinn records native `main` snapshots, checks
their contents and audits the proposed Git index. Native branch, staging and
maintenance commands belong in standalone repositories. A Git-carried store
accepts only the supported refs and reachable objects.

Forge compression and hashes do not provide confidentiality or authenticate
the author. Forge has no native remote, access control or secret scanner.
Use trusted local directories and a trusted Djinn installation. Keep private
material out of test projects and public history.

## License

[MIT](license) · [Third-party notices](notice.md)
