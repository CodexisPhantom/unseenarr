//! Typed model of the Prowlarr Cardigann definition schema versions 11 and 12.

use std::fmt;
use std::hash::Hash;
use std::marker::PhantomData;

use indexmap::IndexMap;
use serde::Deserialize;
use serde::de::{self, Deserializer, MapAccess, Visitor};

use crate::schema::{CATEGORIES, LANGUAGES, SchemaVersion};

fn deserialize_unique_map<'de, D, K, V>(deserializer: D) -> Result<IndexMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: Deserialize<'de> + Eq + Hash + fmt::Display,
    V: Deserialize<'de>,
{
    deserializer.deserialize_map(UniqueMapVisitor::<K, V>(PhantomData))
}

fn deserialize_optional_unique_map<'de, D, K, V>(
    deserializer: D,
) -> Result<Option<IndexMap<K, V>>, D::Error>
where
    D: Deserializer<'de>,
    K: Deserialize<'de> + Eq + Hash + fmt::Display,
    V: Deserialize<'de>,
{
    deserializer.deserialize_option(OptionalUniqueMapVisitor::<K, V>(PhantomData))
}

struct UniqueMapVisitor<K, V>(PhantomData<(K, V)>);

impl<'de, K, V> Visitor<'de> for UniqueMapVisitor<K, V>
where
    K: Deserialize<'de> + Eq + Hash + fmt::Display,
    V: Deserialize<'de>,
{
    type Value = IndexMap<K, V>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a mapping with unique keys")
    }

    fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        collect_unique_map(map)
    }
}

struct OptionalUniqueMapVisitor<K, V>(PhantomData<(K, V)>);

impl<'de, K, V> Visitor<'de> for OptionalUniqueMapVisitor<K, V>
where
    K: Deserialize<'de> + Eq + Hash + fmt::Display,
    V: Deserialize<'de>,
{
    type Value = Option<IndexMap<K, V>>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a mapping or null")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(None)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserialize_unique_map(deserializer).map(Some)
    }

    fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        collect_unique_map(map).map(Some)
    }
}

fn collect_unique_map<'de, K, V, A>(mut map: A) -> Result<IndexMap<K, V>, A::Error>
where
    K: Deserialize<'de> + Eq + Hash + fmt::Display,
    V: Deserialize<'de>,
    A: MapAccess<'de>,
{
    let mut values = IndexMap::new();
    while let Some(key) = map.next_key::<K>()? {
        if values.contains_key(&key) {
            return Err(de::Error::custom(format!("duplicate key `{key}`")));
        }
        let value = map.next_value::<V>()?;
        values.insert(key, value);
    }
    Ok(values)
}

macro_rules! name_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $( $(#[$variant_meta:meta])* $variant:ident => $text:literal ),+ $(,)?
        }
        label: $label:literal
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        $vis enum $name {
            $( $(#[$variant_meta])* $variant, )+
        }

        impl $name {
            /// The name as written in a definition file.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $text, )+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let text = String::deserialize(deserializer)?;
                match text.as_str() {
                    $( $text => Ok(Self::$variant), )+
                    _ => Err(de::Error::custom(format!(
                        concat!("unknown ", $label, " `{}`"),
                        text
                    ))),
                }
            }
        }
    };
}

name_enum! {
    /// The privacy class of a tracker.
    pub enum IndexerType {
        Public => "public",
        SemiPrivate => "semi-private",
        Private => "private",
    }
    label: "indexer type"
}

name_enum! {
    /// How a definition logs in to a tracker.
    pub enum LoginMethod {
        Form => "form",
        Post => "post",
        Cookie => "cookie",
        Get => "get",
        OneUrl => "oneurl",
    }
    label: "login method"
}

name_enum! {
    /// The kind of one setting field in the indexer setup form.
    pub enum SettingType {
        Info => "info",
        Text => "text",
        Password => "password",
        Checkbox => "checkbox",
        Select => "select",
        InfoCategory8000 => "info_category_8000",
        InfoCookie => "info_cookie",
        InfoFlareSolverr => "info_flaresolverr",
        InfoUserAgent => "info_useragent",
    }
    label: "setting type"
}

