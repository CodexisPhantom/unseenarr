//! Release-name parser for movies, specified in `docs/07-release-scoring.md`.
//!
//! The parser never fails: a name it does not understand yields a result
//! with an unknown source and the whole name as the title.

use std::sync::LazyLock;

use regex::Regex;

#[cfg(test)]
mod tests;

/// Vertical resolution of a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    R480p,
    R576p,
    R720p,
    R1080p,
    R2160p,
}

/// Where the video comes from, as in Radarr's `QualitySource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Unknown,
    Workprint,
    Cam,
    Telesync,
    Telecine,
    Dvd,
    Tv,
    WebDl,
    WebRip,
    Bluray,
}

/// Refinement of the source, as in Radarr's quality `Modifier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modifier {
    None,
    Regional,
    Screener,
    RawHd,
    BrDisk,
    Remux,
}

/// Video codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    X264,
    X265,
    Av1,
    Xvid,
}

/// Audio format tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audio {
    Aac,
    Ac3,
    Eac3,
    Dts,
    DtsHdMa,
    TrueHd,
    Atmos,
}

/// HDR format tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hdr {
    Hdr10,
    Hdr10Plus,
    DolbyVision,
}

/// Language tag of a release name. `Multi` is the `MULTI` tag. The other
/// variants are the languages Radarr lists (`Language.cs`), so a profile
/// language code and a custom format language condition can name every
/// variant here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    English,
    French,
    Spanish,
    German,
    Italian,
    Danish,
    Dutch,
    Japanese,
    Icelandic,
    Chinese,
    Russian,
    Polish,
    Vietnamese,
    Swedish,
    Norwegian,
    Finnish,
    Turkish,
    Portuguese,
    Greek,
    Korean,
    Hungarian,
    Hebrew,
    Lithuanian,
    Czech,
    Hindi,
    Romanian,
    Thai,
    Bulgarian,
    Arabic,
    Ukrainian,
    Persian,
    Bengali,
    Slovak,
    Latvian,
    Catalan,
    Croatian,
    Serbian,
    Bosnian,
    Estonian,
    Tamil,
    Indonesian,
    Telugu,
    Macedonian,
    Slovenian,
    Malayalam,
    Kannada,
    Albanian,
    Afrikaans,
    Marathi,
    Tagalog,
    Urdu,
    Romansh,
    Mongolian,
    Georgian,
    Irish,
    Multi,
}

