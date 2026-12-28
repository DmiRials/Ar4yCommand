use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    Russian,
    English,
    German,
    Spanish,
    French,
    Ukrainian,
}

impl Language {
    pub const ALL: [Self; 6] = [
        Self::Russian,
        Self::English,
        Self::German,
        Self::Spanish,
        Self::French,
        Self::Ukrainian,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::Russian => "ru",
            Self::English => "en",
            Self::German => "de",
            Self::Spanish => "es",
            Self::French => "fr",
            Self::Ukrainian => "uk",
        }
    }

    pub const fn native_name(self) -> &'static str {
        match self {
            Self::Russian => "Русский",
            Self::English => "English",
            Self::German => "Deutsch",
            Self::Spanish => "Español",
            Self::French => "Français",
            Self::Ukrainian => "Українська",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "ru" => Some(Self::Russian),
            "en" => Some(Self::English),
            "de" => Some(Self::German),
            "es" => Some(Self::Spanish),
            "fr" => Some(Self::French),
            "uk" => Some(Self::Ukrainian),
            _ => None,
        }
    }
}

pub const LANGUAGE_PACK_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanguageInfo {
    pub code: String,
    pub name: String,
    pub builtin: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LanguagePackError {
    Io(String),
    TooLarge,
    InvalidUtf8,
    InvalidJson(String),
    InvalidCode,
    ReservedCode(String),
    InvalidName,
    MissingKeys(usize),
    ExtraKeys(usize),
    EmptyTranslation(String),
    PlaceholderMismatch(String),
}

impl fmt::Display for LanguagePackError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "Ошибка чтения или записи: {error}"),
            Self::TooLarge => write!(
                formatter,
                "Файл языкового пакета превышает допустимый размер {} МиБ.",
                LANGUAGE_PACK_LIMIT / (1024 * 1024)
            ),
            Self::InvalidUtf8 => {
                formatter.write_str("Файл языкового пакета должен быть в кодировке UTF-8.")
            }
            Self::InvalidJson(error) => write!(formatter, "Некорректный JSON: {error}"),
            Self::InvalidCode => formatter.write_str(
                "Код языка должен состоять из 2–32 латинских букв, цифр, дефиса или подчёркивания.",
            ),
            Self::ReservedCode(code) => write!(
                formatter,
                "Языковой пакет не может заменить встроенный язык «{code}»."
            ),
            Self::InvalidName => {
                formatter.write_str("Укажите название языка длиной до 128 символов.")
            }
            Self::MissingKeys(count) => {
                write!(formatter, "В языковом пакете отсутствует строк: {count}.")
            }
            Self::ExtraKeys(count) => write!(
                formatter,
                "В языковом пакете найдено неизвестных строк: {count}."
            ),
            Self::EmptyTranslation(key) => {
                write!(formatter, "Пустой перевод для строки «{key}».")
            }
            Self::PlaceholderMismatch(key) => write!(
                formatter,
                "Не совпадают подстановки в переводе строки «{key}»."
            ),
        }
    }
}

impl std::error::Error for LanguagePackError {}

#[derive(Debug, PartialEq, Eq)]
struct LanguagePack {
    code: String,
    name: String,
    translations: HashMap<String, String>,
}

#[derive(Debug)]
struct ExternalLanguage {
    name: String,
    translations: HashMap<String, &'static str>,
}

struct RawLanguagePack {
    code: String,
    name: String,
    translations: UniqueTranslations,
}

struct UniqueTranslations(HashMap<String, String>);

impl<'de> Deserialize<'de> for UniqueTranslations {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct UniqueTranslationsVisitor;

        impl<'de> Visitor<'de> for UniqueTranslationsVisitor {
            type Value = UniqueTranslations;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("объект с уникальными строковыми ключами и переводами")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut values = HashMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    let value = map.next_value::<String>()?;
                    if values.insert(key.clone(), value).is_some() {
                        return Err(de::Error::custom(format!(
                            "повторяющийся ключ перевода {key:?}"
                        )));
                    }
                }
                Ok(UniqueTranslations(values))
            }
        }

        deserializer.deserialize_map(UniqueTranslationsVisitor)
    }
}

impl<'de> Deserialize<'de> for RawLanguagePack {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RawLanguagePackVisitor;