name_enum! {
    /// A value filter of a field, keyword or selector.
    pub enum FilterName {
        QueryString => "querystring",
        TimeParse => "timeparse",
        DateParse => "dateparse",
        Regexp => "regexp",
        ReReplace => "re_replace",
        Split => "split",
        Replace => "replace",
        Trim => "trim",
        Prepend => "prepend",
        Append => "append",
        ToLower => "tolower",
        ToUpper => "toupper",
        Base64Decode => "base64decode",
        Base64Encode => "base64encode",
        UrlDecode => "urldecode",
        UrlEncode => "urlencode",
        HtmlDecode => "htmldecode",
        HtmlEncode => "htmlencode",
        TimeAgo => "timeago",
        RelTime => "reltime",
        FuzzyTime => "fuzzytime",
        ValidFileName => "validfilename",
        Diacritics => "diacritics",
        JsonJoinArray => "jsonjoinarray",
        HexDump => "hexdump",
        StrDump => "strdump",
        Validate => "validate",
    }
    label: "filter"
}

impl FilterName {
    /// Filters added in schema version 12.
    #[must_use]
    pub const fn requires_v12(self) -> bool {
        matches!(self, Self::Base64Decode | Self::Base64Encode)
    }
}

name_enum! {
    /// A filter applied to one row.
    pub enum RowFilterName {
        AndMatch => "andmatch",
        StrDump => "strdump",
    }
    label: "row filter"
}

name_enum! {
    /// The response format of a search path.
    pub enum ResponseType {
        Json => "json",
        Xml => "xml",
    }
    label: "response type"
}

name_enum! {
    /// The kind of login CAPTCHA.
    pub enum CaptchaType {
        Image => "image",
        Text => "text",
    }
    label: "captcha type"
}

name_enum! {
    /// The only parameter the free-text search mode accepts.
    pub enum SearchParam {
        Q => "q",
    }
    label: "search mode parameter"
}

name_enum! {
    /// A parameter the `tv-search` mode accepts.
    pub enum TvSearchParam {
        Q => "q",
        Season => "season",
        Ep => "ep",
        ImdbId => "imdbid",
        TvdbId => "tvdbid",
        TmdbId => "tmdbid",
        TvMazeId => "tvmazeid",
        TraktId => "traktid",
        DoubanId => "doubanid",
        Year => "year",
        Genre => "genre",
    }
    label: "search mode parameter"
}

name_enum! {
    /// A parameter the `movie-search` mode accepts.
    pub enum MovieSearchParam {
        Q => "q",
        ImdbId => "imdbid",
        TmdbId => "tmdbid",
        TraktId => "traktid",
        DoubanId => "doubanid",
        Year => "year",
        Genre => "genre",
    }
    label: "search mode parameter"
}

name_enum! {
    /// A parameter the `music-search` mode accepts.
    pub enum MusicSearchParam {
        Q => "q",
        Album => "album",
        Artist => "artist",
        Label => "label",
        Track => "track",
        Year => "year",
        Genre => "genre",
    }
    label: "search mode parameter"
}

name_enum! {
    /// A parameter the `book-search` mode accepts.
    pub enum BookSearchParam {
        Q => "q",
        Title => "title",
        Author => "author",
        Publisher => "publisher",
        Year => "year",
        Genre => "genre",
    }
    label: "search mode parameter"
}

/// A language code accepted by the schemas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Language(String);

impl Language {
    /// The language code as written in the definition.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Language {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        if LANGUAGES.contains(&text.as_str()) {
            Ok(Self(text))
        } else {
            Err(de::Error::custom(format!("unknown language `{text}`")))
        }
    }
}

/// A standard Newznab category name accepted by the schemas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerCategory(String);

impl IndexerCategory {
    /// The category name as written in the definition.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for IndexerCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for IndexerCategory {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        if CATEGORIES.contains(&text.as_str()) {
            Ok(Self(text))
        } else {
            Err(de::Error::custom(format!("unknown category `{text}`")))
        }
    }
}

const BASE_FIELD_NAMES: &[&str] = &[
    "download",
    "magnet",
    "infohash",
    "details",
    "comments",
    "title",
    "description",
    "category",
    "categorydesc",
    "size",
    "leechers",
    "seeders",
    "date",
    "files",
    "grabs",
    "downloadvolumefactor",
    "uploadvolumefactor",
    "minimumratio",
    "minimumseedtime",
    "imdb",
    "imdbid",
    "tmdbid",
    "rageid",
    "tvdbid",
    "tvmazeid",
    "traktid",
    "doubanid",
    "poster",
    "genre",
    "year",
    "author",
    "booktitle",
    "publisher",
    "album",
    "artist",
    "label",
    "track",
];

const PIPE_FIELD_NAMES: &[&str] = &[
    "title|append",
    "description|append",
    "category|append",
    "category|noappend",
    "categorydesc|append",
    "categorydesc|noappend",
];