impl Language {
    /// Lowercase ISO 639-1 code, or `"multi"` for [`Language::Multi`].
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::French => "fr",
            Self::Spanish => "es",
            Self::German => "de",
            Self::Italian => "it",
            Self::Danish => "da",
            Self::Dutch => "nl",
            Self::Japanese => "ja",
            Self::Icelandic => "is",
            Self::Chinese => "zh",
            Self::Russian => "ru",
            Self::Polish => "pl",
            Self::Vietnamese => "vi",
            Self::Swedish => "sv",
            Self::Norwegian => "no",
            Self::Finnish => "fi",
            Self::Turkish => "tr",
            Self::Portuguese => "pt",
            Self::Greek => "el",
            Self::Korean => "ko",
            Self::Hungarian => "hu",
            Self::Hebrew => "he",
            Self::Lithuanian => "lt",
            Self::Czech => "cs",
            Self::Hindi => "hi",
            Self::Romanian => "ro",
            Self::Thai => "th",
            Self::Bulgarian => "bg",
            Self::Arabic => "ar",
            Self::Ukrainian => "uk",
            Self::Persian => "fa",
            Self::Bengali => "bn",
            Self::Slovak => "sk",
            Self::Latvian => "lv",
            Self::Catalan => "ca",
            Self::Croatian => "hr",
            Self::Serbian => "sr",
            Self::Bosnian => "bs",
            Self::Estonian => "et",
            Self::Tamil => "ta",
            Self::Indonesian => "id",
            Self::Telugu => "te",
            Self::Macedonian => "mk",
            Self::Slovenian => "sl",
            Self::Malayalam => "ml",
            Self::Kannada => "kn",
            Self::Albanian => "sq",
            Self::Afrikaans => "af",
            Self::Marathi => "mr",
            Self::Tagalog => "tl",
            Self::Urdu => "ur",
            Self::Romansh => "rm",
            Self::Mongolian => "mn",
            Self::Georgian => "ka",
            Self::Irish => "ga",
            Self::Multi => "multi",
        }
    }

    /// The language of an ISO 639-1 code. `nb` is Norwegian, as in
    /// [`crate::custom_format::language_code_id`]. `None` for `multi`,
    /// `any`, `original` and unknown codes.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "en" => Self::English,
            "fr" => Self::French,
            "es" => Self::Spanish,
            "de" => Self::German,
            "it" => Self::Italian,
            "da" => Self::Danish,
            "nl" => Self::Dutch,
            "ja" => Self::Japanese,
            "is" => Self::Icelandic,
            "zh" => Self::Chinese,
            "ru" => Self::Russian,
            "pl" => Self::Polish,
            "vi" => Self::Vietnamese,
            "sv" => Self::Swedish,
            "no" | "nb" => Self::Norwegian,
            "fi" => Self::Finnish,
            "tr" => Self::Turkish,
            "pt" => Self::Portuguese,
            "el" => Self::Greek,
            "ko" => Self::Korean,
            "hu" => Self::Hungarian,
            "he" => Self::Hebrew,
            "lt" => Self::Lithuanian,
            "cs" => Self::Czech,
            "hi" => Self::Hindi,
            "ro" => Self::Romanian,
            "th" => Self::Thai,
            "bg" => Self::Bulgarian,
            "ar" => Self::Arabic,
            "uk" => Self::Ukrainian,
            "fa" => Self::Persian,
            "bn" => Self::Bengali,
            "sk" => Self::Slovak,
            "lv" => Self::Latvian,
            "ca" => Self::Catalan,
            "hr" => Self::Croatian,
            "sr" => Self::Serbian,
            "bs" => Self::Bosnian,
            "et" => Self::Estonian,
            "ta" => Self::Tamil,
            "id" => Self::Indonesian,
            "te" => Self::Telugu,
            "mk" => Self::Macedonian,
            "sl" => Self::Slovenian,
            "ml" => Self::Malayalam,
            "kn" => Self::Kannada,
            "sq" => Self::Albanian,
            "af" => Self::Afrikaans,
            "mr" => Self::Marathi,
            "tl" => Self::Tagalog,
            "ur" => Self::Urdu,
            "rm" => Self::Romansh,
            "mn" => Self::Mongolian,
            "ka" => Self::Georgian,
            "ga" => Self::Irish,
            _ => return None,
        })
    }
}

/// Everything the parser reads from one release name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRelease {
    /// Movie title with separators replaced by spaces.
    pub title: String,
    /// Release year of the movie.
    pub year: Option<u16>,
    /// Resolution tag, if any.
    pub resolution: Option<Resolution>,
    /// Source; `Source::Unknown` when the name has no source tag.
    pub source: Source,
    /// Source modifier such as remux.
    pub modifier: Modifier,
    /// Video codec tag, if any.
    pub codec: Option<Codec>,
    /// Audio tags, without duplicates.
    pub audio: Vec<Audio>,
    /// Audio channels such as `5.1`, from a tag like `DDP5.1`.
    pub audio_channels: Option<String>,
    /// HDR tags, without duplicates.
    pub hdr: Vec<Hdr>,
    /// Release group.
    pub release_group: Option<String>,
    /// Edition such as `IMAX` or `Extended`.
    pub edition: Option<String>,
    /// The name has a `PROPER` tag.
    pub proper: bool,
    /// The name has a `REPACK` or `RERIP` tag.
    pub repack: bool,
    /// Revision: 1 for a first release, 2 for a proper or repack, and so on.
    pub version: u8,
    /// Language tags; empty means unknown.
    pub languages: Vec<Language>,
    /// The name says the subtitles are burned in.
    pub hardcoded_subs: bool,
    /// The name has a `3D` tag.
    pub three_d: bool,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex is valid")
}

pub(crate) const WEBSITE_LABEL: &str = r"[a-z0-9-]+";
pub(crate) const WEBSITE_TLDS_UNAMBIGUOUS: &str = "com|org|xyz";
pub(crate) const WEBSITE_TLDS_STRICT: &str = "pl|to|me|tv|io|info|net|cc";

