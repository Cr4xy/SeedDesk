//! Embedded component-owned UTF-8 catalogs. Callers select explicit message
//! keys; user text, paths, identifiers and external diagnostics are opaque data.
use crate::Language;
use serde::{
    de::{MapAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::OnceLock,
};

const MESSAGE_BYTES: usize = 16384;
const ARGUMENT_BYTES: usize = 4096;
const MESSAGE_DEPTH: usize = 16;

#[derive(Deserialize)]
#[serde(untagged)]
enum Message {
    Text(String),
    Plural(UniqueMap<String>),
}
// Serde maps silently overwrite duplicate keys; reject duplicates during deserialization.
struct UniqueMap<T>(BTreeMap<String, T>);
impl<'de, T: Deserialize<'de>> Deserialize<'de> for UniqueMap<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MapVisitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for MapVisitor<T> {
            type Value = UniqueMap<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with unique message keys")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut map = BTreeMap::new();
                while let Some((key, value)) = access.next_entry::<String, T>()? {
                    if map.insert(key.clone(), value).is_some() {
                        return Err(serde::de::Error::custom(format!("duplicate key: {key}")));
                    }
                }
                Ok(UniqueMap(map))
            }
        }
        deserializer.deserialize_map(MapVisitor(std::marker::PhantomData))
    }
}
type Messages = BTreeMap<String, Message>;
struct Catalogs {
    english: Messages,
    german: Messages,
}

/// The keys of the catalog source `english` that `translation` does not translate, for the owning
/// tests of a component whose every language is complete. The sources are handed in because a
/// release build's [`Catalog`] holds none of its added languages.
pub fn untranslated(english: &str, translation: &str) -> Result<Vec<String>, String> {
    let keys = |source| {
        serde_json::from_str::<UniqueMap<Message>>(source)
            .map(|map| map.0.into_keys())
            .map_err(|error| error.to_string())
    };
    let translated: std::collections::BTreeSet<String> = keys(translation)?.collect();
    Ok(keys(english)?
        .filter(|key| !translated.contains(key))
        .collect())
}