        impl<'de> Visitor<'de> for RawLanguagePackVisitor {
            type Value = RawLanguagePack;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("языковой пакет с полями code, name и translations")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut code = None;
                let mut name = None;
                let mut translations = None;
                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "code" => {
                            if code.replace(map.next_value()?).is_some() {
                                return Err(de::Error::duplicate_field("code"));
                            }
                        }
                        "name" => {
                            if name.replace(map.next_value()?).is_some() {
                                return Err(de::Error::duplicate_field("name"));
                            }
                        }
                        "translations" => {
                            if translations.replace(map.next_value()?).is_some() {
                                return Err(de::Error::duplicate_field("translations"));
                            }
                        }
                        _ => {
                            return Err(de::Error::unknown_field(
                                &field,
                                &["code", "name", "translations"],
                            ));
                        }
                    }
                }
                Ok(RawLanguagePack {
                    code: code.ok_or_else(|| de::Error::missing_field("code"))?,
                    name: name.ok_or_else(|| de::Error::missing_field("name"))?,
                    translations: translations
                        .ok_or_else(|| de::Error::missing_field("translations"))?,
                })
            }
        }

        deserializer.deserialize_map(RawLanguagePackVisitor)
    }
}

fn validate_language_code(value: &str) -> Result<String, LanguagePackError> {
    let code = value.trim();
    if !(2..=32).contains(&code.len())
        || !code.as_bytes()[0].is_ascii_alphabetic()
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(LanguagePackError::InvalidCode);
    }
    Ok(code.to_ascii_lowercase())
}

fn placeholder_signature(text: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'{' {
            index += 1;
            continue;
        }
        if bytes.get(index + 1) == Some(&b'{') {
            index += 2;
            continue;
        }
        if let Some(offset) = bytes[index + 1..].iter().position(|byte| *byte == b'}') {
            let end = index + 1 + offset;
            result.push(&text[index + 1..end]);
            index = end + 1;
        } else {
            break;
        }
    }
    result
}

fn validate_language_pack(
    bytes: &[u8],
    reference: &HashMap<String, String>,
) -> Result<LanguagePack, LanguagePackError> {
    if bytes.len() as u64 > LANGUAGE_PACK_LIMIT {
        return Err(LanguagePackError::TooLarge);
    }
    std::str::from_utf8(bytes).map_err(|_| LanguagePackError::InvalidUtf8)?;
    let raw: RawLanguagePack = serde_json::from_slice(bytes)
        .map_err(|error| LanguagePackError::InvalidJson(error.to_string()))?;
    let code = validate_language_code(&raw.code)?;
    if Language::from_code(&code).is_some() {
        return Err(LanguagePackError::ReservedCode(code));
    }
    let name = raw.name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err(LanguagePackError::InvalidName);
    }
    let translations = raw.translations.0;
    let reference_keys = reference.keys().map(String::as_str).collect::<HashSet<_>>();
    let missing = reference_keys
        .iter()
        .filter(|key| !translations.contains_key(**key))
        .count();
    if missing > 0 {
        return Err(LanguagePackError::MissingKeys(missing));
    }
    let extra = translations
        .keys()
        .filter(|key| !reference_keys.contains(key.as_str()))
        .count();
    if extra > 0 {
        return Err(LanguagePackError::ExtraKeys(extra));
    }
    for (key, source) in reference {
        let translated = translations
            .get(key)
            .expect("missing keys were checked above");
        if translated.trim().is_empty() {
            return Err(LanguagePackError::EmptyTranslation(key.clone()));
        }
        if placeholder_signature(translated) != placeholder_signature(source) {
            return Err(LanguagePackError::PlaceholderMismatch(key.clone()));
        }
    }
    Ok(LanguagePack {
        code,
        name: name.to_owned(),
        translations,
    })
}

fn read_language_pack(
    path: &Path,
    reference: &HashMap<String, String>,
) -> Result<LanguagePack, LanguagePackError> {
    let file = File::open(path).map_err(|error| LanguagePackError::Io(error.to_string()))?;
    let mut bytes = Vec::new();
    file.take(LANGUAGE_PACK_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| LanguagePackError::Io(error.to_string()))?;
    validate_language_pack(&bytes, reference)
}

pub fn languages_dir() -> PathBuf {
    gtk::glib::user_data_dir()
        .join("ar4ycommander")
        .join("languages")
}

