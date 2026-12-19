//! `make standing-closure`: which files the processes a preview leaves
//! standing are built from, as the walk of the Mutator that is running reads
//! a revision.
//!
//! The offer a range gets turns on that walk (`preview_closure`), so the walk
//! is what a chat needs to read when it asks why a path withholds Try, or
//! which files a planned change would put across the stable boundary. This
//! mode runs that walk itself on committed revisions of the checkout it is
//! started in, reading Git and nothing else, rather than leaving each chat to
//! write a probe test or a second copy of the walk.

use anyhow::{bail, ensure, Context, Result};
use seeddesk_workflow::preview_closure::{
    root_closure, root_closure_changes, standing_closure, standing_closure_changes, GitRevisionTree,
};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

pub const STANDING_CLOSURE_ARGUMENT: &str = "--seeddesk-mutator-standing-closure";

const USAGE: &str = "usage: --seeddesk-mutator-standing-closure [--root-only] [--since REVISION] \
                     [--below PATH]... [REVISION]";

#[derive(Debug, Default, PartialEq, Eq)]
struct ClosureQuestion {
    revision: Option<String>,
    since: Option<String>,
    below: Vec<String>,
    root_only: bool,
}

impl ClosureQuestion {
    fn parse(arguments: &[String]) -> Result<Self> {
        let mut question = Self::default();
        let mut words = arguments.iter();
        while let Some(word) = words.next() {
            match word.as_str() {
                "--root-only" if !question.root_only => question.root_only = true,
                "--since" if question.since.is_none() => {
                    question.since = Some(words.next().context(USAGE)?.clone());
                }
                "--below" => {
                    let prefix = words.next().context(USAGE)?.trim_end_matches('/');
                    ensure!(
                        !prefix.is_empty(),
                        "--below names a path, not the whole tree"
                    );
                    question.below.push(prefix.to_owned());
                }
                revision if !revision.starts_with('-') && question.revision.is_none() => {
                    question.revision = Some(revision.to_owned());
                }
                _ => bail!(USAGE),
            }
        }
        Ok(question)
    }

