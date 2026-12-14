//! The naming settings and their live preview (docs/09-filesystem.md,
//! "Naming templates" and "Naming templates for TV"). The engine is
//! `unseenarr_core::naming`.

use axum::Json;
use axum::extract::State;
use db::settings::{get_bool, get_string, set_bool, set_string};
use serde::{Deserialize, Serialize};
use unseenarr_core::naming::{
    self, ColonReplacement, MovieFacts, MultiEpisodeStyle, NamingConfig, SeriesFacts,
    TemplateError, validate_template, validate_tv_template,
};
use utoipa::ToSchema;

use crate::AppState;
use crate::access::{Require, SettingsManage, SettingsRead};
use crate::audit::{Actor, Changes, ClientIp, Event, record};
use crate::error::Problem;

const MOVIE_FOLDER: &str = "naming.movie_folder";
const MOVIE_FILE: &str = "naming.movie_file";
const RENAME_MOVIES: &str = "naming.rename_movies";
const SHOW_FOLDER: &str = "naming.show_folder";
const SEASON_FOLDER: &str = "naming.season_folder";
const SPECIALS_FOLDER: &str = "naming.specials_folder";
const EPISODE_STANDARD: &str = "naming.episode_standard";
const EPISODE_DAILY: &str = "naming.episode_daily";
const EPISODE_ANIME: &str = "naming.episode_anime";
const MULTI_EPISODE_STYLE: &str = "naming.multi_episode_style";
const RENAME_EPISODES: &str = "naming.rename_episodes";
const REPLACE_ILLEGAL: &str = "naming.replace_illegal_characters";
const COLON: &str = "naming.colon_replacement";

fn failed(error: impl std::fmt::Display) -> Problem {
    tracing::error!(%error, "naming settings");
    Problem::internal()
}

fn overridden(key: &str) -> Problem {
    let mut problem = Problem::conflict("setting_overridden", "The environment sets this setting");
    problem.detail = Some(format!(
        "{key} is set by {} and cannot be changed here. Remove the variable to edit it.",
        db::settings::Overrides::var_name(key)
    ));
    problem
}

async fn text(state: &AppState, key: &str) -> Result<Option<String>, Problem> {
    if let Some(value) = state.settings_overrides.get(key) {
        return Ok(Some(value.expose().to_owned()));
    }
    get_string(&state.db, key).await.map_err(failed)
}

async fn flag(state: &AppState, key: &str) -> Result<Option<bool>, Problem> {
    if let Some(value) = state.settings_overrides.get(key) {
        return Ok(Some(!matches!(
            value.expose().to_ascii_lowercase().as_str(),
            "false" | "0" | "no"
        )));
    }
    get_bool(&state.db, key).await.map_err(failed)
}

/// The stored settings with the defaults for what is not stored.
pub async fn config(state: &AppState) -> Result<NamingConfig, Problem> {
    let defaults = NamingConfig::default();
    Ok(NamingConfig {
        movie_folder: text(state, MOVIE_FOLDER)
            .await?
            .unwrap_or(defaults.movie_folder),
        movie_file: text(state, MOVIE_FILE)
            .await?
            .unwrap_or(defaults.movie_file),
        rename_movies: flag(state, RENAME_MOVIES)
            .await?
            .unwrap_or(defaults.rename_movies),
        show_folder: text(state, SHOW_FOLDER)
            .await?
            .unwrap_or(defaults.show_folder),
        season_folder: text(state, SEASON_FOLDER)
            .await?
            .unwrap_or(defaults.season_folder),
        specials_folder: text(state, SPECIALS_FOLDER)
            .await?
            .unwrap_or(defaults.specials_folder),
        episode_standard: text(state, EPISODE_STANDARD)
            .await?
            .unwrap_or(defaults.episode_standard),
        episode_daily: text(state, EPISODE_DAILY)
            .await?
            .unwrap_or(defaults.episode_daily),
        episode_anime: text(state, EPISODE_ANIME)
            .await?
            .unwrap_or(defaults.episode_anime),
        multi_episode_style: text(state, MULTI_EPISODE_STYLE)
            .await?
            .and_then(|value| MultiEpisodeStyle::parse(&value))
            .unwrap_or(defaults.multi_episode_style),
        rename_episodes: flag(state, RENAME_EPISODES)
            .await?
            .unwrap_or(defaults.rename_episodes),
        replace_illegal_characters: flag(state, REPLACE_ILLEGAL)
            .await?
            .unwrap_or(defaults.replace_illegal_characters),
        colon_replacement: text(state, COLON)
            .await?
            .and_then(|value| ColonReplacement::parse(&value))
            .unwrap_or(defaults.colon_replacement),
    })
}