fn reference_translations() -> Result<&'static HashMap<String, String>, LanguagePackError> {
    translations()
        .map(|file| &file.en)
        .ok_or_else(|| LanguagePackError::InvalidJson("встроенные переводы недоступны".into()))
}

fn install_language_pack_into(
    source: &Path,
    directory: &Path,
    reference: &HashMap<String, String>,
) -> Result<LanguagePack, LanguagePackError> {
    let file = File::open(source).map_err(|error| LanguagePackError::Io(error.to_string()))?;
    let mut bytes = Vec::new();
    file.take(LANGUAGE_PACK_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| LanguagePackError::Io(error.to_string()))?;
    let pack = validate_language_pack(&bytes, reference)?;
    fs::create_dir_all(directory).map_err(|error| LanguagePackError::Io(error.to_string()))?;
    let target = directory.join(format!("{}.json", pack.code));
    let mut temporary = tempfile::NamedTempFile::new_in(directory)
        .map_err(|error| LanguagePackError::Io(error.to_string()))?;
    temporary
        .write_all(&bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|error| LanguagePackError::Io(error.to_string()))?;
    temporary
        .persist(&target)
        .map_err(|error| LanguagePackError::Io(error.error.to_string()))?;
    Ok(pack)
}

fn language_packs_from_dir(
    directory: &Path,
    reference: &HashMap<String, String>,
) -> Vec<LanguagePack> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut paths = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect::<Vec<_>>();
    paths.sort();
    let mut seen = HashSet::new();
    let mut packs = Vec::new();
    for path in paths {
        let Ok(pack) = read_language_pack(&path, reference) else {
            continue;
        };
        if seen.insert(pack.code.clone()) {
            packs.push(pack);
        }
    }
    packs
}

fn language_from_locale(value: &str) -> Option<Language> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let without_encoding = value.split('.').next().unwrap_or(value);
    let without_modifier = without_encoding
        .split('@')
        .next()
        .unwrap_or(without_encoding);
    let normalized = without_modifier.replace('-', "_");
    let primary = normalized.split('_').next().unwrap_or_default();
    if primary.eq_ignore_ascii_case("c") || primary.eq_ignore_ascii_case("posix") {
        return None;
    }
    Language::from_code(primary)
}

fn language_from_language_list(value: &str) -> Option<Language> {
    value.split(':').find_map(language_from_locale)
}

fn language_from_env_values(
    language: Option<&str>,
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> Language {
    language
        .and_then(language_from_language_list)
        .or_else(|| lc_all.and_then(language_from_locale))
        .or_else(|| lc_messages.and_then(language_from_locale))
        .or_else(|| lang.and_then(language_from_locale))
        .unwrap_or(Language::Russian)
}

pub fn system_language() -> Language {
    let language = env::var("LANGUAGE").ok();
    let lc_all = env::var("LC_ALL").ok();
    let lc_messages = env::var("LC_MESSAGES").ok();
    let lang = env::var("LANG").ok();
    language_from_env_values(
        language.as_deref(),
        lc_all.as_deref(),
        lc_messages.as_deref(),
        lang.as_deref(),
    )
}

static CURRENT_LANGUAGE: OnceLock<RwLock<String>> = OnceLock::new();
static EXTERNAL_LANGUAGES: OnceLock<RwLock<HashMap<String, ExternalLanguage>>> = OnceLock::new();

fn current_language() -> &'static RwLock<String> {
    CURRENT_LANGUAGE.get_or_init(|| RwLock::new(Language::Russian.code().to_owned()))
}

fn external_languages() -> &'static RwLock<HashMap<String, ExternalLanguage>> {
    EXTERNAL_LANGUAGES.get_or_init(|| RwLock::new(HashMap::new()))
}

#[derive(Deserialize)]
struct TranslationFile {
    en: HashMap<String, String>,
    de: HashMap<String, String>,
    es: HashMap<String, String>,
    fr: HashMap<String, String>,
    uk: HashMap<String, String>,
}

impl TranslationFile {
    fn for_language(&self, language: Language) -> Option<&HashMap<String, String>> {
        match language {
            Language::Russian => None,
            Language::English => Some(&self.en),
            Language::German => Some(&self.de),
            Language::Spanish => Some(&self.es),
            Language::French => Some(&self.fr),
            Language::Ukrainian => Some(&self.uk),
        }
    }
}