pub(crate) fn website_tlds() -> String {
    format!("{WEBSITE_TLDS_UNAMBIGUOUS}|{WEBSITE_TLDS_STRICT}")
}

pub(crate) fn website_single_label_domain(tlds: &str) -> String {
    format!(r"{WEBSITE_LABEL}\.(?:{tlds})")
}

/// `www.` host with at least one label and a 2-6 letter TLD. The lazy label
/// stops at the first short TLD, so `www.yts.mx.Some.Movie` keeps the title.
pub(crate) fn website_www_domain() -> String {
    format!(r"www\.(?:{WEBSITE_LABEL}\.)+?[a-z]{{2,6}}")
}

static WEBSITE: LazyLock<Regex> = LazyLock::new(|| {
    let www = website_www_domain();
    let bracketed = format!(
        r"(?:{www}|{})",
        website_single_label_domain(WEBSITE_TLDS_UNAMBIGUOUS)
    );
    let bare = website_single_label_domain(&website_tlds());
    re(&format!(
        concat!(
            r"(?i)^(?:",
            r"(?:\[\s*{bracketed}\s*\]|\(\s*{bracketed}\s*\))[-._\s]*",
            r"|{www}[-._\s]+",
            // A bare domain needs a spaced hyphen so `.PL.` or title words are kept.
            r"|{bare}\s+-+\s+",
            r")",
        ),
        bracketed = bracketed,
        www = www,
        bare = bare,
    ))
});
static EXTENSION: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\.(?:mkv|mp4|avi|m4v|wmv|mov)$"));
static YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:1[89]|20)\d{2}\b"));
static RESOLUTION: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)\b(?:(?P<r480>480[pi]|640x480|848x480)|(?P<r576>576[pi])",
        r"|(?P<r720>720[pi]|1280x720|960p)|(?P<r1080>1080[pi]|1920x1080|1440p|fhd)",
        r"|(?P<r2160>2160p|3840x2160|4k|uhd))\b",
    ))
});
static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)\b(?:(?P<webrip>web[-. ]?rip|webmux|web[-. ]?cap)",
        r"|(?P<webdl>web[-. ]?dl(?:mux)?|webhd|web)",
        r"|(?P<bluray>blu[-. ]?ray|bdrip|brrip|bdmux|bdmv|bdiso|bd(?:25|50|66|100)?|uhdbd|hd[-. ]?dvd|br[-. ]?disk)",
        r"|(?P<rawhd>raw[-. ]?hd)",
        r"|(?P<tv>hdtv|pdtv|sdtv|dsr|tvrip)",
        r"|(?P<scr>(?:dvd|bd|hd)?[-. ]?scr(?:eener)?)",
        r"|(?P<regional>r\d|regional)",
        r"|(?P<dvdr>dvd[-. ]?r|dvd[59])",
        r"|(?P<dvd>dvd(?:rip|mux)?|xvidvd)",
        r"|(?P<ts>telesynch?|hd[-. ]?ts(?:rip)?|ts(?:rip)?|pdvd)",
        r"|(?P<tc>telecine|hd[-. ]?tc|tc)",
        r"|(?P<cam>camrip|(?:new|hq)?cam|hd[-. ]?cam(?:rip)?)",
        r"|(?P<wp>workprint|wp))\b",
    ))
});
/// Capture group of `SOURCE` and what it means. `dvdr` uses the remux
/// modifier because Radarr defines DVD-R as source DVD with modifier REMUX.
const SOURCES: &[(&str, Source, Modifier)] = &[
    ("webrip", Source::WebRip, Modifier::None),
    ("webdl", Source::WebDl, Modifier::None),
    ("bluray", Source::Bluray, Modifier::None),
    ("rawhd", Source::Tv, Modifier::RawHd),
    ("tv", Source::Tv, Modifier::None),
    ("scr", Source::Dvd, Modifier::Screener),
    ("regional", Source::Dvd, Modifier::Regional),
    ("dvdr", Source::Dvd, Modifier::Remux),
    ("dvd", Source::Dvd, Modifier::None),
    ("ts", Source::Telesync, Modifier::None),
    ("tc", Source::Telecine, Modifier::None),
    ("cam", Source::Cam, Modifier::None),
    ("wp", Source::Workprint, Modifier::None),
];
static REMUX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:(?:bd|uhd)[-. ]?)?remux\b"));
static BR_DISK: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:complete|iso|bdiso|bdmv|bd(?:25|50|66|100)|br[-. ]?disk)\b"));
static CODEC: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)\b(?:(?P<x264>x264|h[. ]?264|avc)|(?P<x265>x265|h[. ]?265|hevc)",
        r"|(?P<av1>av1)|(?P<xvid>xvid))\b",
    ))
});
static DTS_HD_MA: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bdts[-. ]?(?:hd[-. ]?)?ma\b"));
static DTS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bdts\b"));
static TRUE_HD: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\btrue[-. ]?hd\b"));
static EAC3: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:(?:e-?ac-?3|ddp|ddplus)(?:\d[. ]\d)?\b|dd\+)"));
static AC3: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(?:ac-?3|dd)(?:\d[. ]\d)?\b"));
static AAC: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\baac(?:\d[. ]\d)?\b"));
static ATMOS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\batmos\b"));
static AUDIO_CHANNELS: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?:^|[^0-9])(?P<channels>[1-8]\.[0-2])(?:[^0-9]|$)"));
static DOLBY_VISION: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:dv|dovi|dolby[. ]?vision)\b"));
static HDR10_PLUS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bhdr10(?:\+|p\b|plus\b)"));
static HDR10: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\bhdr(?:10)?\b"));
static EDITION: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)\b(?:(?:the[. ])?(?:(?:recut|extended|ultimate)[. ])?",
        r"(?:director.?s|collector.?s|theatrical|ultimate|extended|despecialized",
        r"|(?:special|rouge|final|assembly|imperial|diamond|signature|hunter|rekall)[. ](?:cut|edition|version)",
        r"|\d{2,3}(?:th)?[. ]anniversary)",
        r"(?:[. ](?:cut|edition|version))?",
        r"(?:[. ](?:extended|uncensored|remastered|unrated|uncut|open.?matte|imax|fan.?edit))?",
        r"|uncensored|remastered|unrated|uncut|open.?matte|imax|fan.?edit|restored|[234]in1)\b",
    ))
});
static REVISION: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(proper|repack|rerip)(\d)?\b"));
static HARDCODED_SUBS: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(?:hc|subbed|hardsubs?|hardcoded|korsub)\b"));
static THREE_D: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b3d\b"));
/// Repost suffixes after the real group, as in the TV parser
/// (`tv_release::REPOST_SUFFIX`): `-NTb-Obfuscated` is group `NTb`.
static REPOST_SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)(?:-(?:rp|1|nzbgeek|\[n-z-b\]|obfuscated|scrambled|sample|pre|postbot|xpost",
        r"|rakuv[a-z0-9]*|whiterev|buymore|asrequested|alternativetorequested|gerov",
        r"|z0ids3n|chamele0n|4p|4planet|altezachen|repackpost))+$",
    ))
});
static HYPHEN_GROUP_ONE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)-([a-z0-9]+)(?:\[\w+\])?\s*$"));
/// Two-part hyphen group at the end, as in the TV parser: `-YTS-MX`.
static HYPHEN_GROUP_TWO: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)-([a-z0-9]+)-([a-z0-9]+)(?:\[\w+\])?\s*$"));
/// Text after a last hyphen that is the end of a tag, not a group. The same
/// list as the TV parser (`tv_release::NOT_GROUP_WORD`), so a trailing codec,
/// source, audio, HDR, resolution, revision or language tag is never taken
/// for the group.
static NOT_GROUP: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"(?i)^(?:dl|ray|rip|hd|x|ma|es|en|cat|eng|jap|jpn|ger|fra|fre|ita|spa|esp|rus|pol|pl",
        r"|hdrip|r|disk|bit|\d{1,2}(?:bit)?|\d{3,4}[pi]|[se]\d+|[0-9a-f]{8}",
        r"|264|265|266|x264|x265|x266|h264|h265|hevc|avc|av1|xvid|divx",
        r"|aac|ac3|eac3|dts|flac|opus|truehd|atmos|dd|ddp",
        r"|hdr|hdr10|dv|dovi|sdr|remux|proper|repack|rerip|v\d",
        r"|web|webdl|webrip|hdtv|sdtv|pdtv|dsr|dvd|dvdrip|bd|bdrip|brrip|bluray",
        r"|batch|complete|subs?|dub|dubbed|dual|multi|raw|ova|ovd|special|unrated)$",
    ))
});
static BRACKET_GROUP: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\[([a-z0-9][a-z0-9 ._-]*)\]\s*$"));