/// The folder for a new movie, from the stored folder template. The default
/// template is the fallback when the stored one renders nothing for this movie.
pub async fn movie_folder(
    state: &AppState,
    movie: &db::movies::Metadata,
    collection: Option<&str>,
) -> Result<String, Problem> {
    let facts = MovieFacts {
        title: movie.title.clone(),
        original_title: movie.original_title.clone(),
        year: movie.year,
        collection: collection.map(str::to_owned),
        imdb_id: movie.imdb_id.clone(),
        tmdb_id: movie.tmdb_id,
    };
    let folder = config(state).await?.movie_folder(&facts);
    Ok(if folder.is_empty() {
        naming::movie_folder_name(&movie.title, movie.year)
    } else {
        folder
    })
}

/// The folder for a new show, from the stored show folder template. The
/// default template (`{Series Title}`) is the fallback when the stored one
/// renders nothing for this show, so a new show always has a folder name.
pub async fn show_folder(state: &AppState, series: &SeriesFacts) -> Result<String, Problem> {
    let folder = config(state).await?.show_folder(series);
    Ok(if folder.is_empty() {
        NamingConfig::default().show_folder(series)
    } else {
        folder
    })
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NamingSettings {
    /// Template of the movie folder, for example
    /// `{Movie Title} ({Release Year})`.
    movie_folder: String,
    /// Template of the movie file name, without the extension.
    movie_file: String,
    /// Off: an imported file keeps its original name.
    rename_movies: bool,
    /// Template of the show folder. The Sonarr default is `{Series Title}`.
    show_folder: String,
    /// Template of a season folder, for example `Season {season}`.
    season_folder: String,
    /// Template of the specials folder (season 0).
    specials_folder: String,
    /// Template of a standard episode file name, without the extension.
    episode_standard: String,
    /// Template of a daily episode file name, without the extension.
    episode_daily: String,
    /// Template of an anime episode file name, without the extension.
    episode_anime: String,
    /// How a file covering several episodes writes their numbers:
    /// `extend`, `duplicate`, `repeat`, `scene`, `range` or
    /// `prefixed_range` (the default).
    multi_episode_style: String,
    /// Off: an imported episode file keeps its original name.
    rename_episodes: bool,
    /// Off: illegal characters are removed instead of replaced.
    replace_illegal_characters: bool,
    /// How a colon is written: `delete`, `dash`, `spaceDash`,
    /// `spaceDashSpace` or `smart`.
    colon_replacement: String,
    /// Fields set by an environment variable (`UNSEENARR_SETTING_...`). They are
    /// read-only: a change is refused with 409 `setting_overridden`.
    overridden: Vec<&'static str>,
}

/// A field that is absent keeps the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NamingSettingsPatch {
    movie_folder: Option<String>,
    movie_file: Option<String>,
    rename_movies: Option<bool>,
    show_folder: Option<String>,
    season_folder: Option<String>,
    specials_folder: Option<String>,
    episode_standard: Option<String>,
    episode_daily: Option<String>,
    episode_anime: Option<String>,
    /// `extend`, `duplicate`, `repeat`, `scene`, `range` or
    /// `prefixed_range`.
    multi_episode_style: Option<String>,
    rename_episodes: Option<bool>,
    replace_illegal_characters: Option<bool>,
    /// `delete`, `dash`, `spaceDash`, `spaceDashSpace` or `smart`.
    colon_replacement: Option<String>,
}

const FIELDS: [(&str, &str); 13] = [
    ("movieFolder", MOVIE_FOLDER),
    ("movieFile", MOVIE_FILE),
    ("renameMovies", RENAME_MOVIES),
    ("showFolder", SHOW_FOLDER),
    ("seasonFolder", SEASON_FOLDER),
    ("specialsFolder", SPECIALS_FOLDER),
    ("episodeStandard", EPISODE_STANDARD),
    ("episodeDaily", EPISODE_DAILY),
    ("episodeAnime", EPISODE_ANIME),
    ("multiEpisodeStyle", MULTI_EPISODE_STYLE),
    ("renameEpisodes", RENAME_EPISODES),
    ("replaceIllegalCharacters", REPLACE_ILLEGAL),
    ("colonReplacement", COLON),
];