fn translations() -> Option<&'static TranslationFile> {
    static TRANSLATIONS: OnceLock<Option<TranslationFile>> = OnceLock::new();
    TRANSLATIONS
        .get_or_init(|| serde_json::from_str(include_str!("i18n/translations.json")).ok())
        .as_ref()
}

pub fn set_language(language: Language) {
    if let Ok(mut current) = current_language().write() {
        *current = language.code().to_owned();
    }
}

pub fn current_language_code() -> String {
    current_language()
        .read()
        .map(|code| code.clone())
        .unwrap_or_else(|_| Language::Russian.code().to_owned())
}

pub fn set_language_code(code: &str) -> bool {
    let code = code.trim().to_ascii_lowercase();
    let builtin = Language::from_code(&code).is_some();
    let external = !builtin
        && external_languages()
            .read()
            .is_ok_and(|languages| languages.contains_key(&code));
    if !builtin && !external {
        return false;
    }
    current_language()
        .write()
        .map(|mut current| *current = code)
        .is_ok()
}

fn leak_language_pack(pack: LanguagePack) -> (String, ExternalLanguage) {
    let translations = pack
        .translations
        .into_iter()
        .map(|(key, value)| (key, Box::leak(value.into_boxed_str()) as &'static str))
        .collect();
    (
        pack.code,
        ExternalLanguage {
            name: pack.name,
            translations,
        },
    )
}

pub fn reload_external_languages() {
    let Ok(reference) = reference_translations() else {
        return;
    };
    let mut loaded = HashMap::new();
    for pack in language_packs_from_dir(&languages_dir(), reference) {
        let (code, language) = leak_language_pack(pack);
        loaded.insert(code, language);
    }
    if let Ok(mut languages) = external_languages().write() {
        *languages = loaded;
    }
}

pub fn available_languages() -> Vec<LanguageInfo> {
    let mut languages = Language::ALL
        .iter()
        .map(|language| LanguageInfo {
            code: language.code().to_owned(),
            name: language.native_name().to_owned(),
            builtin: true,
        })
        .collect::<Vec<_>>();
    if let Ok(external) = external_languages().read() {
        let mut names = external
            .iter()
            .map(|(code, language)| LanguageInfo {
                code: code.clone(),
                name: language.name.clone(),
                builtin: false,
            })
            .collect::<Vec<_>>();
        names.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.code.cmp(&right.code))
        });
        languages.extend(names);
    }
    languages
}

pub fn install_language_pack(path: &Path) -> Result<LanguageInfo, LanguagePackError> {
    let reference = reference_translations()?;
    let pack = install_language_pack_into(path, &languages_dir(), reference)?;
    let info = LanguageInfo {
        code: pack.code.clone(),
        name: pack.name.clone(),
        builtin: false,
    };
    let (code, language) = leak_language_pack(pack);
    if let Ok(mut languages) = external_languages().write() {
        languages.insert(code, language);
    }
    Ok(info)
}

