//! Bidirectional, transitive chat-link ACL (agents cannot self-link, and transitivity avoids
//! relaying). Links are monotonic (immutable `.spawned-by` descent and append-only `.chat-links-v1`
//! sidecars written on drag-in).

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const MAX_PERSON_LINKS: usize = 128;
/// The longest part of the person's message a link keeps, to show the chat
/// at the other end why it was linked.
pub const MAX_LINK_MESSAGE: usize = 4 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonLink {
    pub chat: String,
    /// The newest message the person linked the two chats in, as it was
    /// sent, cut to [`MAX_LINK_MESSAGE`].
    pub message: String,
    pub at_unix_ms: u64,
}

/// Every chat the person linked with one chat, in the order they first did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatLinks {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<PersonLink>,
}

impl ChatLinks {
    pub fn validate(&self, own: &str) -> Result<()> {
        ensure!(
            self.links.len() <= MAX_PERSON_LINKS,
            "a chat links at most {MAX_PERSON_LINKS} chats"
        );
        for (index, link) in self.links.iter().enumerate() {
            ensure!(
                crate::is_chat_identity(&link.chat) && link.chat != own,
                "a link names another chat by its identity"
            );
            ensure!(
                link.message.len() <= MAX_LINK_MESSAGE,
                "a link keeps at most {MAX_LINK_MESSAGE} bytes of the message"
            );
            ensure!(
                self.links[..index]
                    .iter()
                    .all(|other| other.chat != link.chat),
                "a chat is linked once"
            );
        }
        Ok(())
    }

    pub fn get(&self, chat: &str) -> Option<&PersonLink> {
        self.links.iter().find(|link| link.chat == chat)
    }

    /// Links `chats` with `own`; already-linked chats keep their position with updated messages,
    /// and exceeding `MAX_PERSON_LINKS` rejects the whole batch atomically.
    pub fn link(
        &mut self,
        own: &str,
        chats: &[String],
        message: &str,
        at_unix_ms: u64,
    ) -> Result<bool> {
        let message = bounded_message(message);
        let mut next = self.clone();
        let mut changed = false;
        for chat in chats {
            if chat == own || !crate::is_chat_identity(chat) {
                continue;
            }
            match next.links.iter_mut().find(|link| &link.chat == chat) {
                Some(link) => {
                    if link.message != message || link.at_unix_ms != at_unix_ms {
                        link.message.clone_from(&message);
                        link.at_unix_ms = at_unix_ms;
                        changed = true;
                    }
                }
                None => {
                    ensure!(
                        next.links.len() < MAX_PERSON_LINKS,
                        "this chat already links {MAX_PERSON_LINKS} chats"
                    );
                    next.links.push(PersonLink {
                        chat: chat.clone(),
                        message: message.clone(),
                        at_unix_ms,
                    });
                    changed = true;
                }
            }
        }
        *self = next;
        Ok(changed)
    }
}

fn bounded_message(message: &str) -> String {
    if message.len() <= MAX_LINK_MESSAGE {
        return message.to_owned();
    }
    let marker = "…";
    let mut end = MAX_LINK_MESSAGE - marker.len();
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{marker}", &message[..end])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatLink {
    /// The other chat prepared this one.
    Parent,
    /// This chat prepared the other.
    Child,
    Sibling,
    /// The person linked the two, in a message they wrote into `written_in`.
    Person {
        written_in: String,
        message: String,
    },
    /// Nothing links the two chats themselves, but a chain of links joins
    /// them, starting with `via`, a chat this one is linked with.
    Through {
        via: String,
    },
    /// The other side is no chat but the terminal conversation that prepared
    /// this one from the command line ([`message_sender_link`]).
    Terminal,
}

impl ChatLink {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Terminal => "the terminal agent that prepared this chat",
            Self::Parent => "the chat that prepared this one",
            Self::Child => "a chat this one prepared",
            Self::Sibling => "a chat prepared beside this one",
            Self::Person { .. } => "a chat the person linked with this one",
            Self::Through { .. } => "a chat linked with this one through another chat",
        }
    }
}

