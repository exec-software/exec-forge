// Copyright (C) MMVIII - MMXXVI Execute Software.  All rights reserved.
//! The same local repository API serves the human and JSON interfaces.
use crate::object::{ObjectId, ObjectType, Person};
use crate::repository::{MergeOutcome, Repository};
use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "exec-forge",
    version,
    about = "Local, content-addressed version control"
)]
struct Cli {
    /// Start discovery in this directory. File arguments are relative to it.
    #[arg(short, long, global = true)]
    repo: Option<PathBuf>,
    /// Print one machine-readable result.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create an empty repository, refusing to reset existing metadata.
    Init { path: Option<PathBuf> },
    /// Compare staged, edited, deleted, conflicted and untracked files.
    Status,
    /// Capture file bytes, deletions and modes at staging time.
    Add {
        #[arg(conflicts_with_all = ["all", "snapshot"])]
        files: Vec<String>,
        /// Include all tracked and visible working files under this repository.
        #[arg(short = 'A', long, conflicts_with = "snapshot")]
        all: bool,
        /// For Djinn's isolated export only. Include even ignored files.
        #[arg(long)]
        snapshot: bool,
    },
    /// Clear the staging area without touching the worktree.
    Unstage {
        #[arg(long, required = true)]
        all: bool,
    },
    /// Record the staged tree.
    Commit {
        #[arg(short, long)]
        message: String,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        email: Option<String>,
    },
    /// Show first-parent history or traverse all parents with --graph.
    Log {
        #[arg(short, long, default_value_t = 30)]
        count: usize,
        #[arg(long)]
        oneline: bool,
        #[arg(long)]
        graph: bool,
    },
    /// Inspect a branch, tag, commit, tree or blob.
    Show {
        #[arg(default_value = "HEAD")]
        id: String,
    },
    /// Export a verified commit into a new directory.
    Export {
        directory: PathBuf,
        #[arg(long, default_value = "HEAD")]
        revision: String,
    },
    /// List branches, create NAME or delete a merged branch with -d NAME.
    Branch {
        #[arg(conflicts_with_all = ["delete", "list"])]
        name: Option<String>,
        #[arg(short, long, conflicts_with = "list")]
        delete: Option<String>,
        #[arg(short, long)]
        list: bool,
    },
    #[command(hide = true)]
    BranchCreate { name: String },
    #[command(hide = true)]
    BranchList,
    #[command(hide = true)]
    BranchDelete { name: String },
    /// Switch branches and update the working files.
    Checkout { name: String },
    /// Merge a branch or abort a pending merge.
    Merge {
        #[arg(required_unless_present = "abort")]
        branch: Option<String>,
        #[arg(long, conflicts_with = "branch")]
        abort: bool,
    },
    /// Recover an interrupted worktree transaction.
    Recover,
    /// Compare two revisions.
    Diff {
        id1: String,
        #[arg(default_value = "HEAD")]
        id2: String,
    },
    /// List, create or delete a tag. Add -m for an annotation.
    Tag {
        #[arg(conflicts_with_all = ["delete", "list"])]
        name: Option<String>,
        #[arg(requires = "name")]
        target: Option<String>,
        #[arg(short, long, requires = "name")]
        message: Option<String>,
        #[arg(short, long, conflicts_with = "list")]
        delete: Option<String>,
        #[arg(short, long)]
        list: bool,
    },
    #[command(hide = true)]
    TagCreate {
        name: String,
        #[arg(default_value = "HEAD")]
        target: String,
        #[arg(short, long)]
        message: Option<String>,
    },
    #[command(hide = true)]
    TagList,
    #[command(hide = true)]
    TagDelete { name: String },
    /// Read or write a local or global setting.
    Config {
        #[arg(long, global = true)]
        global: bool,
        #[command(subcommand)]
        operation: Setting,
    },
    #[command(hide = true)]
    ConfigSet { key: String, value: String },
    #[command(hide = true)]
    ConfigGet { key: String },
    /// Check object contents, graph integrity, refs, tags and staging.
    Fsck,
    /// Report unreachable objects. Deletion requires --prune.
    Gc {
        #[arg(long)]
        prune: bool,
        #[arg(long, default_value_t = 30)]
        retain_days: u32,
    },
}

#[derive(Subcommand)]
enum Setting {
    /// Read the effective value.
    Get { key: String },
    /// Persist just this setting.
    Set { key: String, value: String },
}

fn output(machine: bool, data: Value, display: impl std::fmt::Display) {
    if machine {
        println!("{data}");
    } else {
        println!("{display}");
    }
}