async fn current(state: &AppState) -> Result<NamingSettings, Problem> {
    let config = config(state).await?;
    Ok(NamingSettings {
        movie_folder: config.movie_folder,
        movie_file: config.movie_file,
        rename_movies: config.rename_movies,
        show_folder: config.show_folder,
        season_folder: config.season_folder,
        specials_folder: config.specials_folder,
        episode_standard: config.episode_standard,
        episode_daily: config.episode_daily,
        episode_anime: config.episode_anime,
        multi_episode_style: config.multi_episode_style.as_str().to_owned(),
        rename_episodes: config.rename_episodes,
        replace_illegal_characters: config.replace_illegal_characters,
        colon_replacement: config.colon_replacement.as_str().to_owned(),
        overridden: FIELDS
            .iter()
            .filter(|(_, key)| state.settings_overrides.contains(key))
            .map(|(field, _)| *field)
            .collect(),
    })
}

fn invalid_template(field: &str, error: &TemplateError) -> Problem {
    Problem::validation(field, &error.to_string())
}

/// Applies the patch to `config`; a bad template or colon rule is a 422.
fn apply(config: &mut NamingConfig, patch: &NamingSettingsPatch) -> Result<(), Problem> {
    let (movie, file) = naming::sample();
    if let Some(template) = &patch.movie_folder {
        validate_template(template).map_err(|error| invalid_template("movieFolder", &error))?;
        config.movie_folder.clone_from(template);
        if config.movie_folder(&movie).is_empty() {
            return Err(Problem::validation("movieFolder", "must produce a name"));
        }
    }
    if let Some(template) = &patch.movie_file {
        validate_template(template).map_err(|error| invalid_template("movieFile", &error))?;
        config.movie_file.clone_from(template);
        if config.movie_file(&movie, &file).is_empty() {
            return Err(Problem::validation("movieFile", "must produce a name"));
        }
    }
    if let Some(value) = patch.rename_movies {
        config.rename_movies = value;
    }
    let (series, episode) = naming::tv_sample();
    if let Some(template) = &patch.show_folder {
        validate_tv_template(template).map_err(|error| invalid_template("showFolder", &error))?;
        config.show_folder.clone_from(template);
        if config.show_folder(&series).is_empty() {
            return Err(Problem::validation("showFolder", "must produce a name"));
        }
    }
    if let Some(template) = &patch.season_folder {
        validate_tv_template(template).map_err(|error| invalid_template("seasonFolder", &error))?;
        config.season_folder.clone_from(template);
        if config.season_folder(&series, true, 1).is_empty() {
            return Err(Problem::validation("seasonFolder", "must produce a name"));
        }
    }
    if let Some(template) = &patch.specials_folder {
        validate_tv_template(template)
            .map_err(|error| invalid_template("specialsFolder", &error))?;
        config.specials_folder.clone_from(template);
        if config.season_folder(&series, true, 0).is_empty() {
            return Err(Problem::validation("specialsFolder", "must produce a name"));
        }
    }
    for (field, template, kind) in [
        ("episodeStandard", &patch.episode_standard, "standard"),
        ("episodeDaily", &patch.episode_daily, "daily"),
        ("episodeAnime", &patch.episode_anime, "anime"),
    ] {
        if let Some(template) = template {
            validate_tv_template(template).map_err(|error| invalid_template(field, &error))?;
            match kind {
                "daily" => config.episode_daily.clone_from(template),
                "anime" => config.episode_anime.clone_from(template),
                _ => config.episode_standard.clone_from(template),
            }
            let mut sample_episode = episode.clone();
            sample_episode.series_type = kind.to_owned();
            if config.episode_file(&sample_episode).is_empty() {
                return Err(Problem::validation(field, "must produce a name"));
            }
        }
    }
    if let Some(value) = &patch.multi_episode_style {
        config.multi_episode_style = MultiEpisodeStyle::parse(value).ok_or_else(|| {
            Problem::validation(
                "multiEpisodeStyle",
                "must be extend, duplicate, repeat, scene, range or prefixed_range",
            )
        })?;
    }
    if let Some(value) = patch.rename_episodes {
        config.rename_episodes = value;
    }
    if let Some(value) = patch.replace_illegal_characters {
        config.replace_illegal_characters = value;
    }
    if let Some(value) = &patch.colon_replacement {
        config.colon_replacement = ColonReplacement::parse(value).ok_or_else(|| {
            Problem::validation(
                "colonReplacement",
                "must be delete, dash, spaceDash, spaceDashSpace or smart",
            )
        })?;
    }
    Ok(())
}