/// Precedence: descent beats person link (stronger relationship), and any direct link beats a
/// transitive chain.
pub fn link_between(store: &crate::ChatStore, own: &str, other: &str) -> Option<ChatLink> {
    if own == other || !crate::is_chat_identity(other) {
        return None;
    }
    direct_link(store, own, other).or_else(|| linked_through(store, own, other))
}

/// Resolves message sender `from` (including CLI terminal preparer); unlike [`link_between`],
/// nothing writes/asks/waits *to* a terminal, so [`link_between`] never yields
/// [`ChatLink::Terminal`].
pub fn message_sender_link(store: &crate::ChatStore, own: &str, from: &str) -> Option<ChatLink> {
    if store
        .read_chat_terminal_preparer(own)
        .is_some_and(|preparer| preparer.sender == from)
    {
        return Some(ChatLink::Terminal);
    }
    link_between(store, own, from)
}

fn direct_link(store: &crate::ChatStore, own: &str, other: &str) -> Option<ChatLink> {
    let own_parent = store.read_chat_spawned_by(own);
    if own_parent.as_deref() == Some(other) {
        return Some(ChatLink::Parent);
    }
    let other_parent = store.read_chat_spawned_by(other);
    if other_parent.as_deref() == Some(own) {
        return Some(ChatLink::Child);
    }
    if own_parent.is_some() && own_parent == other_parent {
        return Some(ChatLink::Sibling);
    }
    person_link(store, own, other)
}

/// The newest message the person linked `own` and `other` in, written into
/// either of them. A sidecar that cannot be read links nothing.
fn person_link(store: &crate::ChatStore, own: &str, other: &str) -> Option<ChatLink> {
    let mine = store
        .read_chat_links(own)
        .ok()
        .and_then(|links| links.get(other).cloned())
        .map(|link| (own, link));
    let theirs = store
        .read_chat_links(other)
        .ok()
        .and_then(|links| links.get(own).cloned())
        .map(|link| (other, link));
    mine.into_iter()
        .chain(theirs)
        .max_by_key(|(_, link)| link.at_unix_ms)
        .map(|(written_in, link)| ChatLink::Person {
            written_in: written_in.to_owned(),
            message: link.message,
        })
}

/// The chain of links joining `own` with `other`, which nothing links
/// directly: the shortest one, named by the chat this one is linked with that
/// it starts with. A store that cannot be listed joins nothing.
fn linked_through(store: &crate::ChatStore, own: &str, other: &str) -> Option<ChatLink> {
    let graph = LinkGraph::read(store)?;
    let mut reached = BTreeSet::from([own]);
    let mut queue = VecDeque::new();
    for next in graph.neighbours(own) {
        if reached.insert(next) {
            queue.push_back((next, next));
        }
    }
    while let Some((chat, via)) = queue.pop_front() {
        if chat == other {
            return Some(ChatLink::Through {
                via: via.to_owned(),
            });
        }
        for next in graph.neighbours(chat) {
            if reached.insert(next) {
                queue.push_back((next, via));
            }
        }
    }
    None
}

#[derive(Default)]
struct LinkGraph {
    parents: BTreeMap<String, String>,
    children: BTreeMap<String, BTreeSet<String>>,
    /// The chats the person linked with each, recorded in either chat.
    person: BTreeMap<String, BTreeSet<String>>,
}

impl LinkGraph {
    fn read(store: &crate::ChatStore) -> Option<Self> {
        let mut graph = Self::default();
        for chat in store.chats_with_link_records().ok()? {
            if let Some(parent) = store.read_chat_spawned_by(&chat) {
                graph
                    .children
                    .entry(parent.clone())
                    .or_default()
                    .insert(chat.clone());
                graph.parents.insert(chat.clone(), parent);
            }
            for link in store
                .read_chat_links(&chat)
                .map(|links| links.links)
                .unwrap_or_default()
            {
                graph
                    .person
                    .entry(link.chat.clone())
                    .or_default()
                    .insert(chat.clone());
                graph
                    .person
                    .entry(chat.clone())
                    .or_default()
                    .insert(link.chat);
            }
        }
        Some(graph)
    }

