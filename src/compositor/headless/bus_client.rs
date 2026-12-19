//! A D-Bus client for tests: method calls, the signals a test subscribed to,
//! and the owners of the names it watches.
//!
//! It is a plain [`Connection`] with the bookkeeping a test wants around it.
//! Every message that arrives is sorted as it is read: a reply is kept for
//! the call it answers, a signal is kept in arrival order until the test
//! takes it, and a `NameOwnerChanged` for a watched name moves that name's
//! owner. Nothing here waits on a clock the harness moves. A blocking call
//! waits only under the test's real-time hang guard, which decides no
//! outcome; a test whose answer needs something else to run in the meantime
//! — a headless session's broker turns — sends with [`BusClient::begin_call`]
//! and polls [`BusClient::poll_reply`] from its own wait.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    time::Duration,
};

use anyhow::Result;

use crate::dbus::{Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};

/// How long a blocking call, signal or owner wait may take before the test is
/// declared hung. A guard, never an outcome: every wait here is for a peer on
/// the same machine answering deterministically.
const HANG_GUARD: Duration = Duration::from_secs(120);

const STEP: Duration = Duration::from_millis(10);

pub struct BusClient {
    connection: Connection,
    replies: BTreeMap<u32, Message>,
    signals: VecDeque<Message>,
    calls: VecDeque<Message>,
    owners: BTreeMap<String, Option<String>>,
    /// Watched names whose first owner answer has not arrived yet, by the
    /// serial of the `GetNameOwner` asking.
    owner_questions: BTreeMap<u32, String>,
    rules: BTreeSet<String>,
}

impl BusClient {
    pub(super) fn over_connection(connection: Connection) -> Self {
        Self {
            connection,
            replies: BTreeMap::new(),
            signals: VecDeque::new(),
            calls: VecDeque::new(),
            owners: BTreeMap::new(),
            owner_questions: BTreeMap::new(),
            rules: BTreeSet::new(),
        }
    }

    /// The actual daemon name reported by a remote client's ready receipt.
    /// This is convenient addressing data, never authenticated process data.
    pub(super) fn remote_unique_name(&mut self, name: String) {
        assert!(self.connection.unique_name.is_empty());
        self.connection.unique_name = name;
    }

    pub fn connect(socket: &Path) -> Self {
        // SAFETY: getuid always succeeds and reads nothing outside the caller.
        let uid = unsafe { libc::getuid() };
        let connection = Connection::open(socket, uid).unwrap_or_else(|error| {
            panic!(
                "connect a test client to the bus at {}: {error:#}",
                socket.display()
            )
        });
        Self::over_connection(connection)
    }

    pub fn unique_name(&self) -> &str {
        self.connection.unique_name()
    }

    pub fn send(&mut self, message: Message) -> u32 {
        let serial = self
            .connection
            .send(message)
            .unwrap_or_else(|error| panic!("queue a test client's message: {error:#}"));
        self.connection
            .flush()
            .unwrap_or_else(|error| panic!("send a test client's message: {error:#}"));
        serial
    }

    pub fn begin_call(&mut self, call: Message) -> u32 {
        assert_eq!(
            call.kind,
            MessageKind::MethodCall,
            "only a call has a reply"
        );
        self.send(call)
    }

    pub fn poll_reply(&mut self, serial: u32) -> Option<Result<Message>> {
        self.pump();
        let reply = self.replies.remove(&serial)?;
        Some(if reply.kind == MessageKind::Error {
            let detail = reply.body.first().and_then(Value::as_str).unwrap_or("");
            Err(anyhow::anyhow!(
                "{}: {detail}",
                reply
                    .error_name
                    .as_deref()
                    .unwrap_or("an unnamed D-Bus error")
            ))
        } else {
            Ok(reply)
        })
    }

    pub fn call(&mut self, call: Message) -> Result<Message> {
        let serial = self.begin_call(call);
        self.wait("a D-Bus reply", |client| client.poll_reply(serial))
    }