/// The naming settings.
#[utoipa::path(
    get,
    path = "/api/v1/settings/naming",
    tag = "settings",
    responses(
        (status = 200, description = "The settings", body = NamingSettings),
        (status = 403, description = "Permission denied", body = Problem),
    )
)]
pub async fn get_naming(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
) -> Result<Json<NamingSettings>, Problem> {
    current(&state).await.map(Json)
}

/// Changes the naming settings. A template with an unknown token is refused.
#[utoipa::path(
    put,
    path = "/api/v1/settings/naming",
    tag = "settings",
    request_body = NamingSettingsPatch,
    responses(
        (status = 200, description = "The settings after the change", body = NamingSettings),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 409, description = "The environment sets this setting", body = Problem),
        (status = 422, description = "Validation failed", body = Problem),
    )
)]
pub async fn update_naming(
    caller: Require<SettingsManage>,
    State(state): State<AppState>,
    ip: ClientIp,
    Json(body): Json<NamingSettingsPatch>,
) -> Result<Json<NamingSettings>, Problem> {
    let mut changed = config(&state).await?;
    apply(&mut changed, &body)?;
    let sent = [
        body.movie_folder.is_some(),
        body.movie_file.is_some(),
        body.rename_movies.is_some(),
        body.show_folder.is_some(),
        body.season_folder.is_some(),
        body.specials_folder.is_some(),
        body.episode_standard.is_some(),
        body.episode_daily.is_some(),
        body.episode_anime.is_some(),
        body.multi_episode_style.is_some(),
        body.rename_episodes.is_some(),
        body.replace_illegal_characters.is_some(),
        body.colon_replacement.is_some(),
    ];
    for ((_, key), sent) in FIELDS.iter().zip(sent) {
        if sent && state.settings_overrides.contains(key) {
            return Err(overridden(key));
        }
    }

    let before = current(&state).await?;
    let db = &state.db;
    if body.movie_folder.is_some() {
        set_string(db, MOVIE_FOLDER, &changed.movie_folder)
            .await
            .map_err(failed)?;
    }
    if body.movie_file.is_some() {
        set_string(db, MOVIE_FILE, &changed.movie_file)
            .await
            .map_err(failed)?;
    }
    if body.rename_movies.is_some() {
        set_bool(db, RENAME_MOVIES, changed.rename_movies)
            .await
            .map_err(failed)?;
    }
    if body.show_folder.is_some() {
        set_string(db, SHOW_FOLDER, &changed.show_folder)
            .await
            .map_err(failed)?;
    }
    if body.season_folder.is_some() {
        set_string(db, SEASON_FOLDER, &changed.season_folder)
            .await
            .map_err(failed)?;
    }
    if body.specials_folder.is_some() {
        set_string(db, SPECIALS_FOLDER, &changed.specials_folder)
            .await
            .map_err(failed)?;
    }
    if body.episode_standard.is_some() {
        set_string(db, EPISODE_STANDARD, &changed.episode_standard)
            .await
            .map_err(failed)?;
    }
    if body.episode_daily.is_some() {
        set_string(db, EPISODE_DAILY, &changed.episode_daily)
            .await
            .map_err(failed)?;
    }
    if body.episode_anime.is_some() {
        set_string(db, EPISODE_ANIME, &changed.episode_anime)
            .await
            .map_err(failed)?;
    }
    if body.multi_episode_style.is_some() {
        set_string(
            db,
            MULTI_EPISODE_STYLE,
            changed.multi_episode_style.as_str(),
        )
        .await
        .map_err(failed)?;
    }
    if body.rename_episodes.is_some() {
        set_bool(db, RENAME_EPISODES, changed.rename_episodes)
            .await
            .map_err(failed)?;
    }
    if body.replace_illegal_characters.is_some() {
        set_bool(db, REPLACE_ILLEGAL, changed.replace_illegal_characters)
            .await
            .map_err(failed)?;
    }
    if body.colon_replacement.is_some() {
        set_string(db, COLON, changed.colon_replacement.as_str())
            .await
            .map_err(failed)?;
    }
    let after = current(&state).await?;

    let changes = Changes::new()
        .field("movieFolder", &before.movie_folder, &after.movie_folder)
        .field("movieFile", &before.movie_file, &after.movie_file)
        .field("renameMovies", before.rename_movies, after.rename_movies)
        .field("showFolder", &before.show_folder, &after.show_folder)
        .field("seasonFolder", &before.season_folder, &after.season_folder)
        .field(
            "specialsFolder",
            &before.specials_folder,
            &after.specials_folder,
        )
        .field(
            "episodeStandard",
            &before.episode_standard,
            &after.episode_standard,
        )
        .field("episodeDaily", &before.episode_daily, &after.episode_daily)
        .field("episodeAnime", &before.episode_anime, &after.episode_anime)
        .field(
            "multiEpisodeStyle",
            &before.multi_episode_style,
            &after.multi_episode_style,
        )
        .field(
            "renameEpisodes",
            before.rename_episodes,
            after.rename_episodes,
        )
        .field(
            "replaceIllegalCharacters",
            before.replace_illegal_characters,
            after.replace_illegal_characters,
        )
        .field(
            "colonReplacement",
            &before.colon_replacement,
            &after.colon_replacement,
        );
    let event = Event::new("setting.updated")
        .target("setting", "naming")
        .data(changes.into_data());
    record(&state, &Actor::of(&state, &caller).await, &ip, event).await;
    Ok(Json(after))
}

