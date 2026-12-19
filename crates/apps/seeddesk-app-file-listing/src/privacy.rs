//! Conservative name-based withholding for unattended reads.
use std::path::Path;
/// Words that make a name say the file holds something private, wherever in
/// the name they stand.
const PRIVATE_WORDS: [&str; 13] = [
    "secret",
    "password",
    "passwd",
    "passphrase",
    "credential",
    "private_key",
    "private-key",
    "privatekey",
    "apikey",
    "api_key",
    "api-key",
    "keystore",
    "id_rsa",
];
const PRIVATE_KEY_NAMES: [&str; 4] = ["id_dsa", "id_ecdsa", "id_ed25519", "id_xmss"];
const PRIVATE_SUFFIXES: [&str; 15] = [
    "pem", "key", "jks", "p12", "pfx", "pkcs12", "kdbx", "gpg", "pgp", "asc", "ppk", "crt", "cer",
    "der", "csr",
];
const PRIVATE_NAMES: [&str; 10] = [
    ".netrc",
    ".pgpass",
    ".htpasswd",
    ".my.cnf",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".dockercfg",
    "shadow",
    "wallet.dat",
];
const PRIVATE_DIRECTORIES: [&str; 9] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".password-store",
    "secrets",
    "credentials",
    "keys",
    "private",
];

/// Returns true if unattended reads must skip this file based on its name. Normally file types are
/// sniffed from bytes, but name-only withholding applies here because a false positive only drops
/// an unneeded preview whereas a false negative could render a private key in a thumbnail grid.
pub fn withheld(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if name.is_empty() {
        return false;
    }
    if path.parent().is_some_and(|parent| {
        parent.ancestors().filter_map(Path::file_name).any(|name| {
            PRIVATE_DIRECTORIES.contains(&name.to_string_lossy().to_lowercase().as_str())
        })
    }) {
        return true;
    }
    if PRIVATE_NAMES.contains(&name.as_str()) || name == ".env" || name.starts_with(".env.") {
        return true;
    }
    if PRIVATE_KEY_NAMES.contains(&name.as_str()) {
        return true;
    }
    if PRIVATE_WORDS.iter().any(|word| name.contains(word)) {
        return true;
    }
    name.rsplit_once('.')
        .is_some_and(|(stem, suffix)| !stem.is_empty() && PRIVATE_SUFFIXES.contains(&suffix))
}