    pub fn call_ok(&mut self, call: Message) -> Vec<Value> {
        let member = call.member.clone().unwrap_or_default();
        self.call(call)
            .unwrap_or_else(|error| panic!("the D-Bus call {member} failed: {error:#}"))
            .body
    }

    pub fn subscribe(&mut self, rule: &str) {
        if !self.rules.insert(rule.to_owned()) {
            return;
        }
        self.call_ok(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "AddMatch")
                .with_body(vec![Value::Str(rule.to_owned())]),
        );
    }

    pub fn signals(&mut self) -> Vec<Message> {
        self.pump();
        self.signals.iter().cloned().collect()
    }

    pub fn take_signals(&mut self, matches: impl Fn(&Message) -> bool) -> Vec<Message> {
        self.pump();
        let (taken, kept): (Vec<Message>, Vec<Message>) = std::mem::take(&mut self.signals)
            .into_iter()
            .partition(|signal| matches(signal));
        self.signals = kept.into();
        taken
    }

    pub fn wait_for_signal(&mut self, what: &str, matches: impl Fn(&Message) -> bool) -> Message {
        self.wait(what, |client| {
            client.pump();
            let index = client.signals.iter().position(&matches)?;
            client.signals.remove(index)
        })
    }

    pub fn take_calls(&mut self) -> Vec<Message> {
        self.pump();
        self.calls.drain(..).collect()
    }

    pub fn watch_name(&mut self, name: &str) {
        if self.owners.contains_key(name) || self.owner_questions.values().any(|n| n == name) {
            return;
        }
        self.subscribe(&format!(
            "type='signal',sender='{BUS_SERVICE}',interface='{BUS_INTERFACE}',\
             member='NameOwnerChanged',arg0='{name}'"
        ));
        let serial = self.send(
            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner")
                .with_body(vec![Value::Str(name.to_owned())]),
        );
        self.owner_questions.insert(serial, name.to_owned());
    }

    /// Who owns a watched name, as last reported: `None` while the first
    /// answer is outstanding, `Some(None)` for a name nobody owns.
    pub fn owner(&mut self, name: &str) -> Option<Option<String>> {
        self.pump();
        self.owners.get(name).cloned()
    }

    pub fn wait_for_owner(&mut self, name: &str, present: bool) -> Option<String> {
        self.watch_name(name);
        let what = if present {
            format!("{name} to be owned")
        } else {
            format!("{name} to be released")
        };
        self.wait(&what, |client| match client.owner(name) {
            Some(owner) if owner.is_some() == present => Some(owner),
            _ => None,
        })
    }

    pub fn pump(&mut self) {
        self.connection
            .flush()
            .unwrap_or_else(|error| panic!("write to the test client's bus: {error:#}"));
        loop {
            let arrived = self
                .connection
                .receive()
                .unwrap_or_else(|error| panic!("read the test client's bus: {error:#}"));
            if arrived.is_empty() {
                return;
            }
            for message in arrived {
                self.sort(message);
            }
        }
    }

    fn sort(&mut self, message: Message) {
        match message.kind {
            MessageKind::MethodReturn | MessageKind::Error => {
                let Some(serial) = message.reply_serial else {
                    return;
                };
                if let Some(name) = self.owner_questions.remove(&serial) {
                    let owner = (message.kind == MessageKind::MethodReturn)
                        .then(|| message.body.first().and_then(Value::as_str))
                        .flatten()
                        .map(ToOwned::to_owned);
                    // A change reported while the question was out is newer
                    // than its answer.
                    self.owners.entry(name).or_insert(owner);
                } else {
                    self.replies.insert(serial, message);
                }
            }
            MessageKind::Signal => {
                if message.sender.as_deref() == Some(BUS_SERVICE)
                    && message.is(BUS_INTERFACE, "NameOwnerChanged")
                {
                    if let [Value::Str(name), _, Value::Str(owner)] = message.body.as_slice() {
                        let watched = self.owners.contains_key(name)
                            || self.owner_questions.values().any(|asked| asked == name);
                        if watched {
                            self.owners
                                .insert(name.clone(), (!owner.is_empty()).then(|| owner.clone()));
                        }
                    }
                }
                self.signals.push_back(message);
            }
            MessageKind::MethodCall => self.calls.push_back(message),
        }
    }

    fn wait<T>(&mut self, what: &str, mut ready: impl FnMut(&mut Self) -> Option<T>) -> T {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            if let Some(answer) = ready(self) {
                return answer;
            }
            if self.connection.is_closed() {
                panic!("the bus closed the test client's connection while it waited for {what}");
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "a test client hung waiting for {what}\n{}",
                crate::clock::harness::watchdog_report()
            );
            self.connection.wait(Some(STEP));
        }
    }
}

