use super::*;
use crate::tests_prelude::*;
use seeddesk_workflow::provider_usage::ProviderUsage;
use std::time::Duration;

const SECOND: &str = "11111111111111111111111111111111";
const THIRD: &str = "22222222222222222222222222222222";
const CHAT: &str = "33333333333333333333333333333333";
/// The file the fake CLI keeps a profile's sign-in in. Only the fake writes
/// or removes it, with no permission for anyone to read it, so a SeedDesk
/// operation that opened it would fail.
const FAKE_SIGN_IN: &str = ".credentials.json";
/// A release of the CLI that reads usage, and the newest one that does not.
const SUPPORTED_CLI: &str = "2.1.294 (Claude Code)";
const OLD_CLI: &str = "2.1.276 (Claude Code)";

fn claude_home(root: &Path) -> AccountsStore {
    let home = root.join(".claude");
    fs::create_dir_all(home.join("projects/-work")).unwrap();
    seeddesk_atomic_file::write(home.join("projects/-work/session.jsonl"), "{}\n").unwrap();
    fs::create_dir_all(home.join("plugins")).unwrap();
    fs::create_dir_all(home.join("shell-snapshots")).unwrap();
    seeddesk_atomic_file::write(home.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
    seeddesk_atomic_file::write(home.join("CLAUDE.md"), "Be careful.\n").unwrap();
    write_account_record(&root.join(".claude.json"), "default");
    let store = AccountsStore::at(AccountProvider::Claude, home);
    assert_eq!(store.default_account_record, root.join(".claude.json"));
    store
}

fn write_account_record(path: &Path, account: &str) {
    seeddesk_atomic_file::write(
        path,
        json!({"numStartups": 3, "oauthAccount": {
            "emailAddress": format!("{account}@example.invalid"),
            "accountUuid": format!("{account}-uuid"),
            "organizationName": "Example"
        }})
        .to_string(),
    )
    .unwrap();
}

fn write_fake_sign_in(home: &Path) {
    let path = home.join(FAKE_SIGN_IN);
    seeddesk_atomic_file::write(&path, "fake sign-in").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
}

/// Fake CLI usage answer shapes keyed by profile name (`default` for own login): `fresh N`,
/// `seeded`, `unavailable` (default), `signed-out`, `api-key`, `error`, `strange`, or `hang` (never
/// answers).
fn set_usage_answers(cli: &Path, answers: &[(&str, &str)]) {
    let answers: serde_json::Map<String, Value> = answers
        .iter()
        .map(|(name, shape)| ((*name).to_owned(), Value::from(*shape)))
        .collect();
    seeddesk_atomic_file::write(cli.join("answers.json"), Value::Object(answers).to_string())
        .unwrap();
}

fn read_json_log(cli: &Path, name: &str) -> Vec<Value> {
    fs::read_to_string(cli.join(name))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Every usage reading the fake CLI was started for, in order: the profile it
/// was pointed at, the directory it ran in and what that held, the account it
/// answered for and how, and the environment the reading cares about.
fn usage_readings(cli: &Path) -> Vec<Value> {
    read_json_log(cli, "readings")
}

/// Fake `claude` CLI supporting `version`, headless sign-in (`NAME#STATE` -> `NAME@example.invalid`
/// in `CLAUDE_CONFIG_DIR`), sign-out, and `initialize`/`get_usage` requests; `mode` selects sign-in
/// behavior.
fn fake_claude_cli(directory: &Path, mode: &str, version: &str) -> PathBuf {
    let executable = directory.join("claude-fake");
    let code = r#"#!/usr/bin/python3
import fcntl, json, os, pathlib, signal, subprocess, sys
mode = MODE
version = VERSION
usage_arguments = USAGE_ARGUMENTS
watched = ENVIRONMENT
here = pathlib.Path(__file__).resolve().parent
declared = os.environ.get('CLAUDE_CONFIG_DIR')
home = pathlib.Path(declared or os.path.expanduser('~/.claude'))
arguments = sys.argv[1:]
def publish(path, text, permissions=None):
    staged = path.with_name(path.name + '.partial')
    staged.write_text(text)
    if permissions is not None:
        os.chmod(staged, permissions)
    staged.replace(path)
def record(name, entry):
    with open(here / name, 'a') as log:
        log.write(json.dumps(entry) + '\n')
def account_name():
    # A profile inside this test's own directory is read; any other is the
    # person's own login, which a test never touches.
    if declared is None or not pathlib.Path(declared).resolve().is_relative_to(here.parent.resolve()):
        return 'default'
    try:
        return json.loads((home / '.claude.json').read_text())['oauthAccount']['emailAddress'].split('@')[0]
    except (OSError, KeyError, TypeError, ValueError):
        return None
def answer(request_id, response):
    print(json.dumps({'type': 'control_response', 'response': {'subtype': 'success', 'request_id': request_id, 'response': response}}), flush=True)
def refuse(request_id, error):
    print(json.dumps({'type': 'control_response', 'response': {'subtype': 'error', 'request_id': request_id, 'error': error}}), flush=True)
def usage(available, limits):
    return {'session': {'total_cost_usd': 0, 'total_api_duration_ms': 0, 'total_duration_ms': 300, 'model_usage': {}},
            'subscription_type': 'max' if available else None, 'rate_limits_available': available,
            'rate_limits': limits, 'behaviors': None}
def metering(weekly, complete):
    limits = {
        'five_hour': {'utilization': 10, 'resets_at': '2099-01-01T00:00:00.500000+00:00', 'locked_reason': None},
        'seven_day': {'utilization': 100 - weekly, 'resets_at': '2099-01-07T00:00:00.500000+00:00', 'locked_reason': None},
        'seven_day_opus': None,
        'extra_usage': {'is_enabled': False},
        'seven_day_breakdown': {'as_of': '2099-01-01T00:00:00.500000+00:00', 'rows': []},
    }
    if complete:
        limits['limits'] = [
            {'kind': 'session', 'group': 'session', 'percent': 10, 'severity': 'normal', 'resets_at': '2099-01-01T00:00:00.500000+00:00', 'scope': None, 'is_active': True},
            {'kind': 'weekly_all', 'group': 'weekly', 'percent': 100 - weekly, 'severity': 'normal', 'resets_at': '2099-01-07T00:00:00.500000+00:00', 'scope': None, 'is_active': False},
            {'kind': 'weekly_scoped', 'group': 'weekly', 'percent': 0, 'severity': 'normal', 'resets_at': '2099-01-07T00:00:00+00:00', 'scope': {'model': {'id': None, 'display_name': 'Fable'}, 'surface': None}, 'is_active': False},
        ]
        limits['model_scoped'] = [{'display_name': 'Fable', 'utilization': 0, 'resets_at': '2099-01-07T00:00:00+00:00'}]
    return limits
if arguments == ['--version']:
    print(version)
    sys.exit(0)
if arguments == usage_arguments:
    name = account_name()
    try:
        answers = json.loads((here / 'answers.json').read_text())
    except OSError:
        answers = {}
    shape = answers.get(name, 'unavailable') if name is not None else 'signed-out'
    record('readings', {
        'profile': declared, 'directory': os.getcwd(), 'entries': sorted(os.listdir('.')),
        'account': name, 'shape': shape,
        'environment': {variable: os.environ.get(variable) for variable in watched},
    })
    for line in sys.stdin:
        request = json.loads(line)
        request_id = request['request_id']
        subtype = request['request']['subtype']
        if subtype == 'initialize':
            if shape == 'signed-out':
                account = {'tokenSource': 'none', 'apiProvider': 'firstParty'}
            elif shape == 'api-key':
                account = {'tokenSource': 'none', 'apiKeySource': 'ANTHROPIC_API_KEY', 'apiProvider': 'firstParty'}
            else:
                account = {'email': '<redacted>', 'subscriptionType': 'Claude Max', 'apiProvider': 'firstParty'}
            answer(request_id, {'commands': [], 'models': [], 'account': account, 'pid': os.getpid()})
        elif subtype == 'get_usage' and request['request'].get('skip_behaviors') is True:
            if shape.startswith('fresh '):
                answer(request_id, usage(True, metering(int(shape.split()[1]), True)))
            elif shape == 'seeded':
                answer(request_id, usage(True, metering(46, False)))
            elif shape == 'unavailable':
                answer(request_id, usage(True, None))
            elif shape in ('signed-out', 'api-key'):
                answer(request_id, usage(False, None))
            elif shape == 'error':
                refuse(request_id, 'Usage could not be loaded right now')
            elif shape == 'strange':
                limits = metering(46, True)
                for limit in limits['limits']:
                    limit['utilization'] = limit.pop('percent')
                answer(request_id, usage(True, limits))
            elif shape == 'hang':
                # Start a process of its own that outlives this one unless
                # its whole tree is ended, and answer nothing.
                subprocess.Popen([sys.executable, '-c', '''
import fcntl, os, pathlib, signal, sys
here = pathlib.Path(sys.argv[1])
held = open(here / 'grandchild.lock', 'a')
fcntl.flock(held, fcntl.LOCK_EX)
(here / 'grandchild.ready.partial').write_text('ready')
(here / 'grandchild.ready.partial').replace(here / 'grandchild.ready')
while True:
    signal.pause()
''', str(here)], start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                while True:
                    signal.pause()
        else:
            refuse(request_id, 'Unsupported control request subtype: ' + subtype)
    sys.exit(0)
if arguments == ['auth', 'logout']:
    if mode == 'cancel-published':
        held = open(here / 'sign-in-alive.lock', 'a')
        # Settlement must run after the sign-in process released its lock.
        # No wait can hide a settlement made while the CLI still mutates it.
        fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
        publish(here / 'settlement-saw-stopped-cli', 'ready')
    record('signouts', {'profile': declared})
    if 'sign-out-refused' in mode:
        sys.stderr.write('Failed to log out\n')
        sys.exit(1)
    (home / '.credentials.json').unlink(missing_ok=True)
    publish(home / '.claude.json', json.dumps({'numStartups': 4}))
    print('Successfully logged out from your Anthropic account.')
    sys.exit(0)
if arguments != ['auth', 'login', '--claudeai']:
    sys.exit(91)
# The person opens the address from Settings: the CLI must not open a
# browser of its own.
if os.environ.get('BROWSER') != '/usr/bin/true' or 'DISPLAY' in os.environ or 'WAYLAND_DISPLAY' in os.environ:
    sys.stderr.write('Login failed: the CLI was allowed to open a browser\n')
    sys.exit(1)
record('sign-ins', {'profile': declared})
if mode == 'network':
    # The network the sign-in runs in, and the proxy it is told to use.
    publish(here / 'network', json.dumps({
        'namespace': os.readlink('/proc/self/ns/net'),
        'proxy': os.environ.get('HTTPS_PROXY')}))
url = 'https://claude.com/cai/oauth/authorize?code=true&client_id=fixture&state=fixture-state'
if mode == 'hostile-address':
    url = 'https://claude.example.invalid/cai/oauth/authorize?state=fixture-state'
if mode == 'short-address':
    url = 'https://claude.ai/oauth/authorize?z-hUodr7lE7oeXMe-e3TYKOrGW7P39_oXTjLn-S8Bc5cc'
sys.stdout.write('Opening browser to sign in…\n')
if mode == 'hyperlink':
    sys.stdout.write("If the browser didn't open, visit: \x1b]8;;" + url + "\x07" + url + "\x1b]8;;\x07\n")
else:
    sys.stdout.write("If the browser didn't open, visit: " + url + "\n")
sys.stdout.write('Paste code here if prompted > ')
sys.stdout.flush()
code = sys.stdin.readline().strip()
publish(here / 'received-code', code)
name, _, state = code.partition('#')
if mode == 'refused' or not name or not state:
    sys.stderr.write('Login failed: Request failed with status code 400 for ' + code + '\n')
    sys.exit(1)
publish(home / '.credentials.json', 'sign-in of ' + name, 0)
publish(home / '.claude.json', json.dumps({'oauthAccount': {
    'emailAddress': name + '@example.invalid',
    'accountUuid': name + '-uuid'}}))
if mode.startswith('cancel-'):
    if mode == 'cancel-published':
        held = open(here / 'sign-in-alive.lock', 'a')
        fcntl.flock(held, fcntl.LOCK_EX)
    if mode == 'cancel-unreadable':
        publish(home / '.claude.json', '{broken')
    publish(here / 'credentials-published', 'ready')
    # The test chooses cancellation after publication while this process is
    # still alive, rather than racing its ordinary successful exit.
    sys.stdin.readline()
sys.stdout.write('Login successful.\n')
sys.exit(0)
"#
    .replace("MODE", &serde_json::to_string(mode).unwrap())
    .replace("VERSION", &serde_json::to_string(version).unwrap())
    .replace(
        "USAGE_ARGUMENTS",
        &serde_json::to_string(&crate::CLAUDE_USAGE_ARGUMENTS).unwrap(),
    )
    .replace(
        "ENVIRONMENT",
        &serde_json::to_string(
            &crate::CLAUDE_USAGE_ENVIRONMENT
                .iter()
                .map(|(variable, _)| *variable)
                .chain([crate::CLAUDE_TRAFFIC_SWITCH, "PATH"])
                .collect::<Vec<_>>(),
        )
        .unwrap(),
    );
    // Written by a child, so no fork of another test's thread can hold the
    // script open for writing when it is run.
    seeddesk_test_seal::descriptors::write_executable(&executable, code.as_bytes()).unwrap();
    executable
}

fn fake_claude(directory: &Path, mode: &str) -> PathBuf {
    fake_claude_cli(directory, mode, SUPPORTED_CLI)
}

fn await_login(login: &ClaudeLogin, waiting: bool) -> LoginProgress {
    let deadline = test_deadline(Duration::from_secs(30));
    login
        .await_progress(
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
            |progress| {
                matches!(
                    progress,
                    LoginProgress::Connected | LoginProgress::Failed(_) | LoginProgress::Cancelled
                ) || waiting && matches!(progress, LoginProgress::Waiting { .. })
            },
        )
        .unwrap_or_else(|| panic!("sign-in worker did not finish: {:?}", login.progress()))
}

fn start_sign_in(
    store: &AccountsStore,
    executable: &Path,
    repairing: Option<&str>,
    code: &str,
) -> ClaudeLogin {
    let login = ClaudeLogin::start(
        store.clone(),
        executable.to_path_buf(),
        repairing.map(str::to_owned),
    )
    .unwrap();
    let LoginProgress::Waiting { url, code: shown } = await_login(&login, true) else {
        panic!(
            "the sign-in never offered an address: {:?}",
            login.progress()
        );
    };
    assert!(
        CLAUDE_SIGN_IN_ADDRESSES
            .iter()
            .any(|page| url.starts_with(&format!("{page}?"))),
        "{url}"
    );
    assert_eq!(shown, None, "a Claude sign-in shows no code of its own");
    login.submit_code(code).unwrap();
    login
}

fn sign_in(
    store: &AccountsStore,
    executable: &Path,
    repairing: Option<&str>,
    code: &str,
) -> LoginProgress {
    await_login(&start_sign_in(store, executable, repairing, code), false)
}

fn profiles(store: &AccountsStore) -> Vec<PathBuf> {
    let directory = store.default_home.join("seeddesk-accounts");
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .map(|entry| entry.path())
        .collect()
}

fn list_account(store: &AccountsStore, id: &str, name: &str) -> PathBuf {
    register_claude_account(
        store,
        id,
        &format!("{name}@example.invalid"),
        identity_digest(&format!("{name}-uuid")),
    );
    let profile = store.profile(id).unwrap();
    fs::create_dir_all(&profile).unwrap();
    write_account_record(&profile.join(".claude.json"), name);
    write_fake_sign_in(&profile);
    profile
}

#[track_caller]
fn register_claude_account(store: &AccountsStore, id: &str, label: &str, identity: Option<String>) {
    store
        .register(ProviderAccount {
            id: id.into(),
            label: label.into(),
            identity,
            ..ProviderAccount::default_account(AccountProvider::Claude.label())
        })
        .unwrap();
}

#[track_caller]
fn store_account(store: &AccountsStore, id: &str) -> ProviderAccount {
    store.read().unwrap().account(id).unwrap().clone()
}

fn claude_weekly_reading(
    label: &str,
    identity: &str,
    weekly_remaining: u32,
    resets_at_unix_ms: Option<u64>,
) -> AccountReading {
    AccountReading {
        probe_unix_ms: now_unix_ms(),
        label: label.into(),
        identity: Some(identity.into()),
        windows: vec![UsageWindow {
            label: "weekly".into(),
            scope: None,
            used_percent: 100 - weekly_remaining,
            resets_at_unix_ms,
        }],
        limit_resets_available: None,
        credits_balance: None,
        model_access: None,
        codex_capacity: None,
    }
}

fn claude_session() -> crate::AgentSession {
    crate::AgentSession {
        schema: crate::CHAT_SIDECAR_SCHEMA,
        backend: crate::RecordedBackend::Claude,
        id: "claude-session".into(),
    }
}

#[track_caller]
fn wait_dir_until(dir: &Path, timeout: Duration, context: &str, predicate: impl FnMut() -> bool) {
    let deadline = test_deadline(timeout);
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    let changes = seeddesk_wait::Changes::of(dir).unwrap();
    assert!(changes.wait_until(&bound, predicate).unwrap(), "{context}");
}

#[track_caller]
fn assert_failed_contains(progress: &LoginProgress, needle: &str) {
    assert!(
        matches!(progress, LoginProgress::Failed(error) if error.contains(needle)),
        "{progress:?}"
    );
}

struct ClaudeFixture {
    temporary: TempDir,
    store: AccountsStore,
    cli: PathBuf,
    executable: PathBuf,
}

impl ClaudeFixture {
    #[track_caller]
    fn new(mode: &str) -> Self {
        Self::with_version(mode, SUPPORTED_CLI)
    }

    #[track_caller]
    fn with_version(mode: &str, version: &str) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let store = claude_home(temporary.path());
        let cli = temporary.path().join("cli");
        fs::create_dir_all(&cli).unwrap();
        let executable = fake_claude_cli(&cli, mode, version);
        Self {
            temporary,
            store,
            cli,
            executable,
        }
    }

    #[track_caller]
    fn set_usage(&self, answers: &[(&str, &str)]) {
        set_usage_answers(&self.cli, answers);
    }

    #[track_caller]
    fn sign_in(&self, repairing: Option<&str>, code: &str) -> LoginProgress {
        sign_in(&self.store, &self.executable, repairing, code)
    }

    #[track_caller]
    fn start_sign_in(&self, repairing: Option<&str>, code: &str) -> ClaudeLogin {
        start_sign_in(&self.store, &self.executable, repairing, code)
    }

    #[track_caller]
    fn list(&self, id: &str, name: &str) -> PathBuf {
        list_account(&self.store, id, name)
    }

    #[track_caller]
    fn account(&self, id: &str) -> ProviderAccount {
        store_account(&self.store, id)
    }
}

#[test]
fn claude_accounts_sign_in_adds_a_private_profile_that_shares_conversations() {
    let fixture = ClaudeFixture::new("success");
    fixture.set_usage(&[("second", "fresh 70")]);
    assert_eq!(
        fixture.sign_in(None, "second#fixture-state"),
        LoginProgress::Connected
    );
    assert_eq!(
        fs::read_to_string(fixture.cli.join("received-code")).unwrap(),
        "second#fixture-state"
    );

    let registry = fixture.store.read().unwrap();
    assert_eq!(registry.accounts.len(), 2);
    let default = &registry.accounts[0];
    assert_eq!(
        default.label, "default@example.invalid",
        "the ordinary login is read for recognition and never replaced"
    );
    assert!(default.identity.is_some());
    let added = &registry.accounts[1];
    assert_eq!(added.label, "second@example.invalid");
    assert_eq!(
        added.identity,
        identity_digest("second-uuid"),
        "an account is recognised by the digest of its own identifier"
    );
    assert_eq!(
        added.usage.current_weekly_remaining(now_unix_ms()),
        Some(70)
    );

    let profile = fixture.store.profile(&added.id).unwrap();
    let readings = usage_readings(&fixture.cli);
    assert_eq!(readings.len(), 1, "{readings:?}");
    assert_eq!(
        readings[0]["profile"],
        profile.to_str().unwrap(),
        "the new account is read in the profile it signed in in"
    );
    assert_eq!(
        fs::metadata(&profile).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(
        profile.join(FAKE_SIGN_IN).is_file(),
        "the CLI stored the sign-in in the account's own profile"
    );
    // Settings are the person's own and copied; their instructions, plugins
    // and every conversation are the default home's own directories.
    let settings = fs::symlink_metadata(profile.join("settings.json")).unwrap();
    assert!(settings.is_file());
    assert_eq!(
        fs::read_to_string(profile.join("settings.json")).unwrap(),
        r#"{"model":"opus"}"#
    );
    for shared in ["CLAUDE.md", "plugins"] {
        assert_eq!(
            fs::read_link(profile.join(shared)).unwrap(),
            fixture.store.default_home.join(shared)
        );
    }
    for shared in CLAUDE_SHARED_SESSION_DIRECTORIES {
        assert_eq!(
            fs::read_link(profile.join(shared)).unwrap(),
            fixture.store.default_home.join(shared),
            "{shared} is read by a resumed conversation"
        );
        assert!(fixture.store.default_home.join(shared).is_dir());
    }
    assert!(
        profile.join("projects/-work/session.jsonl").is_file(),
        "a session the default login recorded is found under the added account"
    );
    assert!(
        fs::symlink_metadata(profile.join("shell-snapshots")).is_err(),
        "each process writes its own shell snapshot, so none are shared"
    );
    assert!(
        !fixture.store.default_home.join(FAKE_SIGN_IN).exists(),
        "no sign-in is ever stored in the default home"
    );
}

/// Runs sign-in in its own network namespace so its loopback listener is isolated from the host's
/// shared loopback, reaching the provider via the bridge on the namespace's 127.0.0.1.
#[test]
fn claude_sign_in_runs_in_a_network_of_its_own_behind_its_bridge() {
    let fixture = ClaudeFixture::new("network");
    assert_eq!(
        fixture.sign_in(None, "network#fixture-state"),
        LoginProgress::Connected
    );
    let network: Value =
        serde_json::from_str(&fs::read_to_string(fixture.cli.join("network")).unwrap()).unwrap();
    let own = fs::read_link("/proc/self/ns/net").unwrap();
    let namespace = network["namespace"].as_str().unwrap();
    assert!(namespace.starts_with("net:["), "{namespace}");
    assert_ne!(Path::new(namespace), own, "the sign-in shares this network");
    let proxy = network["proxy"].as_str().unwrap();
    assert!(proxy.starts_with("http://127.0.0.1:"), "{proxy}");
}

#[test]
fn claude_accounts_refuse_to_connect_the_same_account_twice() {
    let fixture = ClaudeFixture::new("success");
    let duplicate = fixture.sign_in(None, "default#fixture-state");
    assert_failed_contains(&duplicate, "already connected");
    assert_eq!(fixture.store.read().unwrap().accounts.len(), 1);
    assert!(
        profiles(&fixture.store).is_empty(),
        "a refused sign-in leaves no sign-in in an unlisted profile"
    );
    assert_eq!(
        fixture.sign_in(None, "second#fixture-state"),
        LoginProgress::Connected
    );
    let again = fixture.sign_in(None, "second#fixture-state");
    assert_failed_contains(&again, "already connected");
    assert_eq!(fixture.store.read().unwrap().accounts.len(), 2);
    assert_eq!(profiles(&fixture.store).len(), 1);
}

#[test]
fn claude_accounts_successful_sign_in_survives_unavailable_usage() {
    let fixture = ClaudeFixture::new("success");
    fixture.set_usage(&[("second", "unavailable"), ("third", "error")]);
    for code in ["second#fixture-state", "third#fixture-state"] {
        assert_eq!(fixture.sign_in(None, code), LoginProgress::Connected);
    }
    let registry = fixture.store.read().unwrap();
    assert_eq!(registry.accounts.len(), 3);
    for added in &registry.accounts[1..] {
        assert!(added.usage.failure.is_some());
        assert!(added.usage.windows.is_empty());
        assert!(fixture
            .store
            .profile(&added.id)
            .unwrap()
            .join(FAKE_SIGN_IN)
            .is_file());
    }
    assert!(registry.accounts[2]
        .usage
        .failure
        .as_ref()
        .is_some_and(|failure| failure.detail.contains("could not read usage")));
}

/// The CLI names why it refused a sign-in, and that is what the person
/// reads — with the code they pasted taken out, because it is a live
/// credential that must reach neither the panel nor the journal.
#[test]
fn claude_accounts_report_the_reason_a_sign_in_was_refused_without_its_code() {
    let fixture = ClaudeFixture::new("refused");
    let refused = fixture.sign_in(None, "secret-authorization#secret-state");
    let LoginProgress::Failed(error) = refused else {
        panic!("a refused sign-in fails: {refused:?}");
    };
    assert!(error.contains("status code 400"), "{error}");
    assert!(error.contains("Add the account again"), "{error}");
    assert!(!error.contains("secret-authorization"), "{error}");
    assert!(!error.contains("secret-state"), "{error}");
    assert_eq!(fixture.store.read().unwrap().accounts.len(), 1);
    assert!(profiles(&fixture.store).is_empty());
}

#[test]
fn claude_accounts_cancelled_sign_in_removes_its_unlisted_profile() {
    let fixture = ClaudeFixture::new("success");
    let login = ClaudeLogin::start(fixture.store.clone(), fixture.executable, None).unwrap();
    assert!(matches!(
        await_login(&login, true),
        LoginProgress::Waiting { .. }
    ));
    assert_eq!(
        profiles(&fixture.store).len(),
        1,
        "the sign-in writes into its own profile"
    );
    login.cancel();
    assert_eq!(await_login(&login, false), LoginProgress::Cancelled);
    assert!(
        login.submit_code("late#fixture-state").is_err(),
        "an ended sign-in takes no code"
    );
    assert_eq!(fixture.store.read().unwrap().accounts.len(), 1);
    assert!(profiles(&fixture.store).is_empty());
}

/// Because the CLI has already overwritten the profile's sign-in before the post-login usage read,
/// cancelling while that read waits its turn must keep the new sign-in, clear the refusal, record
/// no reading, and leave profiles untouched.
#[test]
fn claude_repeat_sign_in_cancelled_during_its_reading_keeps_the_new_sign_in() {
    let fixture = ClaudeFixture::new("success");
    let profile = fixture.list(SECOND, "second");
    fixture
        .store
        .note_signed_out(SECOND, now_unix_ms())
        .unwrap();
    let before = fixture.account(SECOND).usage;
    fixture.set_usage(&[("second", "fresh 60")]);

    // Holding the turn to read usage keeps the reading after the sign-in
    // waiting until Cancel has been pressed; no delay picks the order.
    let turn = fixture.store.claude_usage_read_lock().unwrap();
    let login = fixture.start_sign_in(Some(SECOND), "second#fixture-state");
    wait_dir_until(
        &fixture.store.directory,
        Duration::from_secs(30),
        "the completed sign-in takes the refusal off the account before its reading",
        || fixture.account(SECOND).signed_out.is_none(),
    );
    login.cancel();
    drop(turn);
    assert_eq!(await_login(&login, false), LoginProgress::Cancelled);

    let account = fixture.account(SECOND);
    assert!(account.signed_out.is_none());
    assert_eq!(
        account.usage, before,
        "a cancelled sign-in records no reading"
    );
    assert!(profile.join(FAKE_SIGN_IN).is_file());
    assert_eq!(profiles(&fixture.store), [profile]);
}

#[test]
fn claude_cancelled_repeat_sign_in_settles_published_credentials() {
    for mode in [
        "cancel-published",
        "cancel-sign-out-refused",
        "cancel-unreadable",
    ] {
        let fixture = ClaudeFixture::new(mode);
        let profile = fixture.list(SECOND, "second");
        let login = fixture.start_sign_in(Some(SECOND), "third#fixture-state");
        wait_dir_until(
            &fixture.cli,
            Duration::from_secs(30),
            "credentials were not published",
            || fixture.cli.join("credentials-published").exists(),
        );
        login.cancel();
        let progress = await_login(&login, false);
        assert!(
            matches!(&progress, LoginProgress::Failed(_)),
            "{mode}: {progress:?}"
        );
        let account = fixture.account(SECOND);
        assert_eq!(account.label, "second@example.invalid");
        assert_eq!(account.identity, identity_digest("second-uuid"));
        assert!(account.signed_out.is_some());
        assert!(usage_readings(&fixture.cli).is_empty());
        if mode == "cancel-published" {
            assert!(
                fixture.cli.join("settlement-saw-stopped-cli").is_file(),
                "the CLI has stopped before settlement signs its changed identity out"
            );
            assert!(!profile.join(FAKE_SIGN_IN).exists());
        } else {
            assert!(profile.join(FAKE_SIGN_IN).exists());
        }
        if mode == "cancel-sign-out-refused" {
            assert_failed_contains(&progress, "signing it out failed");
        }
    }
}

#[test]
fn claude_cancel_before_code_keeps_the_listed_identity_and_its_fence() {
    let fixture = ClaudeFixture::new("success");
    let profile = fixture.list(SECOND, "second");
    let refused = now_unix_ms();
    fixture.store.note_signed_out(SECOND, refused).unwrap();
    let login = ClaudeLogin::start(
        fixture.store.clone(),
        fixture.executable.clone(),
        Some(SECOND.into()),
    )
    .unwrap();
    assert!(matches!(
        await_login(&login, true),
        LoginProgress::Waiting { .. }
    ));
    login.cancel();
    assert_eq!(await_login(&login, false), LoginProgress::Cancelled);
    assert_eq!(fixture.account(SECOND).signed_out, Some(refused));
    assert!(profile.join(FAKE_SIGN_IN).exists());
}

#[test]
fn claude_session_refuses_changed_and_fenced_unverified_profiles() {
    let (temporary, chats) = test_chat_store();
    let store = claude_home(temporary.path());
    let profile = list_account(&store, SECOND, "second");
    store.toggle(DEFAULT_ACCOUNT).unwrap();
    let mut chosen = crate::StartAccounts::default();
    chosen.choose(AgentModel::ClaudeOpus, Some(SECOND.into()));
    chats.write_chat_start_accounts(CHAT, &chosen).unwrap();
    let prepare = || {
        ClaudeSessionContext::prepare_in(
            store.clone(),
            chats.clone(),
            CHAT,
            AgentModel::ClaudeOpus,
            crate::AgentLaunch::Start,
        )
    };
    assert_eq!(prepare().unwrap().selected.id, SECOND);
    write_account_record(&profile.join(".claude.json"), "third");
    assert!(prepare()
        .err()
        .unwrap()
        .to_string()
        .contains("different Claude account"));
    store.note_signed_out(SECOND, now_unix_ms()).unwrap();
    assert!(prepare()
        .err()
        .unwrap()
        .to_string()
        .contains("different Claude account"));
    seeddesk_atomic_file::write(profile.join(".claude.json"), "{broken").unwrap();
    assert!(prepare()
        .err()
        .unwrap()
        .to_string()
        .contains("could not confirm"));
    store
        .update_account(SECOND, |account| account.signed_out = None)
        .unwrap();
    assert_eq!(
        prepare().unwrap().selected.id,
        SECOND,
        "an unfenced transient identity rewrite keeps today's launch path"
    );
}

/// The address is offered to a browser from Settings, so nothing but
/// Claude's own sign-in page is. A terminal link around it is read through.
#[test]
fn claude_sign_in_addresses_are_claudes_own_page_and_nothing_else() {
    let temporary = tempfile::tempdir().unwrap();
    let store = claude_home(temporary.path());
    let hostile = ClaudeLogin::start(
        store.clone(),
        fake_claude(temporary.path(), "hostile-address"),
        None,
    )
    .unwrap();
    let LoginProgress::Failed(refusal) = await_login(&hostile, false) else {
        panic!(
            "a foreign address must fail the sign-in: {:?}",
            hostile.progress()
        );
    };
    assert_eq!(
        refusal,
        "Claude offered a sign-in page Mutator does not recognise, so it was not opened: \
         got https://claude.example.invalid/cai/oauth/authorize?…, \
         expected https://claude.ai/oauth/authorize?… or https://claude.com/cai/oauth/authorize?…",
        "the refusal names the expected pages and where the address led, never its query"
    );
    assert!(!refusal.contains("fixture-state"), "{refusal}");
    assert!(profiles(&store).is_empty());
    assert_eq!(
        sign_in(
            &store,
            &fake_claude(temporary.path(), "hyperlink"),
            None,
            "second#fixture-state"
        ),
        LoginProgress::Connected
    );
    // Claude Code 2.1.332 and later print a short address on claude.ai.
    assert_eq!(
        sign_in(
            &store,
            &fake_claude(temporary.path(), "short-address"),
            None,
            "third#fixture-state"
        ),
        LoginProgress::Connected
    );

    for page in [
        "https://claude.ai/oauth/authorize?z-hUodr7lE7oeXMe-e3TYKOrGW7P39_oXTjLn-S8Bc5cc",
        "https://claude.com/cai/oauth/authorize?code=true&state=abc",
    ] {
        assert_eq!(validated_claude_sign_in_address(page).unwrap(), page);
        for (line, expected) in [
            (
                format!("If the browser didn't open, visit: {page}"),
                Some(page),
            ),
            (
                format!(
                    "If the browser didn't open, visit: \u{1b}]8;;{page}\u{7}{page}\u{1b}]8;;\u{7}"
                ),
                Some(page),
            ),
            (format!("visit: \u{1b}[34m{page}\u{1b}[39m"), Some(page)),
            ("Opening browser to sign in…".to_owned(), None),
        ] {
            assert_eq!(
                sign_in_address_from_output(&line)
                    .map(Result::unwrap)
                    .as_deref(),
                expected,
                "{line:?}"
            );
        }
    }
    for hostile in [
        "https://claude.com.example.invalid/cai/oauth/authorize?state=x",
        "https://claude.ai.example.invalid/oauth/authorize?state=x",
        "https://claude.com/cai/oauth/authorize",
        "https://claude.ai/oauth/authorize",
        "https://claude.ai/oauth/authorized?state=x",
        "https://claude.com/cai/oauth/elsewhere?state=x",
        "http://claude.com/cai/oauth/authorize?state=x",
        "https://claude.com/cai/oauth/authorize?state=\"x\"",
    ] {
        assert!(
            validated_claude_sign_in_address(hostile).is_err(),
            "{hostile} is not Claude's sign-in page"
        );
    }
}

#[test]
fn claude_sign_in_codes_are_checked_before_they_reach_the_cli() {
    assert_eq!(
        validated_claude_sign_in_code("  abc-DEF_123#state-456 \n").unwrap(),
        "abc-DEF_123#state-456",
        "the spacing a paste brings is not part of the code"
    );
    for (pasted, refusal) in [
        ("", "Paste the code"),
        ("abcdef", "only part of the code"),
        ("#state", "only part of the code"),
        ("abc#", "only part of the code"),
        ("abc#def#ghi", "only part of the code"),
        ("abc def#ghi", "not a sign-in code"),
    ] {
        let error = validated_claude_sign_in_code(pasted)
            .unwrap_err()
            .to_string();
        assert!(error.contains(refusal), "{pasted:?}: {error}");
    }
    assert!(validated_claude_sign_in_code(&format!("{}#s", "a".repeat(2000))).is_err());
}

/// Re-signing an added account runs inside its existing profile with no profile creation or
/// migration; if a different account is signed in instead, the CLI signs it back out so the account
/// stays signed out until repaired as itself.
#[test]
fn claude_accounts_sign_in_again_in_the_accounts_own_profile() {
    let fixture = ClaudeFixture::new("success");
    let profile = fixture.list(SECOND, "second");
    fixture
        .store
        .note_signed_out(SECOND, now_unix_ms())
        .unwrap();
    fixture.set_usage(&[("second", "fresh 40"), ("third", "fresh 90")]);

    let mistaken = fixture.sign_in(Some(SECOND), "third#fixture-state");
    assert!(
        matches!(&mistaken, LoginProgress::Failed(error)
            if error.contains("third@example.invalid") && error.contains("second@example.invalid")),
        "{mistaken:?}"
    );
    assert_eq!(
        read_json_log(&fixture.cli, "sign-ins"),
        [json!({"profile": profile.to_str().unwrap()})],
        "the account signs in again in its own profile"
    );
    assert_eq!(
        read_json_log(&fixture.cli, "signouts"),
        [json!({"profile": profile.to_str().unwrap()})],
        "the other account is signed out of that profile by the CLI"
    );
    assert!(!profile.join(FAKE_SIGN_IN).exists());
    let account = fixture.account(SECOND);
    assert!(account.signed_out.is_some());
    assert_eq!(account.label, "second@example.invalid");
    assert_eq!(account.identity, identity_digest("second-uuid"));
    assert!(
        usage_readings(&fixture.cli).is_empty(),
        "the other account is never read as this one"
    );

    assert_eq!(
        fixture.sign_in(Some(SECOND), "second#fixture-state"),
        LoginProgress::Connected
    );
    let repaired = fixture.store.read().unwrap();
    assert_eq!(repaired.accounts.len(), 2, "signing in again adds nothing");
    let account = repaired.account(SECOND).unwrap();
    assert!(account.signed_out.is_none());
    assert_eq!(
        account.usage.current_weekly_remaining(now_unix_ms()),
        Some(40)
    );
    assert!(profile.join(FAKE_SIGN_IN).is_file());
    assert_eq!(
        profiles(&fixture.store),
        std::slice::from_ref(&profile),
        "no profile of its own"
    );
    assert_eq!(read_json_log(&fixture.cli, "sign-ins").len(), 2);
    assert_eq!(usage_readings(&fixture.cli)[0]["account"], "second");

    let cli = fixture.temporary.path().join("refusing");
    fs::create_dir_all(&cli).unwrap();
    let refusing = fake_claude(&cli, "sign-out-refused");
    let stuck = sign_in(
        &fixture.store,
        &refusing,
        Some(SECOND),
        "third#fixture-state",
    );
    assert_failed_contains(&stuck, "could not sign it out");
    assert!(fixture.account(SECOND).signed_out.is_some());

    // The person's own login is repaired in their terminal, never here.
    assert!(ClaudeLogin::start(
        fixture.store.clone(),
        fixture.executable,
        Some(DEFAULT_ACCOUNT.to_owned()),
    )
    .is_err());
}

/// Reads each account's usage via the CLI in its profile (default login omits profile so CLI
/// resolves it like a chat) inside a dedicated empty cwd with reports/updates/connectors disabled
/// and network enabled, never reading the CLI's stored sign-in.
#[test]
fn claude_account_usage_is_read_through_the_cli_in_each_accounts_own_profile() {
    let fixture = ClaudeFixture::new("success");
    write_fake_sign_in(&fixture.store.default_home);
    fixture.list(SECOND, "second");
    fixture.list(THIRD, "third");
    fixture.set_usage(&[
        ("default", "fresh 80"),
        ("second", "fresh 30"),
        ("third", "fresh 100"),
    ]);
    let registry = fixture.store.read().unwrap();
    for account in &registry.accounts {
        let reading = read_claude_account(&fixture.store, account, &fixture.executable);
        fixture.store.record_reading(&account.id, reading).unwrap();
    }

    let readings = usage_readings(&fixture.cli);
    let profiles: Vec<&Value> = readings.iter().map(|reading| &reading["profile"]).collect();
    assert_eq!(
        profiles,
        [
            &std::env::var("CLAUDE_CONFIG_DIR").map_or(Value::Null, Value::from),
            &Value::from(fixture.store.profile(SECOND).unwrap().to_str().unwrap()),
            &Value::from(fixture.store.profile(THIRD).unwrap().to_str().unwrap()),
        ],
        "one reading per account, each in its own profile"
    );
    let mut directories = std::collections::BTreeSet::new();
    for reading in &readings {
        let directory = reading["directory"].as_str().unwrap();
        assert!(directories.insert(directory.to_owned()));
        assert_eq!(reading["entries"], json!([]), "{reading}");
        assert!(
            !Path::new(directory).exists(),
            "the reading's directory goes with it"
        );
        for (variable, value) in crate::CLAUDE_USAGE_ENVIRONMENT {
            assert_eq!(reading["environment"][variable], value, "{reading}");
        }
        assert_eq!(
            reading["environment"][crate::CLAUDE_TRAFFIC_SWITCH],
            Value::Null
        );
    }

    let registry = fixture.store.read().unwrap();
    let [default, second, third] = &registry.accounts[..] else {
        panic!("three accounts are listed");
    };
    assert_eq!(default.label, "default@example.invalid");
    for (account, remaining) in [(default, 80), (second, 30), (third, 100)] {
        assert_eq!(
            account.usage.current_weekly_remaining(now_unix_ms()),
            Some(remaining)
        );
        assert!(account.usage.failure.is_none());
    }
    assert_eq!(third.label, "third@example.invalid");
    let fable = second
        .usage
        .windows
        .iter()
        .find(|window| window.scope.as_deref() == Some("Fable"))
        .expect("the week metering one model is read too");
    assert_eq!(fable.label, "weekly");

    // New chats take the whole week first.
    let model = AgentModel::ClaudeOpus;
    assert_eq!(registry.select(model, now_unix_ms()).unwrap().id, THIRD);
}

/// Failed usage reads preserve the prior reading as stale with the failure reason but exclude it
/// from current allowance; covers errors, non-subscription logins, timeouts/unanswered, CLI saved
/// copies, and partial/unrecognized responses.
#[test]
fn claude_account_readings_that_fail_keep_the_last_reading_marked_stale() {
    let fixture = ClaudeFixture::new("success");
    let profile = fixture.list(SECOND, "second");
    let read = |shape: &str| {
        fixture.set_usage(&[("second", shape), ("third", "fresh 90")]);
        let account = fixture.account(SECOND);
        let reading = read_claude_account(&fixture.store, &account, &fixture.executable);
        let failure = reading.as_ref().err().map(ToString::to_string);
        fixture.store.record_reading(SECOND, reading).unwrap();
        (failure, fixture.account(SECOND))
    };
    let (failure, fresh) = read("fresh 70");
    assert_eq!(failure, None);
    assert_eq!(
        fresh.usage.current_weekly_remaining(now_unix_ms()),
        Some(70)
    );

    for (shape, reason) in [
        ("seeded", "only an older saved reading"),
        ("unavailable", "Claude did not answer"),
        ("signed-out", "not signed in"),
        ("api-key", "API key"),
        ("error", "could not read usage"),
        ("strange", "does not recognise"),
    ] {
        let (failure, account) = read(shape);
        let failure = failure.unwrap_or_else(|| panic!("{shape} is a failed reading"));
        assert!(failure.contains(reason), "{shape}: {failure}");
        assert_eq!(
            account.usage.windows, fresh.usage.windows,
            "{shape}: the last reading stays"
        );
        assert_eq!(
            account.usage.current_weekly_remaining(now_unix_ms()),
            None,
            "{shape}: a reading that failed is never the current allowance"
        );
        let row = account_usage_row(AccountProvider::Claude, &account, now_unix_ms());
        assert!(!row.failed && !row.submeters.is_empty(), "{shape}: {row:?}");
        let warning = row.stale.unwrap_or_default();
        assert!(
            warning.starts_with("Usage can't be read right now: ")
                && warning.contains(reason)
                && warning.contains("Usage is stale"),
            "{shape}: {warning}"
        );
    }

    let (failure, account) = read("fresh 50");
    assert_eq!(failure, None);
    let row = account_usage_row(AccountProvider::Claude, &account, now_unix_ms());
    assert_eq!(row.stale, None, "a fresh reading clears the warning");

    write_account_record(&profile.join(".claude.json"), "third");
    let (failure, account) = read("fresh 50");
    let failure = failure.expect("another account's reading is not this one's");
    assert!(
        failure.contains("signed in as third@example.invalid now"),
        "{failure}"
    );
    assert_eq!(account.label, "second@example.invalid");
    assert_eq!(account.identity, identity_digest("second-uuid"));
    assert_eq!(account.usage.current_weekly_remaining(now_unix_ms()), None);
}

/// A CLI older than the release whose answer says when it is a saved copy is
/// never asked for usage, whatever provider setup said when it was set up. The
/// same file updated in place is asked again.
#[test]
fn claude_usage_is_never_read_through_a_cli_too_old_to_tell_fresh_from_saved() {
    let fixture = ClaudeFixture::with_version("success", OLD_CLI);
    fixture.list(SECOND, "second");
    fixture.set_usage(&[("second", "fresh 70")]);
    let account = fixture.account(SECOND);

    let refused = read_claude_account(&fixture.store, &account, &fixture.executable)
        .err()
        .expect("an old CLI is not asked");
    assert!(
        refused.to_string().contains("2.1.276 is too old")
            && refused.to_string().contains("2.1.277 or newer"),
        "{refused:#}"
    );
    assert!(
        usage_readings(&fixture.cli).is_empty(),
        "the old CLI was never asked"
    );

    let updated = fake_claude_cli(&fixture.cli, "success", "2.2.0 (Claude Code)");
    assert_eq!(updated, fixture.executable);
    let reading = read_claude_account(&fixture.store, &account, &fixture.executable).unwrap();
    assert!(!reading.windows.is_empty());
    assert_eq!(usage_readings(&fixture.cli).len(), 1);
}

/// Only one usage reading runs at a time, from any thread or window: one
/// that finds another holding the turn waits in the kernel's lock for it to
/// end before it starts a CLI of its own.
#[test]
fn claude_usage_readings_run_one_at_a_time() {
    let fixture = ClaudeFixture::new("success");
    fixture.list(SECOND, "second");
    fixture.set_usage(&[("second", "fresh 70")]);
    let account = fixture.account(SECOND);

    let holder = fixture.store.claude_usage_read_lock().unwrap();
    let (sender, receiver) = crate::events::mpsc::channel();
    let waiting = {
        let (store, executable) = (fixture.store.clone(), fixture.executable.clone());
        std::thread::spawn(move || {
            sender
                .send(unsafe { libc::syscall(libc::SYS_gettid) })
                .unwrap();
            read_claude_account(&store, &account, &executable)
        })
    };
    let tid = receiver.recv().unwrap();
    // Synchronize on entry into the real blocking flock, never a sleep or a
    // guess that the other thread has reached it. The hang guard catches a
    // stuck fixture; elapsed time is not the outcome.
    let deadline = test_deadline(Duration::from_secs(30));
    let syscall = format!("/proc/self/task/{tid}/syscall");
    let blocked = loop {
        if waiting.is_finished() || seeddesk_test_seal::hang_guard::passed(deadline) {
            break false;
        }
        let current = fs::read_to_string(&syscall).unwrap_or_default();
        let mut fields = current.split_whitespace();
        if fields
            .next()
            .and_then(|number| number.parse::<libc::c_long>().ok())
            == Some(libc::SYS_flock)
        {
            fields.next(); // descriptor
            if fields.next() == Some("0x2") {
                break true;
            }
        }
        std::thread::yield_now();
    };
    let started_while_held = usage_readings(&fixture.cli).len();
    drop(holder);
    let reading = waiting.join().unwrap();
    assert!(
        blocked,
        "the reading must wait in flock while another holds the turn: {:?}",
        reading.as_ref().err()
    );
    assert_eq!(
        started_while_held, 0,
        "no CLI starts while another reading holds the turn"
    );
    assert!(!reading.unwrap().windows.is_empty());
    assert_eq!(usage_readings(&fixture.cli).len(), 1);
    assert_eq!(
        CrossProcessLockPurpose::ClaudeUsageRead.contention(),
        seeddesk_core::lock_diagnostics::ContentionHandling::WaitsOut
    );
}

/// A CLI that never answers is ended, together with every process it
/// started, once the reading's watchdog passes and not before. The clock is
/// the harness's, moved by the test, so no real time decides it.
#[test]
fn a_claude_usage_reading_that_never_answers_ends_the_clis_whole_process_tree() {
    seeddesk_test_seal::seal_test!();
    let fixture = ClaudeFixture::new("success");
    let clock = seeddesk_core::clock::harness::HarnessClock::install(fixture.temporary.path());
    clock.opt_in_watchdog(crate::CLAUDE_USAGE_READ);
    fixture.list(SECOND, "second");
    fixture.set_usage(&[("second", "hang")]);
    let account = fixture.account(SECOND);
    let changes = seeddesk_wait::Changes::of(&fixture.cli).unwrap();
    let reading = {
        let (store, executable) = (fixture.store.clone(), fixture.executable.clone());
        std::thread::spawn(move || read_claude_account(&store, &account, &executable))
    };
    let deadline = test_deadline(Duration::from_secs(60));
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    assert!(
        changes
            .wait_until(&bound, || fixture.cli.join("grandchild.ready").exists())
            .unwrap(),
        "the CLI never started the process it leaves behind"
    );
    assert!(
        clock.still_waiting(crate::CLAUDE_USAGE_READ, &bound),
        "the reading waits for the answer while its watchdog has not passed"
    );
    assert!(!reading.is_finished());
    clock.advance(crate::USAGE_READ_TIMEOUT);
    let error = reading
        .join()
        .unwrap()
        .err()
        .expect("a CLI that never answers is a failed reading");
    assert!(
        error
            .to_string()
            .contains("did not report the account's usage within 30 seconds"),
        "{error:#}"
    );
    assert!(
        seeddesk_wait::lock_free(&fixture.cli.join("grandchild.lock"), &bound).unwrap(),
        "a process the CLI started outlived the reading"
    );
}

/// A chat whose sign-in was refused keeps every chat off that account, for
/// every model, until a reading made after the refusal proves the sign-in
/// works again.
#[test]
fn claude_accounts_skip_a_signed_out_account_until_it_reads_again() {
    let temporary = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let store = claude_home(temporary.path());
    let now = now_unix_ms();
    let reading =
        |weekly: u32| claude_weekly_reading("second@example.invalid", "second", weekly, None);
    register_claude_account(
        &store,
        SECOND,
        "second@example.invalid",
        Some("second".into()),
    );
    store.record_reading(SECOND, Ok(reading(10))).unwrap();
    let model = AgentModel::ClaudeOpus;
    assert_eq!(store.read().unwrap().select(model, now).unwrap().id, SECOND);

    clock.advance(Duration::from_millis(1));
    let refused = now_unix_ms();
    store
        .note_wait(
            SECOND,
            crate::UsageLimitWait {
                model,
                window: crate::UsageLimitWindowKind::Credential,
                observed_unix_ms: refused,
                message_reset_unix_ms: None,
            },
        )
        .unwrap();
    let registry = store.read().unwrap();
    let second = registry.account(SECOND).unwrap();
    assert_eq!(second.signed_out, Some(refused));
    for model in [AgentModel::ClaudeOpus, AgentModel::ClaudeSonnet] {
        assert!(second.is_exhausted(model, now), "{model:?}");
    }
    assert!(registry.select(model, now).is_none());
    assert_eq!(
        registry
            .for_conversation(Some(SECOND), model, now)
            .unwrap()
            .id,
        SECOND,
        "with nowhere else to go, a chat stays on its account and waits"
    );
    let row = account_usage_row(AccountProvider::Claude, second, now);
    assert!(!row.failed);
    assert_eq!(row.remaining_percent, Some(10));
    assert!(
        row.stale.as_deref().is_some_and(
            |warning| warning.contains("Usage is stale") && warning.contains("sign in again")
        ),
        "{row:?}"
    );
    let mut never_read = second.clone();
    never_read.usage = ProviderUsage::default();
    let row = account_usage_row(AccountProvider::Claude, &never_read, now);
    assert!(
        row.failed && row.detail.contains("sign in again"),
        "{row:?}"
    );
    assert!(row.remaining_percent.is_none() && row.stale.is_none());

    clock.advance(Duration::from_millis(1));
    // The production transaction must preserve the probe's time even when
    // the result is saved after a newer refusal.
    for observed in [refused - 1, refused] {
        let mut probe = reading(10);
        probe.probe_unix_ms = observed;
        store.record_reading(SECOND, Ok(probe)).unwrap();
        let registry = store.read().unwrap();
        let account = registry.account(SECOND).unwrap();
        assert_eq!(account.signed_out, Some(refused));
        assert_eq!(account.usage.read_unix_ms, Some(observed));
        assert!(registry.select(model, refused + 2).is_none());
        assert!(
            account_usage_row(AccountProvider::Claude, account, refused + 2)
                .stale
                .unwrap()
                .contains("sign in again")
        );
    }
    let mut probe = reading(10);
    probe.probe_unix_ms = refused + 1;
    store.record_reading(SECOND, Ok(probe)).unwrap();
    let registry = store.read().unwrap();
    let account = registry.account(SECOND).unwrap();
    assert!(account.signed_out.is_none());
    assert_eq!(registry.select(model, refused + 1).unwrap().id, SECOND);
    let row = account_usage_row(AccountProvider::Claude, account, refused + 1);
    assert_eq!(row.remaining_percent, Some(10));
    assert!(row.stale.is_none(), "a fresh reading clears the warning");

    // Codex never records a sign-in this way, so its file is unchanged by
    // the Claude fields.
    let codex = AccountsStore::at(AccountProvider::Codex, temporary.path().join(".codex"));
    codex
        .register(ProviderAccount {
            id: SECOND.into(),
            label: "codex@example.invalid".into(),
            identity: Some("codex".into()),
            ..ProviderAccount::default_account(AccountProvider::Codex.label())
        })
        .unwrap();
    let saved = fs::read_to_string(
        temporary
            .path()
            .join(".codex/seeddesk-accounts/accounts.json"),
    )
    .unwrap();
    assert!(!saved.contains("signed_out"), "{saved}");
}

/// Mythos chats only start/resume on an account marked for Mythos (overriding opening choice and
/// quota, refusing rather than falling back), and running processes stop taking turns if the mark
/// is removed or the profile's signed-in account changes.
#[test]
fn a_mythos_chat_never_runs_on_an_account_without_mythos() {
    let (temporary, chats) = test_chat_store();
    let store = claude_home(temporary.path());
    let executable = fake_claude(temporary.path(), "success");
    let model = AgentModel::ClaudeMythos52;
    let profile = list_account(&store, SECOND, "second");
    set_usage_answers(
        temporary.path(),
        &[("default", "fresh 100"), ("second", "fresh 20")],
    );
    let read = |id: &str| {
        let account = store.read().unwrap().account(id).unwrap().clone();
        store
            .record_reading(id, read_claude_account(&store, &account, &executable))
            .unwrap();
    };
    read(DEFAULT_ACCOUNT);
    read(SECOND);
    let session = claude_session();
    let mut chosen = crate::StartAccounts::default();
    chosen.choose(model, Some(DEFAULT_ACCOUNT.to_owned()));
    chats.write_chat_start_accounts(CHAT, &chosen).unwrap();
    let prepare = |launch| {
        ClaudeSessionContext::prepare_in(store.clone(), chats.clone(), CHAT, model, launch)
    };
    let refused = || {
        for launch in [
            crate::AgentLaunch::Start,
            crate::AgentLaunch::Resume(&session),
        ] {
            let refused = prepare(launch).err().unwrap().to_string();
            assert!(refused.contains("Mythos 5.2"), "{refused}");
        }
    };
    refused();

    store.toggle_mythos(SECOND).unwrap();
    // A later reading of the account keeps the mark.
    read(SECOND);
    let mut context = prepare(crate::AgentLaunch::Start).unwrap();
    assert_eq!(context.selected.id, SECOND);
    context.require_access().unwrap();
    context.ready().unwrap();

    // Its weekly limit moves it nowhere: the only marked account is waited
    // for. A reading that fails pauses nothing.
    context
        .note_quota_failure(crate::UsageLimitWait {
            model,
            window: crate::UsageLimitWindowKind::Weekly,
            observed_unix_ms: now_unix_ms(),
            message_reset_unix_ms: None,
        })
        .unwrap();
    assert!(store.read().unwrap().select(model, now_unix_ms()).is_none());
    set_usage_answers(temporary.path(), &[("second", "seeded")]);
    read(SECOND);
    context.require_access().unwrap();
    assert_eq!(
        prepare(crate::AgentLaunch::Resume(&session))
            .unwrap()
            .selected
            .id,
        SECOND
    );

    write_account_record(&profile.join(".claude.json"), "third");
    let paused = context.require_access().unwrap_err().to_string();
    assert!(paused.contains("another Claude account"), "{paused}");
    write_account_record(&profile.join(".claude.json"), "second");
    context.require_access().unwrap();

    store.toggle_mythos(SECOND).unwrap();
    let paused = context.require_access().unwrap_err().to_string();
    assert!(paused.contains("Mythos 5.2"), "{paused}");
    refused();
    store.remove(SECOND).unwrap();
    let unlisted = context.require_access().unwrap_err().to_string();
    assert!(unlisted.contains("no longer listed"), "{unlisted}");
}

#[test]
fn claude_session_binds_a_chat_to_its_account_and_hands_it_over() {
    let (temporary, chats) = test_chat_store();
    let store = claude_home(temporary.path());
    let model = AgentModel::ClaudeOpus;
    let session = claude_session();
    let path = ClaudeSessionContext::path(&chats, CHAT, model);

    let mut context = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        CHAT,
        model,
        crate::AgentLaunch::Start,
    )
    .unwrap();
    assert!(!context.managed_accounts);
    assert_eq!(context.selected.id, DEFAULT_ACCOUNT);
    assert_eq!(
        context.configuration_directory(),
        store.profile(DEFAULT_ACCOUNT).unwrap().as_path()
    );
    context.ready().unwrap();
    assert!(!path.exists(), "one login needs no record");

    // Accounts added later: a chat recorded before them resumes on the
    // login it ran on for as long as that has room.
    let now = now_unix_ms();
    register_claude_account(
        &store,
        SECOND,
        "second@example.invalid",
        Some("second".into()),
    );
    fs::create_dir_all(store.profile(SECOND).unwrap()).unwrap();
    for (id, remaining) in [(DEFAULT_ACCOUNT, 60), (SECOND, 20)] {
        store
            .record_reading(
                id,
                Ok(claude_weekly_reading(
                    &format!("{id}@example.invalid"),
                    id,
                    remaining,
                    Some(now + 604_800_000),
                )),
            )
            .unwrap();
    }
    let mut context = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        CHAT,
        model,
        crate::AgentLaunch::Resume(&session),
    )
    .unwrap();
    assert!(context.managed_accounts);
    assert_eq!(context.selected.id, DEFAULT_ACCOUNT);
    assert!(!context.switching());
    context.ready().unwrap();
    assert_eq!(
        ClaudeSessionContext::recorded_account(&chats, CHAT, model)
            .unwrap()
            .as_deref(),
        Some(DEFAULT_ACCOUNT)
    );

    // Its weekly limit, recorded against the account it ran on, moves the
    // next process to the account with room — the same conversation,
    // pointed at the other profile.
    let wait = crate::UsageLimitWait {
        model,
        window: crate::UsageLimitWindowKind::Weekly,
        observed_unix_ms: now_unix_ms(),
        message_reset_unix_ms: None,
    };
    context.note_quota_failure(wait).unwrap();
    assert_eq!(
        context.binding.quota_failure,
        Some((DEFAULT_ACCOUNT.to_owned(), wait.observed_unix_ms))
    );
    let mut next = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        CHAT,
        model,
        crate::AgentLaunch::Resume(&session),
    )
    .unwrap();
    assert_eq!(next.selected.id, SECOND);
    assert!(next.switching());
    assert_eq!(
        next.configuration_directory(),
        store.profile(SECOND).unwrap().as_path()
    );
    next.ready().unwrap();
    assert!(!next.switching());
    assert_eq!(
        ClaudeSessionContext::recorded_account(&chats, CHAT, model)
            .unwrap()
            .as_deref(),
        Some(SECOND)
    );

    // A fresh conversation owes nothing to the slot's earlier record, and
    // new chats start on an account that still has room.
    let fresh =
        ClaudeSessionContext::prepare_in(store, chats, CHAT, model, crate::AgentLaunch::Start)
            .unwrap();
    assert!(!fresh.switching());
    assert_eq!(fresh.selected.id, SECOND);
}

