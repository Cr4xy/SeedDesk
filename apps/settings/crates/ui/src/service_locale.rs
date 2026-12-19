//! Messages owned by Settings' service pages. Opaque service/user values are
//! named arguments, never catalog keys.
use seeddesk_app_services::regional::{self, Catalog, OwnedMessage};

pub static CATALOG: Catalog = Catalog::new(
    "settings.services",
    include_str!("locales/service_en.json"),
    include_str!("locales/service_de.json"),
)
.with_translations(&[
    (
        "fr",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_fr.json"
        )),
    ),
    (
        "es",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_es.json"
        )),
    ),
    (
        "pt_BR",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_pt_BR.json"
        )),
    ),
    (
        "it",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_it.json"
        )),
    ),
    (
        "nl",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_nl.json"
        )),
    ),
    (
        "pl",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_pl.json"
        )),
    ),
    (
        "ru",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_ru.json"
        )),
    ),
    (
        "uk",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_uk.json"
        )),
    ),
    (
        "tr",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_tr.json"
        )),
    ),
    (
        "zh_CN",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_zh_CN.json"
        )),
    ),
    (
        "ko",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_ko.json"
        )),
    ),
    (
        "ja",
        seeddesk_app_services::regional::shared_translation!(include_str!(
            "locales/service_ja.json"
        )),
    ),
]);

pub fn text(key: &'static str) -> &'static str {
    regional::text(&CATALOG, key)
}

pub fn format(key: &'static str, arguments: &[(&str, &str)]) -> String {
    regional::format_message(&CATALOG, key, arguments, None)
        .expect("validated Settings service message and arguments")
}

pub fn plural(key: &'static str, count: u64, arguments: &[(&str, &str)]) -> String {
    regional::plural_message(&CATALOG, key, count, arguments)
        .expect("validated Settings service plural and arguments")
}

/// Retain the message rather than its language at the time of an operation.
pub fn message(key: &'static str, arguments: &[(&str, &str)]) -> OwnedMessage {
    OwnedMessage::new(&CATALOG, key, arguments, None)
}

pub fn render(message: &OwnedMessage) -> String {
    regional::render_message(message).expect("validated retained Settings service message")
}

/// One retained owned message or opaque service detail. The cache is refreshed
/// with page presentation; the underlying fields and pending operation stay put.
#[derive(Clone, Debug)]
pub struct DeferredText {
    disposition: seeddesk_locale::message_value::RetryDisposition,
    owned: Option<OwnedMessage>,
    details: Vec<String>,
    text: String,
}
impl DeferredText {
    /// Carry opaque detail beside a retained descriptor, without passing it
    /// through the catalog's bounded argument formatter.
    pub fn with_raw_detail(mut self, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        if !detail.is_empty() {
            self.details.push(detail);
            self.refresh();
        }
        self
    }
    pub fn refresh(&mut self) {
        self.text = self.for_language(regional::preferences().language);
    }
    pub fn for_language(&self, language: seeddesk_locale::Language) -> String {
        let mut text = self.heading_for_language(language);
        for detail in &self.details {
            text.push(' ');
            text.push_str(detail);
        }
        text
    }
    /// Project the complete owned heading separately when a bounded form
    /// transports opaque detail through its continuation rows.
    pub fn heading_for_language(&self, language: seeddesk_locale::Language) -> String {
        self.owned.as_ref().map_or_else(
            || self.text.clone(),
            |message| {
                message
                    .render(language)
                    .expect("validated retained service message")
            },
        )
    }
    pub fn raw_details(&self) -> &[String] {
        &self.details
    }
    /// Give an opaque reply an explicit complete owned heading. Existing owned
    /// messages retain their descriptor and independent raw details.
    pub fn with_context(self, key: &'static str) -> Self {
        if self.owned.is_some() {
            self
        } else {
            with_detail(key, self.text)
        }
    }
    pub fn as_str(&self) -> &str {
        &self.text
    }
}
impl Default for DeferredText {
    fn default() -> Self {
        String::new().into()
    }
}
impl From<String> for DeferredText {
    fn from(text: String) -> Self {
        Self {
            disposition: Default::default(),
            owned: None,
            details: Vec::new(),
            text,
        }
    }
}
impl From<&str> for DeferredText {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}
impl From<OwnedMessage> for DeferredText {
    fn from(owned: OwnedMessage) -> Self {
        let text = render(&owned);
        Self {
            disposition: Default::default(),
            owned: Some(owned),
            details: Vec::new(),
            text,
        }
    }
}
impl std::ops::Deref for DeferredText {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl std::fmt::Display for DeferredText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
impl PartialEq for DeferredText {
    fn eq(&self, other: &Self) -> bool {
        self.disposition == other.disposition
            && self.owned == other.owned
            && self.details == other.details
            && (self.owned.is_some() || self.text == other.text)
    }
}
impl Eq for DeferredText {}
#[cfg(any(test, feature = "test-support"))]
impl PartialEq<str> for DeferredText {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}
#[cfg(any(test, feature = "test-support"))]
impl PartialEq<&str> for DeferredText {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}
#[cfg(any(test, feature = "test-support"))]
impl PartialEq<String> for DeferredText {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other
    }
}

pub fn deferred(key: &'static str, arguments: &[(&str, &str)]) -> DeferredText {
    message(key, arguments).into()
}

/// Use a named template for ordinary values and a complete explicit heading
/// with separate raw detail for provider values beyond the catalog's bounds.
pub fn deferred_with_raw_fallback(
    key: &'static str,
    name: &'static str,
    raw: &str,
    heading: &'static str,
) -> DeferredText {
    // Catalog argument contract limit is 4096 UTF-8 bytes.
    if raw.len() > 4096 {
        checked_deferred(heading, &[]).with_raw_detail(raw)
    } else {
        checked_deferred(key, &[(name, raw)])
    }
}

fn checked_deferred(key: &'static str, arguments: &[(&str, &str)]) -> DeferredText {
    use seeddesk_locale::Language;
    let owned = message(key, arguments);
    let checked = |language| {
        owned.render(language).unwrap_or_else(|_| {
            panic!(
                "invalid Settings service message {}:{key}",
                CATALOG.component()
            )
        })
    };
    let english = checked(Language::English);
    let german = checked(Language::German);
    DeferredText {
        text: match regional::preferences().language {
            Language::English => english,
            Language::German => german,
            added => owned.render(added).unwrap_or(english),
        },
        disposition: Default::default(),
        owned: Some(owned),
        details: Vec::new(),
    }
}

/// Keep owned wording in the shared status line, including its existing tone
/// and lifetime machinery. Opaque service replies remain verbatim.
pub fn say(
    status: &mut seeddesk_app_widgets::status_line::Status,
    text: impl Into<DeferredText>,
    tone: seeddesk_app_widgets::status_line::Tone,
) {
    let text = text.into();
    if let Some(message) = text.owned {
        let result = if text.details.is_empty() {
            status.say_owned(message, tone)
        } else {
            status.say_owned_with_detail(message, tone, text.details.join(" "))
        };
        result.expect("validated owned service status");
    } else {
        status.say(seeddesk_app_widgets::status_line::Words::new(
            text.text, tone,
        ));
    }
}
impl From<DeferredText> for String {
    fn from(text: DeferredText) -> Self {
        text.text
    }
}

/// Retain independently owned details when a complete sentence embeds them.
/// Names and service replies enter as opaque leaves; only explicit catalogs render.
pub fn composed(key: &'static str, arguments: &[(&'static str, DeferredText)]) -> DeferredText {
    let opaque: Vec<_> = arguments
        .iter()
        .filter(|(_, text)| text.owned.is_none())
        .map(|(name, text)| (*name, text.as_str()))
        .collect();
    let mut owned = message(key, &opaque);
    let mut details = Vec::new();
    for (name, text) in arguments {
        if let Some(source) = &text.owned {
            owned = owned.with_message_argument(name, source.clone());
        }
        details.extend(text.details.iter().cloned());
    }
    // The complete context embeds only the owned heading. Raw service details
    // follow that heading outside the bounded formatter, in their original order.
    let mut text = DeferredText {
        disposition: Default::default(),
        owned: Some(owned),
        details,
        text: String::new(),
    };
    text.refresh();
    text
}