/// Lowercase language tag and its language. The English name of every
/// language in Radarr's list, plus the French tag variants scene releases
/// use for French.
const LANGUAGES: &[(&str, Language)] = &[
    ("english", Language::English),
    ("french", Language::French),
    ("truefrench", Language::French),
    ("vff", Language::French),
    ("vfq", Language::French),
    ("vostfr", Language::French),
    ("spanish", Language::Spanish),
    ("german", Language::German),
    ("italian", Language::Italian),
    ("danish", Language::Danish),
    ("dutch", Language::Dutch),
    ("japanese", Language::Japanese),
    ("icelandic", Language::Icelandic),
    ("chinese", Language::Chinese),
    ("russian", Language::Russian),
    ("polish", Language::Polish),
    ("vietnamese", Language::Vietnamese),
    ("swedish", Language::Swedish),
    ("norwegian", Language::Norwegian),
    ("finnish", Language::Finnish),
    ("turkish", Language::Turkish),
    ("portuguese", Language::Portuguese),
    ("greek", Language::Greek),
    ("korean", Language::Korean),
    ("hungarian", Language::Hungarian),
    ("hebrew", Language::Hebrew),
    ("lithuanian", Language::Lithuanian),
    ("czech", Language::Czech),
    ("hindi", Language::Hindi),
    ("romanian", Language::Romanian),
    ("thai", Language::Thai),
    ("bulgarian", Language::Bulgarian),
    ("arabic", Language::Arabic),
    ("ukrainian", Language::Ukrainian),
    ("persian", Language::Persian),
    ("bengali", Language::Bengali),
    ("slovak", Language::Slovak),
    ("latvian", Language::Latvian),
    ("catalan", Language::Catalan),
    ("croatian", Language::Croatian),
    ("serbian", Language::Serbian),
    ("bosnian", Language::Bosnian),
    ("estonian", Language::Estonian),
    ("tamil", Language::Tamil),
    ("indonesian", Language::Indonesian),
    ("telugu", Language::Telugu),
    ("macedonian", Language::Macedonian),
    ("slovenian", Language::Slovenian),
    ("malayalam", Language::Malayalam),
    ("kannada", Language::Kannada),
    ("albanian", Language::Albanian),
    ("afrikaans", Language::Afrikaans),
    ("marathi", Language::Marathi),
    ("tagalog", Language::Tagalog),
    ("urdu", Language::Urdu),
    ("romansh", Language::Romansh),
    ("mongolian", Language::Mongolian),
    ("georgian", Language::Georgian),
    ("irish", Language::Irish),
    ("multi", Language::Multi),
];
static LANGUAGE: LazyLock<Regex> = LazyLock::new(|| {
    let words: Vec<&str> = LANGUAGES.iter().map(|(word, _)| *word).collect();
    re(&format!(r"(?i)\b(?:{})\b", words.join("|")))
});