/// Keys are code-selected (never from display text) and values are strings or CLDR plural templates
/// with {name}; EN/DE cover every key while added languages fall back to English.
/// Run validate in owning tests; a bad catalog stays retained as an error and is never reparsed or
/// silently replaced.
pub struct Catalog {
    component: &'static str,
    english: &'static str,
    german: &'static str,
    translations: &'static [(&'static str, &'static str)],
    parsed: OnceLock<Result<Catalogs, String>>,
    // A process parses only the added languages it displays.
    added: [OnceLock<Result<Messages, String>>; Language::ALL.len()],
}
impl Catalog {
    pub const fn new(component: &'static str, english: &'static str, german: &'static str) -> Self {
        Self {
            component,
            english,
            german,
            translations: &[],
            parsed: OnceLock::new(),
            added: [const { OnceLock::new() }; Language::ALL.len()],
        }
    }
    /// The component's catalogs for languages other than English and
    /// German, each named by its language's tag.
    pub const fn with_translations(
        mut self,
        translations: &'static [(&'static str, &'static str)],
    ) -> Self {
        self.translations = translations;
        self
    }
    pub const fn component(&self) -> &'static str {
        self.component
    }
    /// The languages other than English and German this catalog translates.
    pub fn translated(&self) -> impl Iterator<Item = Language> + '_ {
        self.translations
            .iter()
            .filter_map(|(tag, _)| Language::from_tag(tag))
    }

    /// Check JSON, duplicate and empty keys, coverage, kinds, nonempty bounded
    /// values, balanced named placeholders and their parity, and plural forms,
    /// for English, German and every added translation.
    pub fn validate(&self) -> Result<(), String> {
        self.parsed()?;
        for (index, (tag, _)) in self.translations.iter().enumerate() {
            match Language::from_tag(tag) {
                Some(language)
                    if !language.complete()
                        && !self.translations[..index].iter().any(|(t, _)| t == tag) =>
                {
                    // shared_translation! expands to empty in release builds because translations
                    // load at runtime.
                    if !self.translations[index].1.is_empty() {
                        self.added(language)?;
                    }
                }
                _ => {
                    return Err(format!(
                        "{}: {tag} is not an added language, or is declared twice",
                        self.component
                    ))
                }
            }
        }
        Ok(())
    }

    // Interactive legacy lookups prepare only the requested language. Full
    // validation belongs in the owning tests, so unused catalogs stay unparsed.
    fn prepare(&self, language: Language) -> Result<(), String> {
        self.parsed()?;
        if !language.complete() {
            self.added(language)?;
        }
        Ok(())
    }

    fn parsed(&self) -> Result<&Catalogs, String> {
        self.parsed
            .get_or_init(|| {
                let parse = |source| {
                    serde_json::from_str::<UniqueMap<Message>>(source)
                        .map(|map| map.0)
                        .map_err(|error| error.to_string())
                };
                let catalogs = (|| {
                    if self.component.trim().is_empty() {
                        return Err("Empty component name".into());
                    }
                    let catalogs = Catalogs {
                        english: parse(self.english)?,
                        german: parse(self.german)?,
                    };
                    validate(&catalogs)?;
                    Ok(catalogs)
                })();
                catalogs.map_err(|error: String| format!("{}: {error}", self.component))
            })
            .as_ref()
            .map_err(Clone::clone)
    }
    fn added(&self, language: Language) -> Result<Option<&Messages>, String> {
        let Some((_, source)) = self
            .translations
            .iter()
            .find(|(tag, _)| *tag == language.tag())
        else {
            return Ok(None);
        };
        let english = &self.parsed()?.english;
        self.added[language.index()]
            .get_or_init(|| {
                if source.is_empty() {
                    return Ok(shared::translation(self.component, language)
                        .map(|source| shared::fitting(english, &source, language))
                        .unwrap_or_default());
                }
                serde_json::from_str::<UniqueMap<Message>>(source)
                    .map(|map| map.0)
                    .map_err(|error| error.to_string())
                    .and_then(|added| validate_added(english, &added, language).map(|()| added))
                    .map_err(|error| format!("{} ({}): {error}", self.component, language.tag()))
            })
            .as_ref()
            .map(Some)
            .map_err(Clone::clone)
    }
    /// The message and the language it is written in: an added language's
    /// missing message is the English one, rendered with English plural rules.
    fn message(&self, language: Language, key: &str) -> Result<(&Message, Language), String> {
        let catalogs = self.parsed()?;
        let found = match language {
            Language::English => catalogs.english.get(key).map(|m| (m, language)),
            Language::German => catalogs.german.get(key).map(|m| (m, language)),
            added => self
                .added(added)?
                .and_then(|messages| messages.get(key))
                .map(|m| (m, added))
                .or_else(|| catalogs.english.get(key).map(|m| (m, Language::English))),
        };
        found.ok_or_else(|| format!("{}: Unknown message key: {key}", self.component))
    }
    /// Look up plain static text. Templates must use `format` or `plural` so
    /// untranslated placeholder syntax can never accidentally reach the UI.
    pub fn text(&self, language: Language, key: &str) -> Result<&str, String> {
        match self.message(language, key)?.0 {
            Message::Text(value) if !value.contains('{') => Ok(value),
            _ => Err(format!(
                "{}: Message requires formatting: {key}",
                self.component
            )),
        }
    }
    /// Convenience for literal keys in a static component catalog. A missing
    /// key or a template is a programming error, diagnosed with component/key.
    pub fn static_text(&'static self, language: Language, key: &str) -> &'static str {
        self.text(language, key)
            .unwrap_or_else(|error| panic!("{error}"))
    }
    /// The text `english` names, or `english` itself where this catalog has
    /// none: for a component whose English keys are their own fallback, such
    /// as the desktop's. An unreadable catalog is a programming error.
    pub fn text_or_key<'a>(&'static self, language: Language, english: &'a str) -> &'a str {
        self.prepare(language)
            .unwrap_or_else(|error| panic!("{error}"));
        match self.message(language, english) {
            Ok((Message::Text(value), _)) => value.as_str(),
            _ => english,
        }
    }
    /// Values are inserted once verbatim (braces/message-like text are never parsed or translated);
    /// used values cap at 4096 bytes and output at 16384 bytes.
    /// Errors never truncate data—display oversized external details separately from the owned
    /// heading.
    pub fn format(
        &self,
        language: Language,
        key: &str,
        arguments: &[(&str, &str)],
        count: Option<u64>,
    ) -> Result<String, String> {
        let (message, written) = self.message(language, key)?;
        render(message, written, arguments, count)
            .map_err(|error| format!("{}: {key}: {error}", self.component))
    }
    /// Selects the ICU cardinal form using count; supply a pre-formatted named count argument
    /// explicitly when a template displays it.
    /// Unused arguments are allowed so singular templates may omit plural placeholders (parity is
    /// checked per language).
    pub fn plural(
        &self,
        language: Language,
        key: &str,
        count: u64,
        arguments: &[(&str, &str)],
    ) -> Result<String, String> {
        let (message, written) = self.message(language, key)?;
        if !matches!(message, Message::Plural(_)) {
            return Err(format!("{}: Message is not plural: {key}", self.component));
        }
        render(message, written, arguments, Some(count))
            .map_err(|error| format!("{}: {key}: {error}", self.component))
    }
}