fn valid_field_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if PIPE_FIELD_NAMES.contains(&name) {
        return true;
    }
    if let Some(rest) = name.strip_prefix('_') {
        return !rest.is_empty()
            && rest.chars().all(|character| {
                character.is_ascii_alphanumeric() || character == '_' || character == '-'
            });
    }
    if let Some((base, rest)) = name.split_once('_') {
        return !rest.is_empty()
            && BASE_FIELD_NAMES.contains(&base)
            && rest
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_');
    }
    BASE_FIELD_NAMES.contains(&name)
}

/// A field key in `search.fields`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldName(String);

impl FieldName {
    /// The full field key, including modifiers.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The name before the first `|` modifier separator.
    #[must_use]
    pub fn base_name(&self) -> &str {
        self.0.split_once('|').map_or(&self.0, |(base, _)| base)
    }

    /// The modifiers after the first `|` separator, in order.
    pub fn modifiers(&self) -> impl Iterator<Item = &str> {
        self.0.split('|').skip(1)
    }
}

impl fmt::Display for FieldName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for FieldName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        if valid_field_name(&text) {
            Ok(Self(text))
        } else {
            Err(de::Error::custom(format!("unsupported field `{text}`")))
        }
    }
}

/// One argument of a filter.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterArg {
    /// A string argument.
    Text(String),
    /// An integer argument.
    Integer(i64),
    /// A floating point argument.
    Number(f64),
    /// A boolean argument.
    Bool(bool),
}

struct FilterArgVisitor;

impl<'de> Visitor<'de> for FilterArgVisitor {
    type Value = FilterArg;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string, integer, number or boolean")
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(FilterArg::Text(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(FilterArg::Text(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(FilterArg::Integer(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        i64::try_from(value)
            .map(FilterArg::Integer)
            .map_err(|_| E::custom(format!("filter argument integer {value} is out of range")))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value.is_finite() {
            Ok(FilterArg::Number(value))
        } else {
            Err(E::custom("filter argument number must be finite"))
        }
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(FilterArg::Bool(value))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Err(E::custom("filter argument cannot be null"))
    }

    fn visit_seq<A>(self, _seq: A) -> Result<Self::Value, A::Error>
    where
        A: de::SeqAccess<'de>,
    {
        Err(de::Error::custom("filter argument must be a scalar"))
    }

    fn visit_map<A>(self, _map: A) -> Result<Self::Value, A::Error>
    where
        A: de::MapAccess<'de>,
    {
        Err(de::Error::custom("filter argument must be a scalar"))
    }
}

impl<'de> Deserialize<'de> for FilterArg {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(FilterArgVisitor)
    }
}

/// The arguments of a filter.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterArgs {
    /// One string or integer argument.
    Single(FilterArg),
    /// A list of string, number or boolean arguments.
    List(Vec<FilterArg>),
}

struct FilterArgsVisitor;

impl<'de> Visitor<'de> for FilterArgsVisitor {
    type Value = FilterArgs;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string, integer or list of scalar arguments")
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(FilterArgs::Single(FilterArg::Text(value.to_owned())))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(FilterArgs::Single(FilterArg::Text(value)))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(FilterArgs::Single(FilterArg::Integer(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        i64::try_from(value)
            .map(|value| FilterArgs::Single(FilterArg::Integer(value)))
            .map_err(|_| E::custom(format!("filter argument integer {value} is out of range")))
    }

    fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Err(E::custom(
            "filter args must be a string, integer or list of scalar arguments",
        ))
    }

    fn visit_bool<E>(self, _value: bool) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Err(E::custom(
            "filter args must be a string, integer or list of scalar arguments",
        ))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Err(E::custom(
            "filter args must be a string, integer or list of scalar arguments",
        ))
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: de::SeqAccess<'de>,
    {
        let mut args = Vec::new();
        while let Some(arg) = seq.next_element::<FilterArg>()? {
            args.push(arg);
        }
        Ok(FilterArgs::List(args))
    }

    fn visit_map<A>(self, _map: A) -> Result<Self::Value, A::Error>
    where
        A: de::MapAccess<'de>,
    {
        Err(de::Error::custom(
            "filter args must be a string, integer or list of scalar arguments",
        ))
    }
}

impl<'de> Deserialize<'de> for FilterArgs {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(FilterArgsVisitor)
    }
}

/// One filter entry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    /// The filter name.
    pub name: FilterName,
    /// The arguments; absent for filters that take none.
    #[serde(default, deserialize_with = "deserialize_optional_filter_args")]
    pub args: Option<FilterArgs>,
}

/// One row filter entry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowFilter {
    /// The row filter name.
    pub name: RowFilterName,
    /// The arguments; absent for filters that take none.
    #[serde(default, deserialize_with = "deserialize_optional_filter_args")]
    pub args: Option<FilterArgs>,
}

fn deserialize_optional_filter_args<'de, D>(deserializer: D) -> Result<Option<FilterArgs>, D::Error>
where
    D: Deserializer<'de>,
{
    FilterArgs::deserialize(deserializer).map(Some)
}

/// A CSS or JSON selector with optional transformations.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectorBlock {
    /// The selector, possibly a template.
    pub selector: Option<String>,
    /// The attribute to read instead of text.
    pub attribute: Option<String>,
    /// Whether a missing selector leaves the value empty.
    pub optional: bool,
    /// The fallback value used when an optional selector matches nothing.
    pub default: Option<String>,
    /// Case branches scanned in order.
    pub case: IndexMap<String, String>,
    /// A selector whose matching elements are removed first.
    pub remove: Option<String>,
    /// Literal or templated text instead of a selector.
    pub text: Option<String>,
    /// Filters applied in order.
    pub filters: Vec<Filter>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectorBlockWire {
    selector: Option<String>,
    attribute: Option<String>,
    #[serde(default)]
    optional: bool,
    default: Option<String>,
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    case: IndexMap<String, String>,
    remove: Option<String>,
    text: Option<String>,
    #[serde(default)]
    filters: Vec<Filter>,
}

impl<'de> Deserialize<'de> for SelectorBlock {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = SelectorBlockWire::deserialize(deserializer)?;
        if wire.default.is_some() && !wire.optional {
            return Err(de::Error::custom(
                "selector `default` requires `optional: true`",
            ));
        }
        Ok(Self {
            selector: wire.selector,
            attribute: wire.attribute,
            optional: wire.optional,
            default: wire.default,
            case: wire.case,
            remove: wire.remove,
            text: wire.text,
            filters: wire.filters,
        })
    }
}

