use super::*;
use crate::agents::codex_configuration::{
    declared_mcp_servers, declared_mcp_servers_in, MAX_CODEX_CONFIGURATION_BYTES,
};
use crate::vm_bridge::{McpBridgeDeclaration, VM_MCP_SERVER_NAME};
use std::{fs, path::Path};

fn names(configuration: &str) -> Vec<String> {
    declared_mcp_servers(configuration)
        .unwrap_or_else(|problem| panic!("{problem} in {configuration:?}"))
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

fn bridge_with_roles(roles: crate::ToolRoles) -> McpBridgeDeclaration {
    McpBridgeDeclaration::new(
        Path::new("/w/client"),
        Path::new("/w/v.sock"),
        "cafe",
        Path::new("/w/p.sock"),
        "beef",
        AgentModel::CodexSol,
        roles,
    )
}

fn bridge() -> McpBridgeDeclaration {
    bridge_with_roles(crate::ToolRoles::default())
}

fn overrides(arguments: &[String]) -> Vec<&str> {
    arguments
        .windows(2)
        .filter(|pair| pair[0] == "-c")
        .map(|pair| pair[1].as_str())
        .collect()
}

/// A TOML basic string, written here independently of the encoder under test.
fn quoted(name: &str) -> String {
    let mut quoted = String::from('"');
    for character in name.chars() {
        match character {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(character);
            }
            character if character.is_control() => {
                quoted.push_str(&format!("\\U{:08x}", u32::from(character)));
            }
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

#[test]
fn every_shape_a_codex_configuration_names_a_server_in_is_found() {
    let configuration = r#"
model = "gpt-5"
[mcp_servers.alpha]
command = "/bin/alpha"
[mcp_servers.beta.env]
TOKEN = "x"
["mcp_servers"."quoted name"]
command = "/bin/quoted"
[other]
mcp_servers = "not this one"
"#;
    assert_eq!(
        sorted(names(configuration)),
        vec!["alpha", "beta", "quoted name"]
    );

    let inline = "mcp_servers = { gamma = { command = \"/bin/gamma\" }, delta = { command = \"/bin/delta\" } }\n";
    assert_eq!(sorted(names(inline)), vec!["delta", "gamma"]);

    let table =
        "[mcp_servers]\nepsilon = { command = \"/bin/epsilon\" }\nzeta.command = \"/bin/zeta\"\n";
    assert_eq!(sorted(names(table)), vec!["epsilon", "zeta"]);

    let dotted = "mcp_servers.eta.command = \"/bin/eta\"\n";
    assert_eq!(names(dotted), vec!["eta"]);

    assert!(names("model = \"gpt-5\"\n").is_empty());
    assert!(names("").is_empty());
}

#[test]
fn escaped_names_decode_exactly_as_toml_defines_them() {
    let configuration = r#"
[mcp_servers."tool\u0031"]
command = "/bin/one"
[mcp_servers."tab\there"]
[mcp_servers."quote\"and\\backslash"]
[mcp_servers."\b\f\n\r"]
[mcp_servers."\U0001F600"]
[mcp_servers."\x41\e"]
["mcp\u005fservers".escaped_table]
"#;
    assert_eq!(
        names(configuration),
        vec![
            "tool1",
            "tab\there",
            "quote\"and\\backslash",
            "\u{8}\u{c}\n\r",
            "\u{1F600}",
            "A\u{1b}",
            "escaped_table",
        ]
    );
    assert_eq!(
        names("\"mcp\\u005Fservers\".\"esc\\u0061ped\".command = \"x\"\n"),
        vec!["escaped"]
    );
}

#[test]
fn literal_names_keep_every_backslash() {
    let configuration = r#"
mcp_servers.'a"b'.command = "/bin/a"
[mcp_servers.'lit\x']
[mcp_servers.'C:\path\u0031']
['mcp_servers'.'literal table']
"#;
    assert_eq!(
        names(configuration),
        vec!["a\"b", "lit\\x", "C:\\path\\u0031", "literal table"]
    );
}

#[test]
fn dotted_names_allow_whitespace_around_their_dots() {
    let configuration = "mcp_servers . spaced\t. command = \"/bin/spaced\"\n\
                         [ mcp_servers . \"dotted.name\" . env ]\n\
                         [mcp_servers]\n\
                         \"in.table\" . command = \"/bin/in\"\n\
                         plain . args = []\n";
    assert_eq!(
        names(configuration),
        vec!["spaced", "dotted.name", "in.table", "plain"]
    );
}

#[test]
fn inline_tables_name_each_of_their_keys() {
    let single_line = r#"mcp_servers = { a = { command = "x", args = ["{", "}", ","] }, "b c".command = "y", 'd' = {} }"#;
    assert_eq!(names(single_line), vec!["a", "b c", "d"]);

    // Codex's parser also takes an inline table over several lines, with
    // comments and a trailing comma.
    let multi_line = "mcp_servers = {\n\
                      \x20 # a comment holding } and ] and =\n\
                      \x20 first = { command = \"/bin/first\", env = { KEY = \"}\" } },\n\
                      \x20 second.command = \"/bin/second\",\n\
                      }\n\
                      [mcp_servers]\n\
                      third = { env = { NESTED = { deeper = [1, { x = 2 }] } } }\n";
    assert_eq!(names(multi_line), vec!["first", "second", "third"]);
}

#[test]
fn text_that_only_looks_like_a_server_names_none() {
    let configuration = r#"
note = """
[mcp_servers.inside_multi_line]
mcp_servers.also_inside = 1
"""
quotes = """a "" b """"
joined = """one \
   [mcp_servers.after_a_joined_line] """
literal = '''
[mcp_servers.inside_literal]
'''''
# [mcp_servers.commented]
title = "[mcp_servers.in_a_string]" # [mcp_servers.trailing_comment]
list = [ "a", { mcp_servers = 1 }, [ 1, 2 ], ]
when = 1979-05-27 07:32:00Z
[profiles.p.mcp_servers.in_a_profile]
[other]
mcp_servers.not_root = 1
[another]
mcp_servers = { also_not_root = {} }
[mcp_servers.after_strings]
"#;
    assert_eq!(names(configuration), vec!["after_strings"]);
}

#[test]
fn an_empty_name_is_a_name() {
    assert_eq!(
        names("[mcp_servers.\"\"]\ncommand = \"/bin/x\"\n"),
        vec![""]
    );
    assert_eq!(names("[mcp_servers]\n'' = { command = \"x\" }\n"), vec![""]);
    let arguments = bridge().codex_arguments(&[String::new()]);
    assert!(overrides(&arguments).contains(&"mcp_servers={ \"\" = { enabled = false } }"));
}

#[test]
fn a_byte_order_mark_and_crlf_lines_are_read() {
    assert_eq!(
        names("\u{feff}[mcp_servers.bom]\r\ncommand = \"x\"\r\n# done\r\n"),
        vec!["bom"]
    );
}

#[test]
fn every_scanned_name_round_trips_into_an_override_naming_exactly_it() {
    let awkward = [
        "plain",
        "dash-and_underscore",
        "with space",
        "a.b",
        "",
        "quote\"",
        "back\\slash",
        "tab\t",
        "line\nbreak",
        "control\u{1}",
        "delete\u{7f}",
        "é",
        "\u{1F600}",
        "x=y",
        "#hash",
        "[bracket]",
        "{brace}",
        "'single'",
    ]
    .map(str::to_owned)
    .to_vec();
    let configuration = awkward
        .iter()
        .map(|name| format!("[mcp_servers.{}]\ncommand = \"/bin/true\"\n", quoted(name)))
        .collect::<String>();
    let scanned = names(&configuration);
    assert_eq!(scanned, awkward);

    let arguments = bridge().codex_arguments(&scanned);
    let overrides = overrides(&arguments);
    let disabling = overrides
        .iter()
        .filter(|value| value.starts_with("mcp_servers="))
        .collect::<Vec<_>>();
    assert_eq!(disabling.len(), 1, "{overrides:?}");
    // Codex reads an override's value as TOML, so reading it back with the
    // same decoder names exactly the servers that are switched off.
    assert_eq!(sorted(names(disabling[0])), sorted(awkward.clone()));
    assert_eq!(
        disabling[0].matches("= { enabled = false }").count(),
        awkward.len()
    );
    // Codex keeps quotes in an override's key literally, so no key path may
    // spell an account server: only this bridge's own bare name appears in one.
    for value in &overrides {
        if let Some(path) = value.strip_prefix("mcp_servers.") {
            assert!(
                path.starts_with(&format!("{VM_MCP_SERVER_NAME}.")),
                "{value}"
            );
        }
    }
}

#[test]
fn the_account_servers_are_switched_off_before_the_bridge_is_declared() {
    let arguments = bridge().codex_arguments(&[
        "zeta".to_owned(),
        VM_MCP_SERVER_NAME.to_owned(),
        "alpha".to_owned(),
        "alpha".to_owned(),
    ]);
    let values = overrides(&arguments);
    // A later override at a path replaces what an earlier one set there, so
    // the table switching servers off has to come before the bridge's keys.
    assert_eq!(
        values[0],
        "mcp_servers={ alpha = { enabled = false }, zeta = { enabled = false } }"
    );
    assert!(values[1..]
        .iter()
        .all(|value| value.starts_with(&format!("mcp_servers.{VM_MCP_SERVER_NAME}."))));
    assert!(
        !values[0].contains(VM_MCP_SERVER_NAME),
        "the chat's own server must not be switched off"
    );

    let without = bridge().codex_arguments(&[]);
    assert!(overrides(&without)
        .iter()
        .all(|value| !value.starts_with("mcp_servers=")));
}

/// A chat in a coordinator tree keeps its plan through the plan tools the
/// person watches, so Codex's own plan tool is switched off for it; every
/// other chat keeps Codex's own default.
#[test]
fn a_chat_that_keeps_a_plan_starts_codex_without_its_own_plan_tool() {
    let home = tempfile::tempdir().unwrap();
    let switch = "tools.update_plan.enabled=false";
    let ordinary = codex_account_arguments(&bridge(), home.path(), false, false).unwrap();
    assert!(!overrides(&ordinary).contains(&switch));
    for (coordinator, child) in [(true, false), (false, true)] {
        let bridge = bridge_with_roles(crate::ToolRoles {
            quarantine: None,
            coordinator,
            child,
            maintainer: false,
        });
        let arguments = codex_account_arguments(&bridge, home.path(), false, false).unwrap();
        assert!(overrides(&arguments).contains(&switch), "{arguments:?}");
        assert_eq!(arguments.last().map(String::as_str), Some("app-server"));
    }
}

#[test]
fn a_launch_switches_off_what_the_account_configuration_declares() {
    let home = tempfile::tempdir().unwrap();
    seeddesk_atomic_file::write(
        home.path().join("config.toml"),
        "[mcp_servers.\"tool\\u0031\"]\ncommand = \"/bin/one\"\n",
    )
    .unwrap();
    let arguments = codex_account_arguments(&bridge(), home.path(), false, false).unwrap();
    assert_eq!(
        overrides(&arguments)[0],
        "mcp_servers={ tool1 = { enabled = false } }"
    );
    assert_eq!(arguments.last().map(String::as_str), Some("app-server"));
}

#[test]
fn quarantine_provider_arguments_harden_claude_codex_and_gemini() {
    let home = tempfile::tempdir().unwrap();
    let quarantine_roles = crate::ToolRoles {
        quarantine: Some(crate::coordinator_tools::QuarantineToolRole::Active),
        ..Default::default()
    };
    let q_bridge = McpBridgeDeclaration::new(
        Path::new(crate::vm_bridge::QUARANTINE_PINNED_BIN_PATH),
        Path::new(crate::vm_bridge::QUARANTINE_MCP_SOCKET_PATH),
        "cafe",
        Path::new("/w/p.sock"),
        "beef",
        AgentModel::CodexSol,
        quarantine_roles,
    )
    .with_coordinator_models(&["codex:gpt-6-astra".to_owned()]);
    assert!(!q_bridge
        .environment
        .contains_key(crate::PREPARE_CHAT_SOCKET_ENV));
    assert!(!q_bridge
        .environment
        .contains_key(crate::PREPARE_CHAT_CREDENTIAL_ENV));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&q_bridge.secrets_file()).unwrap(),
        serde_json::json!({crate::vm_bridge::VM_PORTAL_CREDENTIAL_ENV: "cafe"})
    );
    assert!(!q_bridge
        .environment
        .contains_key(crate::vm_bridge::COORDINATOR_MODELS_ENV));
    assert_eq!(
        q_bridge.environment[crate::vm_bridge::TOOL_ROLES_ENV],
        "quarantine:active"
    );

    let codex_args = codex_account_arguments(&q_bridge, home.path(), false, true).unwrap();
    let codex_overrides = overrides(&codex_args);
    assert!(!codex_args.iter().any(|argument| argument.contains("cafe")));
    for required in crate::agents::launch::CODEX_QUARANTINE_OVERRIDES {
        assert!(
            codex_overrides.contains(&required),
            "missing Codex quarantine override {required} in {codex_overrides:?}"
        );
    }
    for shell_off in ["features.shell_tool=false", "features.unified_exec=false"] {
        assert!(
            codex_overrides.contains(&shell_off),
            "Quarantine Codex must not get a shell: {codex_overrides:?}"
        );
    }
    for tools in [
        "mcp_servers.seeddesk_vm.enabled_tools=[\"mark_done\",\"review_read_file\",\"review_list_folder\",\"review_search_text\"]",
        "mcp_servers.seeddesk_vm.tools.mark_done.approval_mode=\"approve\"",
        "mcp_servers.seeddesk_vm.tools.review_read_file.approval_mode=\"approve\"",
        "mcp_servers.seeddesk_vm.tools.review_list_folder.approval_mode=\"approve\"",
        "mcp_servers.seeddesk_vm.tools.review_search_text.approval_mode=\"approve\"",
    ] {
        assert!(codex_overrides.contains(&tools), "{codex_overrides:?}");
    }
    let ordinary = codex_account_arguments(&bridge(), home.path(), false, true).unwrap();
    assert!(
        !ordinary.iter().any(|argument| argument.contains("review_")
            || argument.contains("enabled_tools")
            || argument.contains("approval_mode")),
        "{ordinary:?}"
    );
    assert!(
        !codex_overrides.contains(&"features.default_mode_request_user_input=true"),
        "Quarantine Codex must not enable native questions"
    );
    let thread_req = crate::thread_start_request_with_sandbox(
        Path::new("/tmp/cell"),
        AgentModel::CodexSol,
        &crate::agents::quarantine_instructions(crate::Backend::Codex),
        "read-only",
    );
    assert_eq!(thread_req["params"]["sandbox"], "read-only");
    assert_eq!(thread_req["params"]["cwd"], "/tmp/cell");

    let claude_args = crate::claude_arguments(
        "11111111-2222-4333-8444-555555555555",
        AgentModel::ClaudeOpus,
        crate::AgentLaunch::Start,
        &q_bridge,
    );
    assert!(!claude_args.iter().any(|argument| argument.contains("cafe")));
    assert!(claude_args
        .windows(2)
        .any(|pair| pair == ["--setting-sources", "user"]));
    assert!(claude_args.iter().any(|arg| arg == "--strict-mcp-config"));
    assert!(claude_args
        .iter()
        .any(|arg| arg == "--disable-slash-commands"));
    assert!(claude_args
        .windows(2)
        .any(|pair| pair == ["--tools", "Read,Grep,Glob"]));
    let settings_index = claude_args
        .iter()
        .position(|arg| arg == "--settings")
        .unwrap();
    assert!(claude_args[settings_index + 1].contains(crate::command_guard::PINNED_MUTATOR_BIN_ENV));
    let claude_env = crate::claude_quarantine_environment();
    for key in [
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
        "DISABLE_TELEMETRY",
        "DISABLE_ERROR_REPORTING",
        "DISABLE_AUTOUPDATER",
        crate::command_guard::QUARANTINE_GUARD_ENV,
    ] {
        assert!(
            claude_env.iter().any(|(k, v)| *k == key && *v == "1"),
            "missing Claude quarantine env {key}"
        );
    }

    let gemini_args =
        crate::agents::providers::gemini_arguments(Some(Path::new("/home/u/.gemini")));
    assert!(gemini_args.iter().any(|arg| arg == "--disable-telemetry"));
}

/// Every provider learns the source's real path, which no environment
/// variable hides, and exactly the file tools its launch gives it.
#[test]
fn quarantine_instructions_name_the_source_and_each_providers_file_tools() {
    for backend in crate::Backend::ALL {
        let text = crate::agents::quarantine_instructions(backend);
        assert!(
            text.contains("read-only at `/run/seeddesk-source`"),
            "{text}"
        );
        assert!(!text.contains('$') && !text.contains('{'), "{text}");
        let claude = backend == crate::Backend::Claude;
        assert_eq!(text.contains("`Grep`"), claude, "{text}");
        for tool in seeddesk_workflow::quarantine_review_tools::FILE_TOOLS {
            assert_eq!(text.contains(tool), !claude, "{tool}: {text}");
        }
        assert_eq!(
            text.contains("call_mcp_tool"),
            backend == crate::Backend::Gemini,
            "{text}"
        );
    }
}

#[test]
fn a_missing_configuration_declares_nothing() {
    let home = tempfile::tempdir().unwrap();
    assert!(declared_mcp_servers_in(&home.path().join("config.toml"))
        .unwrap()
        .is_empty());
    assert!(
        declared_mcp_servers_in(&home.path().join("absent/config.toml"))
            .unwrap()
            .is_empty()
    );
    let arguments = codex_account_arguments(&bridge(), home.path(), false, false).unwrap();
    assert!(overrides(&arguments)
        .iter()
        .all(|value| !value.starts_with("mcp_servers=")));
}

fn refusal(path: &Path) -> String {
    let error = declared_mcp_servers_in(path).expect_err("the configuration must be refused");
    let message = format!("{error:#}");
    assert!(
        message.starts_with("Codex was not started, because SeedDesk could not read"),
        "{message}"
    );
    assert!(message.contains(&path.display().to_string()), "{message}");
    message
}

#[test]
fn a_symbolic_link_refuses_the_launch() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("elsewhere.toml");
    seeddesk_atomic_file::write(&target, "[mcp_servers.linked]\ncommand = \"/bin/x\"\n").unwrap();
    let path = home.path().join("config.toml");
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let message = refusal(&path);
    assert!(message.contains("it is a symbolic link"), "{message}");
    assert!(message.contains("Replace the link"), "{message}");
    assert!(codex_account_arguments(&bridge(), home.path(), false, false).is_err());

    // A link to nothing is refused too: Codex might find something there.
    fs::remove_file(&target).unwrap();
    assert!(refusal(&path).contains("it is a symbolic link"));
}

