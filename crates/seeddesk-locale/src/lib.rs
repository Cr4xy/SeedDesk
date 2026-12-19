//! Personal presentation preferences. Nothing here changes the process locale,
//! system locale, timezone or clock. Serialized values remain language-neutral.
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    ffi::{c_void, CString},
    os::raw::{c_char, c_int},
    ptr::NonNull,
};

pub mod formatting;
pub mod message_value;
pub mod messages;
pub mod presentation;

/// The interface languages SeedDesk offers. English is every catalog's
/// complete source and German its complete, reviewed translation; the other
/// languages translate what they have and show English for the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    English,
    German,
    French,
    Spanish,
    BrazilianPortuguese,
    Italian,
    Dutch,
    Polish,
    Russian,
    Ukrainian,
    Turkish,
    SimplifiedChinese,
    Korean,
    Japanese,
}
impl Language {
    /// Every offered language, in the order the chooser lists them.
    pub const ALL: [Self; 14] = [
        Self::English,
        Self::German,
        Self::French,
        Self::Spanish,
        Self::BrazilianPortuguese,
        Self::Italian,
        Self::Dutch,
        Self::Polish,
        Self::Russian,
        Self::Ukrainian,
        Self::Turkish,
        Self::SimplifiedChinese,
        Self::Korean,
        Self::Japanese,
    ];
    /// Interface tag for `SEEDDESK_LANGUAGE`, `LANGUAGE`, manifest `[locales.TAG]`, and catalog
    /// filenames. Region-qualified tags use POSIX form so gettext's `LANGUAGE` list understands
    /// them.
    pub fn tag(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::German => "de",
            Self::French => "fr",
            Self::Spanish => "es",
            Self::BrazilianPortuguese => "pt_BR",
            Self::Italian => "it",
            Self::Dutch => "nl",
            Self::Polish => "pl",
            Self::Russian => "ru",
            Self::Ukrainian => "uk",
            Self::Turkish => "tr",
            Self::SimplifiedChinese => "zh_CN",
            Self::Korean => "ko",
            Self::Japanese => "ja",
        }
    }
    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|language| language.tag() == tag)
    }
    /// The ICU language, and script where it matters, without a territory:
    /// [`Preferences::presentation_locale`] adds the region's.
    pub fn locale(self) -> &'static str {
        match self {
            Self::BrazilianPortuguese => "pt",
            Self::SimplifiedChinese => "zh_Hans",
            language => language.tag(),
        }
    }
    /// The `LC_MESSAGES` locale new launches receive.
    pub fn messages_locale(self) -> &'static str {
        match self {
            Self::English => "en_GB.UTF-8",
            Self::German => "de_DE.UTF-8",
            Self::French => "fr_FR.UTF-8",
            Self::Spanish => "es_ES.UTF-8",
            Self::BrazilianPortuguese => "pt_BR.UTF-8",
            Self::Italian => "it_IT.UTF-8",
            Self::Dutch => "nl_NL.UTF-8",
            Self::Polish => "pl_PL.UTF-8",
            Self::Russian => "ru_RU.UTF-8",
            Self::Ukrainian => "uk_UA.UTF-8",
            Self::Turkish => "tr_TR.UTF-8",
            Self::SimplifiedChinese => "zh_CN.UTF-8",
            Self::Korean => "ko_KR.UTF-8",
            Self::Japanese => "ja_JP.UTF-8",
        }
    }
    pub fn native_name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::German => "Deutsch",
            Self::French => "Français",
            Self::Spanish => "Español",
            Self::BrazilianPortuguese => "Português (Brasil)",
            Self::Italian => "Italiano",
            Self::Dutch => "Nederlands",
            Self::Polish => "Polski",
            Self::Russian => "Русский",
            Self::Ukrainian => "Українська",
            Self::Turkish => "Türkçe",
            Self::SimplifiedChinese => "简体中文",
            Self::Korean => "한국어",
            Self::Japanese => "日本語",
        }
    }
    /// The CLDR cardinal categories whole counts reach in this language: the
    /// exact forms a plural message has in its catalog. ICU selects among
    /// them; a category the installed ICU adds later falls back to `other`.
    pub fn plural_forms(self) -> &'static [&'static str] {
        match self {
            Self::English | Self::German | Self::Dutch | Self::Turkish => &["one", "other"],
            Self::French | Self::Spanish | Self::BrazilianPortuguese | Self::Italian => {
                &["one", "many", "other"]
            }
            Self::Polish | Self::Russian | Self::Ukrainian => &["one", "few", "many", "other"],
            Self::SimplifiedChinese | Self::Korean | Self::Japanese => &["other"],
        }
    }
    /// Whether every catalog must translate every message; incomplete languages fall back to
    /// English per message.
    pub fn complete(self) -> bool {
        matches!(self, Self::English | Self::German)
    }
    /// The language's position in [`Language::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }
    pub fn layout_direction(self) -> LayoutDirection {
        match self {
            Self::English
            | Self::German
            | Self::French
            | Self::Spanish
            | Self::BrazilianPortuguese
            | Self::Italian
            | Self::Dutch
            | Self::Polish
            | Self::Russian
            | Self::Ukrainian
            | Self::Turkish
            | Self::SimplifiedChinese
            | Self::Korean
            | Self::Japanese => LayoutDirection::LeftToRight,
        }
    }
}

/// Interface layout direction and Left/Right movement, plus direction for neutral strings like
/// numbers. String-internal text direction still comes from the text shaper.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LayoutDirection {
    #[default]
    LeftToRight,
    RightToLeft,
}
impl LayoutDirection {
    pub fn is_right_to_left(self) -> bool {
        self == Self::RightToLeft
    }
}

