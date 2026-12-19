"""Where a checkout's apps are, said once: SeedDesk's own, and those of the
asset repositories the trusted host names.

Every script that finds, names or classifies an app's directory asks here, so
where apps live is this one setting rather than a path each script spells
out. `src/repository_apps.rs` (`APPS_DIRECTORY`, `REPOSITORIES_DIRECTORY`)
says the same for the Rust side, and `scripts/cargo.sh` for the trusted
wrapper.

SeedDesk's own apps are the directories directly below `APPS_DIRECTORY`, each
named by its identifier. Which asset repositories exist is never read from the
tree: the trusted host that runs a tool (a chat's build broker, the merge
manager, the installer) writes one file naming each repository's name, checkout
and base commit, and names that file in `HOST_REPOSITORIES_ENVIRONMENT`.
Without the variable every tool sees SeedDesk's own apps and nothing else,
exactly as before asset repositories existed.

The apps of a named repository are its top-level directories holding a
`seeddesk-app.toml`. They are the user layer: an app of a repository wins over
a built-in app with the same identifier, which then takes no part in anything
the host input reaches. Two repositories offering one identifier are refused,
because neither could win.

A repository path is the checkout-relative POSIX path Git names a file by. A
named repository's files take theirs below `REPOSITORIES_DIRECTORY/<name>/`, so
the job model can key, map and name them beside SeedDesk's own without either
spelling where the other lies. `link_repositories` makes that prefix real in a
checkout: `app-repositories/<name>` becomes a symbolic link to the named
checkout, so a job command that names `app-repositories/<name>/<id>` runs
unchanged wherever the repository was checked out. The directory is ignored by
Git, and nothing ever finds a repository by listing it.

    app_location.py repository-app --root ROOT DIRECTORY

is how `scripts/cargo.sh` admits a repository app's directory: it prints the
repository's name, the app's identifier, whether the repository keeps
SeedDesk's dependency policy (1 or 0) and the app's directory below
`REPOSITORIES_DIRECTORY`, tab-separated, or refuses.
"""

from __future__ import annotations

import argparse
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
import json
import os
from pathlib import Path, PurePosixPath
import re
import secrets
import stat
import sys
import tomllib

APPS_DIRECTORY = "apps"
#: Where a checkout's job model and job commands find each named repository.
REPOSITORIES_DIRECTORY = "app-repositories"
#: The file the trusted host writes, naming the asset repositories it hands a tool.
HOST_REPOSITORIES_ENVIRONMENT = "SEEDDESK_APP_REPOSITORIES"
#: What marks a directory as an app.
APP_MANIFEST = "seeddesk-app.toml"
#: A repository's own settings, at its top.
REPOSITORY_SETTINGS = "seeddesk-app-repository.toml"
HOST_SCHEMA = 1
MAX_HOST_INPUT_BYTES = 256 * 1024
#: As many as a person may configure (`crates/seeddesk-asset-repositories`).
MAX_REPOSITORIES = 32
#: The rule `crates/seeddesk-asset-approvals/src/name.rs` names a repository by.
REPOSITORY_NAME = re.compile(r"[a-z0-9][a-z0-9._-]{0,63}\Z")
RESERVED_REPOSITORY_NAMES = frozenset({"seeddesk"})
#: An app identifier, as `scripts/app_catalog.py` checks it.
APP_IDENTIFIER = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")
COMMIT = re.compile(r"[0-9a-f]{40}(?:[0-9a-f]{24})?\Z")
SETTINGS_FIELDS = ("permissive_licenses", "dependency_policy")
MAX_SETTINGS_BYTES = 64 * 1024


class HostInputError(ValueError):
    """The host's list of asset repositories cannot be used as it stands."""


# ---------------------------------------------------------------------------
# SeedDesk's own apps
# ---------------------------------------------------------------------------


def applications_directory(root: Path) -> Path:
    """The directory of `root`'s checkout that holds SeedDesk's own apps."""

    return root / APPS_DIRECTORY