pub fn translate(text: &'static str) -> &'static str {
    let code = current_language_code();
    if let Some(language) = Language::from_code(&code) {
        return translations()
            .and_then(|file| file.for_language(language))
            .and_then(|table| table.get(text))
            .map_or(text, String::as_str);
    }
    external_languages()
        .read()
        .ok()
        .and_then(|languages| {
            languages
                .get(&code)
                .and_then(|language| language.translations.get(text).copied())
        })
        .unwrap_or(text)
}

#[macro_export]
macro_rules! tr {
    ($text:expr $(,)?) => {
        $crate::i18n::translate($text)
    };
}

#[macro_export]
macro_rules! trf {
    ($template:expr $(,)?) => {{
        let template = $crate::tr!($template);
        formatx::formatx!(template).unwrap_or_else(|_| template.to_owned())
    }};
    ($template:expr, $($args:tt)+) => {{
        let template = $crate::tr!($template);
        formatx::formatx!(template, $($args)+).unwrap_or_else(|_| template.to_owned())
    }};
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};

    const DYNAMIC_KEYS: &[&str] = &[
        "*caption",
        "ADD",
        "COMMANDS[a].1",
        "COMMANDS[b].1",
        "COMMANDS[index].1",
        "EXPORT",
        "FIELD_LABELS[i]",
        "FIELD_LABELS[index]",
        "IMPORT",
        "LABEL",
        "NAV_HINT",
        "Self::STALE",
        "TITLE",
        "command.title",
        "heading",
        "label",
        "name",
        "p.category",
        "p.name",
        "p.note",
        "self.category",
        "self.name",
        "self.note",
        "settings::BEHAVIOR",
        "title",
    ];

    #[test]
    fn locale_normalization_handles_encodings_modifiers_and_language_lists() {
        assert_eq!(language_from_locale("ru_RU.UTF-8"), Some(Language::Russian));
        assert_eq!(language_from_locale("en-US"), Some(Language::English));
        assert_eq!(language_from_locale("de_DE@euro"), Some(Language::German));
        assert_eq!(
            language_from_locale("uk_UA.UTF-8@euro"),
            Some(Language::Ukrainian)
        );
        assert_eq!(language_from_locale("C.UTF-8"), None);
        assert_eq!(language_from_locale("POSIX"), None);
        assert_eq!(
            language_from_language_list("uk_UA:ru_RU"),
            Some(Language::Ukrainian)
        );
        assert_eq!(
            language_from_language_list("xx_YY:fr_FR"),
            Some(Language::French)
        );
        assert_eq!(language_from_language_list("C:POSIX"), None);
    }

    #[test]
    fn system_language_prefers_language_then_lc_all_then_lc_messages_then_lang() {
        assert_eq!(
            language_from_env_values(Some("uk_UA"), Some("de_DE"), Some("es_ES"), Some("fr_FR")),
            Language::Ukrainian
        );
        assert_eq!(
            language_from_env_values(Some("xx_YY"), Some("de_DE"), Some("es_ES"), Some("fr_FR")),
            Language::German
        );
        assert_eq!(
            language_from_env_values(Some("C"), Some("POSIX"), Some("es_ES"), Some("fr_FR")),
            Language::Spanish
        );
        assert_eq!(
            language_from_env_values(None, None, None, Some("en_GB.UTF-8")),
            Language::English
        );
        assert_eq!(
            language_from_env_values(None, Some("C.UTF-8"), None, Some("POSIX")),
            Language::Russian
        );
    }

    #[test]
    fn translation_tables_have_matching_keys_and_placeholders() {
        let file = translations().expect("translations.json is valid");
        let reference = &file.en;
        assert!(!reference.is_empty());
        for language in [
            Language::English,
            Language::German,
            Language::Spanish,
            Language::French,
            Language::Ukrainian,
        ] {
            let table = file.for_language(language).unwrap();
            assert_eq!(
                table.len(),
                reference.len(),
                "{language:?}: key count mismatch"
            );
            for (key, english) in reference {
                let translated = table
                    .get(key)
                    .unwrap_or_else(|| panic!("{language:?}: missing key {key:?}"));
                assert!(
                    !translated.trim().is_empty(),
                    "{language:?}: empty key {key:?}"
                );
                assert_eq!(
                    placeholder_signature(translated),
                    placeholder_signature(english),
                    "{language:?}: placeholder mismatch for {key:?}"
                );
            }
        }
    }

    fn rust_string_at(source: &str, quote: usize) -> Option<(String, usize)> {
        let bytes = source.as_bytes();
        if bytes.get(quote) != Some(&b'"') {
            return None;
        }
        let mut index = quote + 1;
        let mut value = String::new();
        while index < bytes.len() {
            match bytes[index] {
                b'"' => return Some((value, index + 1)),
                b'\\' => {
                    index += 1;
                    let escaped = *bytes.get(index)?;
                    if escaped == b'\n' || escaped == b'\r' {
                        if escaped == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                            index += 1;
                        }
                        index += 1;
                        while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                            index += 1;
                        }
                        continue;
                    }
                    match escaped {
                        b'n' => value.push('\n'),
                        b'r' => value.push('\r'),
                        b't' => value.push('\t'),
                        b'\\' => value.push('\\'),
                        b'"' => value.push('"'),
                        b'\'' => value.push('\''),
                        b'0' => value.push('\0'),
                        b'x' => {
                            let hex = source.get(index + 1..index + 3)?;
                            value.push(char::from(u8::from_str_radix(hex, 16).ok()?));
                            index += 2;
                        }
                        b'u' if bytes.get(index + 1) == Some(&b'{') => {
                            let end = source.get(index + 2..)?.find('}')? + index + 2;
                            let code = u32::from_str_radix(&source[index + 2..end], 16).ok()?;
                            value.push(char::from_u32(code)?);
                            index = end;
                        }
                        other => value.push(char::from(other)),
                    }
                    index += 1;
                }
                _ => {
                    let character = source[index..].chars().next()?;
                    value.push(character);
                    index += character.len_utf8();
                }
            }
        }
        None
    }

    fn dynamic_expression(source: &str, start: usize) -> String {
        let bytes = source.as_bytes();
        let mut index = start;
        let mut depth = 0usize;
        let mut in_string = false;
        let mut escaped = false;
        while index < bytes.len() {
            let byte = bytes[index];
            if in_string {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    in_string = false;
                }
                index += 1;
                continue;
            }
            match byte {
                b'"' => in_string = true,
                b'(' | b'[' | b'{' => depth += 1,
                b')' if depth == 0 => break,
                b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => break,
                _ => {}
            }
            index += 1;
        }
        source[start..index]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn collect_rust_files(directory: &Path, result: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(directory).expect("read source directory") {
            let path = entry.expect("read source entry").path();
            if path.is_dir() {
                collect_rust_files(&path, result);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                result.push(path);
            }
        }
    }

    #[test]
    fn translation_keys_used_in_source_are_present() {
        let file = translations().expect("translations.json is valid");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rust_files(&root, &mut files);
        files.sort();

        let mut missing = Vec::new();
        let mut unexpected_dynamic = Vec::new();
        for path in files {
            if path.file_name().is_some_and(|name| name == "i18n.rs") {
                continue;
            }
            let source = fs::read_to_string(&path).expect("read Rust source");
            for pattern in ["tr!(", "trf!("] {
                for (position, _) in source.match_indices(pattern) {
                    if source[..position]
                        .chars()
                        .next_back()
                        .is_some_and(|character| character.is_alphanumeric() || character == '_')
                    {
                        continue;
                    }
                    let mut argument = position + pattern.len();
                    let remaining = &source[argument..];
                    let whitespace = remaining
                        .chars()
                        .take_while(|character| character.is_whitespace())
                        .map(char::len_utf8)
                        .sum::<usize>();
                    argument += whitespace;
                    if source.as_bytes().get(argument) == Some(&b'"') {
                        let (key, _) = rust_string_at(&source, argument)
                            .unwrap_or_else(|| panic!("unterminated string in {}", path.display()));
                        if !file.en.contains_key(&key) {
                            missing.push(format!("{}: {key:?}", path.display()));
                        }
                    } else {
                        let expression = dynamic_expression(&source, argument);
                        if !DYNAMIC_KEYS.contains(&expression.as_str()) {
                            unexpected_dynamic.push(format!("{}: {expression:?}", path.display()));
                        }
                    }
                }
            }
        }

        assert!(
            missing.is_empty(),
            "translation keys missing from translations.json:\n{}",
            missing.join("\n")
        );
        assert!(
            unexpected_dynamic.is_empty(),
            "dynamic translation expressions need an audit allowlist entry:\n{}",
            unexpected_dynamic.join("\n")
        );
        assert!(file.en.contains_key("Миниатюры изображений"));
    }

    fn valid_language_pack(code: &str) -> serde_json::Value {
        let reference = reference_translations().expect("embedded English translations");
        serde_json::json!({
            "code": code,
            "name": "Polski",
            "translations": reference,
        })
    }

    fn pack_bytes(pack: &serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(pack).expect("serialize test language pack")
    }

    #[test]
    fn a_complete_language_pack_is_loaded_for_every_embedded_key() {
        let reference = reference_translations().unwrap();
        let pack = validate_language_pack(&pack_bytes(&valid_language_pack("PL")), reference)
            .expect("valid language pack");
        assert_eq!(pack.code, "pl");
        assert_eq!(pack.name, "Polski");
        assert_eq!(pack.translations.len(), reference.len());
        assert_eq!(pack.translations["Объектов: {}"], reference["Объектов: {}"]);
    }

    #[test]
    fn malformed_json_and_non_utf8_packs_are_rejected() {
        let reference = reference_translations().unwrap();
        assert!(matches!(
            validate_language_pack(b"{", reference),
            Err(LanguagePackError::InvalidJson(_))
        ));
        assert_eq!(
            validate_language_pack(&[0xff, 0xfe], reference),
            Err(LanguagePackError::InvalidUtf8)
        );
    }

    #[test]
    fn incomplete_or_extended_pack_key_sets_are_rejected() {
        let reference = reference_translations().unwrap();
        let mut incomplete = valid_language_pack("pl");
        incomplete["translations"]
            .as_object_mut()
            .unwrap()
            .remove("Объектов: {}");
        assert_eq!(
            validate_language_pack(&pack_bytes(&incomplete), reference),
            Err(LanguagePackError::MissingKeys(1))
        );

        let mut extended = valid_language_pack("pl");
        extended["translations"]
            .as_object_mut()
            .unwrap()
            .insert("Лишняя строка".into(), "Dodatkowy tekst".into());
        assert_eq!(
            validate_language_pack(&pack_bytes(&extended), reference),
            Err(LanguagePackError::ExtraKeys(1))
        );
    }

    #[test]
    fn duplicate_translation_keys_are_rejected_before_json_can_overwrite_them() {
        let reference = reference_translations().unwrap();
        let duplicate = r#"{
            "code": "pl",
            "name": "Polski",
            "translations": {
                "Объектов: {}": "Obiekty: {}",
                "Объектов: {}": "Inne obiekty: {}"
            }
        }"#;
        let error = validate_language_pack(duplicate.as_bytes(), reference).unwrap_err();
        assert!(
            matches!(&error, LanguagePackError::InvalidJson(message) if message.contains("повторяющийся")),
            "{error:?}"
        );
    }

    #[test]
    fn empty_translations_and_changed_placeholders_are_rejected() {
        let reference = reference_translations().unwrap();
        let mut empty = valid_language_pack("pl");
        empty["translations"]["Объектов: {}"] = serde_json::Value::String("   ".into());
        assert_eq!(
            validate_language_pack(&pack_bytes(&empty), reference),
            Err(LanguagePackError::EmptyTranslation("Объектов: {}".into()))
        );

        let mut broken_placeholder = valid_language_pack("pl");
        broken_placeholder["translations"]["Объектов: {}"] =
            serde_json::Value::String("Obiekty".into());
        assert_eq!(
            validate_language_pack(&pack_bytes(&broken_placeholder), reference),
            Err(LanguagePackError::PlaceholderMismatch(
                "Объектов: {}".into()
            ))
        );
    }

    #[test]
    fn unsafe_codes_and_builtin_overrides_are_rejected() {
        let reference = reference_translations().unwrap();
        for code in ["../pl", "pl/evil", "p\0l", "a", ""] {
            assert_eq!(
                validate_language_pack(&pack_bytes(&valid_language_pack(code)), reference),
                Err(LanguagePackError::InvalidCode),
                "{code:?}"
            );
        }
        for code in ["ru", "en", "de", "es", "fr", "uk"] {
            assert_eq!(
                validate_language_pack(&pack_bytes(&valid_language_pack(code)), reference),
                Err(LanguagePackError::ReservedCode(code.into())),
                "{code}"
            );
        }
    }

    #[test]
    fn oversized_pack_is_rejected_before_writing_an_installed_file() {
        let reference = reference_translations().unwrap();
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("huge.json");
        let destination = root.path().join("languages");
        fs::write(&source, vec![b' '; LANGUAGE_PACK_LIMIT as usize + 1]).unwrap();
        assert_eq!(
            install_language_pack_into(&source, &destination, reference),
            Err(LanguagePackError::TooLarge)
        );
        assert!(!destination.exists());
    }

    #[test]
    fn installing_a_pack_writes_a_safe_file_and_broken_siblings_are_ignored() {
        let reference = reference_translations().unwrap();
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("upload.data");
        let destination = root.path().join("languages");
        fs::write(&source, pack_bytes(&valid_language_pack("pl"))).unwrap();
        let installed = install_language_pack_into(&source, &destination, reference).unwrap();
        assert_eq!(installed.code, "pl");
        assert!(destination.join("pl.json").is_file());
        assert!(!destination.join("upload.data").exists());

        fs::write(destination.join("broken.json"), b"{not json").unwrap();
        fs::write(
            destination.join("override.json"),
            pack_bytes(&valid_language_pack("en")),
        )
        .unwrap();
        let loaded = language_packs_from_dir(&destination, reference);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].code, "pl");
        assert_eq!(loaded[0].name, "Polski");
    }
}
