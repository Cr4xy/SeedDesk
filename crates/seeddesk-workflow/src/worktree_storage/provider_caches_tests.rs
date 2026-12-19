use super::super::catalogs::{
    archived_provider_state_reclaimable, chat_directory, slim_archived_provider_state,
    ProviderStateSlimming,
};
use super::super::storage_tests::{assert_err_contains, provider_state_root, put, CHAT, OTHER};
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
};

const CLAUDE: &str = "claude:claude-opus-5-5";
const CODEX: &str = "codex:gpt-6.1-sol-xhigh";

fn write_files(root: &Path, files: &[(&str, &[u8])]) {
    for (relative, bytes) in files {
        put(&root.join(relative), bytes);
    }
}

fn digest_tree(root: &Path, excluded: &[&str]) -> BTreeMap<PathBuf, String> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            if excluded.iter().any(|cache| relative.starts_with(cache)) {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).unwrap();
            let mode = metadata.permissions().mode();
            let description = if metadata.file_type().is_symlink() {
                format!("link {mode:o} {}", fs::read_link(&path).unwrap().display())
            } else if metadata.is_dir() {
                pending.push(path.clone());
                format!("directory {mode:o}")
            } else if !metadata.is_file() {
                // A pipe is never read: nothing would ever write to it.
                format!("special {mode:o}")
            } else {
                let digest = Sha256::digest(fs::read(&path).unwrap());
                let digest = digest
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                format!("file {mode:o} {digest}")
            };
            entries.insert(relative, description);
        }
    }
    entries
}

const CACHE_PATHS: [&str; 3] = [
    "claude:claude-opus-5-5/plugins/marketplaces/claude-plugins-official",
    "codex:gpt-6.1-sol-xhigh/models_cache.json",
    "codex:gpt-6.1-sol-xhigh/cache/codex_apps_tools",
];