def built_in_directory(root: Path, identifier: str) -> Path:
    """The directory SeedDesk's own app `identifier` has in `root`'s checkout."""

    return root / APPS_DIRECTORY / identifier


def application_path(identifier: str, *parts: str) -> str:
    """The repository path of SeedDesk's own app `identifier`'s directory, or of
    `parts` below it."""

    return "/".join((APPS_DIRECTORY, identifier, *parts))


# ---------------------------------------------------------------------------
# Repository paths
# ---------------------------------------------------------------------------


def repository_path(name: str, *parts: str) -> str:
    """The repository path the named repository's top, or `parts` below it,
    has beside SeedDesk's own files."""

    return "/".join((REPOSITORIES_DIRECTORY, name, *parts))


def repository_of(path: str) -> tuple[str, str] | None:
    """The named repository a repository path lies in and the path inside it
    (`""` for the repository's top itself), or `None` for one of SeedDesk's own."""

    parts = PurePosixPath(path).parts
    if len(parts) < 2 or parts[0] != REPOSITORIES_DIRECTORY:
        return None
    return parts[1], "/".join(parts[2:])


def app_directory_of(path: str) -> str | None:
    """The repository path of the app directory `path` lies in, or `None` for a
    path no app's directory holds: `apps/<id>` for one of SeedDesk's own and
    `app-repositories/<name>/<id>` for a repository's. A file directly in
    `APPS_DIRECTORY` or at a repository's top lies in none."""

    parts = PurePosixPath(path).parts
    if len(parts) >= 3 and parts[0] == APPS_DIRECTORY:
        return "/".join(parts[:2])
    if len(parts) >= 4 and parts[0] == REPOSITORIES_DIRECTORY:
        return "/".join(parts[:3])
    return None


def application_of(path: str) -> str | None:
    """The app a repository path lies in, or `None` for a path no app's
    directory holds (including a file directly in `APPS_DIRECTORY`, or at the
    top of a repository)."""

    directory = app_directory_of(path)
    return None if directory is None else PurePosixPath(directory).name


def application_named_by(path: str) -> str | None:
    """The app whose directory the repository path `path` is, exactly, or
    `None`."""

    parts = PurePosixPath(path).parts
    if len(parts) == 2 and parts[0] == APPS_DIRECTORY:
        return parts[1]
    if len(parts) == 3 and parts[0] == REPOSITORIES_DIRECTORY:
        return parts[2]
    return None


def app_directories(files: Iterable[str]) -> dict[str, str]:
    """Every app a tree's files hold, by identifier, with the repository path of
    its directory: each directory with its app manifest. A tree the host input
    composed holds each identifier once (`scripts/test_job_model.py`)."""

    found: dict[str, str] = {}
    for path in sorted(files):
        directory = app_directory_of(path)
        if directory is not None and path == f"{directory}/{APP_MANIFEST}":
            found.setdefault(PurePosixPath(directory).name, directory)
    return found


# ---------------------------------------------------------------------------
# The host input
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class HostRepository:
    """One asset repository the trusted host names."""

    name: str
    #: The repository's checkout: an absolute path.
    checkout: Path
    #: The commit the repository's part of a change is compared with, or
    #: `None` where the host names none: every job of it is then pending
    #: unless a gate already proved it, as on a canonical checkout.
    base: str | None = None

    @property
    def path(self) -> str:
        """The repository path of its top beside SeedDesk's own files."""

        return repository_path(self.name)


def valid_repository_name(name: object) -> bool:
    return (isinstance(name, str) and REPOSITORY_NAME.fullmatch(name) is not None
            and name not in RESERVED_REPOSITORY_NAMES)