fn add_paths(repo: &Repository, here: &Path, paths: &[String]) -> Result<()> {
    let here = here.canonicalize()?;
    let mut names = vec![];
    for value in paths {
        ensure!(
            !value.is_empty() && !Path::new(value).is_absolute(),
            "expected relative path"
        );
        let path = here.join(value);
        let relative = path.strip_prefix(repo.root())?;
        ensure!(
            !relative
                .components()
                .any(|p| p == std::path::Component::ParentDir),
            "parent paths are not accepted"
        );
        let clean: PathBuf = relative.components().collect();
        let name = clean.to_str().context("non-UTF-8 path")?;
        #[cfg(windows)]
        let name = &name.replace('\\', "/");
        names.push(if name.is_empty() {
            ".".into()
        } else {
            name.to_owned()
        });
    }
    repo.add(&names.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Dispatch a command. Conflicts are a distinct, recoverable exit status.
pub fn run() -> Result<u8> {
    let cli = Cli::parse();
    let machine = cli.json;
    let base = cli.repo.unwrap_or_else(|| PathBuf::from("."));
    use Command::*;
    let action = match cli.command {
        Init { path } => {
            let repo = Repository::init(&base.join(path.unwrap_or_default()))?;
            output(
                machine,
                json!({"root": repo.root(), "branch": repo.current_branch()?}),
                format_args!(
                    "Initialized empty exec-forge repository in {}",
                    repo.root().display()
                ),
            );
            return Ok(0);
        }
        Config { global, operation } => {
            let local = if global {
                None
            } else {
                Some(Repository::discover(&base)?)
            };
            match operation {
                Setting::Get { key } => {
                    let value = if let Some(repo) = local {
                        repo.config().get(&key)?
                    } else {
                        crate::config::Config::load_global()?.get(&key)?
                    };
                    output(machine, json!({"key":key,"value":value}), value);
                }
                Setting::Set { key, value } => {
                    if let Some(repo) = local {
                        crate::config::Config::set_local(&repo.root().join(".exec"), &key, &value)?;
                    } else {
                        crate::config::Config::set_global(&key, &value)?;
                    }
                    output(
                        machine,
                        json!({"updated":key}),
                        format_args!("Updated {key}"),
                    );
                }
            }
            return Ok(0);
        }
        Branch {
            name: Some(name), ..
        } => BranchCreate { name },
        Branch {
            delete: Some(name), ..
        } => BranchDelete { name },
        Branch { .. } => BranchList,
        Tag {
            name: Some(name),
            target,
            message,
            ..
        } => TagCreate {
            name,
            target: target.unwrap_or_else(|| "HEAD".into()),
            message,
        },
        Tag {
            delete: Some(name), ..
        } => TagDelete { name },
        Tag { .. } => TagList,
        other => other,
    };
    let repo = Repository::discover(&base)?;
    match action {
        Status => {
            let status = repo.status()?;
            if machine {
                let mut result = serde_json::to_value(&status)?;
                result["branch"] = json!(repo.current_branch()?);
                result["revision"] = json!(repo.head_id()?);
                println!("{result}");
            } else if status.is_clean() {
                println!("working tree clean");
            } else {
                if status.merging {
                    println!("Merge in progress");
                }
                for path in &status.conflicts {
                    println!("UU {path:?}");
                }
                for (path, kind) in &status.staged_kinds {
                    println!("{kind}  {path:?}");
                }
                for path in &status.modified {
                    println!(" M {path:?}");
                }
                for path in &status.deleted {
                    println!(" D {path:?}");
                }
                for path in &status.untracked {
                    println!("?? {path:?}");
                }
            }
        }
        Add {
            files,
            all,
            snapshot,
        } => {
            if snapshot {
                repo.snapshot()?;
            } else if all {
                repo.add(&["."])?;
            } else {
                add_paths(&repo, &base, &files)?;
            }
            output(machine, json!({"staged":true}), "Index updated");
        }
        Unstage { .. } => {
            repo.unstage_all()?;
            output(machine, json!({"cleared":true}), "Index cleared");
        }
        Commit {
            message,
            author,
            email,
        } => {
            let id = repo.commit(&message, author.as_deref(), email.as_deref())?;
            output(
                machine,
                json!({"revision":id}),
                format_args!("Committed: {id}"),
            );
        }
        Log {
            count,
            oneline,
            graph,
        } => {
            let log = repo.history(count, graph)?;
            if machine {
                let commits: Vec<_> = log
                    .into_iter()
                    .map(|(id, c)| json!({"revision":id,"commit":c}))
                    .collect();
                println!("{}", json!({"commits":commits}));
            } else {
                for (id, c) in log {
                    if graph {
                        println!(
                            "* {id} <- {}",
                            c.parents
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(" ")
                        );
                    }
                    if oneline {
                        println!(
                            "{} {}",
                            &id.as_str()[..12],
                            c.message.lines().next().unwrap_or_default()
                        );
                    } else {
                        println!(
                            "commit {id}\ntree {}\nauthor {} <{}>\ndate {}\n\n{}\n",
                            c.tree, c.author.name, c.author.email, c.author.timestamp, c.message
                        );
                    }
                }
            }
        }
        Show { id } => {
            let id = ObjectId::parse(&id).or_else(|_| repo.resolve(&id))?;
            let text = repo.show(&id)?;
            output(machine, json!({"id":id,"content":text}), text);
        }
        Export {
            directory,
            revision,
        } => {
            let dir = base.join(directory);
            repo.export(&revision, &dir)?;
            output(
                machine,
                json!({"destination":dir}),
                format_args!("Exported to {}", dir.display()),
            );
        }
        BranchCreate { name } => {
            repo.branch_create(&name)?;
            output(
                machine,
                json!({"created":name}),
                format_args!("Created branch {name}"),
            );
        }
        BranchDelete { name } => {
            repo.branch_delete(&name)?;
            output(
                machine,
                json!({"deleted":name}),
                format_args!("Deleted branch {name}"),
            );
        }
        BranchList => {
            let branches = repo.branch_list()?;
            let current = repo.current_branch()?;
            if machine {
                println!("{}", json!({"branch":current,"branches":branches}));
            } else {
                for branch in branches {
                    println!("{} {branch}", if branch == current { "*" } else { " " });
                }
            }
        }
        Checkout { name } => {
            repo.checkout(&name)?;
            output(
                machine,
                json!({"branch":name}),
                format_args!("Switched to {name}"),
            );
        }
        Merge { branch, abort } => {
            if abort {
                repo.abort_merge()?;
                output(machine, json!({"aborted":true}), "Merge aborted");
            } else {
                let outcome = repo.integrate(&branch.context("branch required")?)?;
                if machine {
                    println!("{}", serde_json::to_string(&outcome)?);
                } else {
                    match &outcome {
                        MergeOutcome::Conflicts { paths } => {
                            for p in paths {
                                println!("CONFLICT {p:?}");
                            }
                            println!("Resolve, add and commit, or run merge --abort");
                        }
                        MergeOutcome::UpToDate { revision } => {
                            println!("Already up to date at {revision}")
                        }
                        MergeOutcome::FastForward { revision } => {
                            println!("Fast-forward to {revision}")
                        }
                        MergeOutcome::Merged { revision } => println!("Merged: {revision}"),
                    }
                }
                if matches!(outcome, MergeOutcome::Conflicts { .. }) {
                    return Ok(2);
                }
            }
        }
        Recover => {
            repo.recover()?;
            output(machine, json!({"recovered":true}), "Recovery complete");
        }
        Diff { id1, id2 } => {
            let diff = repo.diff(&repo.resolve(&id1)?, &repo.resolve(&id2)?)?;
            if machine {
                println!("{}", serde_json::to_string(&diff)?);
            } else {
                print!("{diff}");
            }
        }
        TagCreate {
            name,
            target,
            message,
        } => {
            let _lock = repo.lock()?;
            let id = repo.resolve(&target)?;
            if let Some(note) = message {
                let author = Person {
                    name: repo
                        .config()
                        .user_name
                        .clone()
                        .unwrap_or_else(|| "Unknown".into()),
                    email: repo
                        .config()
                        .user_email
                        .clone()
                        .unwrap_or_else(|| "unknown@example.invalid".into()),
                    timestamp: chrono::Utc::now(),
                };
                repo.tags().create_annotated(
                    &name,
                    &id,
                    ObjectType::Commit,
                    Some(author),
                    Some(note),
                )?;
            } else {
                repo.tags().create_lightweight(&name, &id)?;
            }
            output(
                machine,
                json!({"tag":name,"revision":id}),
                format_args!("Tagged {id} as {name}"),
            );
        }
        TagList => {
            let tags = repo.tags().list()?;
            if machine {
                println!("{}", json!({"tags":tags}));
            } else {
                for t in tags {
                    println!("{t}");
                }
            }
        }
        TagDelete { name } => {
            let _lock = repo.lock()?;
            repo.tags().delete(&name)?;
            output(
                machine,
                json!({"deleted":name}),
                format_args!("Deleted tag {name}"),
            );
        }
        ConfigGet { key } => {
            let value = repo.config().get(&key)?;
            output(machine, json!({"key":key,"value":value}), value);
        }
        ConfigSet { key, value } => {
            crate::config::Config::set_local(&repo.root().join(".exec"), &key, &value)?;
            output(
                machine,
                json!({"updated":key}),
                format_args!("Updated {key}"),
            );
        }
        Fsck | Gc { .. } => {
            let prune = match action {
                Gc {
                    prune: true,
                    retain_days,
                } => Some(Duration::from_secs(86400 * u64::from(retain_days))),
                _ => None,
            };
            let report = repo.verify(prune)?;
            output(
                machine,
                serde_json::to_value(&report)?,
                format_args!(
                    "Verified {} reachable, {} unreachable, {} removed",
                    report.reachable, report.unreachable, report.removed
                ),
            );
        }
        _ => anyhow::bail!("invalid command"),
    }
    Ok(0)
}