/// A fresh chat uses the account chosen at opening for that model instead of the Mutator's pick,
/// falling back to the Mutator if that account is paused; resumed conversations never move.
#[test]
fn claude_session_starts_a_fresh_conversation_on_the_account_its_opening_chose() {
    let (temporary, chats) = test_chat_store();
    let store = claude_home(temporary.path());
    let now = now_unix_ms();
    for (id, remaining) in [(DEFAULT_ACCOUNT, 100), (SECOND, 40), (THIRD, 20)] {
        let label = format!("{id}@example.invalid");
        if id != DEFAULT_ACCOUNT {
            register_claude_account(&store, id, &label, Some(id.into()));
            fs::create_dir_all(store.profile(id).unwrap()).unwrap();
        }
        store
            .record_reading(
                id,
                Ok(claude_weekly_reading(
                    &label,
                    id,
                    remaining,
                    Some(now + 604_800_000),
                )),
            )
            .unwrap();
    }
    let started = |model: AgentModel, launch: crate::AgentLaunch<'_>| {
        ClaudeSessionContext::prepare_in(store.clone(), chats.clone(), CHAT, model, launch)
            .unwrap()
            .selected
            .id
    };
    let (opus, sonnet) = (AgentModel::ClaudeOpus, AgentModel::ClaudeSonnet);
    assert_eq!(
        started(opus, crate::AgentLaunch::Start),
        DEFAULT_ACCOUNT,
        "with nothing chosen the Mutator takes the whole week"
    );

    let mut chosen = crate::StartAccounts::default();
    chosen.choose(opus, Some(THIRD.into()));
    chosen.choose(sonnet, Some(SECOND.into()));
    chats.write_chat_start_accounts(CHAT, &chosen).unwrap();
    assert_eq!(started(opus, crate::AgentLaunch::Start), THIRD);
    assert_eq!(
        started(sonnet, crate::AgentLaunch::Start),
        SECOND,
        "each model starts on the account chosen for it"
    );
    let session = claude_session();
    assert_eq!(
        started(opus, crate::AgentLaunch::Resume(&session)),
        DEFAULT_ACCOUNT,
        "a resumed conversation goes back to the account it ran on"
    );

    store.toggle(THIRD).unwrap();
    assert_eq!(
        started(opus, crate::AgentLaunch::Start),
        DEFAULT_ACCOUNT,
        "a paused account starts no chat, so the Mutator picks again"
    );
    chosen.choose(sonnet, None);
    chats.write_chat_start_accounts(CHAT, &chosen).unwrap();
    assert_eq!(started(sonnet, crate::AgentLaunch::Start), DEFAULT_ACCOUNT);
}