def parse_host_input(data: bytes, label: str = HOST_REPOSITORIES_ENVIRONMENT) -> tuple[HostRepository, ...]:
    """The repositories one host input names, in its order.

    The document is `{"schema": 1, "repositories": [{"name", "checkout",
    "base"?}, ...]}`; `crates/seeddesk-asset-repositories/src/host_input.rs`
    writes it for the Rust side.
    """

    if len(data) > MAX_HOST_INPUT_BYTES:
        raise HostInputError(f"{label} is larger than {MAX_HOST_INPUT_BYTES} bytes")
    try:
        document = json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as error:
        raise HostInputError(f"{label} is not JSON: {error}") from None
    if not isinstance(document, dict) or set(document) != {"schema", "repositories"} \
            or document["schema"] != HOST_SCHEMA:
        raise HostInputError(f"{label} must be a schema {HOST_SCHEMA} object of exactly schema and repositories")
    entries = document["repositories"]
    if not isinstance(entries, list) or len(entries) > MAX_REPOSITORIES:
        raise HostInputError(f"{label} must list at most {MAX_REPOSITORIES} repositories")
    repositories: list[HostRepository] = []
    for position, entry in enumerate(entries, 1):
        where = f"{label} repository {position}"
        if not isinstance(entry, dict) or not {"name", "checkout"} <= set(entry) <= {"name", "checkout", "base"}:
            raise HostInputError(f"{where} must hold name, checkout and, optionally, base")
        name, checkout, base = entry["name"], entry["checkout"], entry.get("base")
        if not valid_repository_name(name):
            raise HostInputError(f"{where} has the name {name!r}, which no repository may have")
        if not isinstance(checkout, str) or not os.path.isabs(checkout) or "\0" in checkout \
                or os.path.normpath(checkout) != checkout:
            raise HostInputError(f"{where} ({name}) names no absolute, normalized checkout")
        if base is not None and (not isinstance(base, str) or COMMIT.fullmatch(base) is None):
            raise HostInputError(f"{where} ({name}) names a base that is not an exact commit")
        if any(repository.name == name for repository in repositories):
            raise HostInputError(f"{label} names the repository {name} twice")
        repositories.append(HostRepository(name, Path(checkout), base))
    return tuple(repositories)


def host_input_file(environment: Mapping[str, str] | None = None) -> Path | None:
    """The host input this process was handed, or `None`."""

    value = (os.environ if environment is None else environment).get(HOST_REPOSITORIES_ENVIRONMENT, "")
    if not value:
        return None
    if not os.path.isabs(value):
        raise HostInputError(f"{HOST_REPOSITORIES_ENVIRONMENT} must name an absolute path, not {value!r}")
    return Path(value)


def host_repositories(environment: Mapping[str, str] | None = None) -> tuple[HostRepository, ...]:
    """The asset repositories the trusted host named for this process; none
    without its variable."""

    path = host_input_file(environment)
    if path is None:
        return ()
    try:
        with path.open("rb") as stream:
            data = stream.read(MAX_HOST_INPUT_BYTES + 1)
    except OSError as error:
        raise HostInputError(f"the host's list of asset repositories {path} cannot be read: {error}") from None
    return parse_host_input(data, os.fspath(path))


# ---------------------------------------------------------------------------
# A repository's own settings
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class RepositorySettings:
    """What `seeddesk-app-repository.toml` at a repository's top declares.

    A field it leaves out, and a repository without the file, keeps SeedDesk's
    policy.
    """

    #: SeedDesk's MIT license on the apps' own packages and its
    #: permissive-license policy on what they take from elsewhere.
    permissive_licenses: bool = True
    #: SeedDesk's dependency policy: `scripts/cargo.sh`'s checks of the locked
    #: crates before Cargo runs, and the advisory check of each app's lockfile.
    dependency_policy: bool = True


def parse_settings(data: bytes, label: str = REPOSITORY_SETTINGS) -> RepositorySettings:
    if len(data) > MAX_SETTINGS_BYTES:
        raise HostInputError(f"{label} is larger than {MAX_SETTINGS_BYTES} bytes")
    try:
        document = tomllib.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise HostInputError(f"{label} is not readable TOML: {error}") from None
    unknown = sorted(set(document) - set(SETTINGS_FIELDS))
    if unknown:
        raise HostInputError(f"{label} has the unknown field {unknown[0]!r}; it may hold "
                             f"{' and '.join(SETTINGS_FIELDS)}")
    for field in SETTINGS_FIELDS:
        if field in document and not isinstance(document[field], bool):
            raise HostInputError(f"{label}: {field} must be true or false")
    return RepositorySettings(**{field: document[field] for field in SETTINGS_FIELDS if field in document})