/// Parses a movie release name. Never fails and never panics.
pub fn parse(name: &str) -> ParsedRelease {
    // `_` is a word character for `\b`; `.` has the same length, so offsets hold.
    let normalized = name.trim().replace('_', ".");
    if let Some(found) = WEBSITE.find(&normalized) {
        let candidate = parse_normalized(&normalized[found.end()..]);
        if candidate_has_title(&candidate) {
            return candidate;
        }
    }
    parse_normalized(&normalized)
}

fn candidate_has_title(parsed: &ParsedRelease) -> bool {
    !parsed.title.is_empty()
        && !(parsed.year.is_none() && is_year_token(&parsed.title))
        && !title_is_release_metadata(&parsed.title)
}

pub(crate) fn is_year_token(text: &str) -> bool {
    let text = text.trim();
    YEAR.find(text)
        .is_some_and(|m| m.start() == 0 && m.end() == text.len())
}

pub(crate) fn title_is_release_metadata(title: &str) -> bool {
    let title = title.trim();
    if title.is_empty() {
        return true;
    }
    title.split_whitespace().all(word_is_release_metadata)
}

fn word_is_release_metadata(word: &str) -> bool {
    let cleaned = word.trim_matches(['(', ')', '[', ']']);
    if cleaned.is_empty() {
        return false;
    }
    let tags = [
        &*RESOLUTION,
        &*SOURCE,
        &*CODEC,
        &*EDITION,
        &*REVISION,
        &*REMUX,
        &*BR_DISK,
        &*HDR10_PLUS,
        &*HDR10,
        &*DOLBY_VISION,
        &*ATMOS,
        &*DTS_HD_MA,
        &*DTS,
        &*TRUE_HD,
        &*EAC3,
        &*AC3,
        &*AAC,
        &*HARDCODED_SUBS,
        &*THREE_D,
    ];
    if tags.iter().any(|regex| full_match(regex, cleaned)) {
        return true;
    }
    let Some((tag, rest)) = cleaned.split_once('-') else {
        return false;
    };
    !tag.is_empty() && !rest.is_empty() && tags.iter().any(|regex| full_match(regex, tag))
}