/// Removing an added account deletes only its profile (preserving targets of symlinked
/// conversations/settings/instructions) and reassigns its chats; removing the CLI login only
/// unlists it while leaving CLI credentials on disk.
#[test]
fn claude_accounts_removal_deletes_only_the_accounts_own_profile() {
    let (temporary, chats) = test_chat_store();
    let store = claude_home(temporary.path());
    let executable = fake_claude(temporary.path(), "success");
    assert_eq!(
        sign_in(&store, &executable, None, "second#fixture-state"),
        LoginProgress::Connected
    );
    let second = store.read().unwrap().accounts[1].id.clone();
    let profile = store.profile(&second).unwrap();
    assert!(profile.join(FAKE_SIGN_IN).exists());
    assert!(fs::symlink_metadata(profile.join("projects"))
        .unwrap()
        .file_type()
        .is_symlink());

    let model = AgentModel::ClaudeOpus;
    let session = claude_session();
    let mut context = ClaudeSessionContext::for_test(
        chats.clone(),
        CHAT,
        store.clone(),
        store.read().unwrap().account(&second).unwrap().clone(),
        ClaudeSessionBinding::default(),
    );
    context.ready().unwrap();

    store.remove(&second).unwrap();
    assert!(
        fs::symlink_metadata(&profile).is_err(),
        "the profile and its stored sign-in are gone"
    );
    assert!(profiles(&store).is_empty());
    let listed = store.read().unwrap();
    assert_eq!(listed.accounts.len(), 1);
    assert_eq!(listed.accounts[0].id, DEFAULT_ACCOUNT);
    let home = &store.default_home;
    assert_eq!(
        fs::read_to_string(home.join("projects/-work/session.jsonl")).unwrap(),
        "{}\n",
        "the conversations it shared are the default home's and stay"
    );
    for kept in [
        "plugins",
        "CLAUDE.md",
        "settings.json",
        "file-history",
        "todos",
    ] {
        assert!(home.join(kept).exists(), "{kept} stays");
    }
    assert!(store
        .remove(&second)
        .unwrap_err()
        .to_string()
        .contains("no longer present"));

    let next = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        CHAT,
        model,
        crate::AgentLaunch::Resume(&session),
    )
    .unwrap();
    assert_eq!(next.selected.id, DEFAULT_ACCOUNT);
    assert!(
        next.switching(),
        "the same conversation, on another account"
    );

    write_fake_sign_in(home);
    store.remove(DEFAULT_ACCOUNT).unwrap();
    assert!(store.read().unwrap().accounts.is_empty());
    assert!(home.join(FAKE_SIGN_IN).exists());
    assert!(store.default_account_record.exists());
    assert!(home.join("projects/-work/session.jsonl").exists());
    let refused = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats,
        CHAT,
        model,
        crate::AgentLaunch::Resume(&session),
    )
    .err()
    .expect("no account is left to start on");
    assert!(refused
        .to_string()
        .contains("Add or enable a Claude account"));

    // A removal that deleted the profile but could not write the list is
    // finished by asking again.
    register_claude_account(&store, THIRD, "third@example.invalid", Some("third".into()));
    assert!(fs::symlink_metadata(store.profile(THIRD).unwrap()).is_err());
    store.remove(THIRD).unwrap();
    assert!(store.read().unwrap().accounts.is_empty());
}