    fn admits(&self, path: &str) -> bool {
        self.below.is_empty()
            || self.below.iter().any(|prefix| {
                path == prefix
                    || path
                        .strip_prefix(prefix.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
    }
}

/// Print the answer to `arguments` about the checkout in the current
/// directory: every path on standard output, one per line, and what they are
/// on standard error.
pub fn run_standing_closure_cli(arguments: &[String]) -> Result<()> {
    let question = ClosureQuestion::parse(arguments)?;
    let directory = std::env::current_dir().context("read the current directory")?;
    let repository = PathBuf::from(
        git_line(&directory, &["rev-parse", "--show-toplevel"])
            .context("make standing-closure runs in a Git checkout")?,
    );
    let (paths, sentence) = answer(&repository, &question)?;
    let mut stdout = std::io::stdout().lock();
    for path in &paths {
        writeln!(stdout, "{path}").context("print the closure")?;
    }
    stdout.flush().context("print the closure")?;
    eprintln!("{sentence}");
    Ok(())
}

fn answer(repository: &Path, question: &ClosureQuestion) -> Result<(Vec<String>, String)> {
    let head = resolve(repository, question.revision.as_deref().unwrap_or("HEAD"))?;
    let builders = if question.root_only {
        "the standing binaries that run as root (the broker, the privileged controller and the host spawner) are"
    } else {
        "the broker, the privileged controller, the merge-manager daemon or the host spawner is"
    };
    let below = if question.below.is_empty() {
        String::new()
    } else {
        format!(", below {}", question.below.join(" or "))
    };
    let walk = |error: anyhow::Error, revision: &str| {
        let refusal = error.is::<seeddesk_workflow::preview_closure::SourceWalkRefusal>();
        error.context(if refusal {
            format!(
                "the running Mutator's walk cannot read {revision}; a range ending there is offered Merge untested, never Try this version"
            )
        } else {
            format!("read what the standing binaries are built from at {revision}")
        })
    };
    let common = PathBuf::from(git_line(
        repository,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    let head_tree = GitRevisionTree::at(&common, &head)?;
    let (paths, sentence) = match &question.since {
        None => {
            let closure = if question.root_only {
                root_closure(&head_tree)
            } else {
                standing_closure(&head_tree)
            }
            .map_err(|error| walk(error, &head))?;
            let paths = closure
                .into_iter()
                .filter(|path| question.admits(path))
                .collect::<Vec<_>>();
            let sentence = format!(
                "{} at {} {builders} built from{below}, as the walk of the running Mutator reads it.",
                files(paths.len()),
                short(&head),
            );
            (paths, sentence)
        }
        Some(since) => {
            let base = resolve(repository, since)?;
            let base_tree = GitRevisionTree::at(&common, &base)?;
            let changed = if question.root_only {
                root_closure_changes(&base_tree, &head_tree)
            } else {
                standing_closure_changes(&base_tree, &head_tree)
            }
            .map_err(|error| walk(error, &format!("{}..{}", short(&base), short(&head))))?;
            let paths = changed
                .into_iter()
                .filter(|path| question.admits(path))
                .collect::<Vec<_>>();
            let sentence = format!(
                "{} that {builders} built from differ between {} and {}{below}, as the walk of the running Mutator reads them. \
                 This compares two commits; a chat's own range also leaves out work it merged in, which make gate-info accounts for.",
                files(paths.len()),
                short(&base),
                short(&head),
            );
            (paths, sentence)
        }
    };
    Ok((paths, sentence))
}

fn files(count: usize) -> String {
    match count {
        1 => "1 file".to_owned(),
        count => format!("{count} files"),
    }
}

fn short(oid: &str) -> &str {
    oid.get(..12).unwrap_or(oid)
}

fn resolve(repository: &Path, revision: &str) -> Result<String> {
    ensure!(!revision.starts_with('-'), "{revision:?} is not a revision");
    git_line(
        repository,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )
    .with_context(|| format!("{revision} names no commit in {}", repository.display()))
}

fn git_line(directory: &Path, arguments: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .output()
        .with_context(|| format!("run git {}", arguments.join(" ")))?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        arguments.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let line = String::from_utf8(output.stdout).context("Git answered in something but UTF-8")?;
    Ok(line.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn the_command_line_asks_one_question() {
        assert_eq!(
            ClosureQuestion::parse(&words(
                "--root-only --since main --below src/ --below crates/x HEAD~1"
            ))
            .unwrap(),
            ClosureQuestion {
                revision: Some("HEAD~1".to_owned()),
                since: Some("main".to_owned()),
                below: vec!["src".to_owned(), "crates/x".to_owned()],
                root_only: true,
            }
        );
        for refused in [
            "--since",
            "--below",
            "--below /",
            "a b",
            "--frobnicate",
            "--root-only --root-only",
        ] {
            assert!(
                ClosureQuestion::parse(&words(refused)).is_err(),
                "{refused}"
            );
        }
        let below = ClosureQuestion::parse(&words("--below crates/x")).unwrap();
        assert!(below.admits("crates/x/src/lib.rs"));
        assert!(below.admits("crates/x"));
        assert!(!below.admits("crates/xy/src/lib.rs"));
    }

    #[test]
    fn the_running_walk_names_what_the_broker_is_built_from_and_what_changed() {
        let (_temporary, repository) = test_repository();
        let (closure, sentence) = answer(&repository, &ClosureQuestion::default()).unwrap();
        assert!(closure.iter().any(|path| path == "src/compositor.rs"));
        assert!(closure.iter().any(|path| path == "src/bin/seeddesk.rs"));
        assert!(
            !closure.iter().any(|path| path == "src/notepad.rs"),
            "a module nothing standing reaches is not in the closure: {closure:?}"
        );
        assert!(sentence.contains("built from"), "{sentence}");

        let below = ClosureQuestion::parse(&words("--below src/bin")).unwrap();
        let (paths, _) = answer(&repository, &below).unwrap();
        assert!(!paths.is_empty());
        assert!(
            paths.iter().all(|path| path.starts_with("src/bin/")),
            "{paths:?}"
        );

        seeddesk_atomic_file::write(repository.join("src/compositor.rs"), "// changed\n").unwrap();
        seeddesk_atomic_file::write(repository.join("src/notepad.rs"), "// changed\n").unwrap();
        run_git(
            &repository,
            &["commit", "-qam", "change the broker and an app module"],
        );
        let since = ClosureQuestion::parse(&words("--since HEAD~1")).unwrap();
        let (changed, sentence) = answer(&repository, &since).unwrap();
        assert_eq!(changed, vec!["src/compositor.rs".to_owned()]);
        assert!(sentence.contains("differ between"), "{sentence}");

        assert!(answer(
            &repository,
            &ClosureQuestion::parse(&words("no-such-revision")).unwrap()
        )
        .is_err());
    }
}