    /// The chats `chat` is linked with directly, as [`direct_link`] finds them.
    fn neighbours<'a>(&'a self, chat: &str) -> BTreeSet<&'a str> {
        let mut neighbours = BTreeSet::new();
        if let Some(parent) = self.parents.get(chat) {
            neighbours.insert(parent.as_str());
            if let Some(siblings) = self.children.get(parent) {
                neighbours.extend(siblings.iter().map(String::as_str));
            }
        }
        if let Some(children) = self.children.get(chat) {
            neighbours.extend(children.iter().map(String::as_str));
        }
        if let Some(linked) = self.person.get(chat) {
            neighbours.extend(linked.iter().map(String::as_str));
        }
        neighbours.remove(chat);
        neighbours
    }
}

pub const UNLINKED: &str = "that chat is not linked with this one. A chat can write to \
     and ask the chat that prepared it, the chats it prepared, the chats the same chat \
     prepared, any chat the person linked with it by dragging one into a message they \
     wrote into the other, and every chat linked with one of those in turn";

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccc";
    const D: &str = "dddddddddddddddddddddddddddddddd";

    #[test]
    fn descent_links_parents_children_and_siblings_both_ways() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        store.write_chat_spawned_by(B, A).unwrap();
        store.write_chat_spawned_by(C, A).unwrap();
        assert_eq!(link_between(&store, B, A), Some(ChatLink::Parent));
        assert_eq!(link_between(&store, A, B), Some(ChatLink::Child));
        assert_eq!(link_between(&store, B, C), Some(ChatLink::Sibling));
        assert_eq!(link_between(&store, C, B), Some(ChatLink::Sibling));
        assert_eq!(link_between(&store, A, A), None);
        assert_eq!(link_between(&store, A, D), None);
        assert_eq!(link_between(&store, D, B), None);
        // Two chats nobody prepared are not siblings.
        assert_eq!(link_between(&store, D, "e".repeat(32).as_str()), None);
    }

    #[test]
    fn a_link_the_person_made_holds_both_ways_and_carries_on() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        store
            .create_recorder(&crate::tests_prelude::test_created_record(A, 1))
            .unwrap();
        store
            .create_recorder(&crate::tests_prelude::test_created_record(C, 2))
            .unwrap();
        assert!(store
            .record_person_links(A, &[B.to_owned()], "Propose rough edges to B.", 10)
            .unwrap());
        assert!(!store
            .record_person_links(A, &[B.to_owned()], "Propose rough edges to B.", 10)
            .unwrap());
        store
            .record_person_links(C, &[B.to_owned()], "Talk to B.", 12)
            .unwrap();
        let from_a = ChatLink::Person {
            written_in: A.to_owned(),
            message: "Propose rough edges to B.".to_owned(),
        };
        assert_eq!(link_between(&store, A, B), Some(from_a.clone()));
        assert_eq!(link_between(&store, B, A), Some(from_a));
        assert!(matches!(
            link_between(&store, B, C),
            Some(ChatLink::Person { written_in, .. }) if written_in == C
        ));
        let through_b = Some(ChatLink::Through { via: B.to_owned() });
        assert_eq!(link_between(&store, A, C), through_b);
        assert_eq!(link_between(&store, C, A), through_b);
        assert_eq!(link_between(&store, A, D), None);

        store
            .record_person_links(A, &[B.to_owned()], "B decides.", 20)
            .unwrap();
        assert!(matches!(
            link_between(&store, B, A),
            Some(ChatLink::Person { message, .. }) if message == "B decides."
        ));
    }

    #[test]
    fn chains_of_links_of_every_kind_link_their_ends() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        let [e, f, g, h] = ["e", "f", "1", "2"].map(|digit| digit.repeat(32));
        for (number, identity) in [A, B, C, D, e.as_str(), f.as_str(), g.as_str(), h.as_str()]
            .into_iter()
            .enumerate()
        {
            store
                .create_recorder(&crate::tests_prelude::test_created_record(
                    identity,
                    number as u64 + 1,
                ))
                .unwrap();
        }
        store.write_chat_spawned_by(B, A).unwrap();
        store.write_chat_spawned_by(C, A).unwrap();
        store.write_chat_spawned_by(D, C).unwrap();
        store
            .record_person_links(&e, &[D.to_owned(), f.clone()], "Work with D and F.", 10)
            .unwrap();
        store
            .record_person_links(&g, std::slice::from_ref(&h), "Talk to H.", 11)
            .unwrap();

        let through = |via: &str| {
            Some(ChatLink::Through {
                via: via.to_owned(),
            })
        };
        assert_eq!(link_between(&store, A, D), through(C));
        assert_eq!(link_between(&store, D, A), through(C));
        assert_eq!(link_between(&store, B, D), through(C));
        assert_eq!(link_between(&store, B, &f), through(C));
        assert_eq!(link_between(&store, &f, B), through(&e));
        assert_eq!(link_between(&store, A, &e), through(C));
        assert_eq!(link_between(&store, &e, A), through(D));
        assert_eq!(link_between(&store, B, C), Some(ChatLink::Sibling));
        assert!(matches!(
            link_between(&store, D, &f),
            Some(ChatLink::Through { via }) if via == e
        ));
        for apart in [&g, &h] {
            for chat in [A, B, C, D, &e, &f] {
                assert_eq!(link_between(&store, apart, chat), None);
                assert_eq!(link_between(&store, chat, apart), None);
            }
        }
    }

    #[test]
    fn repeated_link_events_refresh_persisted_context_both_ways() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        for (identity, number) in [(A, 1), (B, 2)] {
            store
                .create_recorder(&crate::tests_prelude::test_created_record(identity, number))
                .unwrap();
        }
        assert!(store
            .record_person_links(A, &[B.to_owned()], "X", 10)
            .unwrap());
        assert!(store
            .record_person_links(B, &[A.to_owned()], "Y", 20)
            .unwrap());
        assert!(store
            .record_person_links(A, &[B.to_owned()], "X", 30)
            .unwrap());
        assert!(!store
            .record_person_links(A, &[B.to_owned()], "X", 30)
            .unwrap());
        let retained = store.read_chat_links(A).unwrap();
        assert_eq!(retained.get(B).unwrap().at_unix_ms, 30);
        let newest = ChatLink::Person {
            written_in: A.to_owned(),
            message: "X".into(),
        };
        assert_eq!(link_between(&store, A, B), Some(newest.clone()));
        assert_eq!(link_between(&store, B, A), Some(newest));

        let prefix = "ü".repeat(MAX_LINK_MESSAGE);
        assert!(store
            .record_person_links(A, &[B.to_owned()], &(prefix.clone() + "first"), 40)
            .unwrap());
        let bounded = store
            .read_chat_links(A)
            .unwrap()
            .get(B)
            .unwrap()
            .message
            .clone();
        assert!(store
            .record_person_links(A, &[B.to_owned()], &(prefix + "second"), 50)
            .unwrap());
        let retained = store.read_chat_links(A).unwrap();
        assert_eq!(retained.get(B).unwrap().message, bounded);
        assert_eq!(retained.get(B).unwrap().at_unix_ms, 50);
    }

    #[test]
    fn links_are_bounded_and_never_name_the_chat_itself() {
        let mut links = ChatLinks::default();
        assert!(!links.link(A, &[A.to_owned()], "x", 1).unwrap());
        assert!(!links.link(A, &["chat 3".to_owned()], "x", 1).unwrap());
        let long = "ü".repeat(MAX_LINK_MESSAGE);
        assert!(links.link(A, &[B.to_owned()], &long, 1).unwrap());
        assert!(links.links[0].message.len() <= MAX_LINK_MESSAGE);
        assert!(links.links[0].message.ends_with('…'));
        links.validate(A).unwrap();
        let many = (0..MAX_PERSON_LINKS)
            .map(|index| format!("{index:032x}"))
            .collect::<Vec<_>>();
        let before = links.clone();
        assert!(links.link(A, &many, "x", 2).is_err());
        assert_eq!(links, before, "a message linking too many chats links none");
    }
}
