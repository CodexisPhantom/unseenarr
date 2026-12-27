//! Language profiles and subtitle files (docs/04-database.md, "Subtitle
//! tables (M10)"). The items of a profile are stored as one JSON list;
//! `core::subtitle` defines and validates them.

use std::collections::{HashMap, HashSet};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, Set, SqlErr,
};
use unseenarr_core::subtitle::Kind;

use crate::entities::{episode_files, language_profiles, movie_files, movies, shows, subtitles};

/// The setting that holds the language profile of a new movie.
pub const DEFAULT_PROFILE_KEY: &str = "subtitles.default_profile_id";

/// What a caller sets on a language profile.
#[derive(Debug, Clone, PartialEq)]
pub struct Values {
    pub name: String,
    pub items: serde_json::Value,
    pub cutoff: Option<i32>,
}

#[derive(Debug)]
pub enum ProfileError {
    NotFound,
    NameTaken,
    /// A movie uses the profile.
    InUse,
    Db(DbErr),
}

impl From<DbErr> for ProfileError {
    fn from(error: DbErr) -> Self {
        if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) {
            Self::NameTaken
        } else {
            Self::Db(error)
        }
    }
}

/// Every language profile, by name.
pub async fn list_profiles(
    db: &DatabaseConnection,
) -> Result<Vec<language_profiles::Model>, DbErr> {
    language_profiles::Entity::find()
        .order_by_asc(language_profiles::Column::Name)
        .all(db)
        .await
}