fn full_match(regex: &Regex, text: &str) -> bool {
    regex
        .find(text)
        .is_some_and(|m| m.start() == 0 && m.end() == text.len())
}

fn parse_normalized(name: &str) -> ParsedRelease {
    let name = EXTENSION.replace(name, "");
    let name: &str = &name;

    // The year is the last year-like token that leaves a title before it,
    // so `2001.A.Space.Odyssey.1968` has the title `2001 A Space Odyssey`.
    let year = YEAR
        .find_iter(name)
        .filter(|m| !clean_title(&name[..m.start()]).is_empty())
        .last();
    let (title_end, tags_start) = match year {
        Some(m) => (m.start(), m.end()),
        None => {
            let first_tag = [&*RESOLUTION, &*SOURCE, &*CODEC, &*EDITION, &*REVISION]
                .iter()
                .filter_map(|regex| regex.find(name))
                .map(|m| m.start())
                .filter(|&start| start > 0)
                .min()
                .unwrap_or(name.len());
            (first_tag, first_tag)
        }
    };

    let rest = &name[tags_start..];
    let (release_group, tags_owned) = extract_release_group(rest);
    let tags: &str = &tags_owned;

    let (source, modifier) = source(tags);
    let mut parsed = ParsedRelease {
        title: clean_title(&name[..title_end]),
        year: year.and_then(|m| m.as_str().parse().ok()),
        resolution: resolution(tags),
        source,
        modifier,
        codec: codec(tags),
        audio: audio(tags),
        audio_channels: audio_channels(tags),
        hdr: hdr(tags),
        release_group,
        edition: EDITION.find(tags).map(|m| m.as_str().replace('.', " ")),
        proper: false,
        repack: false,
        version: 1,
        languages: languages(tags),
        hardcoded_subs: hardcoded_subs(tags),
        three_d: THREE_D.is_match(tags),
    };
    for c in REVISION.captures_iter(tags) {
        if c[1].eq_ignore_ascii_case("proper") {
            parsed.proper = true;
        } else {
            parsed.repack = true;
        }
        let number = c.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(1);
        parsed.version = parsed.version.max(1 + number);
    }
    parsed
}