/// A selector used by `download.before.pathselector` and `download.infohash`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectorField {
    /// The selector, possibly a template.
    pub selector: Option<String>,
    /// The attribute to read instead of text.
    pub attribute: Option<String>,
    /// Whether to read the value from the `before` response.
    #[serde(rename = "usebeforeresponse", default)]
    pub use_before_response: bool,
    /// Filters applied in order.
    #[serde(default)]
    pub filters: Vec<Filter>,
}

/// A tracker error message rule.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorBlock {
    /// The path the rule applies to.
    pub path: Option<String>,
    /// The selector that signals the error.
    pub selector: String,
    /// The selector that reads the message.
    pub message: Option<SelectorBlock>,
}

/// A page and selector that checks a login session.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageTest {
    /// The page to request.
    pub path: String,
    /// The selector that proves the session is valid.
    pub selector: Option<String>,
}

/// A login CAPTCHA form.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Captcha {
    /// The CAPTCHA kind.
    #[serde(rename = "type")]
    pub captcha_type: CaptchaType,
    /// The selector of the CAPTCHA image or question.
    pub selector: String,
    /// The input name that carries the answer.
    pub input: String,
}

/// The `login` block of a definition.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    /// The login flow; Prowlarr reads an absent method as `form`.
    #[serde(default = "default_login_method")]
    pub method: LoginMethod,
    /// Fixed cookies sent with the login request.
    #[serde(default)]
    pub cookies: Vec<String>,
    /// The login page path.
    pub path: Option<String>,
    /// The form submit path when it differs from the form action.
    #[serde(rename = "submitpath")]
    pub submit_path: Option<String>,
    /// The form selector.
    pub form: Option<String>,
    /// The CAPTCHA form.
    pub captcha: Option<Captcha>,
    /// Fixed or templated form inputs.
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    pub inputs: IndexMap<String, String>,
    /// Whether `inputs` keys are selectors.
    #[serde(default)]
    pub selectors: bool,
    /// Values read from the login page and posted as form inputs.
    #[serde(
        rename = "selectorinputs",
        default,
        deserialize_with = "deserialize_unique_map"
    )]
    pub selector_inputs: IndexMap<String, SelectorBlock>,
    /// Values read from the login page and appended to the query string.
    #[serde(
        rename = "getselectorinputs",
        default,
        deserialize_with = "deserialize_unique_map"
    )]
    pub get_selector_inputs: IndexMap<String, SelectorBlock>,
    /// Error message rules for a failed login.
    #[serde(default)]
    pub error: Vec<ErrorBlock>,
    /// The page test for an existing session.
    pub test: Option<PageTest>,
    /// Headers sent with login requests.
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    pub headers: IndexMap<String, Vec<String>>,
}