#[test]
fn quarantine_review_claude_prepare_in_pins_recorded_account_and_persists_before_ready() {
    let (temporary, chats) = test_chat_store();
    let store = claude_home(temporary.path());
    let model = AgentModel::ClaudeOpus;
    let session = claude_session();
    let review_chat = CHAT;
    let ordinary_chat = "11111111111111111111111111111112";
    chats
        .write_quarantine_record(
            review_chat,
            &crate::store::QuarantineRecord {
                schema: 1,
                role: crate::store::QuarantineRole::CodeReview,
                source: crate::store::QuarantineSource::ExternalBundle {
                    label: "Review".into(),
                },
                bundle_id: "fedcba9876543210fedcba9876543210".into(),
                review_group_id: None,
                model: model.spec().key.into(),
                created_unix_ms: 100,
            },
        )
        .unwrap();

    let now = now_unix_ms();
    register_claude_account(
        &store,
        SECOND,
        "second@example.invalid",
        Some("second".into()),
    );
    fs::create_dir_all(store.profile(SECOND).unwrap()).unwrap();
    for (id, remaining) in [(DEFAULT_ACCOUNT, 40), (SECOND, 60)] {
        store
            .record_reading(
                id,
                Ok(claude_weekly_reading(
                    &format!("{id}@example.invalid"),
                    id,
                    remaining,
                    Some(now + 604_800_000),
                )),
            )
            .unwrap();
    }

    let first = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        review_chat,
        model,
        crate::AgentLaunch::Start,
    )
    .unwrap();
    assert_eq!(first.selected.id, DEFAULT_ACCOUNT);
    assert_eq!(
        ClaudeSessionContext::recorded_account(&chats, review_chat, model)
            .unwrap()
            .as_deref(),
        Some(DEFAULT_ACCOUNT),
        "a Claude Quarantine review must record its account during prepare_in before ready()"
    );
    let mut ordinary_first = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        ordinary_chat,
        model,
        crate::AgentLaunch::Start,
    )
    .unwrap();
    ordinary_first.ready().unwrap();

    store.note_exhausted(DEFAULT_ACCOUNT, model, now).unwrap();
    let review_resumed = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        review_chat,
        model,
        crate::AgentLaunch::Resume(&session),
    )
    .unwrap();
    assert_eq!(review_resumed.selected.id, DEFAULT_ACCOUNT);
    let ordinary_resumed = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        ordinary_chat,
        model,
        crate::AgentLaunch::Resume(&session),
    )
    .unwrap();
    assert_eq!(ordinary_resumed.selected.id, SECOND);

    // 3. A signed-out account does NOT refuse an ordinary model start.
    store.note_signed_out(DEFAULT_ACCOUNT, now).unwrap();
    let review_signed_out = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        review_chat,
        model,
        crate::AgentLaunch::Resume(&session),
    )
    .unwrap();
    assert_eq!(review_signed_out.selected.id, DEFAULT_ACCOUNT);

    store.toggle(DEFAULT_ACCOUNT).unwrap();
    let turned_off = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        review_chat,
        model,
        crate::AgentLaunch::Resume(&session),
    )
    .err()
    .unwrap();
    assert!(turned_off.downcast_ref::<ReviewAccountRefusal>().is_some());
    assert!(
        turned_off.to_string().contains("turned off in Settings"),
        "{turned_off}"
    );
    store.toggle(DEFAULT_ACCOUNT).unwrap();

    let fresh_review = "11111111111111111111111111111113";
    chats
        .write_quarantine_record(
            fresh_review,
            &crate::store::QuarantineRecord {
                schema: 1,
                role: crate::store::QuarantineRole::CodeReview,
                source: crate::store::QuarantineSource::ExternalBundle {
                    label: "Fresh".into(),
                },
                bundle_id: "fedcba9876543210fedcba9876543210".into(),
                review_group_id: None,
                model: model.spec().key.into(),
                created_unix_ms: 100,
            },
        )
        .unwrap();
    let fresh = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        fresh_review,
        model,
        crate::AgentLaunch::Start,
    )
    .unwrap();
    assert_eq!(fresh.selected.id, SECOND);

    store.remove(DEFAULT_ACCOUNT).unwrap();
    let removed = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        review_chat,
        model,
        crate::AgentLaunch::Resume(&session),
    )
    .err()
    .unwrap();
    assert!(removed.downcast_ref::<ReviewAccountRefusal>().is_some());
    assert!(
        removed.to_string().contains("no longer in Settings"),
        "{removed}"
    );

    let mythos = AgentModel::ClaudeMythos52;
    store.toggle_mythos(SECOND).unwrap();
    let mythos_ctx = ClaudeSessionContext::prepare_in(
        store.clone(),
        chats.clone(),
        fresh_review,
        mythos,
        crate::AgentLaunch::Start,
    )
    .unwrap();
    assert_eq!(mythos_ctx.selected.id, SECOND);
    store.remove(SECOND).unwrap();
    let mythos_gone = mythos_ctx.require_access().unwrap_err();
    assert!(mythos_gone.downcast_ref::<ReviewAccountRefusal>().is_some());
    assert!(
        mythos_gone.to_string().contains("no longer in Settings"),
        "{mythos_gone}"
    );
}