/// The settings to preview: a field that is absent uses the stored value.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NamingPreviewRequest {
    movie_folder: Option<String>,
    movie_file: Option<String>,
    show_folder: Option<String>,
    season_folder: Option<String>,
    specials_folder: Option<String>,
    episode_standard: Option<String>,
    episode_daily: Option<String>,
    episode_anime: Option<String>,
    /// `extend`, `duplicate`, `repeat`, `scene`, `range` or
    /// `prefixed_range`.
    multi_episode_style: Option<String>,
    replace_illegal_characters: Option<bool>,
    /// `delete`, `dash`, `spaceDash`, `spaceDashSpace` or `smart`.
    colon_replacement: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NamingPreview {
    /// The folder of Radarr's example movie, `The Movie: Title` (2010).
    movie_folder_example: String,
    /// The file name of the example movie, without the extension.
    movie_file_example: String,
    /// The folder of the example show, `The Series: Title` (2024).
    show_folder_example: String,
    /// The season 1 folder of the example show.
    season_folder_example: String,
    /// The specials folder of the example show.
    specials_folder_example: String,
    /// The file name of the example standard episode, without the extension.
    episode_standard_example: String,
    /// The file name of the example daily episode, without the extension.
    episode_daily_example: String,
    /// The file name of the example anime episode, without the extension.
    episode_anime_example: String,
}

/// Renders the example movie with the given settings, saved or not.
#[utoipa::path(
    post,
    path = "/api/v1/settings/naming/preview",
    tag = "settings",
    request_body = NamingPreviewRequest,
    responses(
        (status = 200, description = "The example names", body = NamingPreview),
        (status = 403, description = "Permission denied", body = Problem),
        (status = 422, description = "A template has an unknown token", body = Problem),
    )
)]
pub async fn preview_naming(
    _: Require<SettingsRead>,
    State(state): State<AppState>,
    Json(body): Json<NamingPreviewRequest>,
) -> Result<Json<NamingPreview>, Problem> {
    let mut config = config(&state).await?;
    apply(
        &mut config,
        &NamingSettingsPatch {
            movie_folder: body.movie_folder,
            movie_file: body.movie_file,
            rename_movies: None,
            show_folder: body.show_folder,
            season_folder: body.season_folder,
            specials_folder: body.specials_folder,
            episode_standard: body.episode_standard,
            episode_daily: body.episode_daily,
            episode_anime: body.episode_anime,
            multi_episode_style: body.multi_episode_style,
            rename_episodes: None,
            replace_illegal_characters: body.replace_illegal_characters,
            colon_replacement: body.colon_replacement,
        },
    )?;
    let (movie, file) = naming::sample();
    let (series, episode) = naming::tv_sample();
    let episode_for = |kind: &str| {
        let mut facts = episode.clone();
        facts.series_type = kind.to_owned();
        config.episode_file(&facts)
    };
    Ok(Json(NamingPreview {
        movie_folder_example: config.movie_folder(&movie),
        movie_file_example: config.movie_file(&movie, &file),
        show_folder_example: config.show_folder(&series),
        season_folder_example: config.season_folder(&series, true, 1),
        specials_folder_example: config.season_folder(&series, true, 0),
        episode_standard_example: episode_for("standard"),
        episode_daily_example: episode_for("daily"),
        episode_anime_example: episode_for("anime"),
    }))
}