/// An archived chat's provider homes as a real one holds them: the
/// conversation, databases with journals, credentials, settings, installed
/// plugins and the allow-listed caches beside look-alikes that are not.
fn archived_chat(common: &Path, identity: &str, outside: &Path) -> PathBuf {
    let root = provider_state_root(common, identity);
    let claude = root.join(CLAUDE);
    let codex = root.join(CODEX);
    write_files(
        &claude,
        &[
            (
                "projects/-workspace/session.jsonl",
                b"precious conversation",
            ),
            (".credentials.json", b"credential"),
            (".claude.json", b"{}"),
            ("settings.json", b"{\"enabledPlugins\":{}}"),
            (
                "plugins/known_marketplaces.json",
                b"{\"claude-plugins-official\":{}}",
            ),
            ("plugins/installed_plugins.json", b""),
            ("plugins/plugin-directory-cache-v2.json", b"{}"),
            ("plugins/data/rust-analyzer-lsp/state", b"plugin data"),
            (
                "plugins/marketplaces/another-marketplace/README.md",
                b"kept",
            ),
            ("cache/model-catalog/catalog.json", b"kept"),
            ("models_cache.json", b"a Codex name in a Claude home"),
            (
                "cache/codex_apps_tools/tools.json",
                b"a Codex name in a Claude home",
            ),
            (
                "plugins/marketplaces/claude-plugins-official/.git/HEAD",
                b"ref: refs/heads/main",
            ),
            (
                "plugins/marketplaces/claude-plugins-official/plugins/a/plugin.json",
                b"{}",
            ),
            (
                "plugins/marketplaces/claude-plugins-official/.git/objects/pack/p.pack",
                b"objects",
            ),
        ],
    );
    write_files(
        &codex,
        &[
            ("sessions/2026/10/rollout.jsonl", b"precious rollout"),
            ("state_5.sqlite", b"database"),
            ("state_5.sqlite-wal", b""),
            ("thread_history_1.sqlite", b"database"),
            ("logs_2.sqlite", b"logs"),
            ("logs_2.sqlite-wal", b"undecided journal"),
            ("auth.json", b"credential"),
            ("config.toml", b"[features]"),
            ("cache/codex_apps_server_info/a.json", b"kept"),
            ("cache/remote_plugin_catalog/state.sqlite", b"kept"),
            ("cache/codex_apps_tools_backup/a.json", b"kept"),
            ("plugins/cache/package/payload.json", b"kept"),
            (
                "plugins/marketplaces/claude-plugins-official/a",
                b"a Claude name in Codex",
            ),
            ("models_cache.json", b"{\"client_version\":\"0.162.1\"}"),
            (
                "cache/codex_apps_tools/7ae45e.json",
                b"{\"schema_version\":4}",
            ),
            (
                "cache/codex_apps_tools/0d4e55.json",
                b"{\"schema_version\":4}",
            ),
        ],
    );
    write_files(
        &root,
        &[
            ("historic-model/models_cache.json", b"no provider named"),
            (
                "historic-model/cache/codex_apps_tools/a.json",
                b"no provider named",
            ),
        ],
    );
    // Links inside a removed cache are removed as links; what they name stays.
    symlink(
        outside,
        claude.join("plugins/marketplaces/claude-plugins-official/plugins/escape"),
    )
    .unwrap();
    symlink(
        outside.join("conversation.jsonl"),
        codex.join("cache/codex_apps_tools/linked.json"),
    )
    .unwrap();
    // Read-only content, as Git leaves its objects, is removable all the same.
    fs::set_permissions(
        claude.join("plugins/marketplaces/claude-plugins-official/.git/objects/pack/p.pack"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    root
}

struct CacheFixture {
    temporary: tempfile::TempDir,
    common: PathBuf,
    outside: PathBuf,
    root: PathBuf,
}

impl CacheFixture {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let common = temporary.path().join("common.git");
        let outside = temporary.path().join("outside");
        put(
            &outside.join("conversation.jsonl"),
            b"never follow a cache link",
        );
        let root = archived_chat(&common, CHAT, &outside);
        Self {
            temporary,
            common,
            outside,
            root,
        }
    }

    fn claude(&self) -> PathBuf {
        self.root.join(CLAUDE)
    }

    fn codex(&self) -> PathBuf {
        self.root.join(CODEX)
    }

    fn reclaimable(&self) -> Result<bool> {
        archived_provider_state_reclaimable(&self.common, CHAT)
    }

    fn slim(&self) -> Result<ProviderStateSlimming> {
        slim_archived_provider_state(&self.common, CHAT)
    }

    fn kept(&self) -> BTreeMap<PathBuf, String> {
        digest_tree(&self.root, &CACHE_PATHS)
    }
}

#[test]
fn only_the_listed_caches_leave_and_every_other_byte_stays() {
    let fixture = CacheFixture::new();
    let other = archived_chat(&fixture.common, OTHER, &fixture.outside);
    let transcript = fixture
        .common
        .join(format!("seeddesk/mutator-chats/{CHAT}.jsonl"));
    put(&transcript, b"precious Mutator transcript");
    let kept = fixture.kept();
    let other_before = digest_tree(&other, &[]);
    let outside_before = digest_tree(&fixture.outside, &[]);

    assert!(fixture.reclaimable().unwrap());
    let slimmed = fixture.slim().unwrap();
    assert_eq!(slimmed.caches_removed, 3);
    assert!(slimmed.progressed());
    for cache in CACHE_PATHS {
        assert!(
            fs::symlink_metadata(fixture.root.join(cache)).is_err(),
            "{cache} is a cache the provider fetches again"
        );
    }
    assert_eq!(fixture.kept(), kept);
    assert!(
        !fixture.root.join(REMOVAL_DIRECTORY).exists(),
        "nothing is left behind once the removal finished"
    );
    assert_eq!(
        digest_tree(&other, &[]),
        other_before,
        "another chat is untouched"
    );
    assert_eq!(digest_tree(&fixture.outside, &[]), outside_before);
    assert_eq!(
        fs::read(&transcript).unwrap(),
        b"precious Mutator transcript"
    );

    assert!(!fixture.reclaimable().unwrap());
    assert_eq!(fixture.slim().unwrap(), Default::default());
    assert_eq!(fixture.kept(), kept);
}

#[test]
fn a_link_or_unexpected_entry_at_a_listed_path_is_left_alone_and_reported() {
    let fixture = CacheFixture::new();
    let claude = fixture.claude();
    let codex = fixture.codex();
    // A link where the marketplace clone belongs, naming precious content.
    let marketplace = claude.join("plugins/marketplaces/claude-plugins-official");
    fs::remove_dir_all(&marketplace).unwrap();
    symlink(&fixture.outside, &marketplace).unwrap();
    fs::remove_file(codex.join("models_cache.json")).unwrap();
    put(&codex.join("models_cache.json/inside"), b"not a cache file");
    let excluded = ["codex:gpt-6.1-sol-xhigh/cache/codex_apps_tools"];
    let before = digest_tree(&fixture.root, &excluded);
    let outside_before = digest_tree(&fixture.outside, &[]);

    assert_err_contains(
        fixture.reclaimable(),
        &[
            "claude-plugins-official",
            "symbolic link",
            "models_cache.json",
            "directory",
        ],
    );
    assert_err_contains(
        fixture.slim(),
        &[
            "claude-plugins-official",
            "symbolic link",
            "models_cache.json",
        ],
    );
    // The well-formed cache beside them still went.
    assert!(!codex.join("cache/codex_apps_tools").exists());
    assert_eq!(digest_tree(&fixture.root, &excluded), before);
    assert_eq!(digest_tree(&fixture.outside, &[]), outside_before);

    // A model cache file with a second name elsewhere is not the provider's
    // own file either.
    let fixture = CacheFixture::new();
    fs::hard_link(
        fixture.codex().join("models_cache.json"),
        fixture.outside.join("second-name"),
    )
    .unwrap();
    assert_err_contains(fixture.slim(), &["2 names"]);
    assert!(fixture.codex().join("models_cache.json").is_file());
}

#[test]
fn a_linked_ancestor_of_a_listed_path_is_never_entered() {
    let fixture = CacheFixture::new();
    let plugins = fixture.claude().join("plugins");
    let elsewhere = fixture.temporary.path().join("elsewhere-plugins");
    fs::rename(&plugins, &elsewhere).unwrap();
    symlink(&elsewhere, &plugins).unwrap();
    let before = digest_tree(&elsewhere, &[]);
    assert!(fixture.slim().is_err());
    assert_eq!(digest_tree(&elsewhere, &[]), before);
}

#[test]
fn a_removal_stopped_partway_finishes_on_the_next_pass_and_never_reappears_in_the_home() {
    let fixture = CacheFixture::new();
    let kept = fixture.kept();
    // An earlier pass moved the clone out and stopped before emptying it.
    let chat = chat_directory(&fixture.common, CHAT).unwrap().unwrap();
    let removal = removal_directory(&chat).unwrap();
    let marketplace = fixture.root.join(CACHE_PATHS[0]);
    let moved = fixture
        .root
        .join(REMOVAL_DIRECTORY)
        .join(format!("{CLAUDE}.0"));
    fs::rename(&marketplace, &moved).unwrap();
    drop(removal);
    assert!(present(&chat).unwrap());
    let slimmed = fixture.slim().unwrap();
    assert_eq!(
        slimmed.caches_removed, 2,
        "the two caches still in the home"
    );
    assert!(!fixture.root.join(REMOVAL_DIRECTORY).exists());
    assert!(!marketplace.exists());
    assert_eq!(fixture.kept(), kept);
}

#[test]
fn an_unremovable_entry_stays_in_the_removal_folder_and_keeps_being_reported() {
    let fixture = CacheFixture::new();
    let kept = fixture.kept();
    let pipe = CString::new(
        fixture
            .root
            .join(CACHE_PATHS[2])
            .join("pipe")
            .into_os_string()
            .into_encoded_bytes(),
    )
    .unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    assert_err_contains(fixture.slim(), &["named pipe"]);
    // The cache left the provider's home whole; only the pipe and the folder
    // holding it remain in the removal folder.
    assert!(!fixture.root.join(CACHE_PATHS[2]).exists());
    assert!(!fixture.root.join(CACHE_PATHS[0]).exists());
    assert!(fixture.root.join(REMOVAL_DIRECTORY).exists());
    assert!(fixture.reclaimable().unwrap());
    assert!(fixture.slim().is_err());
    let mut after = fixture.kept();
    after.retain(|path, _| !path.starts_with(REMOVAL_DIRECTORY));
    assert_eq!(after, kept);
}