fn default_login_method() -> LoginMethod {
    LoginMethod::Form
}

/// The `settings` entry of a definition.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingField {
    /// The setting key used in templates and stored JSON.
    pub name: String,
    /// The label shown in the setup form.
    pub label: Option<String>,
    /// The field kind.
    #[serde(rename = "type")]
    pub setting_type: SettingType,
    /// The default value as scalar text.
    pub default: Option<String>,
    /// Select options as value and label, in file order.
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    pub options: IndexMap<String, String>,
    /// Other accepted defaults.
    #[serde(default)]
    pub defaults: Vec<String>,
}

/// True when a setting name may carry a secret that error text must hide.
pub(crate) fn is_secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "password", "passwd", "passkey", "apikey", "api_key", "api-key", "rsskey", "token",
        "cookie", "secret", "auth", "session",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || lower == "key"
        || lower.ends_with("_key")
        || lower.ends_with("-key")
}

impl SettingField {
    /// True for a field the user fills in. Info fields are hints for the setup form.
    #[must_use]
    pub const fn is_input(&self) -> bool {
        !matches!(
            self.setting_type,
            SettingType::Info
                | SettingType::InfoCategory8000
                | SettingType::InfoCookie
                | SettingType::InfoFlareSolverr
                | SettingType::InfoUserAgent
        )
    }

    /// True when the value must be stored encrypted and never returned.
    #[must_use]
    pub fn is_secret(&self) -> bool {
        self.is_input()
            && (self.setting_type == SettingType::Password || is_secret_name(&self.name))
    }

    /// True when a missing value is refused. A field with a default is optional.
    #[must_use]
    pub fn is_required(&self) -> bool {
        matches!(self.setting_type, SettingType::Text | SettingType::Password)
            && self.default.is_none()
    }

    /// Checks a value for a select or checkbox field.
    ///
    /// # Errors
    /// Returns the reason when the value is not accepted by the field.
    pub fn validate_value(&self, value: &str) -> Result<(), String> {
        match self.setting_type {
            SettingType::Checkbox => {
                let lower = value.trim().to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "true" | "false" | "1" | "0" | "yes" | "no" | "on" | "off"
                ) {
                    Ok(())
                } else {
                    Err("must be true or false".to_owned())
                }
            }
            SettingType::Select if !self.options.is_empty() => {
                let trimmed = value.trim();
                let accepted = self.options.contains_key(trimmed)
                    || self.default.as_deref() == Some(trimmed)
                    || self.defaults.iter().any(|default| default == trimmed);
                if accepted {
                    Ok(())
                } else {
                    Err("must be one of the options".to_owned())
                }
            }
            SettingType::Text | SettingType::Password | SettingType::Select => Ok(()),
            SettingType::Info
            | SettingType::InfoCategory8000
            | SettingType::InfoCookie
            | SettingType::InfoFlareSolverr
            | SettingType::InfoUserAgent => Err("is not a setting you can set".to_owned()),
        }
    }
}

/// One `caps.categorymappings` entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CategoryMapping {
    /// The tracker category id or name as scalar text.
    pub id: String,
    /// The standard Newznab category.
    pub cat: IndexerCategory,
    /// The tracker category description.
    pub desc: Option<String>,
    /// Whether releases with this category are searched by default.
    #[serde(rename = "default", default)]
    pub is_default: bool,
}

/// The `caps.categories` map or `caps.categorymappings` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Categories {
    /// Tracker category ids mapped directly to standard categories.
    Map(IndexMap<String, IndexerCategory>),
    /// Tracker categories with explicit ids and descriptions.
    Mappings(Vec<CategoryMapping>),
}

/// Search modes of a definition and their accepted parameters.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Modes {
    /// Free-text search parameters.
    pub search: Vec<SearchParam>,
    /// TV search parameters.
    #[serde(rename = "tv-search", default)]
    pub tv_search: Vec<TvSearchParam>,
    /// Movie search parameters.
    #[serde(rename = "movie-search", default)]
    pub movie_search: Vec<MovieSearchParam>,
    /// Music search parameters.
    #[serde(rename = "music-search", default)]
    pub music_search: Vec<MusicSearchParam>,
    /// Book search parameters.
    #[serde(rename = "book-search", default)]
    pub book_search: Vec<BookSearchParam>,
}