def repository_settings(checkout: Path) -> RepositorySettings:
    """The settings a repository's checkout declares at its top."""

    path = checkout / REPOSITORY_SETTINGS
    try:
        with path.open("rb") as stream:
            data = stream.read(MAX_SETTINGS_BYTES + 1)
    except FileNotFoundError:
        return RepositorySettings()
    except OSError as error:
        raise HostInputError(f"{path} cannot be read: {error}") from None
    return parse_settings(data, os.fspath(path))


# ---------------------------------------------------------------------------
# Where each app is
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class AppLocation:
    """One app, where it lies."""

    identifier: str
    #: Its repository path: `apps/<id>` or `app-repositories/<name>/<id>`.
    path: str
    #: Its directory on disk.
    directory: Path
    #: The repository it comes from; `None` for one of SeedDesk's own.
    repository: HostRepository | None = None


def repository_apps(repository: HostRepository) -> tuple[str, ...]:
    """The apps a repository's checkout holds: its top-level directories, not
    hidden, holding an app manifest, by identifier."""

    try:
        entries = sorted(repository.checkout.iterdir(), key=lambda entry: entry.name)
    except OSError as error:
        raise HostInputError(f"the checkout of repository {repository.name}, {repository.checkout}, cannot be "
                             f"listed: {error}") from None
    return tuple(entry.name for entry in entries
                 if not entry.name.startswith(".") and not entry.is_symlink() and entry.is_dir()
                 and (entry / APP_MANIFEST).is_file())


class AppRoots:
    """SeedDesk's own apps and those of the named repositories, by identifier.

    An app of a repository wins over SeedDesk's own app of the same identifier;
    one identifier two repositories offer is refused.
    """

    def __init__(self, root: Path, repositories: tuple[HostRepository, ...]):
        self.root = root
        self.repositories = repositories
        found: dict[str, AppLocation] = {}
        for repository in repositories:
            for identifier in repository_apps(repository):
                earlier = found.get(identifier)
                if earlier is not None:
                    raise HostInputError(
                        f"repositories {earlier.repository.name} and {repository.name} both offer the app "
                        f"{identifier}; an app's identifier names one app, so remove one of them")
                found[identifier] = AppLocation(identifier, repository_path(repository.name, identifier),
                                                repository.checkout / identifier, repository)
        self.from_repositories = found

    def locate(self, identifier: str) -> AppLocation:
        """Where the app `identifier` is: a repository's when one offers it,
        SeedDesk's own otherwise (whether or not that directory exists)."""

        return self.from_repositories.get(identifier) or AppLocation(
            identifier, application_path(identifier), built_in_directory(self.root, identifier))

    def shadowed(self) -> frozenset[str]:
        """SeedDesk's own apps a repository's app takes the place of."""

        directory = applications_directory(self.root)
        return frozenset(identifier for identifier in self.from_repositories
                         if (directory / identifier / APP_MANIFEST).is_file())

    def locations(self) -> tuple[AppLocation, ...]:
        """Every app this process sees, by identifier: each named repository's,
        and each of SeedDesk's own that none of them takes the place of."""

        found = dict(self.from_repositories)
        for manifest in sorted(applications_directory(self.root).glob(f"*/{APP_MANIFEST}")):
            identifier = manifest.parent.name
            found.setdefault(identifier, AppLocation(identifier, application_path(identifier), manifest.parent))
        return tuple(found[identifier] for identifier in sorted(found))

    def repository_named(self, name: str) -> HostRepository | None:
        return next((repository for repository in self.repositories if repository.name == name), None)

    def containing(self, directory: Path) -> AppLocation | None:
        """The repository app `directory` is, by where it lies: the named
        checkout's own path, or the link `link_repositories` made for it."""

        directory = Path(os.path.abspath(directory))
        lexical = repository_of(directory.relative_to(self.root).as_posix()) \
            if directory.is_relative_to(self.root) else None
        if lexical is not None:
            name, rest = lexical
            repository = self.repository_named(name)
            if repository is None or "/" in rest or not rest:
                return None
            found = self.from_repositories.get(rest)
            return found if found is not None and found.repository == repository else None
        try:
            resolved = directory.resolve(strict=True)
        except OSError:
            return None
        for location in self.from_repositories.values():
            try:
                if location.directory.resolve(strict=True) == resolved:
                    return location
            except OSError:
                continue
        return None


