use super::limits::PREPARED_OPENING_SEPARATOR;
use crate::{AgentModel, ChatAgent, MAX_PREPARED_FLEET_CHATS, MAX_PREPARED_STARTS};
use serde::{Deserialize, Serialize};

/// Join pieces into one message for single-agent chats so later pieces are not sent as mid-turn
/// corrections; mixed chats defer turns.
pub fn opening_messages(prepared: &[String], mixed: bool) -> Vec<String> {
    if mixed {
        return prepared.to_vec();
    }
    match prepared {
        [] => Vec::new(),
        [single] => vec![single.clone()],
        pieces => vec![pieces.join(PREPARED_OPENING_SEPARATOR)],
    }
}

/// Single-agent chats (`!mixed`) receive the joined opening as one turn, so rejection returns every
/// original piece; mixed chats receive pieces individually and return only unsent ones.
pub fn returned_opening(prepared: &[String], mixed: bool, sent: usize) -> Vec<String> {
    if mixed {
        prepared[sent.min(prepared.len())..].to_vec()
    } else {
        prepared.to_vec()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartsStep {
    Fewer,
    More,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetEntry {
    pub agent: ChatAgent,
    pub chats: usize,
}

/// Models and counts a prepared opening starts: `own > 0` includes this chat, while `own == 0`
/// hands it to the first `also` model on start.
/// All readers must go through `PreparedFleet::sanitized` so hand-written sidecars stay within
/// stepper bounds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedFleet {
    /// 0 delegates the origin chat to the first added model.
    pub own: usize,
    pub also: Vec<FleetEntry>,
}

impl Default for PreparedFleet {
    fn default() -> Self {
        PreparedFleet {
            own: 1,
            also: Vec::new(),
        }
    }
}

impl PreparedFleet {
    pub fn is_default(&self) -> bool {
        *self == PreparedFleet::default()
    }

    pub fn total(&self) -> usize {
        self.also
            .iter()
            .fold(self.own, |total, entry| total.saturating_add(entry.chats))
    }

    pub fn models(&self) -> usize {
        self.also.len().saturating_add(1)
    }

    /// Lists every model and count (`own` first); bridges the fleet model to the prepare-chat
    /// portal, which has no origin chat in its target set.
    pub fn entries(&self, own: ChatAgent) -> Vec<FleetEntry> {
        std::iter::once(FleetEntry {
            agent: own,
            chats: self.own,
        })
        .chain(self.also.iter().copied())
        .collect()
    }

    /// The exact target list a person reads on a trusted prepare-chat card.
    pub fn summary(&self, own: ChatAgent) -> String {
        self.entries(own)
            .into_iter()
            .map(|entry| format!("{} × {}", entry.chats, entry.agent.full_label()))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn room(&self) -> usize {
        MAX_PREPARED_FLEET_CHATS.saturating_sub(self.total())
    }

    pub fn line_chats(&self, line: usize) -> Option<usize> {
        match line.checked_sub(1) {
            None => Some(self.own),
            Some(index) => self.also.get(index).map(|entry| entry.chats),
        }
    }

    pub fn line_agent(&self, line: usize, own: ChatAgent) -> Option<ChatAgent> {
        match line.checked_sub(1) {
            None => Some(own),
            Some(index) => self.also.get(index).map(|entry| entry.agent),
        }
    }

    /// Whether `line`'s stepper can move: line 0 may decrement to 0, added lines are removed below
    /// 1, and increments require both per-model and total fleet cap headroom.
    pub fn step_is_offered(&self, line: usize, step: StartsStep) -> bool {
        let Some(chats) = self.line_chats(line) else {
            return false;
        };
        match step {
            StartsStep::Fewer => line > 0 || chats > 0,
            StartsStep::More => chats < MAX_PREPARED_STARTS && self.room() > 0,
        }
    }

    pub fn step(&mut self, line: usize, step: StartsStep) -> bool {
        if !self.step_is_offered(line, step) {
            return false;
        }
        let Some(index) = line.checked_sub(1) else {
            self.own = match step {
                StartsStep::Fewer => self.own.saturating_sub(1),
                StartsStep::More => self.own.saturating_add(1).min(MAX_PREPARED_STARTS),
            };
            return true;
        };
        let Some(entry) = self.also.get_mut(index) else {
            return false;
        };
        match step {
            StartsStep::Fewer if entry.chats <= 1 => {
                self.also.remove(index);
            }
            StartsStep::Fewer => entry.chats = entry.chats.saturating_sub(1),
            StartsStep::More => {
                entry.chats = entry.chats.saturating_add(1).min(MAX_PREPARED_STARTS);
            }
        }
        true
    }

    pub fn may_add(&self) -> bool {
        self.room() > 0
    }

    /// Adds one chat on `agent` (no-op if at total fleet cap); if `agent` is already
    /// present—including `own`—increments its existing entry instead of adding a duplicate line.
    pub fn add(&mut self, agent: ChatAgent, own: ChatAgent) -> bool {
        if !self.may_add() {
            return false;
        }
        if agent == own {
            return self.step(0, StartsStep::More);
        }
        if let Some(line) = self
            .also
            .iter()
            .position(|entry| entry.agent == agent)
            .map(|index| index.saturating_add(1))
        {
            return self.step(line, StartsStep::More);
        }
        self.also.push(FleetEntry { agent, chats: 1 });
        true
    }

    /// Clamps per-model (`MAX_PREPARED_STARTS`) and total (`MAX_PREPARED_FLEET_CHATS`) caps and
    /// deduplicates `also`.
    /// Drops `also` entries with 0 remaining room, but preserves `own == 0` so an added model can
    /// take over the chat.
    pub fn sanitized(&self) -> PreparedFleet {
        let own = self.own.min(MAX_PREPARED_STARTS);
        let mut room = MAX_PREPARED_FLEET_CHATS.saturating_sub(own);
        let mut also: Vec<FleetEntry> = Vec::new();
        for entry in &self.also {
            let chats = entry.chats.min(MAX_PREPARED_STARTS).min(room);
            if chats == 0 || also.iter().any(|kept| kept.agent == entry.agent) {
                continue;
            }
            room -= chats;
            also.push(FleetEntry {
                agent: entry.agent,
                chats,
            });
        }
        PreparedFleet { own, also }
    }

    /// Include the existing chat in its model's allowance, folding sidecar
    /// rows that name that same model before the ordinary total-cap pass.
    pub fn normalized_for_origin(&self, origin: ChatAgent) -> PreparedFleet {
        let mut own = self.own.max(1);
        let mut also = Vec::new();
        for entry in &self.also {
            if entry.agent == origin {
                own = own.saturating_add(entry.chats);
            } else {
                also.push(*entry);
            }
        }
        PreparedFleet {
            own: own.min(MAX_PREPARED_STARTS),
            also,
        }
        .sanitized()
    }

    /// Resolves the owning model and relative fleet: if `own == 0`, the first `also` entry takes
    /// this chat so the total count stays exact.
    /// Returns `None` when no model is selected, which empty Enter must refuse before sending.
    pub fn with_origin(&self, current: ChatAgent) -> Option<(ChatAgent, PreparedFleet)> {
        let sanitized = self.sanitized();
        if sanitized.own > 0 {
            return Some((current, self.normalized_for_origin(current)));
        }
        let (origin, rest) = sanitized.also.split_first()?;
        Some((
            origin.agent,
            PreparedFleet {
                own: origin.chats,
                also: rest.to_vec(),
            },
        ))
    }

    /// Extra chats to spawn beside the origin chat (`own - 1` then `also`) once the opening itself
    /// is accepted; empty means no extra chats.
    pub fn copies(&self, own: ChatAgent) -> Vec<FleetEntry> {
        let sanitized = self.normalized_for_origin(own);
        let own_copies = sanitized.own.saturating_sub(1);
        (own_copies > 0)
            .then_some(FleetEntry {
                agent: own,
                chats: own_copies,
            })
            .into_iter()
            .chain(sanitized.also)
            .collect()
    }

    /// How the diagnostic record names this fleet: each model and its count,
    /// which is what a keystroke's cost is made of and carries no user text.
    pub fn diagnostic(&self, own: ChatAgent) -> String {
        self.entries(own)
            .into_iter()
            .map(|entry| format!("{}:{}", entry.agent.diagnostic_model(), entry.chats))
            .collect::<Vec<_>>()
            .join(",")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatFleetRecord {
    pub schema: u32,
    pub starts: usize,
    #[serde(default)]
    pub also: Vec<FleetEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartAccount {
    pub model: AgentModel,
    pub account: String,
}

/// Per-model start-account preferences (absent = Auto): applied once at conversation start with
/// fallback to Mutator if paused, signed out, or exhausted (later quota failover is unchanged).
/// Keyed by `AgentModel` rather than line index so the choice follows the model across line moves.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartAccounts {
    pub accounts: Vec<StartAccount>,
}

impl StartAccounts {
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }

    pub fn account(&self, model: AgentModel) -> Option<&str> {
        self.accounts
            .iter()
            .find(|entry| entry.model == model)
            .map(|entry| entry.account.as_str())
    }

    pub fn choose(&mut self, model: AgentModel, account: Option<String>) -> bool {
        if self.account(model) == account.as_deref() {
            return false;
        }
        self.accounts.retain(|entry| entry.model != model);
        if let Some(account) = account {
            self.accounts.push(StartAccount { model, account });
        }
        true
    }

    pub fn only(&self, model: AgentModel) -> StartAccounts {
        StartAccounts {
            accounts: self
                .accounts
                .iter()
                .filter(|entry| entry.model == model)
                .cloned()
                .collect(),
        }
    }

    /// These choices held to what can be acted on: a model whose provider
    /// keeps accounts, named once, on an account identity a list can hold.
    /// A hand-written sidecar is read through this.
    pub fn sanitized(&self) -> StartAccounts {
        let mut accounts: Vec<StartAccount> = Vec::new();
        for entry in &self.accounts {
            if entry
                .model
                .backend()
                .and_then(crate::AccountProvider::of)
                .is_none()
                || !seeddesk_workflow::provider_accounts::valid_account_id(&entry.account)
                || accounts.iter().any(|kept| kept.model == entry.model)
            {
                continue;
            }
            accounts.push(entry.clone());
        }
        StartAccounts { accounts }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatStartAccountsRecord {
    pub schema: u32,
    pub accounts: Vec<StartAccount>,
}

pub fn starts_label(starts: usize) -> String {
    match starts {
        1 => "1 chat".to_owned(),
        starts => format!("{starts} chats"),
    }
}