/// The `caps` block of a definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caps {
    /// Either the direct category map or the category mapping list.
    pub categories: Categories,
    /// The supported search modes.
    pub modes: Modes,
    /// Whether free-text search ignores empty inputs.
    pub allow_raw_search: bool,
    /// Whether TV search accepts an IMDb id.
    pub allow_tv_search_imdb: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CapsWire {
    #[serde(default, deserialize_with = "deserialize_optional_unique_map")]
    categories: Option<IndexMap<String, IndexerCategory>>,
    #[serde(rename = "categorymappings")]
    category_mappings: Option<Vec<CategoryMapping>>,
    modes: Modes,
    #[serde(rename = "allowrawsearch", default)]
    allow_raw_search: bool,
    #[serde(rename = "allowtvsearchimdb", default)]
    allow_tv_search_imdb: bool,
}

impl<'de> Deserialize<'de> for Caps {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = CapsWire::deserialize(deserializer)?;
        let categories = match (wire.categories, wire.category_mappings) {
            (Some(categories), None) => Categories::Map(categories),
            (None, Some(mappings)) => Categories::Mappings(mappings),
            (None, None) => {
                return Err(de::Error::custom(
                    "caps must define `categories` or `categorymappings`",
                ));
            }
            (Some(_), Some(_)) => {
                return Err(de::Error::custom(
                    "caps must define either `categories` or `categorymappings`, not both",
                ));
            }
        };
        Ok(Self {
            categories,
            modes: wire.modes,
            allow_raw_search: wire.allow_raw_search,
            allow_tv_search_imdb: wire.allow_tv_search_imdb,
        })
    }
}

/// One `search.fields` entry, in file order.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// The field key, including modifiers.
    pub name: FieldName,
    /// The selector and transformations.
    pub selector: SelectorBlock,
}

fn validate_fields(fields: &[Field]) -> Result<(), String> {
    if fields.len() > 128 {
        return Err("fields must contain at most 128 entries".to_owned());
    }
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for field in fields {
        *counts.entry(field.name.as_str()).or_default() += 1;
    }
    for name in [
        "seeders",
        "size",
        "title",
        "category",
        "categorydesc",
        "download",
        "infohash",
        "magnet",
    ] {
        if counts.get(name).is_some_and(|count| *count > 1) {
            return Err(format!("fields must not contain duplicate `{name}`"));
        }
    }
    let has = |name: &str| counts.contains_key(name);
    let missing: Vec<String> = ["seeders", "size", "title"]
        .into_iter()
        .filter(|name| !has(name))
        .map(|name| format!("`{name}`"))
        .collect();
    if !missing.is_empty() {
        return Err(format!("fields must contain {}", missing.join(", ")));
    }
    let categories = usize::from(has("category")) + usize::from(has("categorydesc"));
    if categories != 1 {
        return Err("fields must contain exactly one of `category` or `categorydesc`".to_owned());
    }
    if !(has("download") || has("infohash") || has("magnet")) {
        return Err("fields must contain `download`, `infohash` or `magnet`".to_owned());
    }
    Ok(())
}

fn deserialize_fields<'de, D>(deserializer: D) -> Result<Vec<Field>, D::Error>
where
    D: Deserializer<'de>,
{
    struct FieldsVisitor;

    impl<'de> Visitor<'de> for FieldsVisitor {
        type Value = Vec<Field>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a mapping of field names to selectors")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut fields = Vec::new();
            while let Some(name) = map.next_key::<FieldName>()? {
                let selector = map.next_value::<SelectorBlock>()?;
                fields.push(Field { name, selector });
            }
            validate_fields(&fields).map_err(de::Error::custom)?;
            Ok(fields)
        }
    }

    deserializer.deserialize_map(FieldsVisitor)
}

/// The `rows` block of a search definition.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rows {
    /// Number of following rows merged into each row.
    #[serde(default)]
    pub after: i64,
    /// Selector for date header rows between result rows.
    pub dateheaders: Option<SelectorBlock>,
    /// The row selector.
    pub selector: Option<String>,
    /// The attribute or JSON path of a row.
    pub attribute: Option<String>,
    /// Whether a missing row selector leaves no results.
    #[serde(default)]
    pub optional: bool,
    /// Whether multiple rows are read from one matched node.
    #[serde(default)]
    pub multiple: bool,
    /// Whether a missing row attribute means no results.
    #[serde(rename = "missingAttributeEqualsNoResults", default)]
    pub missing_attribute_equals_no_results: bool,
    /// Case branches applied to the row.
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    pub case: IndexMap<String, String>,
    /// A selector whose matching elements are removed from each row.
    pub remove: Option<String>,
    /// Literal or templated row text.
    pub text: Option<String>,
    /// Filters applied to each row.
    #[serde(default)]
    pub filters: Vec<RowFilter>,
    /// Selector that reads the result count for JSON responses.
    pub count: Option<SelectorBlock>,
}