/// The release group of the tags region and the region without the group
/// token, mirroring the TV parser (`tv_release::extract_release_group`):
/// repost suffixes (`-NTb-Obfuscated`) come off first, a trailing language
/// word after the group (`-SKGTV English`) does not hide it but still counts
/// as a language tag, two-part hyphen groups (`-YTS-MX`) are one group, and a
/// trailing tag (`-x265`, `-PROPER`, `-1080p`, `[1080p]`) is no group. With no
/// group the region is returned unchanged.
fn extract_release_group(rest: &str) -> (Option<String>, String) {
    let trimmed = rest.trim_end();
    let without_repost = REPOST_SUFFIX
        .find(trimmed)
        .map_or(trimmed.len(), |m| m.start());
    let mut search_end = trimmed[..without_repost]
        .trim_end_matches([' ', '-', '.'])
        .len();
    // A trailing language word after `-GROUP` is not part of the group.
    let candidate = &trimmed[..search_end];
    if let Some(index) = candidate.rfind([' ', '.']) {
        let last = &candidate[index + 1..];
        if !last.is_empty() && !languages(last).is_empty() {
            search_end = index;
        }
    }
    let search = &trimmed[..search_end];

    let found = HYPHEN_GROUP_TWO
        .captures(search)
        .filter(|c| is_valid_hyphen_group(&c[1]) && is_valid_hyphen_group(&c[2]))
        .map(|c| (format!("{}-{}", &c[1], &c[2]), c.get(0).expect("group 0")))
        .or_else(|| {
            HYPHEN_GROUP_ONE
                .captures(search)
                .filter(|c| is_valid_hyphen_group(&c[1]))
                .map(|c| (c[1].to_string(), c.get(0).expect("group 0")))
        })
        .or_else(|| {
            BRACKET_GROUP.captures(search).and_then(|c| {
                let group = c[1].trim();
                is_valid_bracket_group(group)
                    .then(|| (group.to_string(), c.get(0).expect("group 0")))
            })
        });
    match found {
        Some((group, matched)) => {
            let mut tags = String::with_capacity(rest.len());
            tags.push_str(&rest[..matched.start()]);
            tags.push_str(&rest[matched.end()..]);
            (Some(group), tags)
        }
        None => (None, rest.to_string()),
    }
}

fn is_valid_hyphen_group(group: &str) -> bool {
    !group.is_empty()
        && !group.bytes().all(|b| b.is_ascii_digit())
        && !NOT_GROUP.is_match(group)
        && languages(group).is_empty()
}

fn is_valid_bracket_group(group: &str) -> bool {
    !group.is_empty()
        && !group.bytes().all(|b| b.is_ascii_digit())
        && !NOT_GROUP.is_match(group)
        && !RESOLUTION.is_match(group)
        && !SOURCE.is_match(group)
        && codec(group).is_none()
        && audio(group).is_empty()
        && hdr(group).is_empty()
        && languages(group).is_empty()
}

/// Radarr quality name for parsed facts. Temporary: issue #40 adds the
/// quality enum with Radarr ids, which must replace this function.
pub fn quality_name(
    source: Source,
    modifier: Modifier,
    resolution: Option<Resolution>,
) -> &'static str {
    use Resolution::{R480p, R576p, R720p, R1080p, R2160p};
    match (source, modifier, resolution) {
        (_, Modifier::RawHd, _) => "Raw-HD",
        (_, Modifier::BrDisk, _) => "BR-DISK",
        (_, Modifier::Screener, _) => "DVDSCR",
        (_, Modifier::Regional, _) => "REGIONAL",
        (Source::Unknown, _, _) => "Unknown",
        (Source::Workprint, _, _) => "WORKPRINT",
        (Source::Cam, _, _) => "CAM",
        (Source::Telesync, _, _) => "TELESYNC",
        (Source::Telecine, _, _) => "TELECINE",
        (Source::Dvd, Modifier::Remux, _) => "DVD-R",
        (Source::Dvd, _, _) => "DVD",
        (Source::Tv, _, Some(R2160p)) => "HDTV-2160p",
        (Source::Tv, _, Some(R1080p)) => "HDTV-1080p",
        (Source::Tv, _, Some(R720p)) => "HDTV-720p",
        (Source::Tv, _, _) => "SDTV",
        (Source::WebDl, _, Some(R2160p)) => "WEBDL-2160p",
        (Source::WebDl, _, Some(R1080p)) => "WEBDL-1080p",
        (Source::WebDl, _, Some(R720p)) => "WEBDL-720p",
        (Source::WebDl, _, _) => "WEBDL-480p",
        (Source::WebRip, _, Some(R2160p)) => "WEBRip-2160p",
        (Source::WebRip, _, Some(R1080p)) => "WEBRip-1080p",
        (Source::WebRip, _, Some(R720p)) => "WEBRip-720p",
        (Source::WebRip, _, _) => "WEBRip-480p",
        (Source::Bluray, Modifier::Remux, Some(R2160p)) => "Remux-2160p",
        (Source::Bluray, Modifier::Remux, Some(R1080p) | None) => "Remux-1080p",
        (Source::Bluray, _, Some(R2160p)) => "Bluray-2160p",
        (Source::Bluray, _, Some(R1080p)) => "Bluray-1080p",
        (Source::Bluray, _, Some(R576p)) => "Bluray-576p",
        (Source::Bluray, _, Some(R480p)) => "Bluray-480p",
        (Source::Bluray, _, Some(R720p) | None) => "Bluray-720p",
    }
}