/// A deliberately bounded initial chooser. The conventions come from ICU,
/// not this list: adding a region adds its identity, not a formatting table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Region {
    Germany,
    UnitedKingdom,
    UnitedStates,
}
impl Region {
    pub const ALL: [Self; 3] = [Self::Germany, Self::UnitedKingdom, Self::UnitedStates];
    pub fn locale(self) -> &'static str {
        match self {
            Self::Germany => "de_DE",
            Self::UnitedKingdom => "en_GB",
            Self::UnitedStates => "en_US",
        }
    }
    pub fn tag(self) -> &'static str {
        match self {
            Self::Germany => "de-DE",
            Self::UnitedKingdom => "en-GB",
            Self::UnitedStates => "en-US",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Germany => "Germany",
            Self::UnitedKingdom => "United Kingdom",
            Self::UnitedStates => "United States",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HourCycle {
    Twelve,
    TwentyFour,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirstWeekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}
impl FirstWeekday {
    pub fn index(self) -> u8 {
        self as u8
    }
    pub const ALL: [Self; 7] = [
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
        Self::Sunday,
    ];
}
/// Regional Han glyph variant when text lacks a language tag (mainland China, Taiwan, Hong Kong,
/// Japan, and Korea render shared characters differently).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChineseCharacters {
    #[default]
    Simplified,
    TraditionalTaiwan,
    TraditionalHongKong,
    Japanese,
    Korean,
}
impl ChineseCharacters {
    pub const ALL: [Self; 5] = [
        Self::Simplified,
        Self::TraditionalTaiwan,
        Self::TraditionalHongKong,
        Self::Japanese,
        Self::Korean,
    ];
    pub fn is_simplified(&self) -> bool {
        *self == Self::Simplified
    }
    /// Stable identity for settings rows and other action tokens.
    pub fn id(self) -> &'static str {
        match self {
            Self::Simplified => "han-simplified",
            Self::TraditionalTaiwan => "han-taiwan",
            Self::TraditionalHongKong => "han-hong-kong",
            Self::Japanese => "han-japanese",
            Self::Korean => "han-korean",
        }
    }
    /// The English catalog key naming the choice.
    pub fn label(self) -> &'static str {
        match self {
            Self::Simplified => "Simplified Chinese (mainland China)",
            Self::TraditionalTaiwan => "Traditional Chinese (Taiwan)",
            Self::TraditionalHongKong => "Traditional Chinese (Hong Kong)",
            Self::Japanese => "Japanese",
            Self::Korean => "Korean",
        }
    }
    /// BCP 47 shaping tag; None for Simplified since it is the bundled font's default.
    pub fn shaping_language(self) -> Option<&'static str> {
        match self {
            Self::Simplified => None,
            Self::TraditionalTaiwan => Some("zh-TW"),
            Self::TraditionalHongKong => Some("zh-HK"),
            Self::Japanese => Some("ja"),
            Self::Korean => Some("ko"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredPreferences", into = "StoredPreferences")]
pub struct Preferences {
    pub language: Language,
    /// Distinguishes explicit English from untouched legacy profiles (keeps launch env unchanged).
    pub language_selected: bool,
    /// None keeps legacy defaults (English names, 24h, dotted dates, Monday-first).
    pub region: Option<Region>,
    pub hour_cycle: Option<HourCycle>,
    pub show_seconds: Option<bool>,
    pub show_date: Option<bool>,
    pub show_weekday: Option<bool>,
    pub first_weekday: Option<FirstWeekday>,
    pub show_week_numbers: Option<bool>,
    /// Omitted when Simplified so untouched profiles serialize identically to older versions.
    #[serde(skip_serializing_if = "ChineseCharacters::is_simplified")]
    pub chinese_characters: ChineseCharacters,
    #[serde(flatten)]
    pub carried: std::collections::BTreeMap<String, serde_json::Value>,
}
/// Compat wrapper: newer languages travel in interface_language while language stays english/german
/// for older readers; a German choice overrides interface_language.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredPreferences {
    language: Language,
    #[serde(skip_serializing_if = "Option::is_none")]
    interface_language: Option<serde_json::Value>,
    language_selected: bool,
    region: Option<Region>,
    hour_cycle: Option<HourCycle>,
    show_seconds: Option<bool>,
    show_date: Option<bool>,
    show_weekday: Option<bool>,
    first_weekday: Option<FirstWeekday>,
    show_week_numbers: Option<bool>,
    #[serde(skip_serializing_if = "ChineseCharacters::is_simplified")]
    chinese_characters: ChineseCharacters,
    #[serde(flatten)]
    carried: std::collections::BTreeMap<String, serde_json::Value>,
}
const INTERFACE_LANGUAGE: &str = "interface_language";
impl From<StoredPreferences> for Preferences {
    fn from(stored: StoredPreferences) -> Self {
        let mut carried = stored.carried;
        let mut language = stored.language;
        if let Some(value) = stored.interface_language {
            match serde_json::from_value::<Language>(value.clone()) {
                Ok(added) if language == Language::English && !added.complete() => {
                    language = added;
                }
                Ok(_) => {}
                // A language a newer SeedDesk added: kept for it, unread here.
                Err(_) => {
                    carried.insert(INTERFACE_LANGUAGE.into(), value);
                }
            }
        }
        Self {
            language,
            language_selected: stored.language_selected,
            region: stored.region,
            hour_cycle: stored.hour_cycle,
            show_seconds: stored.show_seconds,
            show_date: stored.show_date,
            show_weekday: stored.show_weekday,
            first_weekday: stored.first_weekday,
            show_week_numbers: stored.show_week_numbers,
            chinese_characters: stored.chinese_characters,
            carried,
        }
    }
}
impl From<Preferences> for StoredPreferences {
    fn from(preferences: Preferences) -> Self {
        let mut carried = preferences.carried;
        let carried_language = carried.remove(INTERFACE_LANGUAGE);
        let (language, interface_language) = if preferences.language.complete() {
            (preferences.language, carried_language)
        } else {
            (
                Language::English,
                serde_json::to_value(preferences.language).ok(),
            )
        };
        Self {
            language,
            interface_language,
            language_selected: preferences.language_selected,
            region: preferences.region,
            hour_cycle: preferences.hour_cycle,
            show_seconds: preferences.show_seconds,
            show_date: preferences.show_date,
            show_weekday: preferences.show_weekday,
            first_weekday: preferences.first_weekday,
            show_week_numbers: preferences.show_week_numbers,
            chinese_characters: preferences.chinese_characters,
            carried,
        }
    }
}
impl Preferences {
    pub fn regional_locale(&self) -> &'static str {
        self.region.map_or("en_GB", Region::locale)
    }
    pub fn seconds(&self) -> bool {
        self.show_seconds.unwrap_or(true)
    }
    pub fn date(&self) -> bool {
        self.show_date.unwrap_or(true)
    }
    pub fn weekday(&self) -> bool {
        self.show_weekday.unwrap_or(false)
    }
    pub fn week_numbers(&self) -> bool {
        self.show_week_numbers.unwrap_or(false)
    }
    pub fn first_day(&self) -> u8 {
        self.first_weekday.map_or_else(
            || self.region.map_or(0, |r| conventions(r).first_day),
            FirstWeekday::index,
        )
    }
    pub fn time_label(&self, civil: Civil) -> String {
        let cycle = self
            .hour_cycle
            .or_else(|| self.region.is_none().then_some(HourCycle::TwentyFour));
        let skeleton = match (cycle, self.seconds()) {
            (Some(HourCycle::Twelve), true) => "hms",
            (Some(HourCycle::Twelve), false) => "hm",
            (Some(HourCycle::TwentyFour), true) => "HHmmss",
            (Some(HourCycle::TwentyFour), false) => "HHmm",
            (None, true) => "jms",
            (None, false) => "jm",
        };
        format_date(self.regional_locale(), civil, skeleton).unwrap_or_else(|_| "—".into())
    }
    pub fn date_label(&self, civil: Civil) -> String {
        let date = if !self.date() {
            String::new()
        } else if self.region.is_none() {
            format!("{:02}.{:02}.{:04}", civil.day, civil.month, civil.year)
        } else {
            format_date(self.regional_locale(), civil, "yMMdd").unwrap_or_else(|_| "—".into())
        };
        if !self.weekday() {
            return date;
        }
        let day = format_date(self.regional_locale(), civil, "EEE").unwrap_or_else(|_| "—".into());
        if date.is_empty() {
            day
        } else {
            format!("{day} {date}")
        }
    }
    pub fn month_label(&self, year: i32, month: u8) -> String {
        format_date(
            &self.presentation_locale(),
            Civil {
                year,
                month,
                day: 1,
                hour: 12,
                minute: 0,
                second: 0,
            },
            "yMMMM",
        )
        .unwrap_or_else(|_| "—".into())
    }
    pub fn weekdays(&self) -> Vec<String> {
        (0..7)
            .map(|i| {
                format_date(
                    &self.presentation_locale(),
                    Civil {
                        day: 1 + (self.first_day() + i) % 7,
                        ..Civil::EXAMPLE
                    },
                    "EEE",
                )
                .unwrap_or_else(|_| "—".into())
            })
            .collect()
    }
    pub fn week(&self, civil: Civil) -> Result<(i32, u8), String> {
        // Week numbering ignores grid first-weekday overrides; number rows by the region's
        // first-weekday column.
        week(self.regional_locale(), civil)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}
impl Civil {
    // `2024-01-01` was a Monday; weekday-name extraction relies on this.
    pub const EXAMPLE: Self = Self {
        year: 2024,
        month: 1,
        day: 1,
        hour: 13,
        minute: 5,
        second: 9,
    };
    fn fields(self) -> [i32; 6] {
        [
            self.year,
            self.month.into(),
            self.day.into(),
            self.hour.into(),
            self.minute.into(),
            self.second.into(),
        ]
    }
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() != 19
            || !text.is_ascii()
            || text
                .bytes()
                .enumerate()
                .any(|(i, b)| ![4, 7, 10, 13, 16].contains(&i) && !b.is_ascii_digit())
            || &text[4..5] != "-"
            || &text[7..8] != "-"
            || &text[10..11] != " "
            || &text[13..14] != ":"
            || &text[16..17] != ":"
        {
            return Err("Enter the date and time as YYYY-MM-DD HH:MM:SS.".into());
        }
        let number = |range: std::ops::Range<usize>| {
            text[range]
                .parse::<u16>()
                .map_err(|_| "Enter a valid date and time.".to_owned())
        };
        let small = |range| {
            number(range)
                .and_then(|n| u8::try_from(n).map_err(|_| "Enter a valid date and time.".into()))
        };
        let value = Self {
            year: number(0..4)?.into(),
            month: small(5..7)?,
            day: small(8..10)?,
            hour: small(11..13)?,
            minute: small(14..16)?,
            second: small(17..19)?,
        };
        let fields = value.fields();
        // SAFETY: six readable integers, no retained pointers.
        if !(1..=9999).contains(&value.year) || unsafe { sd_locale_valid(fields.as_ptr()) } != 0 {
            return Err("Enter a valid date and time.".into());
        }
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conventions {
    pub first_day: u8,
    pub minimal_days: u8,
    pub measurement: Measurement,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measurement {
    Metric,
    Us,
    Uk,
}
pub fn conventions(region: Region) -> Conventions {
    static VALUES: std::sync::LazyLock<[Conventions; 3]> =
        std::sync::LazyLock::new(|| Region::ALL.map(read_conventions));
    VALUES[Region::ALL
        .iter()
        .position(|r| *r == region)
        .expect("supported region")]
}
fn read_conventions(region: Region) -> Conventions {
    let locale = CString::new(region.locale()).unwrap();
    let mut out = [0; 3];
    // SAFETY: fixed NUL-terminated locale and three writable integers.
    assert_eq!(
        unsafe { sd_locale_conventions(locale.as_ptr(), out.as_mut_ptr()) },
        0
    );
    Conventions {
        first_day: out[0] as u8,
        minimal_days: out[1] as u8,
        measurement: match out[2] {
            1 => Measurement::Us,
            2 => Measurement::Uk,
            _ => Measurement::Metric,
        },
    }
}
pub fn number(region: Region, value: f64, currency: bool) -> Result<String, String> {
    if !value.is_finite() {
        return Err("The number cannot be displayed.".into());
    }
    let kind = if currency { Kind::Money } else { Kind::Number };
    with_format(kind, region.locale(), "", "", |format| {
        // SAFETY: a live number format this thread opened, and bounded output
        // storage supplied by text_result.
        text_result(|out, len| unsafe { sd_locale_number(format, value, out, len) })
    })
}
fn format_date(locale: &str, civil: Civil, skeleton: &str) -> Result<String, String> {
    format_date_regional(locale, locale, civil, skeleton)
}
/// One civil value written in `locale` through the pattern `pattern_locale`
/// chooses for `skeleton`, which is always one of this crate's constants.
fn format_date_regional(
    locale: &str,
    pattern_locale: &str,
    civil: Civil,
    skeleton: &str,
) -> Result<String, String> {
    let fields = civil.fields();
    with_format(Kind::Date, locale, pattern_locale, skeleton, |format| {
        // SAFETY: a live date format this thread opened, six readable integers
        // and bounded output storage supplied by text_result.
        text_result(|out, len| unsafe { sd_locale_date_format(format, fields.as_ptr(), out, len) })
    })
}
/// An already rounded ASCII decimal written in `locale` with exactly `places`
/// digits after its mark, its thousands grouped when `grouping`.
fn decimal_text(
    locale: &str,
    ascii: &str,
    places: c_int,
    grouping: bool,
) -> Result<String, String> {
    let value = CString::new(ascii).map_err(|_| "This value cannot be displayed.".to_owned())?;
    with_format(Kind::Decimal, locale, "", "", |format| {
        // SAFETY: a live decimal format this thread opened, a terminated
        // string, and bounded output storage supplied by text_result.
        text_result(|out, len| unsafe {
            sd_locale_decimal(format, value.as_ptr(), places, grouping.into(), out, len)
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Date,
    /// A plain number at ICU's own precision.
    Number,
    Money,
    /// An already rounded decimal, at the precision and grouping each call
    /// sets.
    Decimal,
}

struct Kept {
    kind: Kind,
    locale: String,
    /// The locale a date's pattern is chosen in; empty for a number.
    pattern_locale: String,
    /// The skeleton a date's pattern is chosen for; empty for a number.
    skeleton: String,
    format: NonNull<c_void>,
}

impl Kept {
    fn is(&self, kind: Kind, locale: &str, pattern_locale: &str, skeleton: &str) -> bool {
        self.kind == kind
            && self.locale == locale
            && self.pattern_locale == pattern_locale
            && self.skeleton == skeleton
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        close(self.kind, self.format);
    }
}

/// Per-thread ICU format cache cap: normal use needs only a handful for one language and region,
/// while 32 bounds all-locale sweeps via FIFO eviction.
const FORMATS_KEPT: usize = 32;

thread_local! {
    /// Thread-local cache of ICU formats (not thread-safe; avoids ~100us open cost per frame).
    static FORMATS: RefCell<Vec<Kept>> = const { RefCell::new(Vec::new()) };
}

fn with_format(
    kind: Kind,
    locale: &str,
    pattern_locale: &str,
    skeleton: &str,
    write: impl FnOnce(*mut c_void) -> Result<String, String>,
) -> Result<String, String> {
    let kept = FORMATS.try_with(|formats| {
        let mut formats = formats.borrow_mut();
        let index = match formats
            .iter()
            .position(|kept| kept.is(kind, locale, pattern_locale, skeleton))
        {
            Some(index) => index,
            None => {
                let format = open(kind, locale, pattern_locale, skeleton)?;
                if formats.len() >= FORMATS_KEPT {
                    formats.remove(0);
                }
                formats.push(Kept {
                    kind,
                    locale: locale.to_owned(),
                    pattern_locale: pattern_locale.to_owned(),
                    skeleton: skeleton.to_owned(),
                    format,
                });
                formats.len() - 1
            }
        };
        Ok::<_, String>(formats[index].format)
    });
    match kept {
        Ok(format) => write(format?.as_ptr()),
        // TLS already destroyed during thread exit; open a temporary format.
        Err(_) => {
            let format = open(kind, locale, pattern_locale, skeleton)?;
            let written = write(format.as_ptr());
            close(kind, format);
            written
        }
    }
}

fn open(
    kind: Kind,
    locale: &str,
    pattern_locale: &str,
    skeleton: &str,
) -> Result<NonNull<c_void>, String> {
    let unwritable = || "This value cannot be displayed.".to_owned();
    let terminated = |text: &str| CString::new(text).map_err(|_| unwritable());
    let locale = terminated(locale)?;
    let opened = match kind {
        Kind::Date => {
            let pattern_locale = terminated(pattern_locale)?;
            let skeleton = terminated(skeleton)?;
            // SAFETY: live terminated strings; ICU copies what it keeps.
            unsafe {
                sd_locale_date_open(locale.as_ptr(), pattern_locale.as_ptr(), skeleton.as_ptr())
            }
        }
        // SAFETY: a live terminated locale; ICU copies what it keeps.
        Kind::Number | Kind::Decimal => unsafe { sd_locale_number_open(locale.as_ptr(), 0) },
        // SAFETY: as above.
        Kind::Money => unsafe { sd_locale_number_open(locale.as_ptr(), 1) },
    };
    NonNull::new(opened).ok_or_else(unwritable)
}

fn close(kind: Kind, format: NonNull<c_void>) {
    // SAFETY: a format this thread opened and owns alone, closed once.
    unsafe {
        match kind {
            Kind::Date => sd_locale_date_close(format.as_ptr()),
            Kind::Number | Kind::Money | Kind::Decimal => {
                sd_locale_number_close(format.as_ptr());
            }
        }
    }
}
fn week(locale: &str, civil: Civil) -> Result<(i32, u8), String> {
    let locale = CString::new(locale).unwrap();
    let fields = civil.fields();
    let mut out = [0; 2];
    // SAFETY: live terminated locale, six readable and two writable integers.
    if unsafe { sd_locale_week(locale.as_ptr(), fields.as_ptr(), out.as_mut_ptr()) } != 0 {
        return Err("The date cannot be displayed.".into());
    }
    Ok((out[0], out[1] as u8))
}
struct PluralRules(*mut std::ffi::c_void);
impl PluralRules {
    fn new(language: Language) -> Self {
        let locale = CString::new(language.locale()).unwrap();
        // SAFETY: fixed terminated locale; this thread owns the returned handle.
        let rules = unsafe { sd_locale_plural_open(locale.as_ptr()) };
        assert!(!rules.is_null(), "ICU rules for supported languages");
        Self(rules)
    }
}
impl Drop for PluralRules {
    fn drop(&mut self) {
        // SAFETY: this thread is the sole owner, and releases the handle once.
        unsafe { sd_locale_plural_close(self.0) }
    }
}
thread_local! {
    static PLURALS: [std::cell::OnceCell<PluralRules>; Language::ALL.len()] =
        const { [const { std::cell::OnceCell::new() }; Language::ALL.len()] };
}
/// Warm the CLDR rules before entering an interactive painter. A component
/// warms its own catalog (`messages::Catalog::prepare`).
pub fn prepare_language(language: Language) {
    PLURALS.with(|rules| {
        rules[language.index()].get_or_init(|| PluralRules::new(language));
    });
}
pub(crate) fn plural(language: Language, number: u64) -> String {
    PLURALS.with(|rules| {
        let rules = rules[language.index()].get_or_init(|| PluralRules::new(language));
        // SAFETY: a live thread-owned handle and bounded writable output.
        text_result(|out, len| unsafe { sd_locale_plural(rules.0, number as f64, out, len) })
            .expect("ICU plural rules for supported languages")
    })
}
fn text_result(call: impl FnOnce(*mut c_char, c_int) -> c_int) -> Result<String, String> {
    let mut bytes = [0u8; 2048];
    let length = call(bytes.as_mut_ptr().cast(), bytes.len() as c_int);
    if length < 0 || length as usize >= bytes.len() {
        return Err("This value cannot be displayed.".into());
    }
    String::from_utf8(bytes[..length as usize].to_vec())
        .map_err(|_| "This value cannot be displayed.".into())
}
extern "C" {
    fn sd_locale_date_open(
        locale: *const c_char,
        pattern_locale: *const c_char,
        skeleton: *const c_char,
    ) -> *mut c_void;
    fn sd_locale_date_close(format: *mut c_void);
    fn sd_locale_date_format(
        format: *mut c_void,
        civil: *const i32,
        out: *mut c_char,
        capacity: c_int,
    ) -> c_int;
    fn sd_locale_number_open(locale: *const c_char, currency: c_int) -> *mut c_void;
    fn sd_locale_number_close(format: *mut c_void);
    fn sd_locale_number(
        format: *const c_void,
        number: f64,
        out: *mut c_char,
        capacity: c_int,
    ) -> c_int;
    fn sd_locale_decimal(
        format: *mut c_void,
        number: *const c_char,
        places: c_int,
        grouping: c_int,
        out: *mut c_char,
        capacity: c_int,
    ) -> c_int;
    fn sd_locale_conventions(locale: *const c_char, out: *mut i32) -> c_int;
    fn sd_locale_week(locale: *const c_char, civil: *const i32, out: *mut i32) -> c_int;
    fn sd_locale_valid(civil: *const i32) -> c_int;
    fn sd_locale_plural_open(locale: *const c_char) -> *mut std::ffi::c_void;
    fn sd_locale_plural_close(rules: *mut std::ffi::c_void);
    fn sd_locale_plural(
        rules: *const std::ffi::c_void,
        number: f64,
        out: *mut c_char,
        capacity: c_int,
    ) -> c_int;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "preference",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Change {
    Language(Language),
    Region(Option<Region>),
    HourCycle(Option<HourCycle>),
    ShowSeconds(Option<bool>),
    ShowDate(Option<bool>),
    ShowWeekday(Option<bool>),
    FirstWeekday(Option<FirstWeekday>),
    ShowWeekNumbers(Option<bool>),
    ChineseCharacters(ChineseCharacters),
}
impl Preferences {
    pub fn apply(&mut self, change: Change) {
        match change {
            Change::Language(v) => {
                self.language = v;
                self.language_selected = true;
                // Clear unrecognized newer interface_language when user picks a language here.
                self.carried.remove(INTERFACE_LANGUAGE);
            }
            Change::Region(v) => self.region = v,
            Change::HourCycle(v) => self.hour_cycle = v,
            Change::ShowSeconds(v) => self.show_seconds = v,
            Change::ShowDate(v) => self.show_date = v,
            Change::ShowWeekday(v) => self.show_weekday = v,
            Change::FirstWeekday(v) => self.first_weekday = v,
            Change::ShowWeekNumbers(v) => self.show_week_numbers = v,
            Change::ChineseCharacters(v) => self.chinese_characters = v,
        }
    }
    pub fn month_names(&self) -> Vec<String> {
        (1..=12)
            .map(|month| {
                format_date(
                    &self.presentation_locale(),
                    Civil {
                        month,
                        ..Civil::EXAMPLE
                    },
                    "MMMM",
                )
                .expect("supported month name")
            })
            .collect()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub service: String,
    pub version: u32,
    pub change: Option<Change>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Preferences {
        version: u32,
        preferences: Preferences,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

/// The version of [`SettingsRequest`]. Version 1, [`Request`], stays the
/// strict read-and-change service every regional reader speaks.
pub const SETTINGS_VERSION: u32 = 2;

/// Requests from Settings' Language & Region page to the locale service. Unlike v1, reports disk
/// save status and supports retrying a save with no value change.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum SettingsRequest {
    Query {
        service: String,
        version: u32,
    },
    /// Apply one change and answer once it is saved, or failed to save.
    Set {
        service: String,
        version: u32,
        change: Change,
    },
    /// Save the standing preferences again after a failed save.
    Retry {
        service: String,
        version: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum SaveStatus {
    Saved,
    /// Applied, and being written.
    Saving,
    /// Applied for this session, but the last write failed.
    Failed {
        reason: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum SettingsReply {
    Preferences {
        version: u32,
        preferences: Preferences,
        save: SaveStatus,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_profiles_preserve_the_existing_clock_and_calendar() {
        let preferences: Preferences = serde_json::from_str("{}").unwrap();
        assert_eq!(preferences.time_label(Civil::EXAMPLE), "13:05:09");
        assert_eq!(preferences.date_label(Civil::EXAMPLE), "01.01.2024");
        assert_eq!(preferences.first_day(), 0);
        assert!(!preferences.week_numbers());
        assert_eq!(preferences.month_label(2024, 1), "January 2024");
    }
    #[test]
    fn region_and_language_are_independent_and_do_not_erase_overrides() {
        let mut p = Preferences {
            hour_cycle: Some(HourCycle::Twelve),
            first_weekday: Some(FirstWeekday::Wednesday),
            ..Preferences::default()
        };
        p.apply(Change::Region(Some(Region::Germany)));
        assert_eq!(p.language, Language::English);
        assert_eq!(p.first_day(), 2);
        assert_eq!(p.hour_cycle, Some(HourCycle::Twelve));
        assert_eq!(p.date_label(Civil::EXAMPLE), "01.01.2024");
        let before = p.date_label(Civil::EXAMPLE);
        p.apply(Change::Language(Language::German));
        assert_eq!(p.date_label(Civil::EXAMPLE), before);
        p.apply(Change::FirstWeekday(None));
        assert_eq!(p.first_day(), 0);
        p.apply(Change::Region(Some(Region::UnitedStates)));
        assert_eq!(p.first_day(), 6);
    }
    #[test]
    fn an_added_language_is_saved_where_older_readers_carry_it_unread() {
        let mut p = Preferences::default();
        p.apply(Change::Language(Language::Ukrainian));
        p.apply(Change::ChineseCharacters(ChineseCharacters::Japanese));
        let stored = serde_json::to_value(&p).unwrap();
        assert_eq!(stored["language"], "english");
        assert_eq!(stored["interface_language"], "ukrainian");
        assert_eq!(stored["chinese_characters"], "japanese");
        assert_eq!(
            serde_json::from_value::<Preferences>(stored.clone()).unwrap(),
            p
        );
        // A reader that knows only English and German keeps the field it
        // cannot read in `carried`, which this reader then honours again.
        #[derive(Deserialize)]
        struct Older {
            language: OlderLanguage,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum OlderLanguage {
            English,
            German,
        }
        assert!(matches!(
            serde_json::from_value::<Older>(stored.clone())
                .unwrap()
                .language,
            OlderLanguage::English
        ));
        // An older generation choosing German wins over the added language.
        let mut older = stored.clone();
        older["language"] = "german".into();
        let read: Preferences = serde_json::from_value(older).unwrap();
        assert_eq!(read.language, Language::German);
        assert!(!read.carried.contains_key("interface_language"));
        assert!(serde_json::to_value(&read)
            .unwrap()
            .get("interface_language")
            .is_none());
        // A newer SeedDesk's language this one cannot name is kept for it,
        // until a choice made here replaces it.
        let mut newer = stored;
        newer["interface_language"] = "klingon".into();
        let mut read: Preferences = serde_json::from_value(newer).unwrap();
        assert_eq!(read.language, Language::English);
        assert_eq!(
            serde_json::to_value(&read).unwrap()["interface_language"],
            "klingon"
        );
        read.apply(Change::Language(Language::English));
        assert!(serde_json::to_value(&read)
            .unwrap()
            .get("interface_language")
            .is_none());
        // English and German are saved exactly as before.
        let german = Preferences {
            language: Language::German,
            ..Preferences::default()
        };
        let stored = serde_json::to_value(&german).unwrap();
        assert_eq!(stored["language"], "german");
        assert!(stored.get("interface_language").is_none());
    }
    #[test]
    fn every_language_has_a_distinct_tag_name_and_icu_plural_forms() {
        let mut tags = std::collections::BTreeSet::new();
        for language in Language::ALL {
            assert_eq!(Language::ALL[language.index()], language);
            assert!(tags.insert(language.tag()), "{}", language.tag());
            assert_eq!(Language::from_tag(language.tag()), Some(language));
            assert!(!language.native_name().is_empty());
            assert!(language.messages_locale().ends_with(".UTF-8"));
            let forms = language.plural_forms();
            assert_eq!(forms.last(), Some(&"other"));
            // Every category ICU selects for a whole count is a declared form.
            for count in 0..=1_000_000u64 {
                if count > 200 && count % 1_000_000 != 0 && count % 997 != 0 {
                    continue;
                }
                let chosen = plural(language, count);
                assert!(
                    forms.contains(&chosen.as_str()),
                    "{} {count}: {chosen}",
                    language.tag()
                );
            }
        }
        assert_eq!(Language::from_tag("pt-BR"), None);
    }
    #[test]
    fn chinese_character_forms_are_saved_only_when_chosen_and_survive_older_profiles() {
        let untouched = Preferences::default();
        let saved = serde_json::to_value(&untouched).unwrap();
        assert!(
            saved.get("chinese_characters").is_none(),
            "an untouched profile stays what an earlier SeedDesk saved: {saved}"
        );
        let mut p = Preferences {
            region: Some(Region::Germany),
            ..Preferences::default()
        };
        p.apply(Change::ChineseCharacters(
            ChineseCharacters::TraditionalTaiwan,
        ));
        assert_eq!(p.region, Some(Region::Germany), "no other choice moves");
        let saved = serde_json::to_string(&p).unwrap();
        assert!(
            saved.contains(r#""chinese_characters":"traditional_taiwan""#),
            "{saved}"
        );
        let read: Preferences = serde_json::from_str(&saved).unwrap();
        assert_eq!(
            read.chinese_characters,
            ChineseCharacters::TraditionalTaiwan
        );
        assert!(read.carried.is_empty());
        // A SeedDesk that knows nothing of the choice keeps it among the
        // fields it carries; this one reads it back.
        let carried: Preferences =
            serde_json::from_str(r#"{"chinese_characters":"japanese"}"#).unwrap();
        assert_eq!(carried.chinese_characters, ChineseCharacters::Japanese);
        let change: Change =
            serde_json::from_str(r#"{"preference":"chinese_characters","value":"korean"}"#)
                .unwrap();
        p.apply(change);
        assert_eq!(p.chinese_characters, ChineseCharacters::Korean);
        let tags: Vec<_> = ChineseCharacters::ALL
            .iter()
            .map(|forms| forms.shaping_language())
            .collect();
        assert_eq!(
            tags,
            [None, Some("zh-TW"), Some("zh-HK"), Some("ja"), Some("ko")],
            "Simplified Chinese is the bundled face's own default"
        );
        let ids: std::collections::BTreeSet<_> = ChineseCharacters::ALL
            .iter()
            .map(|forms| forms.id())
            .collect();
        assert_eq!(ids.len(), ChineseCharacters::ALL.len());
        assert!(ids
            .iter()
            .all(|id| Region::ALL.iter().all(|r| r.tag() != *id)));
    }
    #[test]
    fn formats_use_cldr_and_explicit_hour_cycles() {
        assert_eq!(
            number(Region::Germany, 1234567.89, false).unwrap(),
            "1.234.567,89"
        );
        assert_eq!(
            number(Region::UnitedStates, 1234567.89, false).unwrap(),
            "1,234,567.89"
        );
        assert!(number(Region::Germany, 1234.56, true)
            .unwrap()
            .contains('€'));
        assert_eq!(
            conventions(Region::Germany).measurement,
            Measurement::Metric
        );
        assert_eq!(
            conventions(Region::UnitedStates).measurement,
            Measurement::Us
        );
        let p = Preferences {
            region: Some(Region::UnitedStates),
            show_seconds: Some(false),
            show_date: Some(false),
            ..Preferences::default()
        };
        assert!(p.time_label(Civil::EXAMPLE).starts_with("1:05"));
        assert!(p.time_label(Civil::EXAMPLE).contains("PM"));
        assert_eq!(p.date_label(Civil::EXAMPLE), "");
        let p = Preferences {
            hour_cycle: Some(HourCycle::TwentyFour),
            ..p
        };
        assert_eq!(p.time_label(Civil::EXAMPLE), "13:05");
    }
    #[test]
    fn midnight_noon_leap_day_and_year_changes_are_distinct() {
        for value in [
            "2024-02-29 00:00:00",
            "2024-02-29 12:00:00",
            "2024-12-31 23:59:59",
            "2025-01-01 00:00:00",
        ] {
            let civil = Civil::parse(value).unwrap();
            assert!(!Preferences::default().date_label(civil).is_empty());
        }
        for invalid in [
            "2023-02-29 12:00:00",
            "2024-13-01 00:00:00",
            "2024-04-31 00:00:00",
            "2024-01-01 24:00:00",
            "2024-01-01 00:60:00",
            "2024-01-01 00:00:60",
        ] {
            assert!(Civil::parse(invalid).is_err(), "{invalid}");
        }
        let p = Preferences {
            hour_cycle: Some(HourCycle::Twelve),
            ..Preferences::default()
        };
        assert!(p
            .time_label(Civil {
                hour: 0,
                ..Civil::EXAMPLE
            })
            .to_uppercase()
            .contains("AM"));
        assert!(p
            .time_label(Civil {
                hour: 12,
                ..Civil::EXAMPLE
            })
            .to_uppercase()
            .contains("PM"));
    }
    #[test]
    fn week_years_follow_the_region_not_the_grid_override() {
        let date = Civil::parse("2021-01-01 12:00:00").unwrap();
        let mut p = Preferences {
            region: Some(Region::Germany),
            ..Preferences::default()
        };
        assert_eq!(p.week(date).unwrap(), (2020, 53));
        p.first_weekday = Some(FirstWeekday::Sunday);
        assert_eq!(p.week(date).unwrap(), (2020, 53));
        p.region = Some(Region::UnitedStates);
        assert_eq!(p.week(date).unwrap(), (2021, 1));
        assert_eq!(
            p.week(Civil::parse("2021-12-26 12:00:00").unwrap())
                .unwrap(),
            (2022, 1)
        );
    }
    #[test]
    fn localized_weekdays_follow_every_first_day() {
        let mut p = Preferences {
            language: Language::German,
            region: Some(Region::Germany),
            ..Preferences::default()
        };
        for day in FirstWeekday::ALL {
            p.first_weekday = Some(day);
            let names = p.weekdays();
            assert_eq!(names.len(), 7);
            assert_eq!(
                names[0],
                format_date(
                    "de_DE",
                    Civil {
                        day: 1 + day.index(),
                        ..Civil::EXAMPLE
                    },
                    "EEE"
                )
                .unwrap()
            );
        }
    }
    fn kept() -> usize {
        FORMATS.with(|formats| formats.borrow().len())
    }

    /// Close every format this thread holds, so that what a test counts is
    /// what it opened itself.
    fn none_kept() {
        FORMATS.with(|formats| formats.borrow_mut().clear());
    }

    #[test]
    fn a_thread_writes_every_date_and_number_through_formats_it_opened_once() {
        let p = Preferences {
            region: Some(Region::Germany),
            ..Preferences::default()
        };
        none_kept();
        let first: Vec<String> = (1..=28)
            .map(|day| {
                p.display_date(Civil {
                    day,
                    ..Civil::EXAMPLE
                })
            })
            .collect();
        assert_eq!(first[0], "01.01.2024");
        assert_eq!(first[27], "28.01.2024");
        assert_eq!(kept(), 1, "one date format for every day written");
        for minute in 0..60 {
            p.display_time(
                Civil {
                    minute,
                    ..Civil::EXAMPLE
                },
                false,
            );
            p.decimal(f64::from(minute) * 1000.5, 1);
        }
        assert_eq!(p.display_time(Civil::EXAMPLE, false), "13:05");
        assert_eq!(p.decimal(1234.5, 1), "1.234,5");
        assert_eq!(
            kept(),
            3,
            "and one time format and one decimal format however many are written"
        );
    }

    /// Verify an invalid date does not leave a cached ICU format in a broken state.
    #[test]
    fn a_kept_format_writes_each_date_as_a_newly_opened_one_would() {
        let p = Preferences {
            region: Some(Region::UnitedKingdom),
            ..Preferences::default()
        };
        let true_date = Civil {
            month: 2,
            day: 28,
            ..Civil::EXAMPLE
        };
        let false_date = Civil {
            day: 30,
            ..true_date
        };
        none_kept();
        let false_alone = p.display_date(false_date);
        let true_after_false = p.display_date(true_date);
        none_kept();
        let true_alone = p.display_date(true_date);
        let false_after_true = p.display_date(false_date);
        assert_eq!(true_alone, "28/02/2024");
        assert_eq!(true_after_false, true_alone);
        assert_eq!(false_after_true, false_alone);
        assert_ne!(false_alone, true_alone);
        assert_eq!(kept(), 1);
    }

    #[test]
    fn a_thread_asked_for_more_formats_than_it_keeps_still_writes_each_correctly() {
        let skeletons = [
            "yMMdd", "MMMM", "EEE", "HHmm", "HHmmss", "yMMM", "MMMd", "yMMMd",
        ];
        let locales = ["en_GB", "en_US", "de_DE", "de_GB", "en_DE"];
        none_kept();
        let mut expected = Vec::new();
        for skeleton in skeletons {
            for locale in locales {
                expected.push(format_date(locale, Civil::EXAMPLE, skeleton).unwrap());
                assert!(kept() <= FORMATS_KEPT);
            }
        }
        assert!(skeletons.len() * locales.len() > FORMATS_KEPT);
        let mut again = expected.iter();
        for skeleton in skeletons {
            for locale in locales {
                assert_eq!(
                    Some(&format_date(locale, Civil::EXAMPLE, skeleton).unwrap()),
                    again.next(),
                    "{locale} {skeleton}"
                );
            }
        }
        assert_eq!(kept(), FORMATS_KEPT);
        assert_eq!(
            format_date("de_DE", Civil::EXAMPLE, "MMMM").unwrap(),
            "Januar"
        );
    }

    #[test]
    fn unknown_saved_preferences_survive_a_supported_rollback() {
        let value = serde_json::json!({"language":"german","region":"germany","future_number_style":{"x":4}});
        let p: Preferences = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(p).unwrap()["future_number_style"],
            value["future_number_style"]
        );
        assert!(serde_json::from_str::<Request>(
            r#"{"service":"locale","version":1,"change":null,"extra":true}"#
        )
        .is_err());
    }
}