/// The response format of a search path.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchResponse {
    /// JSON or XML.
    #[serde(rename = "type")]
    pub response_type: ResponseType,
    /// Text that marks an empty JSON result.
    #[serde(rename = "noResultsMessage")]
    pub no_results_message: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_query_separator() -> String {
    "&".to_owned()
}

/// One `search.paths` entry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchPath {
    /// The path or full URL, possibly a template.
    pub path: String,
    /// The HTTP method, possibly a template. Prowlarr reads GET unless `post`.
    pub method: Option<String>,
    /// Whether redirects are followed for this path.
    #[serde(rename = "followredirect", default)]
    pub follow_redirect: bool,
    /// Tracker categories that select this path.
    #[serde(default)]
    pub categories: Vec<String>,
    /// Query or form inputs.
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    pub inputs: IndexMap<String, String>,
    /// Whether top-level search inputs are added to this path.
    #[serde(rename = "inheritinputs", default = "default_true")]
    pub inherit_inputs: bool,
    /// Separator between query parameters.
    #[serde(rename = "queryseparator", default = "default_query_separator")]
    pub query_separator: String,
    /// The response format of this path.
    pub response: Option<SearchResponse>,
}

/// The `search` block of a definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Search {
    /// Search paths. A single top-level `path` becomes one entry with
    /// `inherit_inputs` true and the default `&` separator.
    pub paths: Vec<SearchPath>,
    /// Whether empty search inputs are sent.
    pub allow_empty_inputs: bool,
    /// Inputs shared by paths that inherit them.
    pub inputs: IndexMap<String, String>,
    /// Headers shared by search requests.
    pub headers: IndexMap<String, Vec<String>>,
    /// Filters applied to the keywords before templating.
    pub keywords_filters: Vec<Filter>,
    /// Error message rules for a failed search.
    pub error: Vec<ErrorBlock>,
    /// Filters applied to the response body before parsing.
    pub preprocessing_filters: Vec<Filter>,
    /// The row block.
    pub rows: Rows,
    /// Result fields in file order.
    pub fields: Vec<Field>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchWire {
    path: Option<String>,
    paths: Option<Vec<SearchPath>>,
    #[serde(rename = "allowEmptyInputs", default)]
    allow_empty_inputs: bool,
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    inputs: IndexMap<String, String>,
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    headers: IndexMap<String, Vec<String>>,
    #[serde(rename = "keywordsfilters", default)]
    keywords_filters: Vec<Filter>,
    #[serde(default)]
    error: Vec<ErrorBlock>,
    #[serde(rename = "preprocessingfilters", default)]
    preprocessing_filters: Vec<Filter>,
    rows: Rows,
    #[serde(deserialize_with = "deserialize_fields")]
    fields: Vec<Field>,
}

impl<'de> Deserialize<'de> for Search {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = SearchWire::deserialize(deserializer)?;
        let paths = match (wire.path, wire.paths) {
            (Some(path), None) => vec![SearchPath {
                path,
                method: None,
                follow_redirect: false,
                categories: Vec::new(),
                inputs: IndexMap::new(),
                inherit_inputs: true,
                query_separator: default_query_separator(),
                response: None,
            }],
            (None, Some(paths)) => paths,
            (None, None) => {
                return Err(de::Error::custom("search must define `path` or `paths`"));
            }
            (Some(_), Some(_)) => {
                return Err(de::Error::custom(
                    "search must define either `path` or `paths`, not both",
                ));
            }
        };
        Ok(Self {
            paths,
            allow_empty_inputs: wire.allow_empty_inputs,
            inputs: wire.inputs,
            headers: wire.headers,
            keywords_filters: wire.keywords_filters,
            error: wire.error,
            preprocessing_filters: wire.preprocessing_filters,
            rows: wire.rows,
            fields: wire.fields,
        })
    }
}