fn clean_title(raw: &str) -> String {
    let words: Vec<&str> = raw
        .split(|c: char| c == '.' || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect();
    words
        .join(" ")
        .trim_start_matches([' ', '-'])
        .trim_end_matches([' ', '-', '(', '['])
        .to_string()
}

fn resolution(tags: &str) -> Option<Resolution> {
    let c = RESOLUTION.captures(tags)?;
    [
        ("r480", Resolution::R480p),
        ("r576", Resolution::R576p),
        ("r720", Resolution::R720p),
        ("r1080", Resolution::R1080p),
        ("r2160", Resolution::R2160p),
    ]
    .into_iter()
    .find(|(group, _)| c.name(group).is_some())
    .map(|(_, resolution)| resolution)
}

fn source(tags: &str) -> (Source, Modifier) {
    let (source, modifier) = SOURCE
        .captures(tags)
        .and_then(|c| SOURCES.iter().find(|(group, _, _)| c.name(group).is_some()))
        .map_or(
            (Source::Unknown, Modifier::None),
            |&(_, source, modifier)| (source, modifier),
        );
    // A remux or a disc image without another source is a Blu-ray.
    if matches!(source, Source::Bluray | Source::Unknown) {
        if REMUX.is_match(tags) {
            return (Source::Bluray, Modifier::Remux);
        }
        if BR_DISK.is_match(tags) {
            return (Source::Bluray, Modifier::BrDisk);
        }
    }
    (source, modifier)
}

pub(crate) fn codec(tags: &str) -> Option<Codec> {
    let c = CODEC.captures(tags)?;
    [
        ("x264", Codec::X264),
        ("x265", Codec::X265),
        ("av1", Codec::Av1),
        ("xvid", Codec::Xvid),
    ]
    .into_iter()
    .find(|(group, _)| c.name(group).is_some())
    .map(|(_, codec)| codec)
}

pub(crate) fn audio(tags: &str) -> Vec<Audio> {
    let mut audio = Vec::new();
    if AAC.is_match(tags) {
        audio.push(Audio::Aac);
    }
    // `DD+` also matches the AC3 pattern, so EAC3 wins.
    if EAC3.is_match(tags) {
        audio.push(Audio::Eac3);
    } else if AC3.is_match(tags) {
        audio.push(Audio::Ac3);
    }
    if DTS_HD_MA.is_match(tags) {
        audio.push(Audio::DtsHdMa);
    } else if DTS.is_match(tags) {
        audio.push(Audio::Dts);
    }
    if TRUE_HD.is_match(tags) {
        audio.push(Audio::TrueHd);
    }
    if ATMOS.is_match(tags) {
        audio.push(Audio::Atmos);
    }
    audio
}

fn audio_channels(tags: &str) -> Option<String> {
    AUDIO_CHANNELS
        .captures(tags)
        .map(|captures| captures["channels"].to_owned())
}

pub(crate) fn hdr(tags: &str) -> Vec<Hdr> {
    let mut hdr = Vec::new();
    if HDR10_PLUS.is_match(tags) {
        hdr.push(Hdr::Hdr10Plus);
    } else if HDR10.is_match(tags) {
        hdr.push(Hdr::Hdr10);
    }
    if DOLBY_VISION.is_match(tags) {
        hdr.push(Hdr::DolbyVision);
    }
    hdr
}

pub(crate) fn languages(tags: &str) -> Vec<Language> {
    let mut found = Vec::new();
    for m in LANGUAGE.find_iter(tags) {
        let word = m.as_str().to_ascii_lowercase();
        if let Some((_, language)) = LANGUAGES.iter().find(|(tag, _)| *tag == word)
            && !found.contains(language)
        {
            found.push(*language);
        }
    }
    found
}

pub(crate) fn hardcoded_subs(tags: &str) -> bool {
    HARDCODED_SUBS.is_match(tags)
}