/// Retained UI message storing identity and bounded opaque arguments (never catalog keys) to render
/// in the active language when shown.
/// Keep arbitrary external detail separate beside the owned heading so byte limits cannot truncate
/// it or reject display.
#[derive(Clone)]
pub struct OwnedMessage(Box<OwnedMessageInner>);

#[derive(Clone)]
struct OwnedMessageInner {
    catalog: &'static Catalog,
    key: &'static str,
    arguments: Vec<(String, Argument)>,
    count: Option<u64>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Argument {
    Opaque(String),
    Message(OwnedMessage),
}
impl OwnedMessage {
    /// Static component identity for diagnostics that must not expose arguments.
    pub fn component(&self) -> &'static str {
        self.0.catalog.component()
    }
    /// Explicit static catalog key; no user or external argument content.
    pub fn key(&self) -> &'static str {
        self.0.key
    }
    pub fn new(
        catalog: &'static Catalog,
        key: &'static str,
        arguments: &[(&str, &str)],
        count: Option<u64>,
    ) -> Self {
        Self(Box::new(OwnedMessageInner {
            catalog,
            key,
            arguments: arguments
                .iter()
                .map(|(name, value)| ((*name).to_owned(), Argument::Opaque((*value).to_owned())))
                .collect(),
            count,
        }))
    }
    /// Adds an OwnedMessage as a named argument rendered in its outer context's language; opaque
    /// string arguments are never interpreted as messages.
    /// As with plain arguments, duplicate used names error when rendered.
    pub fn with_message_argument(mut self, name: &str, source: OwnedMessage) -> Self {
        self.0
            .arguments
            .push((name.to_owned(), Argument::Message(source)));
        self
    }
    /// Detach identity and opaque arguments from this component's renderer.
    /// Service handoffs retain descriptors without borrowing a UI catalog.
    pub fn unbound(&self) -> crate::message_value::MessageValue {
        let args: Vec<_> = self
            .0
            .arguments
            .iter()
            .filter_map(|(name, value)| match value {
                Argument::Opaque(text) => Some((name.as_str(), text.as_str())),
                Argument::Message(_) => None,
            })
            .collect();
        let mut result = crate::message_value::MessageValue::template(self.0.key, &args);
        for (name, value) in &self.0.arguments {
            if let Argument::Message(message) = value {
                result = result.with_message_argument(name.clone(), message.unbound());
            }
        }
        result.count = self.0.count;
        result
    }
    /// Explicit rendering, using the catalog's normal argument and size checks.
    /// At most sixteen message levels, including the outer context, are allowed.
    /// A rendered source is subject to the same argument limit as opaque text.
    pub fn render(&self, language: Language) -> Result<String, String> {
        self.render_at(language, 0)
    }
    /// Counts Self header, boxed bodies, vector/string capacities, and nested messages; excludes
    /// static catalog/key storage, allocator metadata/rounding, and render temporaries.
    /// Arithmetic saturates, and trees deeper than the 16-level render contract conservatively
    /// report usize::MAX.
    pub fn retained_bytes(&self) -> usize {
        let heap = self.retained_heap_at(0);
        if heap == usize::MAX {
            usize::MAX
        } else {
            std::mem::size_of::<Self>().saturating_add(heap)
        }
    }
    fn retained_heap_at(&self, depth: usize) -> usize {
        if depth >= MESSAGE_DEPTH {
            return usize::MAX;
        }
        let mut bytes = std::mem::size_of::<OwnedMessageInner>().saturating_add(
            self.0
                .arguments
                .capacity()
                .saturating_mul(std::mem::size_of::<(String, Argument)>()),
        );
        for (name, argument) in &self.0.arguments {
            bytes = bytes.saturating_add(name.capacity());
            bytes = bytes.saturating_add(match argument {
                Argument::Opaque(value) => value.capacity(),
                Argument::Message(source) => source.retained_heap_at(depth + 1),
            });
        }
        bytes
    }
    fn render_at(&self, language: Language, depth: usize) -> Result<String, String> {
        if depth >= MESSAGE_DEPTH {
            return Err(format!(
                "{}: {}: Message nesting is too deep",
                self.0.catalog.component, self.0.key
            ));
        }
        let rendered: Vec<(&str, Cow<'_, str>)> = self
            .0
            .arguments
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    Argument::Opaque(value) => Cow::Borrowed(value.as_str()),
                    Argument::Message(message) => {
                        Cow::Owned(message.render_at(language, depth + 1)?)
                    }
                };
                Ok((name.as_str(), value))
            })
            .collect::<Result<_, String>>()?;
        let arguments: Vec<_> = rendered
            .iter()
            .map(|(name, value)| (*name, value.as_ref()))
            .collect();
        self.0
            .catalog
            .format(language, self.0.key, &arguments, self.0.count)
    }
}
impl PartialEq for OwnedMessage {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0.catalog, other.0.catalog)
            && self.0.key == other.0.key
            && self.0.arguments == other.0.arguments
            && self.0.count == other.0.count
    }
}
impl Eq for OwnedMessage {}
impl fmt::Debug for OwnedMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedMessage")
            .field("component", &self.0.catalog.component)
            .field("key", &self.0.key)
            .field("arguments", &self.0.arguments)
            .field("count", &self.0.count)
            .finish()
    }
}