pub async fn find_profile(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<language_profiles::Model>, DbErr> {
    language_profiles::Entity::find_by_id(id).one(db).await
}

pub async fn create_profile(
    db: &DatabaseConnection,
    values: Values,
) -> Result<language_profiles::Model, ProfileError> {
    let now = crate::now();
    Ok(language_profiles::ActiveModel {
        name: Set(values.name),
        items: Set(values.items),
        cutoff: Set(values.cutoff),
        created_at: Set(now.clone()),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// Replaces every editable field.
pub async fn update_profile(
    db: &DatabaseConnection,
    id: i32,
    values: Values,
) -> Result<language_profiles::Model, ProfileError> {
    let txn = crate::begin_immediate(db).await?;
    let mut profile: language_profiles::ActiveModel = find_profile(&txn, id)
        .await?
        .ok_or(ProfileError::NotFound)?
        .into();
    profile.name = Set(values.name);
    profile.items = Set(values.items);
    profile.cutoff = Set(values.cutoff);
    profile.updated_at = Set(crate::now());
    let profile = profile.update(&txn).await?;
    txn.commit().await?;
    Ok(profile)
}

/// Deletes a profile that no movie or show uses. When it is the default
/// profile, the default is cleared with it.
pub async fn delete_profile(db: &DatabaseConnection, id: i32) -> Result<(), ProfileError> {
    let txn = crate::begin_immediate(db).await?;
    if movie_count(&txn, id).await? > 0 || show_count(&txn, id).await? > 0 {
        return Err(ProfileError::InUse);
    }
    if language_profiles::Entity::delete_by_id(id)
        .exec(&txn)
        .await?
        .rows_affected
        == 0
    {
        return Err(ProfileError::NotFound);
    }
    if crate::settings::get_i64(&txn, DEFAULT_PROFILE_KEY).await? == Some(id.into()) {
        crate::settings::remove(&txn, DEFAULT_PROFILE_KEY).await?;
    }
    txn.commit().await?;
    Ok(())
}

/// How many movies use the profile.
pub async fn movie_count(db: &impl ConnectionTrait, id: i32) -> Result<u64, DbErr> {
    movies::Entity::find()
        .filter(movies::Column::LanguageProfileId.eq(id))
        .count(db)
        .await
}

/// How many shows use the profile.
pub async fn show_count(db: &impl ConnectionTrait, id: i32) -> Result<u64, DbErr> {
    shows::Entity::find()
        .filter(shows::Column::LanguageProfileId.eq(id))
        .count(db)
        .await
}

/// The profile of a new movie, from the setting. `None` when it is not set
/// or points at a profile that is gone.
pub async fn default_profile(db: &DatabaseConnection) -> Result<Option<i32>, DbErr> {
    let Some(id) = crate::settings::get_i64(db, DEFAULT_PROFILE_KEY)
        .await?
        .and_then(|id| i32::try_from(id).ok())
    else {
        return Ok(None);
    };
    Ok(find_profile(db, id).await?.map(|profile| profile.id))
}

/// Sets the language profile of a movie, or clears it with `None`. `false`
/// when there is no such movie.
pub async fn set_movie_profile(
    db: &DatabaseConnection,
    movie_id: i32,
    profile_id: Option<i32>,
) -> Result<bool, DbErr> {
    Ok(movies::Entity::update_many()
        .col_expr(movies::Column::LanguageProfileId, profile_id.into())
        .col_expr(movies::Column::UpdatedAt, crate::now().into())
        .filter(movies::Column::Id.eq(movie_id))
        .exec(db)
        .await?
        .rows_affected
        > 0)
}

/// Sets the language profile of a show, or clears it with `None`. `false`
/// when there is no such show.
pub async fn set_show_profile(
    db: &DatabaseConnection,
    show_id: i32,
    profile_id: Option<i32>,
) -> Result<bool, DbErr> {
    Ok(shows::Entity::update_many()
        .col_expr(shows::Column::LanguageProfileId, profile_id.into())
        .col_expr(shows::Column::UpdatedAt, crate::now().into())
        .filter(shows::Column::Id.eq(show_id))
        .exec(db)
        .await?
        .rows_affected
        > 0)
}

/// The items of a profile up to its cutoff, in order.
fn profile_items(profile: &language_profiles::Model) -> Vec<unseenarr_core::subtitle::Item> {
    let items: Vec<unseenarr_core::subtitle::Item> =
        serde_json::from_value(profile.items.clone()).unwrap_or_default();
    match profile.cutoff {
        Some(cutoff) => items
            .get(..usize::try_from(cutoff).unwrap_or(0).saturating_add(1))
            .unwrap_or_default()
            .to_vec(),
        None => items,
    }
}

/// A subtitle that a movie file still needs.
#[derive(Debug, Clone)]
pub struct Wanted {
    pub movie: movies::Model,
    pub file: movie_files::Model,
    pub language: String,
    pub kind: Kind,
}

/// Every subtitle still wanted (docs/03-domain-model.md, "Subtitles (M10)"):
/// a monitored movie with a language profile, whose video file has no
/// subtitle for a profile item. Only the items up to the cutoff are looked
/// for.
pub async fn wanted(db: &DatabaseConnection) -> Result<Vec<Wanted>, DbErr> {
    let rows = movies::Entity::find()
        .filter(movies::Column::Monitored.eq(true))
        .filter(movies::Column::LanguageProfileId.is_not_null())
        .order_by_asc(movies::Column::Id)
        .all(db)
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    // One bulk query each for the profiles, the files and the subtitles,
    // grouped in memory: the wanted list costs a constant number of
    // queries however many monitored movies the library holds. A profile
    // shared by many movies is read once.
    let profile_ids: Vec<i32> = rows
        .iter()
        .filter_map(|movie| movie.language_profile_id)
        .collect();
    let profiles: HashMap<i32, language_profiles::Model> = language_profiles::Entity::find()
        .filter(language_profiles::Column::Id.is_in(profile_ids))
        .all(db)
        .await?
        .into_iter()
        .map(|profile| (profile.id, profile))
        .collect();
    let movie_ids: Vec<i32> = rows.iter().map(|movie| movie.id).collect();
    let file_rows = movie_files::Entity::find()
        .filter(movie_files::Column::MovieId.is_in(movie_ids))
        .order_by_asc(movie_files::Column::Id)
        .all(db)
        .await?;
    let file_ids: Vec<i32> = file_rows.iter().map(|file| file.id).collect();
    let have: HashSet<(i32, String, String)> = subtitles::Entity::find()
        .filter(subtitles::Column::MovieFileId.is_in(file_ids))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|row| row.movie_file_id.map(|id| (id, row.language, row.kind)))
        .collect();
    let mut files_by_movie: HashMap<i32, Vec<movie_files::Model>> = HashMap::new();
    for file in file_rows {
        files_by_movie.entry(file.movie_id).or_default().push(file);
    }
    let mut wanted = Vec::new();
    for movie in rows {
        let Some(profile_id) = movie.language_profile_id else {
            continue;
        };
        let Some(profile) = profiles.get(&profile_id) else {
            continue;
        };
        let items = profile_items(profile);
        if items.is_empty() {
            continue;
        }
        let files = files_by_movie.remove(&movie.id).unwrap_or_default();
        for file in files {
            for item in &items {
                let key = (
                    file.id,
                    item.language.clone(),
                    item.kind.as_str().to_owned(),
                );
                if !have.contains(&key) {
                    wanted.push(Wanted {
                        movie: movie.clone(),
                        file: file.clone(),
                        language: item.language.clone(),
                        kind: item.kind,
                    });
                }
            }
        }
    }
    Ok(wanted)
}

/// A subtitle that an episode file still needs.
#[derive(Debug, Clone)]
pub struct WantedEpisode {
    pub show: shows::Model,
    pub file: episode_files::Model,
    pub language: String,
    pub kind: Kind,
    /// Season and episode number of the first episode the file covers:
    /// what a provider search asks for. `None` when no episode links to
    /// the file.
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
}

/// Every episode subtitle still wanted (docs/03-domain-model.md, "Subtitles
/// for TV"): a monitored show with a language profile, whose episode file
/// has no subtitle for a profile item. Only the items up to the cutoff are
/// looked for. A file whose episodes are all unmonitored is skipped; a
/// file with no episode link is still wanted, with no season or episode
/// number to search by.
pub async fn wanted_episodes(db: &DatabaseConnection) -> Result<Vec<WantedEpisode>, DbErr> {
    let rows = shows::Entity::find()
        .filter(shows::Column::Monitored.eq(true))
        .filter(shows::Column::LanguageProfileId.is_not_null())
        .order_by_asc(shows::Column::Id)
        .all(db)
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    // One bulk query each for the profiles, the files, the subtitles, the
    // file links and the episodes, grouped in memory, as in [`wanted`].
    let profile_ids: Vec<i32> = rows
        .iter()
        .filter_map(|show| show.language_profile_id)
        .collect();
    let profiles: HashMap<i32, language_profiles::Model> = language_profiles::Entity::find()
        .filter(language_profiles::Column::Id.is_in(profile_ids))
        .all(db)
        .await?
        .into_iter()
        .map(|profile| (profile.id, profile))
        .collect();
    let show_ids: Vec<i32> = rows.iter().map(|show| show.id).collect();
    let file_rows = crate::shows::files_of_shows(db, &show_ids).await?;
    let file_ids: Vec<i32> = file_rows.iter().map(|file| file.id).collect();
    let have: HashSet<(i32, String, String)> = subtitles::Entity::find()
        .filter(subtitles::Column::EpisodeFileId.is_in(file_ids.clone()))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|row| row.episode_file_id.map(|id| (id, row.language, row.kind)))
        .collect();
    let mut files_by_show: HashMap<i32, Vec<episode_files::Model>> = HashMap::new();
    for file in file_rows {
        files_by_show.entry(file.show_id).or_default().push(file);
    }
    // Files of these shows with the episodes they cover, by season then
    // episode number, as `crate::shows::episodes_of_file` orders them:
    // the link rows name the episode ids and the episode rows carry the
    // numbers, so group the episodes under each file in that order.
    let episodes_by_id: HashMap<i32, crate::entities::episodes::Model> =
        crate::shows::episodes_of_shows(db, &show_ids)
            .await?
            .into_iter()
            .map(|episode| (episode.id, episode))
            .collect();
    let mut episodes_by_file: HashMap<i32, Vec<crate::entities::episodes::Model>> = HashMap::new();
    for link in crate::shows::file_links_of(db, &show_ids).await? {
        if let Some(episode) = episodes_by_id.get(&link.episode_id) {
            episodes_by_file
                .entry(link.episode_file_id)
                .or_default()
                .push(episode.clone());
        }
    }
    for episodes in episodes_by_file.values_mut() {
        episodes.sort_by_key(|episode| (episode.season_number, episode.episode_number, episode.id));
    }
    let mut wanted = Vec::new();
    for show in rows {
        let Some(profile_id) = show.language_profile_id else {
            continue;
        };
        let Some(profile) = profiles.get(&profile_id) else {
            continue;
        };
        let items = profile_items(profile);
        if items.is_empty() {
            continue;
        }
        let files = files_by_show.remove(&show.id).unwrap_or_default();
        for file in files {
            let episodes = episodes_by_file.get(&file.id).cloned().unwrap_or_default();
            if !episodes.is_empty() && !episodes.iter().any(|episode| episode.monitored) {
                continue;
            }
            let first = episodes.first();
            for item in &items {
                let key = (
                    file.id,
                    item.language.clone(),
                    item.kind.as_str().to_owned(),
                );
                if !have.contains(&key) {
                    wanted.push(WantedEpisode {
                        show: show.clone(),
                        file: file.clone(),
                        language: item.language.clone(),
                        kind: item.kind,
                        season_number: first.map(|episode| episode.season_number),
                        episode_number: first.map(|episode| episode.episode_number),
                    });
                }
            }
        }
    }
    Ok(wanted)
}

/// The file a subtitle belongs to: a movie file, or an episode file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    MovieFile(i32),
    EpisodeFile(i32),
}

impl Target {
    /// The file id, whichever kind it is.
    #[must_use]
    pub fn file_id(self) -> i32 {
        match self {
            Self::MovieFile(id) | Self::EpisodeFile(id) => id,
        }
    }
}

/// A subtitle that a provider delivered.
#[derive(Debug, Clone)]
pub struct Downloaded {
    pub target: Target,
    pub language: String,
    pub kind: Kind,
    /// Relative to the movie folder, with `/` between the parts.
    pub relative_path: String,
    /// The provider's name, such as `opensubtitles`.
    pub provider: String,
    pub provider_id: String,
    pub score: i32,
}

/// Records a downloaded subtitle. `false` when the file already has one for
/// that language and kind, which a concurrent run may have added.
pub async fn insert_provider(
    db: &DatabaseConnection,
    downloaded: Downloaded,
) -> Result<bool, DbErr> {
    let (movie_file_id, episode_file_id) = match downloaded.target {
        Target::MovieFile(id) => (Some(id), None),
        Target::EpisodeFile(id) => (None, Some(id)),
    };
    let inserted = subtitles::ActiveModel {
        movie_file_id: Set(movie_file_id),
        episode_file_id: Set(episode_file_id),
        language: Set(downloaded.language),
        kind: Set(downloaded.kind.as_str().to_owned()),
        relative_path: Set(downloaded.relative_path),
        provider: Set(Some(downloaded.provider)),
        provider_id: Set(Some(downloaded.provider_id)),
        score: Set(Some(downloaded.score)),
        added_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await;
    match inserted {
        Ok(_) => Ok(true),
        Err(error) if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// One subtitle by id.
pub async fn find(db: &DatabaseConnection, id: i32) -> Result<Option<subtitles::Model>, DbErr> {
    subtitles::Entity::find_by_id(id).one(db).await
}

/// The subtitle of one movie file for one language and kind, if it has one.
pub async fn find_for_movie_file(
    db: &DatabaseConnection,
    movie_file_id: i32,
    language: &str,
    kind: Kind,
) -> Result<Option<subtitles::Model>, DbErr> {
    find_for_target(db, Target::MovieFile(movie_file_id), language, kind).await
}

/// The subtitle of one episode file for one language and kind, if it has one.
pub async fn find_for_episode_file(
    db: &DatabaseConnection,
    episode_file_id: i32,
    language: &str,
    kind: Kind,
) -> Result<Option<subtitles::Model>, DbErr> {
    find_for_target(db, Target::EpisodeFile(episode_file_id), language, kind).await
}

/// Every subtitle of one video file, by language and kind.
pub async fn of_file(
    db: &DatabaseConnection,
    target: Target,
) -> Result<Vec<subtitles::Model>, DbErr> {
    let query = subtitles::Entity::find()
        .order_by_asc(subtitles::Column::Language)
        .order_by_asc(subtitles::Column::Kind);
    let query = match target {
        Target::MovieFile(id) => query.filter(subtitles::Column::MovieFileId.eq(id)),
        Target::EpisodeFile(id) => query.filter(subtitles::Column::EpisodeFileId.eq(id)),
    };
    query.all(db).await
}

async fn find_for_target(
    db: &DatabaseConnection,
    target: Target,
    language: &str,
    kind: Kind,
) -> Result<Option<subtitles::Model>, DbErr> {
    let query = subtitles::Entity::find()
        .filter(subtitles::Column::Language.eq(language))
        .filter(subtitles::Column::Kind.eq(kind.as_str()));
    let query = match target {
        Target::MovieFile(id) => query.filter(subtitles::Column::MovieFileId.eq(id)),
        Target::EpisodeFile(id) => query.filter(subtitles::Column::EpisodeFileId.eq(id)),
    };
    query.one(db).await
}

/// Deletes one subtitle row. `false` when there is no such subtitle.
pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<bool, DbErr> {
    Ok(subtitles::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        > 0)
}

/// Every subtitle of every file of a movie, by file, language and kind.
pub async fn of_movie(
    db: &DatabaseConnection,
    movie_id: i32,
) -> Result<Vec<subtitles::Model>, DbErr> {
    let files: Vec<i32> = movie_files::Entity::find()
        .filter(movie_files::Column::MovieId.eq(movie_id))
        .all(db)
        .await?
        .into_iter()
        .map(|file| file.id)
        .collect();
    subtitles::Entity::find()
        .filter(subtitles::Column::MovieFileId.is_in(files))
        .order_by_asc(subtitles::Column::MovieFileId)
        .order_by_asc(subtitles::Column::Language)
        .order_by_asc(subtitles::Column::Kind)
        .all(db)
        .await
}

/// Every subtitle of every episode file of a show, by file, language and
/// kind.
pub async fn of_show(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Vec<subtitles::Model>, DbErr> {
    let files: Vec<i32> = crate::shows::files_of(db, show_id)
        .await?
        .into_iter()
        .map(|file| file.id)
        .collect();
    subtitles::Entity::find()
        .filter(subtitles::Column::EpisodeFileId.is_in(files))
        .order_by_asc(subtitles::Column::EpisodeFileId)
        .order_by_asc(subtitles::Column::Language)
        .order_by_asc(subtitles::Column::Kind)
        .all(db)
        .await
}

/// A subtitle file found next to a video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub language: String,
    pub kind: Kind,
    /// Relative to the movie folder, with `/` between the parts.
    pub relative_path: String,
}

/// Makes the subtitles of a file without a provider match what is on disk:
/// new ones are added, and ones whose file is gone are removed. When two
/// files have the same language and kind, the first of `found` wins. A
/// subtitle that came from a provider is never changed or replaced.
pub async fn sync_external(
    db: &DatabaseConnection,
    target: Target,
    found: &[Found],
) -> Result<(), DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let query = match target {
        Target::MovieFile(id) => {
            subtitles::Entity::find().filter(subtitles::Column::MovieFileId.eq(id))
        }
        Target::EpisodeFile(id) => {
            subtitles::Entity::find().filter(subtitles::Column::EpisodeFileId.eq(id))
        }
    };
    let existing = query.all(&txn).await?;
    let mut taken: HashSet<(String, String)> = existing
        .iter()
        .map(|row| (row.language.clone(), row.kind.clone()))
        .collect();
    let on_disk: HashSet<&str> = found.iter().map(|f| f.relative_path.as_str()).collect();
    for row in &existing {
        if row.provider.is_none() && !on_disk.contains(row.relative_path.as_str()) {
            subtitles::Entity::delete_by_id(row.id).exec(&txn).await?;
            taken.remove(&(row.language.clone(), row.kind.clone()));
        }
    }
    insert_missing(&txn, target, found, &mut taken).await?;
    txn.commit().await
}

/// Inserts the subtitles of a file that are not recorded yet, and leaves
/// every recorded row alone. The importer uses it for the sidecars it just
/// placed next to a video: a sidecar that already sat at the destination
/// (and was skipped by the import) keeps the row a scan recorded for it.
/// When two files have the same language and kind, the first of `found`
/// wins.
pub async fn record_external(
    db: &DatabaseConnection,
    target: Target,
    found: &[Found],
) -> Result<(), DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let query = match target {
        Target::MovieFile(id) => {
            subtitles::Entity::find().filter(subtitles::Column::MovieFileId.eq(id))
        }
        Target::EpisodeFile(id) => {
            subtitles::Entity::find().filter(subtitles::Column::EpisodeFileId.eq(id))
        }
    };
    let existing = query.all(&txn).await?;
    let mut taken: HashSet<(String, String)> = existing
        .iter()
        .map(|row| (row.language.clone(), row.kind.clone()))
        .collect();
    insert_missing(&txn, target, found, &mut taken).await?;
    txn.commit().await
}

async fn insert_missing(
    txn: &sea_orm::DatabaseTransaction,
    target: Target,
    found: &[Found],
    taken: &mut HashSet<(String, String)>,
) -> Result<(), DbErr> {
    for file in found {
        if !taken.insert((file.language.clone(), file.kind.as_str().to_owned())) {
            continue;
        }
        subtitles::ActiveModel {
            movie_file_id: Set(match target {
                Target::MovieFile(id) => Some(id),
                Target::EpisodeFile(_) => None,
            }),
            episode_file_id: Set(match target {
                Target::MovieFile(_) => None,
                Target::EpisodeFile(id) => Some(id),
            }),
            language: Set(file.language.clone()),
            kind: Set(file.kind.as_str().to_owned()),
            relative_path: Set(file.relative_path.clone()),
            added_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(txn)
        .await?;
    }
    Ok(())
}

/// Stores the new path of a subtitle file after its video was renamed or
/// moved.
pub async fn set_relative_path(
    db: &DatabaseConnection,
    id: i32,
    relative_path: &str,
) -> Result<(), DbErr> {
    subtitles::Entity::update_many()
        .col_expr(
            subtitles::Column::RelativePath,
            sea_orm::sea_query::Expr::value(relative_path.to_owned()),
        )
        .filter(subtitles::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::temp_db;

    fn values(name: &str) -> Values {
        Values {
            name: name.to_owned(),
            items: json!([{ "language": "en", "kind": "normal" }]),
            cutoff: None,
        }
    }

    fn found(language: &str, kind: Kind, path: &str) -> Found {
        Found {
            language: language.to_owned(),
            kind,
            relative_path: path.to_owned(),
        }
    }

    /// A movie with one file, built with SQL to stay independent of the
    /// movie code.
    async fn movie_with_file(db: &DatabaseConnection) -> (i32, i32) {
        use sea_orm::{ConnectionTrait, Statement};
        let backend = db.get_database_backend();
        for sql in [
            "INSERT INTO root_folders (id, path, created_at) VALUES (1, '/m', 'now')",
            "INSERT INTO movies (id, tmdb_id, title, sort_title, year, status, root_folder_id, \
             folder_name, monitored, minimum_availability, added_at, updated_at) \
             VALUES (1, 603, 'The Matrix', 'matrix', 1999, 'released', 1, 'The Matrix (1999)', \
             1, 'released', 'now', 'now')",
            "INSERT INTO movie_files (id, movie_id, relative_path, size, quality_id, added_at) \
             VALUES (1, 1, 'The Matrix.mkv', 1, 0, 'now')",
        ] {
            db.execute_raw(Statement::from_string(backend, sql))
                .await
                .unwrap();
        }
        (1, 1)
    }

    /// A show with one episode file covering one episode, built with SQL
    /// for the same reason as `movie_with_file`.
    async fn show_with_file(db: &DatabaseConnection) -> (i32, i32) {
        use sea_orm::{ConnectionTrait, Statement};
        let backend = db.get_database_backend();
        for sql in [
            "INSERT INTO root_folders (id, path, created_at) VALUES (1, '/s', 'now')",
            "INSERT INTO shows (id, tvdb_id, metadata_provider, title, sort_title, year, \
             status, series_type, root_folder_id, folder_name, monitored, monitor_new_items, \
             added_at, updated_at) VALUES (1, 78804, 'tvdb', 'Example Show', 'example show', \
             2026, 'continuing', 'standard', 1, 'Example Show', 1, 'all', 'now', 'now')",
            "INSERT INTO seasons (show_id, season_number, monitored) VALUES (1, 1, 1)",
            "INSERT INTO episodes (id, show_id, season_number, episode_number, title, \
             monitored, added_at, updated_at) VALUES (1, 1, 1, 1, 'Episode 1', 1, 'now', 'now')",
            "INSERT INTO episode_files (id, show_id, relative_path, size, quality_id, added_at) \
             VALUES (1, 1, 'Season 1/Example Show - S01E01.mkv', 1, 0, 'now')",
            "INSERT INTO episode_file_episodes (episode_file_id, episode_id) VALUES (1, 1)",
        ] {
            db.execute_raw(Statement::from_string(backend, sql))
                .await
                .unwrap();
        }
        (1, 1)
    }

    #[tokio::test]
    async fn profiles_are_created_renamed_and_listed_by_name() {
        let (db, _dir) = temp_db().await;
        let b = create_profile(&db, values("B")).await.unwrap();
        create_profile(&db, values("A")).await.unwrap();
        assert!(matches!(
            create_profile(&db, values("A")).await,
            Err(ProfileError::NameTaken)
        ));
        let names: Vec<_> = list_profiles(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["A", "B"]);

        let mut changed = values("C");
        changed.cutoff = Some(0);
        let updated = update_profile(&db, b.id, changed).await.unwrap();
        assert_eq!((updated.name.as_str(), updated.cutoff), ("C", Some(0)));
        assert!(matches!(
            update_profile(&db, b.id, values("A")).await,
            Err(ProfileError::NameTaken)
        ));
        assert!(matches!(
            update_profile(&db, 99, values("Z")).await,
            Err(ProfileError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_profile_that_a_movie_uses_cannot_be_deleted() {
        let (db, _dir) = temp_db().await;
        let (movie, _) = movie_with_file(&db).await;
        let profile = create_profile(&db, values("English")).await.unwrap();
        assert!(
            set_movie_profile(&db, movie, Some(profile.id))
                .await
                .unwrap()
        );
        assert_eq!(movie_count(&db, profile.id).await.unwrap(), 1);
        assert!(matches!(
            delete_profile(&db, profile.id).await,
            Err(ProfileError::InUse)
        ));

        assert!(set_movie_profile(&db, movie, None).await.unwrap());
        delete_profile(&db, profile.id).await.unwrap();
        assert!(matches!(
            delete_profile(&db, profile.id).await,
            Err(ProfileError::NotFound)
        ));
        assert!(!set_movie_profile(&db, 99, None).await.unwrap());
    }

    #[tokio::test]
    async fn deleting_the_default_profile_clears_the_default() {
        let (db, _dir) = temp_db().await;
        let profile = create_profile(&db, values("English")).await.unwrap();
        assert_eq!(default_profile(&db).await.unwrap(), None);
        crate::settings::set_i64(&db, DEFAULT_PROFILE_KEY, profile.id.into())
            .await
            .unwrap();
        assert_eq!(default_profile(&db).await.unwrap(), Some(profile.id));
        delete_profile(&db, profile.id).await.unwrap();
        assert_eq!(default_profile(&db).await.unwrap(), None);
        assert_eq!(
            crate::settings::get_i64(&db, DEFAULT_PROFILE_KEY)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn sync_adds_new_files_removes_gone_ones_and_keeps_provider_rows() {
        let (db, _dir) = temp_db().await;
        let (movie, file) = movie_with_file(&db).await;
        sync_external(
            &db,
            Target::MovieFile(file),
            &[
                found("en", Kind::Normal, "The Matrix.en.srt"),
                // Same language and kind: the first wins.
                found("en", Kind::Normal, "The Matrix.en.ass"),
                found("fr", Kind::Forced, "The Matrix.fr.forced.srt"),
            ],
        )
        .await
        .unwrap();
        let rows = of_movie(&db, movie).await.unwrap();
        let listed: Vec<_> = rows
            .iter()
            .map(|r| {
                (
                    r.language.as_str(),
                    r.kind.as_str(),
                    r.relative_path.as_str(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("en", "normal", "The Matrix.en.srt"),
                ("fr", "forced", "The Matrix.fr.forced.srt"),
            ]
        );
        assert!(rows.iter().all(|r| r.provider.is_none()));

        // A provider subtitle for de, then a second sync: the French file is
        // gone, a Spanish one is new, the provider row stays.
        subtitles::ActiveModel {
            movie_file_id: Set(Some(file)),
            episode_file_id: Set(None),
            language: Set("de".to_owned()),
            kind: Set("normal".to_owned()),
            relative_path: Set("The Matrix.de.srt".to_owned()),
            provider: Set(Some("opensubtitles".to_owned())),
            added_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        sync_external(
            &db,
            Target::MovieFile(file),
            &[
                found("en", Kind::Normal, "The Matrix.en.srt"),
                found("es", Kind::Normal, "The Matrix.es.srt"),
                // The provider's language and kind: not replaced.
                found("de", Kind::Normal, "The Matrix.ger.srt"),
            ],
        )
        .await
        .unwrap();
        let listed: Vec<_> = of_movie(&db, movie)
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.language, r.provider))
            .collect();
        assert_eq!(
            listed,
            [
                ("de".to_owned(), Some("opensubtitles".to_owned())),
                ("en".to_owned(), None),
                ("es".to_owned(), None),
            ]
        );
    }

    #[tokio::test]
    async fn wanted_lists_the_profile_items_a_file_lacks() {
        let (db, _dir) = temp_db().await;
        let (movie, file) = movie_with_file(&db).await;
        let profile = create_profile(
            &db,
            Values {
                name: "English and Portuguese".to_owned(),
                items: json!([
                    { "language": "en", "kind": "normal" },
                    { "language": "pt-BR", "kind": "normal" },
                ]),
                cutoff: None,
            },
        )
        .await
        .unwrap();
        assert!(
            set_movie_profile(&db, movie, Some(profile.id))
                .await
                .unwrap()
        );

        let listed = wanted(&db).await.unwrap();
        let pairs: Vec<_> = listed
            .iter()
            .map(|w| (w.movie.id, w.file.id, w.language.as_str(), w.kind))
            .collect();
        assert_eq!(
            pairs,
            [(1, 1, "en", Kind::Normal), (1, 1, "pt-BR", Kind::Normal)]
        );

        // One arrives: only the other is still wanted, and a second insert
        // for the same language and kind is refused.
        let downloaded = Downloaded {
            target: Target::MovieFile(file),
            language: "en".to_owned(),
            kind: Kind::Normal,
            relative_path: "The Matrix.en.srt".to_owned(),
            provider: "opensubtitles".to_owned(),
            provider_id: "7001".to_owned(),
            score: 70,
        };
        assert!(insert_provider(&db, downloaded.clone()).await.unwrap());
        assert!(!insert_provider(&db, downloaded).await.unwrap());
        let listed = wanted(&db).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].language, "pt-BR");
        assert_eq!(listed[0].kind, Kind::Normal);

        // A cutoff stops the search after the item it names.
        update_profile(
            &db,
            profile.id,
            Values {
                name: "English and Portuguese".to_owned(),
                items: json!([
                    { "language": "en", "kind": "normal" },
                    { "language": "pt-BR", "kind": "normal" },
                ]),
                cutoff: Some(0),
            },
        )
        .await
        .unwrap();
        assert!(wanted(&db).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_subtitle_is_found_for_its_file_and_deleted_by_its_id() {
        let (db, _dir) = temp_db().await;
        let (_, file) = movie_with_file(&db).await;
        assert!(
            find_for_movie_file(&db, file, "en", Kind::Normal)
                .await
                .unwrap()
                .is_none()
        );
        sync_external(
            &db,
            Target::MovieFile(file),
            &[found("en", Kind::Normal, "a.en.srt")],
        )
        .await
        .unwrap();
        let row = find_for_movie_file(&db, file, "en", Kind::Normal)
            .await
            .unwrap()
            .expect("the synced subtitle");
        assert_eq!(find(&db, row.id).await.unwrap().map(|r| r.id), Some(row.id));
        assert!(
            find_for_movie_file(&db, file, "en", Kind::Hi)
                .await
                .unwrap()
                .is_none()
        );

        assert!(delete(&db, row.id).await.unwrap());
        assert!(!delete(&db, row.id).await.unwrap());
        assert!(find(&db, row.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn subtitles_go_with_their_file() {
        let (db, _dir) = temp_db().await;
        let (movie, file) = movie_with_file(&db).await;
        sync_external(
            &db,
            Target::MovieFile(file),
            &[found("en", Kind::Normal, "a.en.srt")],
        )
        .await
        .unwrap();
        movie_files::Entity::delete_by_id(file)
            .exec(&db)
            .await
            .unwrap();
        assert!(of_movie(&db, movie).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_profile_that_a_show_uses_cannot_be_deleted() {
        let (db, _dir) = temp_db().await;
        let (show, _) = show_with_file(&db).await;
        let profile = create_profile(&db, values("English")).await.unwrap();
        assert!(set_show_profile(&db, show, Some(profile.id)).await.unwrap());
        assert_eq!(show_count(&db, profile.id).await.unwrap(), 1);
        assert!(matches!(
            delete_profile(&db, profile.id).await,
            Err(ProfileError::InUse)
        ));
        assert!(set_show_profile(&db, show, None).await.unwrap());
        delete_profile(&db, profile.id).await.unwrap();
        assert!(!set_show_profile(&db, 99, None).await.unwrap());
    }

    #[tokio::test]
    async fn wanted_episodes_lists_the_items_an_episode_file_lacks() {
        let (db, _dir) = temp_db().await;
        let (show, file) = show_with_file(&db).await;
        let profile = create_profile(
            &db,
            Values {
                name: "English and Portuguese".to_owned(),
                items: json!([
                    { "language": "en", "kind": "normal" },
                    { "language": "pt-BR", "kind": "normal" },
                ]),
                cutoff: None,
            },
        )
        .await
        .unwrap();
        assert!(set_show_profile(&db, show, Some(profile.id)).await.unwrap());

        let listed = wanted_episodes(&db).await.unwrap();
        let pairs: Vec<_> = listed
            .iter()
            .map(|w| {
                (
                    w.show.id,
                    w.file.id,
                    w.language.as_str(),
                    w.kind,
                    w.season_number,
                    w.episode_number,
                )
            })
            .collect();
        assert_eq!(
            pairs,
            [
                (1, 1, "en", Kind::Normal, Some(1), Some(1)),
                (1, 1, "pt-BR", Kind::Normal, Some(1), Some(1)),
            ]
        );

        // One arrives from a provider: it is no longer wanted, and a second
        // insert for the same language and kind is refused.
        let downloaded = Downloaded {
            target: Target::EpisodeFile(file),
            language: "en".to_owned(),
            kind: Kind::Normal,
            relative_path: "Season 1/Example Show - S01E01.en.srt".to_owned(),
            provider: "opensubtitles".to_owned(),
            provider_id: "8001".to_owned(),
            score: 70,
        };
        assert!(insert_provider(&db, downloaded.clone()).await.unwrap());
        assert!(!insert_provider(&db, downloaded).await.unwrap());
        let listed = wanted_episodes(&db).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].language, "pt-BR");

        // A file whose only episode is unmonitored is not wanted any more.
        use sea_orm::{ConnectionTrait, Statement};
        db.execute_raw(Statement::from_string(
            db.get_database_backend(),
            "UPDATE episodes SET monitored = 0 WHERE id = 1",
        ))
        .await
        .unwrap();
        assert!(wanted_episodes(&db).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn episode_subtitles_sync_find_and_go_with_their_file() {
        let (db, _dir) = temp_db().await;
        let (show, file) = show_with_file(&db).await;
        sync_external(
            &db,
            Target::EpisodeFile(file),
            &[
                found("en", Kind::Normal, "Season 1/a.en.srt"),
                // Same language and kind: the first wins.
                found("en", Kind::Normal, "Season 1/a.en.ass"),
                found("fr", Kind::Forced, "Season 1/a.fr.forced.srt"),
            ],
        )
        .await
        .unwrap();
        let rows = of_show(&db, show).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.episode_file_id == Some(file)));
        assert!(rows.iter().all(|r| r.movie_file_id.is_none()));
        let row = find_for_episode_file(&db, file, "fr", Kind::Forced)
            .await
            .unwrap()
            .expect("the synced subtitle");
        assert_eq!(row.relative_path, "Season 1/a.fr.forced.srt");
        assert!(
            find_for_episode_file(&db, file, "de", Kind::Normal)
                .await
                .unwrap()
                .is_none()
        );

        episode_files::Entity::delete_by_id(file)
            .exec(&db)
            .await
            .unwrap();
        assert!(of_show(&db, show).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn wanted_groups_bulk_rows_over_movies_sharing_a_profile() {
        use sea_orm::{ConnectionTrait, Statement};
        let (db, _dir) = temp_db().await;
        let (first, first_file) = movie_with_file(&db).await;
        let backend = db.get_database_backend();
        for sql in [
            "INSERT INTO movies (id, tmdb_id, title, sort_title, year, status, root_folder_id, \
             folder_name, monitored, minimum_availability, added_at, updated_at) \
             VALUES (2, 604, 'The Matrix Reloaded', 'matrix reloaded', 2003, 'released', 1, \
             'The Matrix Reloaded (2003)', 1, 'released', 'now', 'now')",
            "INSERT INTO movie_files (id, movie_id, relative_path, size, quality_id, added_at) \
             VALUES (2, 2, 'Reloaded.mkv', 1, 0, 'now')",
            // An unmonitored movie with a file: never wanted.
            "INSERT INTO movies (id, tmdb_id, title, sort_title, year, status, root_folder_id, \
             folder_name, monitored, minimum_availability, added_at, updated_at) \
             VALUES (3, 605, 'Revolutions', 'revolutions', 2003, 'released', 1, \
             'Revolutions (2003)', 0, 'released', 'now', 'now')",
            "INSERT INTO movie_files (id, movie_id, relative_path, size, quality_id, added_at) \
             VALUES (3, 3, 'Revolutions.mkv', 1, 0, 'now')",
        ] {
            db.execute_raw(Statement::from_string(backend, sql))
                .await
                .unwrap();
        }
        let profile = create_profile(
            &db,
            Values {
                name: "Shared".to_owned(),
                items: json!([
                    { "language": "en", "kind": "normal" },
                    { "language": "pt-BR", "kind": "normal" },
                ]),
                cutoff: None,
            },
        )
        .await
        .unwrap();
        for movie in [first, 2, 3] {
            assert!(
                set_movie_profile(&db, movie, Some(profile.id))
                    .await
                    .unwrap()
            );
        }
        // The second movie already has its English subtitle.
        sync_external(
            &db,
            Target::MovieFile(2),
            &[found("en", Kind::Normal, "Reloaded.en.srt")],
        )
        .await
        .unwrap();
        let _ = first_file;

        let listed = wanted(&db).await.unwrap();
        let pairs: Vec<_> = listed
            .iter()
            .map(|w| (w.movie.id, w.file.id, w.language.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [(first, 1, "en"), (first, 1, "pt-BR"), (2, 2, "pt-BR"),]
        );
    }

    #[tokio::test]
    async fn wanted_episodes_groups_bulk_rows_and_keeps_unlinked_files() {
        use sea_orm::{ConnectionTrait, Statement};
        let (db, _dir) = temp_db().await;
        let (first, first_file) = show_with_file(&db).await;
        let backend = db.get_database_backend();
        for sql in [
            "INSERT INTO shows (id, tvdb_id, metadata_provider, title, sort_title, year, \
             status, series_type, root_folder_id, folder_name, monitored, monitor_new_items, \
             added_at, updated_at) VALUES (2, 78805, 'tvdb', 'Other Show', 'other show', \
             2026, 'continuing', 'standard', 1, 'Other Show', 1, 'all', 'now', 'now')",
            // A file covering no episode: wanted, with no numbers to search by.
            "INSERT INTO episode_files (id, show_id, relative_path, size, quality_id, added_at) \
             VALUES (2, 2, 'Season 1/Other Show - S01E01.mkv', 1, 0, 'now')",
        ] {
            db.execute_raw(Statement::from_string(backend, sql))
                .await
                .unwrap();
        }
        let profile = create_profile(
            &db,
            Values {
                name: "Shared".to_owned(),
                items: json!([
                    { "language": "en", "kind": "normal" },
                    { "language": "pt-BR", "kind": "normal" },
                ]),
                cutoff: None,
            },
        )
        .await
        .unwrap();
        for show in [first, 2] {
            assert!(set_show_profile(&db, show, Some(profile.id)).await.unwrap());
        }
        sync_external(
            &db,
            Target::EpisodeFile(first_file),
            &[found("en", Kind::Normal, "Season 1/a.en.srt")],
        )
        .await
        .unwrap();

        let listed = wanted_episodes(&db).await.unwrap();
        let rows: Vec<_> = listed
            .iter()
            .map(|w| {
                (
                    w.show.id,
                    w.file.id,
                    w.language.as_str(),
                    w.season_number,
                    w.episode_number,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (first, first_file, "pt-BR", Some(1), Some(1)),
                (2, 2, "en", None, None),
                (2, 2, "pt-BR", None, None),
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_delete_profile_sees_a_movie_added_to_it_before_the_delete() {
        use sea_orm::{ConnectionTrait, Statement};
        let (db, _dir) = temp_db().await;
        let (movie, _) = movie_with_file(&db).await;
        let profile = create_profile(&db, values("Doomed")).await.unwrap();
        let profile_id = profile.id;
        let hold = crate::begin_immediate(&db).await.unwrap();
        let task_db = db.clone();
        let deleted = tokio::spawn(async move { delete_profile(&task_db, profile_id).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        hold.execute_raw(Statement::from_sql_and_values(
            hold.get_database_backend(),
            "UPDATE movies SET language_profile_id = ? WHERE id = ?",
            [profile.id.into(), movie.into()],
        ))
        .await
        .unwrap();
        hold.commit().await.unwrap();
        assert!(matches!(deleted.await.unwrap(), Err(ProfileError::InUse)));
    }
}
