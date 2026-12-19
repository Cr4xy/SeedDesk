//! VM-only helper that writes a valid retained Mutator chat into a disposable
//! guest repository through the real backend store and transcript recorder.
//!
//! Keeping this helper in its own `seeddesk_vm_mutator_seed` binary ensures
//! production `seeddesk-mutator` / `mutator-cli` never ship a transcript-seeding
//! command, while still compiling against `CHAT_LOG_SCHEMA`, `TranscriptRecord`,
//! `ChatAgent`, `AgentModel`, and `ChatStore` so seeded chats cannot drift from
//! what the guest Mutator accepts.

use std::{
    fs::File,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_mutator_backend::{
    flush_diagnostics, is_chat_identity, now_unix_ms, open_chat_log_header,
    parse_prepared_chat_model, resolve_canonical_repository, sanitize_chat_name, AgentModel,
    ChatAgent, ChatStore, ChatWorkspace, PickerChoice, TranscriptRecord, CHAT_LOG_SCHEMA,
    DIAGNOSTIC_EXIT_FLUSH_BUDGET, MAX_CHAT_HEADER_PATH_BYTES,
};
use serde::Deserialize;

/// Maximum JSON spec size accepted by `--spec`.
const MAX_SPEC_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SeedRole {
    User,
    Assistant,
    System,
    Failure,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeedMessage {
    pub(crate) role: SeedRole,
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeedChatSpec {
    #[serde(default)]
    pub(crate) repo: Option<PathBuf>,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) worktree: Option<PathBuf>,
    #[serde(default)]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) created_unix_ms: Option<u64>,
    #[serde(default)]
    pub(crate) messages: Vec<SeedMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct SeededChat {
    pub(crate) identity: String,
    pub(crate) log_path: PathBuf,
    pub(crate) worktree: PathBuf,
    pub(crate) title: Option<String>,
    pub(crate) message_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CliAction {
    Help,
    Seed {
        repo_override: Option<PathBuf>,
        spec_source: SpecSource,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SpecSource {
    Inline(SeedChatSpec),
    File(PathBuf),
    Stdin,
}

pub(crate) fn usage() -> String {
    let default_model = PickerChoice::ALL[0].agent().diagnostic_model();
    format!(
        "Seed a retained Mutator chat into a disposable VM lab guest repository.\n\
         \n\
         usage:\n\
         \x20 seeddesk-mutator-seed [--repo PATH] [--title TEXT] [--worktree PATH]\n\
         \x20                       [--model MODEL] [--id ID]\n\
         \x20                       [--user TEXT | --assistant TEXT | --system TEXT | --failure TEXT]...\n\
         \x20 seeddesk-mutator-seed [--repo PATH] --spec FILE\n\
         \x20 seeddesk-mutator-seed --help\n\
         \n\
         Options:\n\
         \x20 --repo PATH       Repository checkout root (defaults to current working directory).\n\
         \x20 --spec FILE       Read JSON spec from FILE, or standard input when FILE is '-'.\n\
         \x20 --title TEXT      Optional sidebar title stored beside the chat log.\n\
         \x20 --worktree PATH   Optional absolute worktree path recorded in the chat header\n\
         \x20                   (defaults to the repository root).\n\
         \x20 --model MODEL     Optional model context key or 'mixed' (default: {default_model}).\n\
         \x20 --id ID           Optional 32-character lowercase hex chat identity.\n\
         \x20 --user TEXT       Append a user message in argument order.\n\
         \x20 --assistant TEXT  Append an assistant answer in argument order.\n\
         \x20 --system TEXT     Append a system message in argument order.\n\
         \x20 --failure TEXT    Append a failure message in argument order.\n\
         \n\
         JSON spec fields:\n\
         \x20 {{\n\
         \x20   \"repo\": \"/optional/repo/root\",\n\
         \x20   \"title\": \"Optional sidebar title\",\n\
         \x20   \"worktree\": \"/optional/absolute/worktree\",\n\
         \x20   \"model\": \"optional model context key or mixed\",\n\
         \x20   \"id\": \"optional 32-hex chat identity\",\n\
         \x20   \"created_unix_ms\": 1700000000000,\n\
         \x20   \"messages\": [\n\
         \x20     {{\"role\": \"user\", \"text\": \"Show the file link\"}},\n\
         \x20     {{\"role\": \"assistant\", \"text\": \"See [README.md](file:///home/seedtest/SeedDesk/README.md).\"}}\n\
         \x20   ]\n\
         \x20 }}\n\
         \n\
         Writes a valid retained chat under <git-common-dir>/seeddesk/mutator-chats/ and\n\
         prints the new 32-character chat identity on standard output.\n"
    )
}

pub(crate) fn parse_cli_args<I, S>(arguments: I) -> Result<CliAction>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut args = arguments.into_iter().map(Into::into);
    let mut repo_override: Option<PathBuf> = None;
    let mut spec_path: Option<String> = None;
    let mut inline = SeedChatSpec::default();
    let mut has_inline = false;

    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--help" | "-h" => return Ok(CliAction::Help),
            "--repo" => {
                let value = next_value(&mut args, "--repo")?;
                ensure!(repo_override.is_none(), "--repo may only be given once");
                repo_override = Some(PathBuf::from(value));
            }
            "--spec" => {
                let value = next_value(&mut args, "--spec")?;
                ensure!(spec_path.is_none(), "--spec may only be given once");
                spec_path = Some(value);
            }
            "--title" => {
                let value = next_value(&mut args, "--title")?;
                ensure!(inline.title.is_none(), "--title may only be given once");
                inline.title = Some(value);
                has_inline = true;
            }
            "--worktree" => {
                let value = next_value(&mut args, "--worktree")?;
                ensure!(
                    inline.worktree.is_none(),
                    "--worktree may only be given once"
                );
                inline.worktree = Some(PathBuf::from(value));
                has_inline = true;
            }
            "--model" => {
                let value = next_value(&mut args, "--model")?;
                ensure!(inline.model.is_none(), "--model may only be given once");
                inline.model = Some(value);
                has_inline = true;
            }
            "--id" => {
                let value = next_value(&mut args, "--id")?;
                ensure!(inline.id.is_none(), "--id may only be given once");
                inline.id = Some(value);
                has_inline = true;
            }
            "--user" => {
                let text = next_value(&mut args, "--user")?;
                inline.messages.push(SeedMessage {
                    role: SeedRole::User,
                    text,
                    model: None,
                    at_unix_ms: None,
                });
                has_inline = true;
            }
            "--assistant" => {
                let text = next_value(&mut args, "--assistant")?;
                inline.messages.push(SeedMessage {
                    role: SeedRole::Assistant,
                    text,
                    model: None,
                    at_unix_ms: None,
                });
                has_inline = true;
            }
            "--system" => {
                let text = next_value(&mut args, "--system")?;
                inline.messages.push(SeedMessage {
                    role: SeedRole::System,
                    text,
                    model: None,
                    at_unix_ms: None,
                });
                has_inline = true;
            }
            "--failure" => {
                let text = next_value(&mut args, "--failure")?;
                inline.messages.push(SeedMessage {
                    role: SeedRole::Failure,
                    text,
                    model: None,
                    at_unix_ms: None,
                });
                has_inline = true;
            }
            other => {
                bail!("unexpected argument {other:?}\n\n{}", usage());
            }
        }
    }

    if let Some(path) = spec_path {
        ensure!(
            !has_inline,
            "--spec cannot be combined with inline chat options (--title, --worktree, --model, --id, or message flags)"
        );
        let spec_source = if path == "-" {
            SpecSource::Stdin
        } else {
            SpecSource::File(PathBuf::from(path))
        };
        return Ok(CliAction::Seed {
            repo_override,
            spec_source,
        });
    }

    Ok(CliAction::Seed {
        repo_override,
        spec_source: SpecSource::Inline(inline),
    })
}

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    args.next()
        .with_context(|| format!("{flag} requires a value"))
}

pub(crate) fn read_spec_from_reader(reader: &mut dyn Read) -> Result<SeedChatSpec> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_SPEC_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("read chat seed JSON spec")?;
    ensure!(
        (bytes.len() as u64) <= MAX_SPEC_BYTES,
        "chat seed JSON spec exceeds {MAX_SPEC_BYTES} bytes"
    );
    serde_json::from_slice(&bytes).context("parse chat seed JSON spec")
}

fn load_spec(source: SpecSource, stdin: &mut dyn Read) -> Result<SeedChatSpec> {
    match source {
        SpecSource::Inline(spec) => Ok(spec),
        SpecSource::Stdin => read_spec_from_reader(stdin),
        SpecSource::File(path) => {
            let mut file = File::open(&path)
                .with_context(|| format!("open chat seed spec {}", path.display()))?;
            read_spec_from_reader(&mut file)
                .with_context(|| format!("read chat seed spec {}", path.display()))
        }
    }
}

fn parse_assistant_model(name: &str) -> Result<AgentModel> {
    match parse_prepared_chat_model(name)? {
        ChatAgent::Single { model } => Ok(model),
        ChatAgent::Mixed => {
            bail!("assistant message model must name a single model rather than \"mixed\"")
        }
    }
}

fn next_chat_number(store: &ChatStore) -> Result<u64> {
    let mut highest = 0_u64;
    for (_, path) in store.scan_chat_logs()? {
        if let Ok(Some(header)) = open_chat_log_header(&path) {
            highest = highest.max(header.chat);
        }
    }
    Ok(highest.saturating_add(1))
}

pub(crate) fn seed_chat(repo: &Path, spec: &SeedChatSpec) -> Result<SeededChat> {
    let (canonical_root, _) = resolve_canonical_repository(repo).with_context(|| {
        format!(
            "open repository at {} (pass --repo /home/seedtest/SeedDesk in a VM lab guest)",
            repo.display()
        )
    })?;
    let (_, base_oid, base_branch) = ChatWorkspace::canonical_base(&canonical_root)?;
    let store = ChatStore::open(&canonical_root)?;

    let identity = match &spec.id {
        Some(id) => {
            ensure!(
                is_chat_identity(id),
                "chat identity {id:?} must be 32 lowercase hexadecimal characters"
            );
            id.clone()
        }
        None => uuid::Uuid::new_v4().simple().to_string(),
    };

    let worktree = match &spec.worktree {
        Some(path) => {
            ensure!(
                path.is_absolute(),
                "worktree path {} must be absolute",
                path.display()
            );
            ensure!(
                path.as_os_str().as_bytes().len() <= MAX_CHAT_HEADER_PATH_BYTES,
                "worktree path exceeds {MAX_CHAT_HEADER_PATH_BYTES} bytes"
            );
            path.clone()
        }
        None => canonical_root.clone(),
    };

    let agent = match &spec.model {
        Some(model) => parse_prepared_chat_model(model)?,
        None => PickerChoice::ALL[0].agent(),
    };

    let created_unix_ms = spec.created_unix_ms.unwrap_or_else(now_unix_ms);
    let chat_number = next_chat_number(&store)?;
    let branch = format!("mutator/{identity}/chat-{chat_number}");

    let mut records = Vec::with_capacity(spec.messages.len());
    for (index, message) in spec.messages.iter().enumerate() {
        let timestamp = Some(
            message
                .at_unix_ms
                .unwrap_or_else(|| created_unix_ms.saturating_add(index as u64 + 1)),
        );
        let record = match message.role {
            SeedRole::User => {
                ensure!(
                    message.model.is_none(),
                    "only assistant messages may specify a model"
                );
                TranscriptRecord::User {
                    item: Some(format!("user:seed-{index}")),
                    text: message.text.clone(),
                    at_unix_ms: timestamp,
                }
            }
            SeedRole::Assistant => {
                let model = message
                    .model
                    .as_deref()
                    .map(parse_assistant_model)
                    .transpose()?;
                TranscriptRecord::Final {
                    item: format!("agent:seed-{index}"),
                    text: message.text.clone(),
                    model,
                    at_unix_ms: timestamp,
                }
            }
            SeedRole::System => {
                ensure!(
                    message.model.is_none(),
                    "only assistant messages may specify a model"
                );
                TranscriptRecord::System {
                    text: message.text.clone(),
                    at_unix_ms: timestamp,
                }
            }
            SeedRole::Failure => {
                ensure!(
                    message.model.is_none(),
                    "only assistant messages may specify a model"
                );
                TranscriptRecord::Failure {
                    text: message.text.clone(),
                    at_unix_ms: timestamp,
                }
            }
        };
        records.push(record);
    }

    let created = TranscriptRecord::Created {
        schema: CHAT_LOG_SCHEMA,
        uuid: identity.clone(),
        chat: chat_number,
        agent: Some(agent),
        backend: None,
        model: None,
        branch,
        worktree: worktree.clone(),
        base_branch,
        base_oid,
        workspace_deferred: false,
        worktrees_on_demand: false,
        created_unix_ms,
        repair: None,
        duplicated_from: None,
        duplicated_messages: None,
        duplicate_request_id: None,
    };

    let mut recorder = store.create_staged_recorder(&created)?;
    for record in &records {
        recorder.record(record)?;
    }
    let _recorder = store.publish_staged_recorder(&identity, recorder)?;

    let title = spec
        .title
        .as_deref()
        .map(sanitize_chat_name)
        .filter(|name| !name.is_empty());
    if let Some(title) = &title {
        store.write_chat_name(&identity, title)?;
    }
    store.ensure_sidecars_durable()?;
    store.publish_chat_change(&identity);
    flush_diagnostics(DIAGNOSTIC_EXIT_FLUSH_BUDGET);

    Ok(SeededChat {
        log_path: store.log_path(&identity),
        identity,
        worktree,
        title,
        message_count: records.len(),
    })
}

pub(crate) fn run_cli_with_io<I, S>(
    arguments: I,
    stdin: &mut dyn Read,
    stdout: &mut dyn io::Write,
) -> Result<()>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    match parse_cli_args(arguments)? {
        CliAction::Help => {
            stdout.write_all(usage().as_bytes())?;
            Ok(())
        }
        CliAction::Seed {
            repo_override,
            spec_source,
        } => {
            let spec = load_spec(spec_source, stdin)?;
            let repo = match repo_override.or_else(|| spec.repo.clone()) {
                Some(path) => path,
                None => std::env::current_dir().context("read current working directory")?,
            };
            let seeded = seed_chat(&repo, &spec)?;
            writeln!(stdout, "{}", seeded.identity)?;
            Ok(())
        }
    }
}

#[allow(dead_code)]
pub(crate) fn run_cli<I, S>(arguments: I) -> Result<()>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    run_cli_with_io(arguments, &mut stdin, &mut stdout)
}