def app_roots(root: Path, environment: Mapping[str, str] | None = None) -> AppRoots:
    """Where every app this process may see is, for `root`'s checkout."""

    return AppRoots(root, host_repositories(environment))


def application_directory(root: Path, identifier: str, environment: Mapping[str, str] | None = None) -> Path:
    """The directory of the app `identifier`: a named repository's app when one
    offers it, SeedDesk's own otherwise."""

    repositories = host_repositories(environment)
    if not repositories:
        return built_in_directory(root, identifier)
    return AppRoots(root, repositories).locate(identifier).directory


def build_identity_root(root: Path, directory: Path, environment: Mapping[str, str] | None = None) -> Path:
    """The checkout whose revision names the build of the app in `directory`:
    its repository's for an app of a named repository, SeedDesk's own
    otherwise."""

    repositories = host_repositories(environment)
    if repositories:
        location = AppRoots(root, repositories).containing(directory)
        if location is not None and location.repository is not None:
            return location.repository.checkout
    return root


# ---------------------------------------------------------------------------
# The links
# ---------------------------------------------------------------------------


def link_repositories(root: Path, repositories: tuple[HostRepository, ...] | None = None,
                      *, retire: bool = False) -> None:
    """Make `root/app-repositories/<name>` a symbolic link to each named
    repository's checkout. Every other link stays: the jobs of several host
    lists share one checkout (the asset repository builder's), each naming
    only its own clone and reading through its own link while another runs.
    Only `retire`, which the stand-alone `link` command alone asks for,
    removes the links of names the list does not hold.

    Only symbolic links are ever written or removed there: anything else is a
    refusal, never something to replace. Without a named repository nothing is
    touched at all, so a tool run without the host input never takes a link
    from a gate that runs with it.
    """

    repositories = host_repositories() if repositories is None else repositories
    directory = root / REPOSITORIES_DIRECTORY
    if not repositories:
        return
    try:
        dir_info = os.lstat(directory)
    except FileNotFoundError:
        dir_info = None
    if dir_info is not None:
        if not stat.S_ISDIR(dir_info.st_mode):
            raise HostInputError(f"{directory} must be a real directory, which only SeedDesk's tools write")
    else:
        directory.mkdir(exist_ok=True)
    named = {repository.name for repository in repositories}
    for repository in repositories:
        link = directory / repository.name
        target = os.fspath(repository.checkout)
        try:
            link_info = os.lstat(link)
        except FileNotFoundError:
            link_info = None
        if link_info is not None:
            if not stat.S_ISLNK(link_info.st_mode):
                raise HostInputError(f"{link} is no link SeedDesk's tools made; remove it so that repository "
                                     f"{repository.name} can be linked there")
            try:
                if os.readlink(link) == target:
                    continue
            except FileNotFoundError:
                pass
        temporary = directory / f".{repository.name}.link-{os.getpid()}-{secrets.token_hex(4)}"
        try:
            os.symlink(target, temporary)
            os.replace(temporary, link)
        except BaseException:
            temporary.unlink(missing_ok=True)
            raise
    if not retire:
        return
    for entry in directory.iterdir():
        if entry.is_symlink() and entry.name not in named and not entry.name.startswith("."):
            entry.unlink(missing_ok=True)


# ---------------------------------------------------------------------------
# What `scripts/cargo.sh` asks
# ---------------------------------------------------------------------------