/// A full owned wrapper sentence followed by an arbitrary opaque service reply.
/// Keep the reply outside the catalog's bounded interpolation contract.
pub fn with_detail(key: &'static str, detail: impl Into<String>) -> DeferredText {
    let owned = message(key, &[]);
    let mut text = DeferredText {
        disposition: Default::default(),
        owned: Some(owned),
        details: vec![detail.into()],
        text: String::new(),
    };
    text.refresh();
    text
}

#[cfg(any(test, feature = "test-support"))]
pub fn in_language<R>(language: seeddesk_locale::Language, body: impl FnOnce() -> R) -> R {
    regional::with_preferences(
        &seeddesk_locale::Preferences {
            language,
            region: Some(seeddesk_locale::Region::UnitedStates),
            ..Default::default()
        },
        body,
    )
}

#[cfg(test)]
#[path = "service_locale_tests.rs"]
mod tests;

/// Bind a worker's explicit descriptor to the Settings catalog on presentation.
impl From<seeddesk_locale::message_value::MessageValue> for DeferredText {
    fn from(value: seeddesk_locale::message_value::MessageValue) -> Self {
        let disposition = value.disposition;
        let Some(key) = value.key else {
            let mut text: Self = value.as_str().to_owned().into();
            text.disposition = disposition;
            return text;
        };
        let args: Vec<_> = value
            .arguments
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut owned = OwnedMessage::new(&CATALOG, key, &args, value.count);
        let mut details = value.details.into_vec();
        for (name, nested) in value.nested {
            let bound = DeferredText::from(nested);
            if let Some(descriptor) = bound.owned {
                owned = owned.with_message_argument(&name, descriptor);
            }
            details.extend(bound.details);
        }
        let mut text = DeferredText {
            disposition: Default::default(),
            owned: Some(owned),
            details,
            text: String::new(),
        };
        text.disposition = disposition;
        text.refresh();
        text
    }
}

impl From<DeferredText> for seeddesk_locale::message_value::MessageValue {
    fn from(value: DeferredText) -> Self {
        let mut result = value
            .owned
            .map(|m| m.unbound())
            .unwrap_or_else(|| value.text.into());
        for detail in value.details {
            result = result.with_raw_detail(detail);
        }
        result.with_disposition(value.disposition)
    }
}

/// Presentation of a worker descriptor; it is bound only when the page reads it.
pub trait MessagePresentation {
    fn for_language(&self, language: seeddesk_locale::Language) -> String;
}
impl MessagePresentation for seeddesk_locale::message_value::MessageValue {
    fn for_language(&self, language: seeddesk_locale::Language) -> String {
        DeferredText::from(self.clone()).for_language(language)
    }
}