fn placeholders(pattern: &str) -> Result<BTreeSet<&str>, String> {
    if pattern.trim().is_empty() {
        return Err("Empty message value".into());
    }
    if pattern.len() > MESSAGE_BYTES {
        return Err("Message is too long".into());
    }
    let mut names = BTreeSet::new();
    let mut rest = pattern;
    while let Some(start) = rest.find(['{', '}']) {
        if rest.as_bytes()[start] == b'}' {
            return Err("Unmatched message brace".into());
        }
        let end = rest[start + 1..]
            .find('}')
            .ok_or("Unclosed message placeholder")?
            + start
            + 1;
        let name = &rest[start + 1..end];
        let mut bytes = name.bytes();
        if !bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("Invalid named message placeholder".into());
        }
        names.insert(name);
        rest = &rest[end + 1..];
    }
    Ok(names)
}
fn validate(catalogs: &Catalogs) -> Result<(), String> {
    if catalogs.english.is_empty() {
        return Err("Empty catalog".into());
    }
    if !catalogs.english.keys().eq(catalogs.german.keys()) {
        return Err("Message key coverage differs".into());
    }
    for (key, english) in &catalogs.english {
        let check = || -> Result<(), String> {
            if key.trim().is_empty() {
                return Err("Empty message key".into());
            }
            match (english, &catalogs.german[key]) {
                (Message::Text(a), Message::Text(b)) => {
                    if placeholders(a)? != placeholders(b)? {
                        return Err("Message placeholders differ".into());
                    }
                }
                (Message::Plural(a), Message::Plural(b)) => {
                    let a = &a.0;
                    let b = &b.0;
                    // Both supported languages use exactly these cardinal
                    // categories for the unsigned integral count API.
                    if a.keys().map(String::as_str).collect::<Vec<_>>() != ["one", "other"]
                        || !a.keys().eq(b.keys())
                    {
                        return Err("Plural forms must be one and other in both languages".into());
                    }
                    for (form, text) in a {
                        if placeholders(text)? != placeholders(&b[form])? {
                            return Err(format!("Plural placeholders differ: {form}"));
                        }
                    }
                }
                _ => return Err("Message kind differs".into()),
            }
            Ok(())
        };
        check().map_err(|error| format!("{key}: {error}"))?;
    }
    Ok(())
}
/// An added language's catalog: a subset of the English keys, each of the same
/// kind, with the English placeholders and exactly the language's plural forms.
fn validate_added(english: &Messages, added: &Messages, language: Language) -> Result<(), String> {
    if added.is_empty() {
        return Err("Empty catalog".into());
    }
    for (key, message) in added {
        fits(english, key, message, language).map_err(|error| format!("{key}: {error}"))?;
    }
    Ok(())
}
fn fits(
    english: &Messages,
    key: &str,
    message: &Message,
    language: Language,
) -> Result<(), String> {
    let source = english
        .get(key)
        .ok_or("Message key is not in the English catalog")?;
    match (source, message) {
        (Message::Text(a), Message::Text(b)) => {
            if placeholders(a)? != placeholders(b)? {
                return Err("Message placeholders differ".into());
            }
        }
        (Message::Plural(a), Message::Plural(b)) => {
            if !b
                .0
                .keys()
                .map(String::as_str)
                .eq(sorted(language.plural_forms()))
            {
                return Err(format!(
                    "Plural forms must be {}",
                    language.plural_forms().join(", ")
                ));
            }
            let mut allowed = BTreeSet::new();
            for text in a.0.values() {
                allowed.extend(placeholders(text)?);
            }
            for (form, text) in &b.0 {
                let used = placeholders(text)?;
                if !used.is_subset(&allowed) {
                    return Err(format!("Plural placeholders differ: {form}"));
                }
            }
            if placeholders(&a.0["other"])? != placeholders(&b.0["other"])? {
                return Err("Plural placeholders differ: other".into());
            }
        }
        _ => return Err("Message kind differs".into()),
    }
    Ok(())
}
fn sorted(forms: &'static [&'static str]) -> impl Iterator<Item = &'static str> {
    let mut forms = forms.to_vec();
    forms.sort_unstable();
    forms.into_iter()
}
fn render(
    message: &Message,
    language: Language,
    arguments: &[(&str, &str)],
    count: Option<u64>,
) -> Result<String, String> {
    let pattern = match message {
        Message::Text(text) => text,
        Message::Plural(forms) => forms
            .0
            .get(&crate::plural(
                language,
                count.ok_or("Missing plural count")?,
            ))
            .or_else(|| forms.0.get("other"))
            .ok_or("Missing plural form")?,
    };
    let mut rest = pattern.as_str();
    let mut output = String::new();
    while let Some(start) = rest.find('{') {
        append(&mut output, &rest[..start])?;
        let end = rest[start..]
            .find('}')
            .ok_or("Unclosed message placeholder")?
            + start;
        let name = &rest[start + 1..end];
        let mut values = arguments.iter().filter(|(key, _)| *key == name);
        let value = values
            .next()
            .map(|(_, value)| *value)
            .ok_or("Missing message argument")?;
        if values.next().is_some() {
            return Err("Duplicate message argument".into());
        }
        if value.len() > ARGUMENT_BYTES {
            return Err("Message argument is too long".into());
        }
        append(&mut output, value)?;
        rest = &rest[end + 1..];
    }
    append(&mut output, rest)?;
    Ok(output)
}
fn append(output: &mut String, value: &str) -> Result<(), String> {
    if value.len() > MESSAGE_BYTES.saturating_sub(output.len()) {
        return Err("Message is too long".into());
    }
    output.push_str(value);
    Ok(())
}