#[test]
fn a_configuration_that_is_not_an_ordinary_file_refuses_the_launch() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    fs::create_dir(&path).unwrap();
    assert!(refusal(&path).contains("it is not an ordinary file"));
    fs::remove_dir(&path).unwrap();

    // Nothing ever writes this pipe, so reading it would wait forever.
    let fifo = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(refusal(&path).contains("it is not an ordinary file"));
}

#[test]
fn an_oversized_configuration_refuses_the_launch() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    let limit = usize::try_from(MAX_CODEX_CONFIGURATION_BYTES).unwrap();
    let mut configuration = "[mcp_servers.kept]\n".to_owned();
    configuration.push_str(&"#".repeat(limit - configuration.len()));
    seeddesk_atomic_file::write(&path, &configuration).unwrap();
    assert_eq!(declared_mcp_servers_in(&path).unwrap(), vec!["kept"]);

    configuration.push('#');
    seeddesk_atomic_file::write(&path, &configuration).unwrap();
    let message = refusal(&path);
    assert!(message.contains("it is larger than 1 MiB"), "{message}");
    assert!(message.contains("Shorten it"), "{message}");
}

#[test]
fn a_configuration_that_is_not_utf8_refuses_the_launch() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    seeddesk_atomic_file::write(&path, b"[mcp_servers.\xff]\n").unwrap();
    let message = refusal(&path);
    assert!(message.contains("it is not UTF-8 text"), "{message}");
}