def runner_app_example(path: str) -> str:
    """The focused Makefile example for a repository app at `path`."""

    return f'make -C {path} SEEDDESK_ROOT="$PWD" debug-test'


def _matching_repository_app(
    root: Path,
    directory: Path,
    repositories: Iterable[HostRepository],
    *,
    apps_by_id: Mapping[str, AppLocation] | None = None,
) -> AppLocation | None:
    """When `directory` lies outside `root` and names a top-level app of a
    configured repository (by repository name or checkout path), return its
    `AppLocation` so callers can show its `app-repositories/<repo>/<app>` link."""

    normalized = Path(os.path.abspath(directory))
    if normalized.is_relative_to(Path(os.path.abspath(root))):
        return None
    parts = normalized.parts
    if len(parts) < 3:
        return None
    repo_name, app_name = parts[-2], parts[-1]
    if APP_IDENTIFIER.fullmatch(app_name) is None:
        return None
    if apps_by_id is not None:
        found = apps_by_id.get(app_name)
        if found is None or found.repository is None:
            return None
        if found.repository.name == repo_name or normalized.parent == found.repository.checkout:
            return found
        return None
    for repository in repositories:
        if repository.name != repo_name and normalized.parent != repository.checkout:
            continue
        try:
            apps = repository_apps(repository)
        except HostInputError:
            continue
        if app_name in apps:
            return AppLocation(app_name, repository_path(repository.name, app_name),
                               repository.checkout / app_name, repository)
    return None


def suggested_runner_app(
    root: Path,
    directory: Path,
    repositories: Iterable[HostRepository],
) -> AppLocation | None:
    """The configured repository app `directory` appears to name outside `root`,
    or `None` when `directory` is inside `root` or names no configured app."""

    return _matching_repository_app(root, directory, repositories)


def admitted_repository_app(root: Path, directory: Path,
                            environment: Mapping[str, str] | None = None) -> tuple[AppLocation, RepositorySettings]:
    """The repository app `directory` is, and its repository's settings, or a
    refusal naming why it is none."""

    repositories = host_repositories(environment)
    if not repositories:
        raise HostInputError(f"{directory} is no app of SeedDesk's own, and {HOST_REPOSITORIES_ENVIRONMENT} "
                             "names no asset repository")
    roots = AppRoots(root, repositories)
    location = roots.containing(directory)
    if location is None or location.repository is None:
        message = (f"{directory} is no app of SeedDesk's own nor of a named asset repository: an app "
                   "stands directly below apps/ or at the top of a named repository")
        suggested = _matching_repository_app(root, directory, repositories, apps_by_id=roots.from_repositories)
        if suggested is not None:
            message += (f". On a runner, address this app through its checkout link {suggested.path} "
                        f"(for example: {runner_app_example(suggested.path)})")
        raise HostInputError(message)
    if APP_IDENTIFIER.fullmatch(location.identifier) is None:
        raise HostInputError(f"{directory} cannot be an app: {location.identifier!r} is no app identifier")
    return location, repository_settings(location.repository.checkout)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    commands = parser.add_subparsers(dest="command", required=True)
    admit = commands.add_parser("repository-app", help="say which named repository's app a directory is")
    admit.add_argument("--root", type=Path, required=True)
    admit.add_argument("directory", type=Path)
    link = commands.add_parser("link", help="link every named repository below app-repositories/ and retire "
                                            "the links of names no longer named")
    link.add_argument("--root", type=Path, required=True)
    arguments = parser.parse_args(argv)
    root = Path(os.path.abspath(arguments.root))
    try:
        if arguments.command == "link":
            # Asked for by a person tidying a checkout of their own, never by a job.
            link_repositories(root, retire=True)
            return 0
        location, settings = admitted_repository_app(root, Path(os.path.abspath(arguments.directory)))
        # The wrapper names the app through its link from here on.
        link_repositories(root)
    except (HostInputError, OSError) as error:
        print(f"Asset repositories: {error}", file=sys.stderr)
        return 1
    print("\t".join((location.repository.name, location.identifier, "1" if settings.dependency_policy else "0",
                     location.path)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