/// Shared added-language catalogs (shared_translation!) are embedded in checked builds and read
/// from SeedDesk's runtime directory in release builds; uncovered programs show English and
/// mismatched runtime entries are skipped rather than refused.
/// Format starts with FORMAT plus a {tag: [offset, length]} index line into per-language
/// {component: source} sections, written by scripts/localization_catalogs.py.
pub mod shared {
    use super::{fits, Language, Message, Messages, UniqueMap};
    use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
    use std::{collections::HashMap, fmt, path::PathBuf};

    /// The runtime artifact holding every shared added-language catalog.
    pub const ASSET: &str = "seeddesk-locale-catalogs";
    /// Its name in the runtime data directory.
    pub const INSTALLED: &str = "catalogs.json";
    /// Shared with seeddesk_ui::text_layout::fonts.
    pub const DIRECTORY_ENV: &str = "SEEDDESK_FONT_DIRECTORY";
    pub const FORMAT: &[u8] = b"SeedDesk shared catalogs 2\n";
    const DIRECTORY: &str = "fonts";
    const INDEX_BYTES: u64 = 64 * 1024;
    const SECTION_BYTES: u64 = 16 * 1024 * 1024;
    /// A runtime installed before the file was indexed holds one object of
    /// `{component: {tag: catalog source}}`, read whole.
    const UNINDEXED_BYTES: u64 = 32 * 1024 * 1024;

    fn candidates() -> Vec<PathBuf> {
        if let Some(directory) = std::env::var_os(DIRECTORY_ENV) {
            return vec![PathBuf::from(directory).join(INSTALLED)];
        }
        let mut paths = Vec::new();
        if let Some(parent) = std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(|e| e.parent())
        {
            paths.push(parent.join(ASSET));
            paths.push(parent.join(DIRECTORY).join(INSTALLED));
            if let Some(runtime) = parent.parent() {
                paths.push(runtime.join(DIRECTORY).join(INSTALLED));
            }
        }
        paths
    }