#[test]
fn a_configuration_it_cannot_read_refuses_the_launch_naming_the_line() {
    let deep = format!("x = {}{}\n", "[".repeat(100), "]".repeat(100));
    let cases: &[(&str, usize, &str)] = &[
        ("[mcp_servers.\"unclosed]\n", 1, "not closed on its line"),
        ("x = 'open\ny = 1\n", 1, "not closed on its line"),
        (
            "x = \"a\\\ny = 1\n",
            1,
            "backslash that does not start an escape",
        ),
        (
            "model = \"x\"\n[mcp_servers.\"bad\\q\"]\n",
            2,
            "the escape `\\q`",
        ),
        ("[mcp_servers.\"\\uD800\"]\n", 1, "not a character"),
        ("[mcp_servers.\"\\u12\"]\n", 1, "4 hexadecimal digits"),
        ("[mcp_servers.\"\\U00110000\"]\n", 1, "not a character"),
        (
            "\n\nmcp_servers = \"x\"\n",
            3,
            "something other than a table of servers",
        ),
        (
            "mcp_servers = [{ a = 1 }]\n",
            1,
            "something other than a table of servers",
        ),
        (
            "[[mcp_servers]]\ncommand = \"x\"\n",
            1,
            "`[[mcp_servers]]`, a list",
        ),
        ("[mcp_servers.été]\n", 1, "outside quotes"),
        ("[mcp_servers.x\n", 1, "not closed with `]`"),
        ("mcp_servers = { a = 1 b = 2 }\n", 1, "not separated by `,`"),
        ("mcp_servers = { , a = 1 }\n", 1, "outside quotes"),
        ("x = [1 2]\n", 1, "not separated by `,`"),
        ("note = \"\"\"\nnever closed\n", 3, "never closed"),
        ("key = 1 trailing\n", 1, "where the line should end"),
        ("[mcp_servers.x] y = 1\n", 1, "where the line should end"),
        ("x = \"a\u{1}b\"\n", 1, "control character inside quotes"),
        ("x = 'a\u{7f}b'\n", 1, "control character inside quotes"),
        ("x = 1\ny = 2\rz = 3\n", 2, "carriage return"),
        ("\"\"\"a\"\"\" = 1\n", 1, "multi-line text as a name"),
        ("x = \"\"\"a \\ b\"\"\"\n", 1, "backslash"),
        ("x =\n", 1, "no value"),
        ("x 1\n", 1, "not followed by `=`"),
        (&deep, 1, "more than 64 deep"),
    ];
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    for (configuration, line, problem) in cases {
        let unreadable = declared_mcp_servers(configuration)
            .expect_err(&format!("{configuration:?} must be refused"));
        assert_eq!(unreadable.line, *line, "{configuration:?}: {unreadable}");
        assert!(
            unreadable.problem.contains(problem),
            "{configuration:?}: {unreadable}"
        );

        seeddesk_atomic_file::write(&path, configuration).unwrap();
        let message = refusal(&path);
        assert!(
            message.contains(&format!(": line {line} {}", unreadable.problem)),
            "{message}"
        );
        assert!(
            message.ends_with("Correct that line, then try again."),
            "{message}"
        );
    }
}