/// Standard org.freedesktop.Notifications.Notify call like notify-send (no icon, actions, or
/// hints); expire_timeout is in ms (0 never expires, -1 is server choice).
pub fn notify(app: &str, replaces: u32, summary: &str, body: &str, expire_timeout: i32) -> Message {
    Message::call(
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
    )
    .with_body(vec![
        Value::Str(app.to_owned()),
        Value::Uint32(replaces),
        Value::Str(String::new()),
        Value::Str(summary.to_owned()),
        Value::Str(body.to_owned()),
        Value::strings(Vec::new()),
        Value::Array {
            element: "{sv}".to_owned(),
            items: Vec::new(),
        },
        Value::Int32(expire_timeout),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unconnected_client() -> (BusClient, std::os::unix::net::UnixStream) {
        let (stream, bus) = std::os::unix::net::UnixStream::pair().unwrap();
        let connection = Connection::from_peer(stream).unwrap();
        let client = BusClient {
            connection,
            replies: BTreeMap::new(),
            signals: VecDeque::new(),
            calls: VecDeque::new(),
            owners: BTreeMap::new(),
            owner_questions: BTreeMap::new(),
            rules: BTreeSet::new(),
        };
        (client, bus)
    }

    #[test]
    fn arriving_messages_are_sorted_by_what_they_answer() {
        let (mut client, _bus) = unconnected_client();
        let mut call = Message::call("org.example", "/", "org.example.Thing", "Do");
        call.serial = 4;
        client.sort(Message::reply_to(&call, vec![Value::Uint32(9)]));
        let mut first = Message::signal("/", "org.example.Thing", "First");
        first.sender = Some(":1.3".to_owned());
        let second = Message::signal("/", "org.example.Thing", "Second");
        client.sort(first);
        client.sort(second);
        let mut asked = Message::call(":1.1", "/", "org.example.Thing", "Ask");
        asked.serial = 2;
        client.sort(asked);
        assert_eq!(
            client.replies.get(&4).map(|reply| reply.body.clone()),
            Some(vec![Value::Uint32(9)])
        );
        assert!(!client.replies.contains_key(&5));
        let members = |signals: &VecDeque<Message>| {
            signals
                .iter()
                .map(|signal| signal.member.clone().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(members(&client.signals), ["First", "Second"]);
        assert_eq!(client.calls.len(), 1);
    }

    /// A watched name follows its ownership changes, and an answer to the
    /// first question never overwrites a change reported after it was asked.
    #[test]
    fn a_watched_name_follows_its_owner() {
        let (mut client, _bus) = unconnected_client();
        client
            .owner_questions
            .insert(7, "org.example.Service".to_owned());
        let changed = |old: &str, new: &str| {
            let mut signal = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged")
                .with_body(vec![
                    Value::Str("org.example.Service".to_owned()),
                    Value::Str(old.to_owned()),
                    Value::Str(new.to_owned()),
                ]);
            signal.sender = Some(BUS_SERVICE.to_owned());
            signal
        };
        client.sort(changed("", ":1.8"));
        let mut question = Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "GetNameOwner");
        question.serial = 7;
        client.sort(Message::error_to(
            &question,
            "org.freedesktop.DBus.Error.NameHasNoOwner",
            "no owner",
        ));
        assert_eq!(
            client.owners.get("org.example.Service"),
            Some(&Some(":1.8".to_owned()))
        );
        client.sort(changed(":1.8", ""));
        assert_eq!(client.owners.get("org.example.Service"), Some(&None));
    }
}