/// The `download.before` block.
#[derive(Debug, Clone, PartialEq)]
pub struct Before {
    /// A fixed request path.
    pub path: Option<String>,
    /// A request path read by a selector.
    pub path_selector: Option<SelectorField>,
    /// The HTTP method.
    pub method: Option<String>,
    /// Query or form inputs.
    pub inputs: IndexMap<String, String>,
    /// Separator between query parameters.
    pub query_separator: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BeforeWire {
    path: Option<String>,
    #[serde(rename = "pathselector")]
    path_selector: Option<SelectorField>,
    method: Option<String>,
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    inputs: IndexMap<String, String>,
    #[serde(rename = "queryseparator", default = "default_query_separator")]
    query_separator: String,
}

impl<'de> Deserialize<'de> for Before {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = BeforeWire::deserialize(deserializer)?;
        match (&wire.path, &wire.path_selector) {
            (Some(_), None) | (None, Some(_)) => {}
            (None, None) => {
                return Err(de::Error::custom(
                    "download.before must define `path` or `pathselector`",
                ));
            }
            (Some(_), Some(_)) => {
                return Err(de::Error::custom(
                    "download.before must define either `path` or `pathselector`, not both",
                ));
            }
        }
        Ok(Self {
            path: wire.path,
            path_selector: wire.path_selector,
            method: wire.method,
            inputs: wire.inputs,
            query_separator: wire.query_separator,
        })
    }
}

/// The `download.infohash` block.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InfoHash {
    /// Reads the info hash.
    pub hash: Option<SelectorField>,
    /// Reads the torrent title.
    pub title: Option<SelectorField>,
    /// Whether to read both fields from the `before` response.
    #[serde(rename = "usebeforeresponse", default)]
    pub use_before_response: bool,
}

/// The `download` block of a definition.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Download {
    /// The HTTP method for selector-based downloads.
    pub method: Option<String>,
    /// A request made before the download selectors run.
    pub before: Option<Before>,
    /// Selectors tried in order to find the download link.
    #[serde(default)]
    pub selectors: Vec<SelectorBlock>,
    /// Reads an info hash and title to build a magnet link.
    pub infohash: Option<InfoHash>,
    /// Headers sent with download requests.
    #[serde(default, deserialize_with = "deserialize_unique_map")]
    pub headers: IndexMap<String, Vec<String>>,
}

fn deserialize_request_delay<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let delay = Option::<f64>::deserialize(deserializer)?;
    if let Some(delay) = delay
        && (!delay.is_finite() || delay < 0.0)
    {
        return Err(de::Error::custom(
            "requestDelay must be a finite, non-negative number of seconds",
        ));
    }
    Ok(delay)
}

/// One parsed Cardigann definition.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    /// The schema version used to parse this definition. The YAML has no
    /// version field; the parser sets this from the caller's version.
    #[serde(skip)]
    pub schema_version: SchemaVersion,
    /// The definition id.
    pub id: String,
    /// Definition ids this definition replaces.
    #[serde(default)]
    pub replaces: Vec<String>,
    /// The display name.
    pub name: String,
    /// The description.
    pub description: String,
    /// The tracker language.
    pub language: Language,
    /// The privacy class.
    #[serde(rename = "type")]
    pub indexer_type: IndexerType,
    /// The page encoding name.
    pub encoding: String,
    /// Whether requests follow redirects.
    #[serde(rename = "followredirect", default)]
    pub follow_redirect: bool,
    /// Whether a download link is checked as a torrent.
    #[serde(rename = "testlinktorrent", default = "default_true")]
    pub test_link_torrent: bool,
    /// Seconds between requests, at most when the engine applies its cap.
    #[serde(
        rename = "requestDelay",
        default,
        deserialize_with = "deserialize_request_delay"
    )]
    pub request_delay: Option<f64>,
    /// Base tracker URLs.
    pub links: Vec<String>,
    /// Old tracker URLs replaced by `links`.
    #[serde(rename = "legacylinks", default)]
    pub legacy_links: Vec<String>,
    /// Client certificate names or settings.
    #[serde(default)]
    pub certificates: Vec<String>,
    /// Capabilities.
    pub caps: Caps,
    /// Setup fields.
    #[serde(default)]
    pub settings: Vec<SettingField>,
    /// The login block, absent for public trackers.
    pub login: Option<Login>,
    /// Search configuration and field order.
    pub search: Search,
    /// Download link resolution.
    pub download: Option<Download>,
}

impl Definition {
    /// The literal value of the search field `name`, when the definition
    /// states one without reading a page. The `text` block wins over a `case`
    /// fallback branch `*`; a field with only a selector has no static value.
    #[must_use]
    pub fn static_field(&self, name: &str) -> Option<&str> {
        let field = self
            .search
            .fields
            .iter()
            .find(|field| field.name.base_name() == name)
            .or_else(|| {
                self.search.fields.iter().find(|field| {
                    field
                        .name
                        .base_name()
                        .strip_prefix(name)
                        .is_some_and(|rest| rest.starts_with('_'))
                })
            })?;
        let value = field
            .selector
            .text
            .as_deref()
            .or_else(|| field.selector.case.get("*").map(String::as_str))?;
        let value = value.trim();
        (!value.is_empty()).then_some(value)
    }
}