    pub(super) fn translation(component: &str, language: Language) -> Option<String> {
        candidates()
            .into_iter()
            .find_map(|path| read(&path, component, language.tag()))
    }

    /// Read one catalog out of an installed file, reading only the index and
    /// the section of `tag`.
    pub fn read(path: &std::path::Path, component: &str, tag: &str) -> Option<String> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::File::open(path).ok()?;
        let mut head = Vec::new();
        (&mut file)
            .take(FORMAT.len() as u64 + INDEX_BYTES)
            .read_to_end(&mut head)
            .ok()?;
        let Some(indexed) = head.strip_prefix(FORMAT) else {
            let mut bytes = head;
            let left = (UNINDEXED_BYTES + 1).saturating_sub(bytes.len() as u64);
            file.take(left).read_to_end(&mut bytes).ok()?;
            if bytes.len() as u64 > UNINDEXED_BYTES {
                return None;
            }
            return pick(&bytes, component, tag);
        };
        let (index, (offset, length)) = span(indexed, tag)?;
        let start = (FORMAT.len() + index) as u64 + offset;
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut section = Vec::new();
        file.take(length).read_to_end(&mut section).ok()?;
        (section.len() as u64 == length).then_some(())?;
        select(&section, component, None)
    }

    pub fn pick(bytes: &[u8], component: &str, tag: &str) -> Option<String> {
        let Some(indexed) = bytes.strip_prefix(FORMAT) else {
            return select(bytes, component, Some(tag));
        };
        let (index, (offset, length)) = span(indexed, tag)?;
        let start = usize::try_from(offset).ok()?.checked_add(index)?;
        let end = start.checked_add(usize::try_from(length).ok()?)?;
        select(indexed.get(start..end)?, component, None)
    }

    /// Where the sections start after the format line, and the bounded
    /// section of `tag` from there, if the index names one.
    fn span(indexed: &[u8], tag: &str) -> Option<(usize, (u64, u64))> {
        let limit = indexed.len().min(INDEX_BYTES as usize);
        let end = indexed[..limit].iter().position(|byte| *byte == b'\n')?;
        let index: HashMap<String, (u64, u64)> = serde_json::from_slice(&indexed[..end]).ok()?;
        let &(offset, length) = index.get(tag)?;
        (length <= SECTION_BYTES).then_some((end + 1, (offset, length)))
    }

    fn select(bytes: &[u8], key: &str, then: Option<&str>) -> Option<String> {
        let mut deserializer = serde_json::Deserializer::from_slice(bytes);
        Pick { key, then }
            .deserialize(&mut deserializer)
            .ok()
            .flatten()
    }

    pub(super) fn fitting(english: &Messages, source: &str, language: Language) -> Messages {
        let Ok(UniqueMap::<Message>(mut messages)) = serde_json::from_str(source) else {
            return Messages::new();
        };
        messages.retain(|key, message| fits(english, key, message, language).is_ok());
        messages
    }

    /// Selects `key` in an object, then `then` inside it, or the string there.
    struct Pick<'a> {
        key: &'a str,
        then: Option<&'a str>,
    }
    impl<'de> DeserializeSeed<'de> for Pick<'_> {
        type Value = Option<String>;
        fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_map(self)
        }
    }
    impl<'de> Visitor<'de> for Pick<'_> {
        type Value = Option<String>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object of shared catalogs")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
            let mut found = None;
            while let Some(key) = access.next_key::<String>()? {
                if key != self.key || found.is_some() {
                    access.next_value::<IgnoredAny>()?;
                    continue;
                }
                found = match self.then {
                    Some(tag) => access.next_value_seed(Pick {
                        key: tag,
                        then: None,
                    })?,
                    None => Some(access.next_value::<String>()?),
                };
            }
            Ok(found)
        }
    }
}

/// Pass a literal include_str!("...") so non-macro readers can see the catalog file dependency.
#[macro_export]
macro_rules! shared_translation {
    ($source:expr) => {{
        #[cfg(debug_assertions)]
        const SOURCE: &str = $source;
        #[cfg(not(debug_assertions))]
        const SOURCE: &str = "";
        SOURCE
    }};
}

#[cfg(test)]
#[path = "messages_tests.rs"]
mod tests;

mod report;
pub use report::{render_owned, render_parts, MessagePart};
