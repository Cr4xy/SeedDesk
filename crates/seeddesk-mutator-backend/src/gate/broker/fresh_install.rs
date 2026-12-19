//! The fresh-install diagnostic's argv contract. Arguments reach Python as
//! separate words, never through make expansion or a shell.

use serde::{Deserialize, Serialize};

pub const FRESH_INSTALL_ARGUMENTS_MAX_WORDS: usize = 64;
pub const FRESH_INSTALL_ARGUMENTS_MAX_BYTES: usize = 4096;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FreshInstallArguments(Vec<String>);

impl FreshInstallArguments {
    pub fn parse(arguments: Vec<String>) -> Option<Self> {
        // Python judges the complete CLI. The broker bounds the request and
        // prevents a client from skipping pool admission or invoking cleanup.
        (!arguments.is_empty()
            && arguments.len() <= FRESH_INSTALL_ARGUMENTS_MAX_WORDS
            && arguments.iter().map(|word| word.len() + 1).sum::<usize>()
                <= FRESH_INSTALL_ARGUMENTS_MAX_BYTES
            && arguments.iter().all(|word| {
                !word.contains('\0')
                    && word.split('=').next() != Some("--admitted")
                    && word.split('=').next() != Some("--clean-stopped")
            }))
        .then_some(Self(arguments))
    }

    pub fn argv(&self) -> Vec<String> {
        let mut argv = vec![
            "-B".to_owned(),
            "tools/fresh-install/fresh_install.py".to_owned(),
        ];
        argv.extend(self.0.clone());
        argv
    }

    pub fn words(&self) -> &[String] {
        &self.0
    }
}
