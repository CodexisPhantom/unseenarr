//! Basic movie queries (docs/04-database.md, "Library tables").

use std::collections::{HashMap, HashSet};

use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbErr,
    EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set, SqlErr,
};
use unseenarr_core::metadata::{MetadataError, MetadataProvider, MovieDetails};
use unseenarr_core::naming;
use unseenarr_core::root_folder;

use crate::entities::{
    movie_files, movie_profiles, movie_tags, movies, quality_profiles, shows, tags,
};

pub async fn find_by_tmdb_id(
    db: &impl ConnectionTrait,
    tmdb_id: i32,
) -> Result<Option<movies::Model>, DbErr> {
    movies::Entity::find()
        .filter(movies::Column::TmdbId.eq(tmdb_id))
        .one(db)
        .await
}

/// The labels of a movie's tags, sorted.
pub async fn tag_labels(db: &DatabaseConnection, movie_id: i32) -> Result<Vec<String>, DbErr> {
    let ids = movie_tags::Entity::find()
        .select_only()
        .column(movie_tags::Column::TagId)
        .filter(movie_tags::Column::MovieId.eq(movie_id))
        .into_tuple::<i32>()
        .all(db)
        .await?;
    Ok(tags::Entity::find()
        .filter(tags::Column::Id.is_in(ids))
        .order_by_asc(tags::Column::Label)
        .all(db)
        .await?
        .into_iter()
        .map(|tag| tag.label)
        .collect())
}

/// The genre labels stored on a movie, empty when the stored value is
/// unreadable (movies from before migration m0034 hold the default `[]`).
pub fn genre_labels(model: &movies::Model) -> Vec<String> {
    serde_json::from_value(model.genres.clone()).unwrap_or_default()
}

/// Every file of a movie, managed and unmanaged, by path.
pub async fn files_of(
    db: &DatabaseConnection,
    movie_id: i32,
) -> Result<Vec<movie_files::Model>, DbErr> {
    movie_files::Entity::find()
        .filter(movie_files::Column::MovieId.eq(movie_id))
        .order_by_asc(movie_files::Column::RelativePath)
        .all(db)
        .await
}

/// The provider's data about a movie, as the `movies` table keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    pub tmdb_id: i32,
    pub imdb_id: Option<String>,
    pub title: String,
    pub original_title: Option<String>,
    /// ISO 639-1 code of the original language, such as `en`.
    pub original_language: Option<String>,
    pub sort_title: String,
    pub year: i32,
    pub overview: Option<String>,
    pub runtime: Option<i32>,
    pub status: String,
    pub in_cinemas: Option<String>,
    pub digital_release: Option<String>,
    pub physical_release: Option<String>,
    pub poster_path: Option<String>,
    pub genres: Vec<String>,
}

impl Metadata {
    /// `None` when the movie has no release date, so no year.
    pub fn from_details(details: &MovieDetails) -> Option<Self> {
        let summary = &details.summary;
        let dates = details.key_dates();
        let some = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        Some(Self {
            tmdb_id: summary.tmdb_id,
            imdb_id: details.imdb_id.clone(),
            title: summary.title.clone(),
            original_title: some(&summary.original_title),
            original_language: summary
                .original_language
                .clone()
                .filter(|code| !code.is_empty()),
            sort_title: naming::sort_title(&summary.title),
            year: summary.year()?,
            overview: some(&summary.overview),
            runtime: details.runtime_minutes.and_then(|m| i32::try_from(m).ok()),
            status: details.radarr_status().to_owned(),
            in_cinemas: dates.in_cinemas,
            digital_release: dates.digital,
            physical_release: dates.physical,
            poster_path: summary.poster_path.clone(),
            genres: details.genres.clone(),
        })
    }
}

/// What a caller sets on a new movie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMovie {
    pub metadata: Metadata,
    pub root_folder_id: i32,
    pub folder_name: String,
    pub monitored: bool,
    pub minimum_availability: String,
    /// The collection the movie belongs to, from `collections::ensure`.
    pub collection_id: Option<i32>,
}

/// The editable parts of a movie. `None` keeps the stored value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Patch {
    pub monitored: Option<bool>,
    pub minimum_availability: Option<String>,
    /// Replaces the whole tag set.
    pub tags: Option<Vec<i32>>,
    /// A `movie_profiles` id of this movie.
    pub primary_profile_id: Option<i32>,
}

/// One quality profile of a movie and the id of its file, if it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileLink {
    pub id: i32,
    pub quality_profile_id: i32,
    pub is_primary: bool,
    pub file_id: Option<i32>,
    /// When the missing search last tried this profile, or `None` before the first try.
    pub last_search_at: Option<String>,
}

/// A movie with its tag ids (sorted) and profiles (primary first).
#[derive(Debug, Clone, PartialEq)]
pub struct Movie {
    pub model: movies::Model,
    pub tags: Vec<i32>,
    pub profiles: Vec<ProfileLink>,
}

#[derive(Debug)]
pub enum MovieError {
    NotFound,
    /// The movie is in the library already.
    TmdbTaken,
    /// The movie is on the import exclusion list.
    Excluded,
    /// Another movie or show of the root folder uses this folder or a nested folder, ignoring case.
    FolderTaken,
    /// A root folder, quality profile or tag id does not exist.
    UnknownReference,
    /// The quality profile is attached to the movie already.
    ProfileTaken,
    /// The primary profile stays while another profile exists; make another
    /// profile primary first.
    PrimaryProfile,
    /// A movie keeps at least one profile.
    LastProfile,
    /// A download outside the final states references the movie profile.
    ActiveDownloads(Vec<crate::entities::downloads::Model>),
    Db(DbErr),
}

impl From<DbErr> for MovieError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::ForeignKeyConstraintViolation(_)) => Self::UnknownReference,
            _ => Self::Db(error),
        }
    }
}

fn unique(ids: &[i32]) -> Vec<i32> {
    let mut seen = Vec::new();
    for id in ids {
        if !seen.contains(id) {
            seen.push(*id);
        }
    }
    seen
}

async fn set_tags(
    db: &impl ConnectionTrait,
    movie_id: i32,
    tag_ids: &[i32],
) -> Result<(), MovieError> {
    movie_tags::Entity::delete_many()
        .filter(movie_tags::Column::MovieId.eq(movie_id))
        .exec(db)
        .await?;
    for tag_id in unique(tag_ids) {
        movie_tags::ActiveModel {
            movie_id: Set(movie_id),
            tag_id: Set(tag_id),
        }
        .insert(db)
        .await?;
    }
    Ok(())
}

async fn insert_profile(
    db: &impl ConnectionTrait,
    movie_id: i32,
    quality_profile_id: i32,
    is_primary: bool,
) -> Result<movie_profiles::Model, MovieError> {
    movie_profiles::ActiveModel {
        movie_id: Set(movie_id),
        quality_profile_id: Set(quality_profile_id),
        is_primary: Set(is_primary),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .map_err(|error| match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => MovieError::ProfileTaken,
        _ => error.into(),
    })
}

/// Which movies [`load`] reads.
#[derive(Clone, Copy)]
enum Scope<'a> {
    Library,
    Wanted(Option<&'a [i32]>),
    Movie(i32),
    Tmdb(i32),
    Collection(i32),
    Ids(&'a [i32]),
}

/// Loads movies with their relations.
async fn load(db: &impl ConnectionTrait, scope: Scope<'_>) -> Result<Vec<Movie>, DbErr> {
    let mut query = movies::Entity::find().order_by_asc(movies::Column::SortTitle);
    match scope {
        Scope::Library => {}
        Scope::Wanted(root_folder_ids) => {
            query = query.filter(movies::Column::Monitored.eq(true));
            if let Some(root_folder_ids) = root_folder_ids {
                if root_folder_ids.is_empty() {
                    return Ok(Vec::new());
                }
                query = query
                    .filter(movies::Column::RootFolderId.is_in(root_folder_ids.iter().copied()));
            }
        }
        Scope::Movie(id) => query = query.filter(movies::Column::Id.eq(id)),
        Scope::Tmdb(tmdb_id) => query = query.filter(movies::Column::TmdbId.eq(tmdb_id)),
        Scope::Collection(id) => query = query.filter(movies::Column::CollectionId.eq(id)),
        Scope::Ids(ids) => query = query.filter(movies::Column::Id.is_in(ids.iter().copied())),
    }
    let models = query.all(db).await?;

    // A few movies are filtered in SQL by their ids; the whole library is
    // read unfiltered instead of with an id list of thousands of entries.
    let mut tags: HashMap<i32, Vec<i32>> = HashMap::new();
    let mut tag_query = movie_tags::Entity::find();
    let mut file_query = movie_files::Entity::find();
    let mut profile_query = movie_profiles::Entity::find();
    if !matches!(scope, Scope::Library) {
        let ids: Vec<i32> = models.iter().map(|model| model.id).collect();
        tag_query = tag_query.filter(movie_tags::Column::MovieId.is_in(ids.clone()));
        file_query = file_query.filter(movie_files::Column::MovieId.is_in(ids.clone()));
        profile_query = profile_query.filter(movie_profiles::Column::MovieId.is_in(ids));
    }
    for link in tag_query
        .order_by_asc(movie_tags::Column::TagId)
        .all(db)
        .await?
    {
        tags.entry(link.movie_id).or_default().push(link.tag_id);
    }

    let files: HashMap<i32, i32> = file_query
        .filter(movie_files::Column::MovieProfileId.is_not_null())
        .all(db)
        .await?
        .into_iter()
        .filter_map(|file| Some((file.movie_profile_id?, file.id)))
        .collect();
    let mut profiles: HashMap<i32, Vec<ProfileLink>> = HashMap::new();
    for profile in profile_query
        .order_by_desc(movie_profiles::Column::IsPrimary)
        .order_by_asc(movie_profiles::Column::Id)
        .all(db)
        .await?
    {
        profiles
            .entry(profile.movie_id)
            .or_default()
            .push(ProfileLink {
                id: profile.id,
                quality_profile_id: profile.quality_profile_id,
                is_primary: profile.is_primary,
                file_id: files.get(&profile.id).copied(),
                last_search_at: profile.last_search_at,
            });
    }

    Ok(models
        .into_iter()
        .map(|model| Movie {
            tags: tags.remove(&model.id).unwrap_or_default(),
            profiles: profiles.remove(&model.id).unwrap_or_default(),
            model,
        })
        .collect())
}

/// Every movie, by sort title.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<Movie>, DbErr> {
    load(db, Scope::Library).await
}

/// The movie fields the calendar reads, without tags, files or profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarRelease {
    pub id: i32,
    pub title: String,
    pub year: i32,
    pub poster_path: Option<String>,
    pub in_cinemas: Option<String>,
    pub digital_release: Option<String>,
    pub physical_release: Option<String>,
}

/// Movie release fields, only from the given root folders when scoped.
pub async fn calendar_releases(
    db: &impl ConnectionTrait,
    allowed_root_folders: Option<&[i32]>,
) -> Result<Vec<CalendarRelease>, DbErr> {
    let mut query = movies::Entity::find()
        .select_only()
        .column(movies::Column::Id)
        .column(movies::Column::Title)
        .column(movies::Column::Year)
        .column(movies::Column::PosterPath)
        .column(movies::Column::InCinemas)
        .column(movies::Column::DigitalRelease)
        .column(movies::Column::PhysicalRelease);
    if let Some(ids) = allowed_root_folders {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        query = query.filter(movies::Column::RootFolderId.is_in(ids.iter().copied()));
    }
    let rows = query
        .into_tuple::<(
            i32,
            String,
            i32,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )>()
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, title, year, poster_path, in_cinemas, digital_release, physical_release)| {
                CalendarRelease {
                    id,
                    title,
                    year,
                    poster_path,
                    in_cinemas,
                    digital_release,
                    physical_release,
                }
            },
        )
        .collect())
}

pub async fn find(db: &impl ConnectionTrait, id: i32) -> Result<Option<Movie>, DbErr> {
    Ok(load(db, Scope::Movie(id)).await?.pop())
}

/// Loads the movies with one of `ids` and their relations, by sort title
/// (as [`list`] orders them). Ids with no row are skipped; an empty list
/// loads nothing. One batched load however many ids, so a page of
/// history rows embeds its movies without a load per row.
pub async fn find_by_ids(db: &impl ConnectionTrait, ids: &[i32]) -> Result<Vec<Movie>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    load(db, Scope::Ids(ids)).await
}

/// One wanted item: a profile of a monitored movie that has no file, or has a
/// file and a quality profile that allows upgrades.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    pub movie: Movie,
    pub profile: ProfileLink,
}

/// The first `limit` wanted items, by movie sort title and then profile order.
///
/// A wanted item is a profile without a file, or with a file whose quality
/// profile allows upgrades. Whether the existing file is below the cutoff, and
/// whether the movie has reached its minimum availability, are the caller's
/// checks: the first needs the scores, the second needs the date.
pub async fn wanted(db: &DatabaseConnection, limit: usize) -> Result<Vec<Wanted>, DbErr> {
    wanted_in(db, limit, None).await
}

/// The first `limit` wanted items among movies in `root_folder_ids`, by movie
/// sort title and then profile order.
pub async fn wanted_in_root_folders(
    db: &DatabaseConnection,
    limit: usize,
    root_folder_ids: &[i32],
) -> Result<Vec<Wanted>, DbErr> {
    wanted_in(db, limit, Some(root_folder_ids)).await
}

async fn wanted_in(
    db: &DatabaseConnection,
    limit: usize,
    root_folder_ids: Option<&[i32]>,
) -> Result<Vec<Wanted>, DbErr> {
    if limit == 0 || root_folder_ids.is_some_and(|ids| ids.is_empty()) {
        return Ok(Vec::new());
    }
    let upgrading: HashSet<i32> = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::UpgradeAllowed.eq(true))
        .all(db)
        .await?
        .into_iter()
        .map(|quality_profile| quality_profile.id)
        .collect();
    // Monitored movies only, filtered in SQL, so the relation queries
    // read their tags, files and profiles instead of the whole library.
    let mut wanted = Vec::new();
    for movie in load(db, Scope::Wanted(root_folder_ids)).await? {
        for profile in &movie.profiles {
            if profile.file_id.is_some() && !upgrading.contains(&profile.quality_profile_id) {
                continue;
            }
            wanted.push(Wanted {
                movie: movie.clone(),
                profile: profile.clone(),
            });
            if wanted.len() == limit {
                return Ok(wanted);
            }
        }
    }
    Ok(wanted)
}

/// Records when the missing search tried one movie profile (docs/07,
/// "Missing search order"). A profile id that no longer exists is ignored.
pub async fn mark_profile_searched(
    db: &DatabaseConnection,
    profile_id: i32,
    searched_at: &str,
) -> Result<(), DbErr> {
    movie_profiles::Entity::update_many()
        .col_expr(
            movie_profiles::Column::LastSearchAt,
            Some(searched_at.to_owned()).into(),
        )
        .filter(movie_profiles::Column::Id.eq(profile_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Loads one movie with its tags and profiles by TMDB id.
pub async fn find_movie_by_tmdb_id(
    db: &DatabaseConnection,
    tmdb_id: i32,
) -> Result<Option<Movie>, DbErr> {
    Ok(load(db, Scope::Tmdb(tmdb_id)).await?.pop())
}

/// Loads movie files by their primary keys.
pub async fn files_by_ids(
    db: &DatabaseConnection,
    ids: &[i32],
) -> Result<HashMap<i32, movie_files::Model>, DbErr> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = movie_files::Entity::find()
        .filter(movie_files::Column::Id.is_in(ids.iter().copied()))
        .all(db)
        .await?;
    Ok(rows.into_iter().map(|file| (file.id, file)).collect())
}

/// The movies of one collection that are in the library, by sort title.
pub async fn in_collection(
    db: &DatabaseConnection,
    collection_id: i32,
) -> Result<Vec<Movie>, DbErr> {
    load(db, Scope::Collection(collection_id)).await
}

/// A file of an adopted movie, as found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFile {
    /// Relative to the movie folder, with `/` between the parts.
    pub relative_path: String,
    pub size: i64,
    /// A quality id of `core::quality`; `0` is `Unknown`.
    pub quality_id: i32,
    /// Lowercase ISO 639-1 language codes (or `"multi"`) parsed from the file or
    /// folder name.
    pub languages: Vec<String>,
    /// The release name the file came from, when known.
    pub scene_name: Option<String>,
    /// The release group parsed from the release name or reported by the source.
    pub release_group: Option<String>,
    /// The edition parsed from the release name or reported by the source.
    pub edition: Option<String>,
    /// Radarr indexer flags of the release the file came from. `None` when
    /// unknown.
    pub indexer_flags: Option<Vec<i32>>,
}

/// Adds a movie with its profiles (the first is primary) and tags in one
/// step: either everything is stored or nothing.
pub async fn create(
    db: &DatabaseConnection,
    new: NewMovie,
    quality_profile_ids: &[i32],
    tag_ids: &[i32],
) -> Result<Movie, MovieError> {
    create_with_files(db, new, quality_profile_ids, tag_ids, &[]).await
}

/// [`create`] for an existing folder. The first of `files` becomes the
/// managed file of the primary profile; the rest are unmanaged files.
pub async fn create_with_files(
    db: &DatabaseConnection,
    new: NewMovie,
    quality_profile_ids: &[i32],
    tag_ids: &[i32],
    files: &[NewFile],
) -> Result<Movie, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    // Checked first, so a movie added twice is reported as such and not as
    // a clash of its own folder name.
    if movies::Entity::find()
        .filter(movies::Column::TmdbId.eq(new.metadata.tmdb_id))
        .one(&txn)
        .await?
        .is_some()
    {
        return Err(MovieError::TmdbTaken);
    }
    // Enforced here, in the one place every add path goes through, so a
    // native, compat, instance-import, adoption or collection add cannot
    // re-add an excluded movie by forgetting its own check.
    if crate::import_exclusions::is_movie_excluded(&txn, new.metadata.tmdb_id).await? {
        return Err(MovieError::Excluded);
    }
    if folder_taken(&txn, new.root_folder_id, &new.folder_name, None).await? {
        return Err(MovieError::FolderTaken);
    }

    let meta = new.metadata;
    let now = crate::now();
    let movie = movies::ActiveModel {
        tmdb_id: Set(meta.tmdb_id),
        imdb_id: Set(meta.imdb_id),
        title: Set(meta.title),
        original_title: Set(meta.original_title),
        original_language: Set(meta.original_language),
        sort_title: Set(meta.sort_title),
        year: Set(meta.year),
        overview: Set(meta.overview),
        runtime: Set(meta.runtime),
        status: Set(meta.status),
        in_cinemas: Set(meta.in_cinemas),
        digital_release: Set(meta.digital_release),
        physical_release: Set(meta.physical_release),
        poster_path: Set(meta.poster_path),
        genres: Set(serde_json::json!(meta.genres)),
        collection_id: Set(new.collection_id),
        root_folder_id: Set(new.root_folder_id),
        folder_name: Set(new.folder_name),
        monitored: Set(new.monitored),
        minimum_availability: Set(new.minimum_availability),
        added_at: Set(now.clone()),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&txn)
    .await
    .map_err(|error| match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => MovieError::TmdbTaken,
        _ => error.into(),
    })?;
    let mut primary_profile = None;
    for (index, profile_id) in unique(quality_profile_ids).into_iter().enumerate() {
        let profile = insert_profile(&txn, movie.id, profile_id, index == 0).await?;
        if index == 0 {
            primary_profile = Some(profile.id);
        }
    }
    for (index, file) in files.iter().enumerate() {
        let languages = (!file.languages.is_empty()).then(|| serde_json::json!(file.languages));
        let indexer_flags = file
            .indexer_flags
            .as_ref()
            .map(|flags| serde_json::json!(flags));
        movie_files::ActiveModel {
            movie_id: Set(movie.id),
            relative_path: Set(file.relative_path.clone()),
            size: Set(file.size),
            quality_id: Set(file.quality_id),
            release_group: Set(file.release_group.clone()),
            edition: Set(file.edition.clone()),
            scene_name: Set(file.scene_name.clone()),
            languages: Set(languages),
            indexer_flags: Set(indexer_flags),
            movie_profile_id: Set(primary_profile.filter(|_| index == 0)),
            added_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    set_tags(&txn, movie.id, tag_ids).await?;
    txn.commit().await?;
    find(db, movie.id).await?.ok_or(MovieError::NotFound)
}

/// Whether a movie other than `except_movie_id` has `folder_name` or a folder
/// inside or around it in `root_folder_id`, ignoring case and path separator.
/// Shows in a legacy mixed root folder count too.
pub async fn folder_taken(
    db: &impl ConnectionTrait,
    root_folder_id: i32,
    folder_name: &str,
    except_movie_id: Option<i32>,
) -> Result<bool, DbErr> {
    let movie_rows = movies::Entity::find()
        .select_only()
        .column(movies::Column::Id)
        .column(movies::Column::FolderName)
        .filter(movies::Column::RootFolderId.eq(root_folder_id))
        .into_tuple::<(i32, String)>()
        .all(db)
        .await?;
    if movie_rows.into_iter().any(|(id, name)| {
        Some(id) != except_movie_id && root_folder::folders_nested(folder_name, &name)
    }) {
        return Ok(true);
    }
    let show_rows = shows::Entity::find()
        .select_only()
        .column(shows::Column::Id)
        .column(shows::Column::FolderName)
        .filter(shows::Column::RootFolderId.eq(root_folder_id))
        .into_tuple::<(i32, String)>()
        .all(db)
        .await?;
    Ok(show_rows
        .into_iter()
        .any(|(_, name)| root_folder::folders_nested(folder_name, &name)))
}

/// Whether a movie other than `except_movie_id` lives at `folder_name` or in
/// a folder inside it in `root_folder_id`, ignoring case and path separator.
/// Deleting `folder_name` would remove its files. Shows in a legacy mixed root
/// folder count too.
pub async fn folder_holds_other(
    db: &impl ConnectionTrait,
    root_folder_id: i32,
    folder_name: &str,
    except_movie_id: Option<i32>,
) -> Result<bool, DbErr> {
    let movie_rows = movies::Entity::find()
        .select_only()
        .column(movies::Column::Id)
        .column(movies::Column::FolderName)
        .filter(movies::Column::RootFolderId.eq(root_folder_id))
        .into_tuple::<(i32, String)>()
        .all(db)
        .await?;
    if movie_rows.into_iter().any(|(id, name)| {
        Some(id) != except_movie_id && root_folder::folder_contains(folder_name, &name)
    }) {
        return Ok(true);
    }
    let show_rows = shows::Entity::find()
        .select_only()
        .column(shows::Column::Id)
        .column(shows::Column::FolderName)
        .filter(shows::Column::RootFolderId.eq(root_folder_id))
        .into_tuple::<(i32, String)>()
        .all(db)
        .await?;
    Ok(show_rows
        .into_iter()
        .any(|(_, name)| root_folder::folder_contains(folder_name, &name)))
}

/// Adds the files of `files` that `movie_id` does not have yet to `known`
/// and fills missing release values of the files it has. Returns the ids of
/// the inserted rows in the order of `files`.
async fn store_files(
    txn: &DatabaseTransaction,
    movie_id: i32,
    files: &[NewFile],
    known: &mut Vec<movie_files::Model>,
) -> Result<Vec<i32>, MovieError> {
    let mut inserted = Vec::new();
    for file in files {
        if let Some(index) = known
            .iter()
            .position(|row| row.relative_path == file.relative_path)
        {
            let existing = known[index].clone();
            let mut update: movie_files::ActiveModel = existing.clone().into();
            let mut changed = false;
            if existing.scene_name.is_none() && file.scene_name.is_some() {
                update.scene_name = Set(file.scene_name.clone());
                changed = true;
            }
            if existing.release_group.is_none() && file.release_group.is_some() {
                update.release_group = Set(file.release_group.clone());
                changed = true;
            }
            if existing.edition.is_none() && file.edition.is_some() {
                update.edition = Set(file.edition.clone());
                changed = true;
            }
            if existing.indexer_flags.is_none() && file.indexer_flags.is_some() {
                update.indexer_flags = Set(file
                    .indexer_flags
                    .as_ref()
                    .map(|flags| serde_json::json!(flags)));
                changed = true;
            }
            if changed {
                known[index] = update.update(txn).await?;
            }
            continue;
        }
        let languages = (!file.languages.is_empty()).then(|| serde_json::json!(file.languages));
        let indexer_flags = file
            .indexer_flags
            .as_ref()
            .map(|flags| serde_json::json!(flags));
        let row = movie_files::ActiveModel {
            movie_id: Set(movie_id),
            relative_path: Set(file.relative_path.clone()),
            size: Set(file.size),
            quality_id: Set(file.quality_id),
            release_group: Set(file.release_group.clone()),
            edition: Set(file.edition.clone()),
            scene_name: Set(file.scene_name.clone()),
            languages: Set(languages),
            indexer_flags: Set(indexer_flags),
            movie_profile_id: Set(None),
            added_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(txn)
        .await?;
        let id = row.id;
        known.push(row);
        inserted.push(id);
    }
    Ok(inserted)
}

/// Stores `files` of an existing movie as unmanaged files and returns the ids
/// it inserted. A file whose path the movie has already stays, with its
/// missing scene name, release group, edition and indexer flags filled from
/// `files`; stored values are kept. A second call with the same files adds
/// nothing.
pub async fn adopt_files(
    db: &DatabaseConnection,
    movie_id: i32,
    files: &[NewFile],
) -> Result<Vec<i32>, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    if movies::Entity::find_by_id(movie_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(MovieError::NotFound);
    }
    let mut known: Vec<movie_files::Model> = movie_files::Entity::find()
        .filter(movie_files::Column::MovieId.eq(movie_id))
        .all(&txn)
        .await?;
    let inserted = store_files(&txn, movie_id, files, &mut known).await?;
    txn.commit().await?;
    Ok(inserted)
}

/// What [`adopt_files_and_attach`] inserted and attached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptedFiles {
    /// Ids of the files this call inserted, in the order given.
    pub inserted: Vec<i32>,
    /// Movie profiles that received a file.
    pub attached: u32,
}

/// Stores `files` as [`adopt_files`] does and makes each inserted file the
/// managed file of a movie profile that has none, primary profile first, in
/// one transaction. The caller passes `files` largest first, as a rescan
/// orders them; each inserted file fills the next empty profile and any
/// extra stays unmanaged. A failure rolls back both the files and the
/// attachments.
pub async fn adopt_files_and_attach(
    db: &DatabaseConnection,
    movie_id: i32,
    files: &[NewFile],
) -> Result<AdoptedFiles, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    if movies::Entity::find_by_id(movie_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(MovieError::NotFound);
    }
    let mut known: Vec<movie_files::Model> = movie_files::Entity::find()
        .filter(movie_files::Column::MovieId.eq(movie_id))
        .all(&txn)
        .await?;
    let inserted = store_files(&txn, movie_id, files, &mut known).await?;
    let profiles: Vec<movie_profiles::Model> = movie_profiles::Entity::find()
        .filter(movie_profiles::Column::MovieId.eq(movie_id))
        .order_by_desc(movie_profiles::Column::IsPrimary)
        .order_by_asc(movie_profiles::Column::Id)
        .all(&txn)
        .await?;
    let taken: HashSet<i32> = known
        .iter()
        .filter_map(|file| file.movie_profile_id)
        .collect();
    let mut attached = 0u32;
    for (profile, file_id) in profiles
        .iter()
        .filter(|profile| !taken.contains(&profile.id))
        .zip(inserted.iter().copied())
    {
        let Some(stored) = known.iter().find(|file| file.id == file_id) else {
            continue;
        };
        let mut update: movie_files::ActiveModel = stored.clone().into();
        update.movie_profile_id = Set(Some(profile.id));
        update.update(&txn).await?;
        attached += 1;
    }
    txn.commit().await?;
    Ok(AdoptedFiles { inserted, attached })
}

/// Fills the missing scene name, release group and edition of an unmanaged
/// movie file from `file`, replaces its indexer flags with those of the
/// claiming release, and makes it the managed file of `profile_id`. Stored
/// flags are replaced even when `file` has none, because the file now belongs
/// to that release.
pub async fn claim_file(
    db: &DatabaseConnection,
    file_id: i32,
    profile_id: i32,
    file: &NewFile,
) -> Result<movie_files::Model, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    let link = movie_profiles::Entity::find_by_id(profile_id)
        .one(&txn)
        .await?
        .ok_or(MovieError::NotFound)?;
    let existing = movie_files::Entity::find_by_id(file_id)
        .one(&txn)
        .await?
        .ok_or(MovieError::NotFound)?;
    if existing.movie_id != link.movie_id {
        return Err(MovieError::UnknownReference);
    }
    if existing.movie_profile_id.is_some() {
        return Err(MovieError::ProfileTaken);
    }
    for old in movie_files::Entity::find()
        .filter(movie_files::Column::MovieProfileId.eq(profile_id))
        .all(&txn)
        .await?
    {
        let mut old: movie_files::ActiveModel = old.into();
        old.movie_profile_id = Set(None);
        old.update(&txn).await?;
    }
    let mut target: movie_files::ActiveModel = existing.clone().into();
    if existing.scene_name.is_none() && file.scene_name.is_some() {
        target.scene_name = Set(file.scene_name.clone());
    }
    if existing.release_group.is_none() && file.release_group.is_some() {
        target.release_group = Set(file.release_group.clone());
    }
    if existing.edition.is_none() && file.edition.is_some() {
        target.edition = Set(file.edition.clone());
    }
    target.indexer_flags = Set(file
        .indexer_flags
        .as_ref()
        .map(|flags| serde_json::json!(flags)));
    target.movie_profile_id = Set(Some(profile_id));
    let updated = target.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

/// Replaces the movie file row `old_id` with a new managed row for
/// `profile_id` in one transaction. The file is already at its target on
/// disk. A failed insert keeps the old row.
pub async fn replace_file(
    db: &DatabaseConnection,
    old_id: i32,
    profile_id: i32,
    file: &NewFile,
) -> Result<i32, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    let old = movie_files::Entity::find_by_id(old_id)
        .one(&txn)
        .await?
        .ok_or(MovieError::NotFound)?;
    let link = movie_profiles::Entity::find_by_id(profile_id)
        .one(&txn)
        .await?
        .ok_or(MovieError::NotFound)?;
    if link.movie_id != old.movie_id {
        return Err(MovieError::UnknownReference);
    }
    for other in movie_files::Entity::find()
        .filter(movie_files::Column::MovieProfileId.eq(profile_id))
        .all(&txn)
        .await?
    {
        if other.id == old.id {
            continue;
        }
        let mut other: movie_files::ActiveModel = other.into();
        other.movie_profile_id = Set(None);
        other.update(&txn).await?;
    }
    movie_files::Entity::delete_by_id(old.id).exec(&txn).await?;
    let languages = (!file.languages.is_empty()).then(|| serde_json::json!(file.languages));
    let indexer_flags = file
        .indexer_flags
        .as_ref()
        .map(|flags| serde_json::json!(flags));
    let row = movie_files::ActiveModel {
        movie_id: Set(old.movie_id),
        relative_path: Set(file.relative_path.clone()),
        size: Set(file.size),
        quality_id: Set(file.quality_id),
        release_group: Set(file.release_group.clone()),
        edition: Set(file.edition.clone()),
        scene_name: Set(file.scene_name.clone()),
        languages: Set(languages),
        indexer_flags: Set(indexer_flags),
        movie_profile_id: Set(Some(profile_id)),
        added_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(row.id)
}

/// Makes `file_id` the managed file of the movie profile `profile_id` and
/// clears the previous one; `None` only clears. The file must belong to the
/// profile's movie.
pub async fn set_managed_file(
    db: &DatabaseConnection,
    profile_id: i32,
    file_id: Option<i32>,
) -> Result<(), MovieError> {
    let txn = crate::begin_immediate(db).await?;
    let link = movie_profiles::Entity::find_by_id(profile_id)
        .one(&txn)
        .await?
        .ok_or(MovieError::NotFound)?;
    let target = match file_id {
        Some(id) => Some(
            movie_files::Entity::find_by_id(id)
                .filter(movie_files::Column::MovieId.eq(link.movie_id))
                .one(&txn)
                .await?
                .ok_or(MovieError::UnknownReference)?,
        ),
        None => None,
    };
    for old in movie_files::Entity::find()
        .filter(movie_files::Column::MovieProfileId.eq(profile_id))
        .all(&txn)
        .await?
    {
        let mut old: movie_files::ActiveModel = old.into();
        old.movie_profile_id = Set(None);
        old.update(&txn).await?;
    }
    if let Some(target) = target {
        let mut target: movie_files::ActiveModel = target.into();
        target.movie_profile_id = Set(Some(profile_id));
        target.update(&txn).await?;
    }
    txn.commit().await?;
    Ok(())
}

/// The TMDB ids of every movie in the library.
pub async fn tmdb_ids(db: &DatabaseConnection) -> Result<Vec<i32>, DbErr> {
    movies::Entity::find()
        .select_only()
        .column(movies::Column::TmdbId)
        .into_tuple()
        .all(db)
        .await
}

/// Changes the editable parts of a movie.
pub async fn update(db: &DatabaseConnection, id: i32, patch: Patch) -> Result<Movie, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    apply_patch(&txn, id, patch).await?;
    let movie = find(&txn, id).await?.ok_or(MovieError::NotFound)?;
    txn.commit().await?;
    Ok(movie)
}

/// Applies `patch` and attaches `quality_profile_id` as a non-primary
/// profile in one transaction: when either step fails, nothing is stored.
/// The flag reports whether the profile was attached (`false` when the movie
/// had it already).
pub async fn update_with_profile(
    db: &DatabaseConnection,
    id: i32,
    patch: Patch,
    quality_profile_id: i32,
) -> Result<(Movie, bool), MovieError> {
    let txn = crate::begin_immediate(db).await?;
    apply_patch(&txn, id, patch).await?;
    let attached = match insert_profile(&txn, id, quality_profile_id, false).await {
        Ok(_) => true,
        Err(MovieError::ProfileTaken) => false,
        Err(error) => return Err(error),
    };
    let movie = find(&txn, id).await?.ok_or(MovieError::NotFound)?;
    txn.commit().await?;
    Ok((movie, attached))
}

/// The body of [`update`] and [`update_with_profile`], inside their
/// transaction.
async fn apply_patch(
    txn: &sea_orm::DatabaseTransaction,
    id: i32,
    patch: Patch,
) -> Result<(), MovieError> {
    let current = movies::Entity::find_by_id(id)
        .one(txn)
        .await?
        .ok_or(MovieError::NotFound)?;
    let mut movie: movies::ActiveModel = current.into();
    if let Some(monitored) = patch.monitored {
        movie.monitored = Set(monitored);
    }
    if let Some(minimum_availability) = patch.minimum_availability {
        movie.minimum_availability = Set(minimum_availability);
    }
    movie.updated_at = Set(crate::now());
    movie.update(txn).await?;
    if let Some(tags) = &patch.tags {
        set_tags(txn, id, tags).await?;
    }
    if let Some(profile_id) = patch.primary_profile_id {
        let profiles = movie_profiles::Entity::find()
            .filter(movie_profiles::Column::MovieId.eq(id))
            .all(txn)
            .await?;
        if !profiles.iter().any(|p| p.id == profile_id) {
            return Err(MovieError::UnknownReference);
        }
        make_primary(txn, id, profile_id).await?;
    }
    Ok(())
}

/// Makes the profile attachment `profile_id` of movie `id` the primary one.
/// At most one primary row can exist, so the old one is cleared first.
async fn make_primary(
    txn: &sea_orm::DatabaseTransaction,
    id: i32,
    profile_id: i32,
) -> Result<(), MovieError> {
    movie_profiles::Entity::update_many()
        .col_expr(movie_profiles::Column::IsPrimary, false.into())
        .filter(movie_profiles::Column::MovieId.eq(id))
        .exec(txn)
        .await?;
    movie_profiles::Entity::update_many()
        .col_expr(movie_profiles::Column::IsPrimary, true.into())
        .filter(movie_profiles::Column::Id.eq(profile_id))
        .exec(txn)
        .await?;
    Ok(())
}

/// The editable parts of many movies at once. `None` and empty tag lists
/// keep the stored value. An id in both `add_tags` and `remove_tags` is
/// removed (the caller validates that the lists hold existing tag ids).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkPatch {
    pub monitored: Option<bool>,
    pub minimum_availability: Option<String>,
    /// Replaces the whole tag set when set, as [`Patch::tags`] does.
    pub tags: Option<Vec<i32>>,
    /// Tag ids added to every movie's tag set.
    pub add_tags: Vec<i32>,
    /// Tag ids removed from every movie's tag set.
    pub remove_tags: Vec<i32>,
    /// A `quality_profiles` id made the primary profile of every movie,
    /// attached first when the movie does not have it yet. With
    /// `keep_primary_profile` the profile is attached as non-primary instead
    /// and the current primary stays.
    pub quality_profile_id: Option<i32>,
    /// Attach `quality_profile_id` without changing which profile is primary.
    pub keep_primary_profile: bool,
}

/// Applies `patch` to every movie in `ids` in one transaction: either every
/// movie changes or none does. Returns the changed movies in `ids` order.
/// `NotFound` when a movie is missing.
pub async fn bulk_update(
    db: &DatabaseConnection,
    ids: &[i32],
    patch: &BulkPatch,
) -> Result<Vec<Movie>, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    for &id in ids {
        let current = movies::Entity::find_by_id(id)
            .one(&txn)
            .await?
            .ok_or(MovieError::NotFound)?;
        let mut movie: movies::ActiveModel = current.into();
        if let Some(monitored) = patch.monitored {
            movie.monitored = Set(monitored);
        }
        if let Some(minimum_availability) = &patch.minimum_availability {
            movie.minimum_availability = Set(minimum_availability.clone());
        }
        movie.updated_at = Set(crate::now());
        movie.update(&txn).await?;
        if let Some(tags) = &patch.tags {
            set_tags(&txn, id, tags).await?;
        } else if !patch.add_tags.is_empty() || !patch.remove_tags.is_empty() {
            let mut kept: Vec<i32> = movie_tags::Entity::find()
                .select_only()
                .column(movie_tags::Column::TagId)
                .filter(movie_tags::Column::MovieId.eq(id))
                .into_tuple::<i32>()
                .all(&txn)
                .await?;
            kept.retain(|tag| !patch.remove_tags.contains(tag));
            for tag in &patch.add_tags {
                if !patch.remove_tags.contains(tag) && !kept.contains(tag) {
                    kept.push(*tag);
                }
            }
            set_tags(&txn, id, &kept).await?;
        }
        if let Some(quality_profile_id) = patch.quality_profile_id {
            let existing = movie_profiles::Entity::find()
                .filter(movie_profiles::Column::MovieId.eq(id))
                .filter(movie_profiles::Column::QualityProfileId.eq(quality_profile_id))
                .one(&txn)
                .await?;
            if patch.keep_primary_profile {
                if existing.is_none() {
                    insert_profile(&txn, id, quality_profile_id, false).await?;
                }
            } else {
                match existing {
                    Some(link) => make_primary(&txn, id, link.id).await?,
                    None => {
                        movie_profiles::Entity::update_many()
                            .col_expr(movie_profiles::Column::IsPrimary, false.into())
                            .filter(movie_profiles::Column::MovieId.eq(id))
                            .exec(&txn)
                            .await?;
                        insert_profile(&txn, id, quality_profile_id, true).await?;
                    }
                }
            }
        }
    }
    let movies = find_by_ids(&txn, ids).await?;
    txn.commit().await?;
    let mut by_id: HashMap<i32, Movie> = movies
        .into_iter()
        .map(|movie| (movie.model.id, movie))
        .collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

/// Deletes the movie row; tag links, profiles and files go with it.
pub async fn delete(db: &impl ConnectionTrait, id: i32) -> Result<(), MovieError> {
    if movies::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        == 0
    {
        return Err(MovieError::NotFound);
    }
    Ok(())
}

/// Makes `profile_id` (a `movie_profiles` id of this movie) the primary
/// profile, clearing the previous primary. Naming the profile that is
/// already primary changes nothing but the movie's `updated_at`, as a
/// movie patch naming it would. A profile of another movie (or no such
/// profile) answers [`MovieError::UnknownReference`].
pub async fn set_primary_profile(
    db: &DatabaseConnection,
    movie_id: i32,
    profile_id: i32,
) -> Result<Movie, MovieError> {
    update(
        db,
        movie_id,
        Patch {
            primary_profile_id: Some(profile_id),
            ..Default::default()
        },
    )
    .await
}

/// Attaches a quality profile to a movie as a non-primary profile.
pub async fn add_profile(
    db: &DatabaseConnection,
    movie_id: i32,
    quality_profile_id: i32,
) -> Result<Movie, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    if movies::Entity::find_by_id(movie_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(MovieError::NotFound);
    }
    insert_profile(&txn, movie_id, quality_profile_id, false).await?;
    let movie = find(&txn, movie_id).await?.ok_or(MovieError::NotFound)?;
    txn.commit().await?;
    Ok(movie)
}

/// Attaches a quality profile from a named compatibility address to a movie
/// as a non-primary profile, after checking inside the transaction that the
/// movie still has none of the address's profiles. Returns
/// [`MovieError::ProfileTaken`] when any of them is already attached or the
/// requested one is.
pub async fn attach_address_profile(
    db: &DatabaseConnection,
    movie_id: i32,
    quality_profile_id: i32,
    address_profile_ids: &[i32],
) -> Result<Movie, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    if movies::Entity::find_by_id(movie_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(MovieError::NotFound);
    }
    let profiles = movie_profiles::Entity::find()
        .filter(movie_profiles::Column::MovieId.eq(movie_id))
        .all(&txn)
        .await?;
    if profiles
        .iter()
        .any(|profile| address_profile_ids.contains(&profile.quality_profile_id))
    {
        return Err(MovieError::ProfileTaken);
    }
    insert_profile(&txn, movie_id, quality_profile_id, false).await?;
    let movie = find(&txn, movie_id).await?.ok_or(MovieError::NotFound)?;
    txn.commit().await?;
    Ok(movie)
}

/// Detaches a profile. Its file, if any, stays as an unmanaged file. The
/// primary profile cannot go while another exists, and the last one never.
/// Refused while a download outside the final states references the profile;
/// finished download rows keep their history with `movie_profile_id` null.
pub async fn remove_profile(
    db: &DatabaseConnection,
    movie_id: i32,
    movie_profile_id: i32,
) -> Result<Movie, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    let profiles = movie_profiles::Entity::find()
        .filter(movie_profiles::Column::MovieId.eq(movie_id))
        .all(&txn)
        .await?;
    let target = profiles
        .iter()
        .find(|profile| profile.id == movie_profile_id)
        .ok_or(MovieError::NotFound)?;
    if profiles.len() == 1 {
        return Err(MovieError::LastProfile);
    }
    if target.is_primary {
        return Err(MovieError::PrimaryProfile);
    }
    let active = crate::downloads::list_active_for_movie_profile(&txn, movie_profile_id).await?;
    if !active.is_empty() {
        return Err(MovieError::ActiveDownloads(active));
    }
    movie_profiles::Entity::delete_by_id(movie_profile_id)
        .exec(&txn)
        .await?;
    let movie = find(&txn, movie_id).await?.ok_or(MovieError::NotFound)?;
    txn.commit().await?;
    Ok(movie)
}

/// The quality profile id behind a `movie_profiles` link, when the link
/// still exists.
pub async fn link_quality_profile_id(
    db: &impl ConnectionTrait,
    link_id: i32,
) -> Result<Option<i32>, DbErr> {
    Ok(movie_profiles::Entity::find_by_id(link_id)
        .one(db)
        .await?
        .map(|link| link.quality_profile_id))
}

/// Detaches the given profile links of a movie in one transaction and
/// deletes the listed managed files of those profiles. Links of other
/// profiles and their files stay. When the primary link is detached, the
/// first remaining link by id becomes primary. A link id that is not of
/// this movie is ignored.
pub async fn detach_profiles(
    db: &DatabaseConnection,
    movie_id: i32,
    profile_link_ids: &[i32],
    delete_file_ids: &[i32],
) -> Result<Movie, MovieError> {
    let txn = crate::begin_immediate(db).await?;
    if movies::Entity::find_by_id(movie_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(MovieError::NotFound);
    }
    if !delete_file_ids.is_empty() {
        movie_files::Entity::delete_many()
            .filter(movie_files::Column::MovieId.eq(movie_id))
            .filter(movie_files::Column::Id.is_in(delete_file_ids.iter().copied()))
            .exec(&txn)
            .await?;
    }
    if !profile_link_ids.is_empty() {
        movie_profiles::Entity::delete_many()
            .filter(movie_profiles::Column::MovieId.eq(movie_id))
            .filter(movie_profiles::Column::Id.is_in(profile_link_ids.iter().copied()))
            .exec(&txn)
            .await?;
    }
    let remaining = movie_profiles::Entity::find()
        .filter(movie_profiles::Column::MovieId.eq(movie_id))
        .order_by_asc(movie_profiles::Column::Id)
        .all(&txn)
        .await?;
    if !remaining.is_empty() && !remaining.iter().any(|link| link.is_primary) {
        let primary_id = remaining[0].id;
        movie_profiles::Entity::update_many()
            .col_expr(movie_profiles::Column::IsPrimary, true.into())
            .filter(movie_profiles::Column::Id.eq(primary_id))
            .exec(&txn)
            .await?;
    }
    let movie = find(&txn, movie_id).await?.ok_or(MovieError::NotFound)?;
    txn.commit().await?;
    Ok(movie)
}

pub async fn find_file(
    db: &DatabaseConnection,
    movie_id: i32,
    file_id: i32,
) -> Result<Option<movie_files::Model>, DbErr> {
    movie_files::Entity::find_by_id(file_id)
        .filter(movie_files::Column::MovieId.eq(movie_id))
        .one(db)
        .await
}

/// Deletes one file row. Returns `false` when no row matched, so a
/// concurrent delete can tell it lost the race.
pub async fn delete_file(db: &impl ConnectionTrait, file_id: i32) -> Result<bool, DbErr> {
    let result = movie_files::Entity::delete_by_id(file_id).exec(db).await?;
    Ok(result.rows_affected > 0)
}

/// Stores the size a file on disk has now (a disk scan found the file at the
/// same path, larger or smaller than the stored size).
pub async fn set_file_size(db: &DatabaseConnection, file_id: i32, size: i64) -> Result<(), DbErr> {
    movie_files::Entity::update_many()
        .col_expr(
            movie_files::Column::Size,
            sea_orm::sea_query::Expr::value(size),
        )
        .filter(movie_files::Column::Id.eq(file_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Stores the root folder and folder name of a movie after its folder moved.
/// Re-checks the target folder name inside the write transaction and answers
/// [`MovieError::FolderTaken`] when another title took it meanwhile.
pub async fn set_location(
    db: &DatabaseConnection,
    id: i32,
    root_folder_id: i32,
    folder_name: &str,
) -> Result<(), MovieError> {
    let txn = crate::begin_immediate(db).await?;
    if folder_taken(&txn, root_folder_id, folder_name, Some(id)).await? {
        txn.rollback().await?;
        return Err(MovieError::FolderTaken);
    }
    let updated = movies::Entity::update_many()
        .col_expr(movies::Column::RootFolderId, Expr::value(root_folder_id))
        .col_expr(
            movies::Column::FolderName,
            Expr::value(folder_name.to_owned()),
        )
        .col_expr(movies::Column::UpdatedAt, Expr::value(crate::now()))
        .filter(movies::Column::Id.eq(id))
        .exec(&txn)
        .await?;
    if updated.rows_affected == 0 {
        txn.rollback().await?;
        return Err(MovieError::NotFound);
    }
    txn.commit().await?;
    Ok(())
}

/// Stores the new path of a movie file after it was renamed or moved inside
/// the movie folder.
pub async fn set_file_relative_path(
    db: &DatabaseConnection,
    file_id: i32,
    relative_path: &str,
) -> Result<(), DbErr> {
    movie_files::Entity::update_many()
        .col_expr(
            movie_files::Column::RelativePath,
            Expr::value(relative_path.to_owned()),
        )
        .filter(movie_files::Column::Id.eq(file_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Stores the new path and size of a file whose on-disk name changed only in
/// case, keeping the row id and its profile attachment.
pub async fn rename_file(
    db: &DatabaseConnection,
    file_id: i32,
    relative_path: &str,
    size: i64,
) -> Result<(), DbErr> {
    movie_files::Entity::update_many()
        .col_expr(
            movie_files::Column::RelativePath,
            Expr::value(relative_path.to_owned()),
        )
        .col_expr(movie_files::Column::Size, Expr::value(size))
        .filter(movie_files::Column::Id.eq(file_id))
        .exec(db)
        .await?;
    Ok(())
}

#[derive(Debug)]
pub enum RefreshError {
    NotFound,
    /// The provider has no release date for the movie, so there is no year.
    NoYear,
    Provider(MetadataError),
    Db(DbErr),
}

impl From<DbErr> for RefreshError {
    fn from(error: DbErr) -> Self {
        Self::Db(error)
    }
}

/// Fetches the movie again and stores the new metadata. The folder name
/// stays as it is: renaming existing folders is a separate action.
pub async fn refresh(
    db: &DatabaseConnection,
    provider: &dyn MetadataProvider,
    id: i32,
) -> Result<movies::Model, RefreshError> {
    let initial = movies::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(RefreshError::NotFound)?;
    let details = provider
        .details(initial.tmdb_id)
        .await
        .map_err(RefreshError::Provider)?;
    let meta = Metadata::from_details(&details).ok_or(RefreshError::NoYear)?;
    // A movie that left its collection at the provider leaves it here.
    let collection_id = match &details.collection {
        Some(reference) => Some(crate::collections::sync(db, provider, reference).await?),
        None => None,
    };
    let txn = crate::begin_immediate(db).await?;
    let current = movies::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or(RefreshError::NotFound)?;
    let mut movie: movies::ActiveModel = current.into();
    movie.imdb_id = Set(meta.imdb_id);
    movie.title = Set(meta.title);
    movie.original_title = Set(meta.original_title);
    movie.original_language = Set(meta.original_language);
    movie.sort_title = Set(meta.sort_title);
    movie.year = Set(meta.year);
    movie.overview = Set(meta.overview);
    movie.runtime = Set(meta.runtime);
    movie.status = Set(meta.status);
    movie.in_cinemas = Set(meta.in_cinemas);
    movie.digital_release = Set(meta.digital_release);
    movie.physical_release = Set(meta.physical_release);
    movie.poster_path = Set(meta.poster_path);
    movie.genres = Set(serde_json::json!(meta.genres));
    movie.collection_id = Set(collection_id);
    movie.updated_at = Set(crate::now());
    let movie = movie.update(&txn).await?;
    txn.commit().await?;
    Ok(movie)
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, Set, SqlErr};

    use super::*;
    use crate::entities::{movie_profiles, quality_profiles, root_folders};
    use crate::testing::temp_db;

    const NOW: &str = "2026-11-24T10:00:00.000Z";

    async fn root_folder(db: &DatabaseConnection) -> i32 {
        root_folders::ActiveModel {
            path: Set("/movies".into()),
            created_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn profile(db: &DatabaseConnection, name: &str) -> i32 {
        quality_profiles::ActiveModel {
            name: Set(name.into()),
            upgrade_allowed: Set(true),
            cutoff_quality_id: Set(7),
            items: Set(serde_json::json!([])),
            language: Set("any".into()),
            min_format_score: Set(0),
            cutoff_format_score: Set(0),
            min_upgrade_format_score: Set(1),
            created_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn movie(db: &DatabaseConnection, tmdb_id: i32, root: i32) -> Result<i32, DbErr> {
        movies::ActiveModel {
            tmdb_id: Set(tmdb_id),
            title: Set(format!("Movie {tmdb_id}")),
            sort_title: Set(format!("movie {tmdb_id}")),
            year: Set(2020),
            status: Set("released".into()),
            root_folder_id: Set(root),
            folder_name: Set(format!("Movie {tmdb_id} (2020)")),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .map(|m| m.id)
    }

    async fn attach(
        db: &DatabaseConnection,
        movie_id: i32,
        quality_profile_id: i32,
        is_primary: bool,
    ) -> Result<i32, DbErr> {
        movie_profiles::ActiveModel {
            movie_id: Set(movie_id),
            quality_profile_id: Set(quality_profile_id),
            is_primary: Set(is_primary),
            created_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .map(|p| p.id)
    }

    async fn file(
        db: &DatabaseConnection,
        movie_id: i32,
        path: &str,
        movie_profile_id: Option<i32>,
    ) -> Result<(), DbErr> {
        movie_files::ActiveModel {
            movie_id: Set(movie_id),
            relative_path: Set(path.into()),
            size: Set(1_000),
            quality_id: Set(7),
            movie_profile_id: Set(movie_profile_id),
            added_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .map(|_| ())
    }

    #[tokio::test]
    async fn a_second_movie_with_the_same_tmdb_id_fails() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let error = movie(&db, 603, root).await.unwrap_err();
        assert!(matches!(
            error.sql_err(),
            Some(SqlErr::UniqueConstraintViolation(_))
        ));
        assert_eq!(find_by_tmdb_id(&db, 603).await.unwrap().unwrap().id, id);
        assert!(find_by_tmdb_id(&db, 1).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn deleting_a_movie_removes_its_tag_links_and_files() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let tag = tags::ActiveModel {
            label: Set("4k".into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        movie_tags::ActiveModel {
            movie_id: Set(id),
            tag_id: Set(tag.id),
        }
        .insert(&db)
        .await
        .unwrap();
        file(&db, id, "a.mkv", None).await.unwrap();
        assert_eq!(tag_labels(&db, id).await.unwrap(), ["4k"]);

        movies::Entity::delete_by_id(id).exec(&db).await.unwrap();

        assert!(
            movie_tags::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            movie_files::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
        // The tag itself stays.
        assert_eq!(tags::Entity::find().all(&db).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn one_movie_keeps_two_managed_files_and_an_unmanaged_one() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let hd = attach(&db, id, profile(&db, "HD").await, true)
            .await
            .unwrap();
        let uhd = attach(&db, id, profile(&db, "4K").await, false)
            .await
            .unwrap();

        file(&db, id, "hd.mkv", Some(hd)).await.unwrap();
        file(&db, id, "uhd.mkv", Some(uhd)).await.unwrap();
        file(&db, id, "extra.mkv", None).await.unwrap();
        file(&db, id, "extra2.mkv", None).await.unwrap();
        assert_eq!(files_of(&db, id).await.unwrap().len(), 4);

        // A profile has one managed file, and a path appears once per movie.
        assert!(file(&db, id, "other.mkv", Some(hd)).await.is_err());
        assert!(file(&db, id, "extra.mkv", None).await.is_err());
    }

    fn new_file(path: &str) -> NewFile {
        NewFile {
            relative_path: path.into(),
            size: 5,
            quality_id: 7,
            languages: vec!["en".into()],
            scene_name: None,
            release_group: None,
            edition: None,
            indexer_flags: None,
        }
    }

    #[tokio::test]
    async fn adopted_files_are_unmanaged_and_adopting_twice_adds_nothing() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        attach(&db, id, profile(&db, "HD").await, true)
            .await
            .unwrap();

        let files = [new_file("a.mkv"), new_file("b.mkv")];
        let first = adopt_files(&db, id, &files).await.unwrap();
        assert_eq!(first.len(), 2);
        assert!(adopt_files(&db, id, &files).await.unwrap().is_empty());
        assert_eq!(files_of(&db, id).await.unwrap().len(), 2);
        let found = find(&db, id).await.unwrap().unwrap();
        assert!(found.profiles.iter().all(|p| p.file_id.is_none()));
        assert!(matches!(
            adopt_files(&db, 999, &files).await,
            Err(MovieError::NotFound)
        ));
    }

    #[tokio::test]
    async fn adopting_files_and_attaching_fills_empty_profiles_primary_first() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let hd = attach(&db, id, profile(&db, "HD").await, true)
            .await
            .unwrap();
        let uhd = attach(&db, id, profile(&db, "4K").await, false)
            .await
            .unwrap();

        let result = adopt_files_and_attach(
            &db,
            id,
            &[new_file("a.mkv"), new_file("b.mkv"), new_file("c.mkv")],
        )
        .await
        .unwrap();

        assert_eq!(result.inserted.len(), 3);
        assert_eq!(result.attached, 2);
        let stored = files_of(&db, id).await.unwrap();
        let profile_of = |path: &str| {
            stored
                .iter()
                .find(|file| file.relative_path == path)
                .unwrap()
                .movie_profile_id
        };
        assert_eq!(profile_of("a.mkv"), Some(hd));
        assert_eq!(profile_of("b.mkv"), Some(uhd));
        assert_eq!(profile_of("c.mkv"), None);
    }

    #[tokio::test]
    async fn adopting_files_and_attaching_rolls_back_files_when_attaching_fails() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        attach(&db, id, profile(&db, "HD").await, true)
            .await
            .unwrap();
        db.execute_unprepared(
            "CREATE TRIGGER fail_file_attach \
             BEFORE UPDATE OF movie_profile_id ON movie_files \
             WHEN NEW.movie_profile_id IS NOT NULL \
             BEGIN SELECT RAISE(ABORT, 'forced failure'); END",
        )
        .await
        .unwrap();

        let result = adopt_files_and_attach(&db, id, &[new_file("a.mkv")]).await;

        assert!(matches!(result, Err(MovieError::Db(_))));
        assert!(files_of(&db, id).await.unwrap().is_empty());
        let stored = find(&db, id).await.unwrap().unwrap();
        assert!(stored.profiles.iter().all(|p| p.file_id.is_none()));
    }

    #[tokio::test]
    async fn adopted_files_keep_the_scene_name_release_group_and_edition() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let file = NewFile {
            relative_path: "a.mkv".into(),
            size: 5,
            quality_id: 7,
            languages: Vec::new(),
            scene_name: Some("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS".into()),
            release_group: Some("SPARKS".into()),
            edition: Some("Directors Cut".into()),
            indexer_flags: None,
        };
        adopt_files(&db, id, &[file]).await.unwrap();
        let stored = files_of(&db, id).await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(
            stored[0].scene_name.as_deref(),
            Some("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS")
        );
        assert_eq!(stored[0].release_group.as_deref(), Some("SPARKS"));
        assert_eq!(stored[0].edition.as_deref(), Some("Directors Cut"));
    }

    #[tokio::test]
    async fn adopting_an_existing_file_fills_only_missing_release_values() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let release =
            |path: &str, scene: Option<&str>, group: Option<&str>, edition: Option<&str>| NewFile {
                relative_path: path.into(),
                size: 5,
                quality_id: 7,
                languages: Vec::new(),
                scene_name: scene.map(str::to_owned),
                release_group: group.map(str::to_owned),
                edition: edition.map(str::to_owned),
                indexer_flags: None,
            };
        adopt_files(
            &db,
            id,
            &[
                release("a.mkv", None, None, None),
                release("b.mkv", Some("Stored.Scene"), None, None),
            ],
        )
        .await
        .unwrap();
        let inserted = adopt_files(
            &db,
            id,
            &[
                release(
                    "a.mkv",
                    Some("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS"),
                    Some("SPARKS"),
                    Some("Directors Cut"),
                ),
                release("b.mkv", Some("New.Scene"), Some("NEW"), Some("Extended")),
            ],
        )
        .await
        .unwrap();
        assert!(inserted.is_empty());
        let stored = files_of(&db, id).await.unwrap();
        assert_eq!(stored.len(), 2);
        let a = stored
            .iter()
            .find(|file| file.relative_path == "a.mkv")
            .unwrap();
        assert_eq!(
            a.scene_name.as_deref(),
            Some("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS")
        );
        assert_eq!(a.release_group.as_deref(), Some("SPARKS"));
        assert_eq!(a.edition.as_deref(), Some("Directors Cut"));
        let b = stored
            .iter()
            .find(|file| file.relative_path == "b.mkv")
            .unwrap();
        assert_eq!(b.scene_name.as_deref(), Some("Stored.Scene"));
        assert_eq!(b.release_group.as_deref(), Some("NEW"));
        assert_eq!(b.edition.as_deref(), Some("Extended"));

        adopt_files(
            &db,
            id,
            &[release(
                "a.mkv",
                Some("Other"),
                Some("OTHER"),
                Some("Other Edition"),
            )],
        )
        .await
        .unwrap();
        let stored = files_of(&db, id).await.unwrap();
        let a = stored
            .iter()
            .find(|file| file.relative_path == "a.mkv")
            .unwrap();
        assert_eq!(
            a.scene_name.as_deref(),
            Some("The.Matrix.1999.Directors.Cut.1080p.BluRay.x264-SPARKS")
        );
        assert_eq!(a.release_group.as_deref(), Some("SPARKS"));
        assert_eq!(a.edition.as_deref(), Some("Directors Cut"));
    }

    #[tokio::test]
    async fn adopting_an_existing_file_fills_only_missing_indexer_flags() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let release = |path: &str, flags: Option<Vec<i32>>| NewFile {
            relative_path: path.into(),
            size: 5,
            quality_id: 7,
            languages: Vec::new(),
            scene_name: None,
            release_group: None,
            edition: None,
            indexer_flags: flags,
        };
        adopt_files(
            &db,
            id,
            &[release("a.mkv", Some(vec![1])), release("b.mkv", None)],
        )
        .await
        .unwrap();
        let inserted = adopt_files(
            &db,
            id,
            &[
                release("a.mkv", Some(vec![2])),
                release("b.mkv", Some(vec![32])),
            ],
        )
        .await
        .unwrap();
        assert!(inserted.is_empty());
        let stored = files_of(&db, id).await.unwrap();
        let a = stored
            .iter()
            .find(|file| file.relative_path == "a.mkv")
            .unwrap();
        assert_eq!(a.indexer_flags, Some(serde_json::json!([1])));
        let b = stored
            .iter()
            .find(|file| file.relative_path == "b.mkv")
            .unwrap();
        assert_eq!(b.indexer_flags, Some(serde_json::json!([32])));
    }

    #[tokio::test]
    async fn claiming_a_movie_file_replaces_the_flags_of_the_earlier_release() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let link = attach(&db, id, profile(&db, "HD").await, true)
            .await
            .unwrap();
        let file_id = adopt_files(
            &db,
            id,
            &[NewFile {
                relative_path: "a.mkv".into(),
                size: 5,
                quality_id: 7,
                languages: Vec::new(),
                scene_name: Some("Old.Scene".into()),
                release_group: Some("OLD".into()),
                edition: Some("Old Edition".into()),
                indexer_flags: Some(vec![32]),
            }],
        )
        .await
        .unwrap()[0];
        let claim = |flags: Option<Vec<i32>>| NewFile {
            relative_path: "a.mkv".into(),
            size: 5,
            quality_id: 7,
            languages: Vec::new(),
            scene_name: Some("New.Scene".into()),
            release_group: Some("NEW".into()),
            edition: Some("New Edition".into()),
            indexer_flags: flags,
        };
        let claimed = claim_file(&db, file_id, link, &claim(Some(vec![1])))
            .await
            .unwrap();
        assert_eq!(claimed.indexer_flags, Some(serde_json::json!([1])));
        assert_eq!(claimed.movie_profile_id, Some(link));
        assert_eq!(claimed.scene_name.as_deref(), Some("Old.Scene"));
        assert_eq!(claimed.release_group.as_deref(), Some("OLD"));
        assert_eq!(claimed.edition.as_deref(), Some("Old Edition"));

        set_managed_file(&db, link, None).await.unwrap();
        let claimed = claim_file(&db, file_id, link, &claim(None)).await.unwrap();
        assert_eq!(claimed.indexer_flags, None);
        assert_eq!(claimed.movie_profile_id, Some(link));
    }

    #[tokio::test]
    async fn set_file_size_stores_the_size_found_on_disk() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let file_id = adopt_files(&db, id, &[new_file("a.mkv")]).await.unwrap()[0];

        set_file_size(&db, file_id, 42).await.unwrap();
        assert_eq!(files_of(&db, id).await.unwrap()[0].size, 42);
        // An unknown id changes nothing and is not an error.
        set_file_size(&db, 999, 1).await.unwrap();
        assert_eq!(files_of(&db, id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn renaming_a_file_keeps_its_profile_and_stores_the_new_path_and_size() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let link = attach(&db, id, profile(&db, "HD").await, true)
            .await
            .unwrap();
        let file_id = adopt_files(&db, id, &[new_file("a.mkv")]).await.unwrap()[0];
        set_managed_file(&db, link, Some(file_id)).await.unwrap();

        rename_file(&db, file_id, "A.MKV", 42).await.unwrap();

        let stored = files_of(&db, id).await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].relative_path, "A.MKV");
        assert_eq!(stored[0].size, 42);
        assert_eq!(stored[0].movie_profile_id, Some(link));
    }

    #[tokio::test]
    async fn the_managed_file_moves_and_clears() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let link = attach(&db, id, profile(&db, "HD").await, true)
            .await
            .unwrap();
        let other = movie(&db, 604, root).await.unwrap();
        let foreign = adopt_files(&db, other, &[new_file("x.mkv")]).await.unwrap()[0];
        let ids = adopt_files(&db, id, &[new_file("a.mkv"), new_file("b.mkv")])
            .await
            .unwrap();

        let managed = |db: &DatabaseConnection| {
            let db = db.clone();
            async move { find(&db, id).await.unwrap().unwrap().profiles[0].file_id }
        };
        set_managed_file(&db, link, Some(ids[0])).await.unwrap();
        assert_eq!(managed(&db).await, Some(ids[0]));
        set_managed_file(&db, link, Some(ids[1])).await.unwrap();
        assert_eq!(managed(&db).await, Some(ids[1]));
        assert!(matches!(
            set_managed_file(&db, link, Some(foreign)).await,
            Err(MovieError::UnknownReference)
        ));
        assert_eq!(managed(&db).await, Some(ids[1]));
        set_managed_file(&db, link, None).await.unwrap();
        assert_eq!(managed(&db).await, None);
    }

    #[tokio::test]
    async fn the_database_rejects_a_second_primary_profile() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = movie(&db, 603, root).await.unwrap();
        let other = movie(&db, 604, root).await.unwrap();
        let hd = profile(&db, "HD").await;
        let uhd = profile(&db, "4K").await;
        attach(&db, id, hd, true).await.unwrap();

        assert!(attach(&db, id, uhd, true).await.is_err());
        // Another movie has its own primary, and a movie takes a profile once.
        attach(&db, other, hd, true).await.unwrap();
        assert!(attach(&db, id, hd, false).await.is_err());
        attach(&db, id, uhd, false).await.unwrap();
    }

    #[tokio::test]
    async fn wanted_offers_monitored_profiles_without_a_file_or_with_upgrades() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let upgrading = profile(&db, "HD").await;
        let no_upgrade = quality_profiles::ActiveModel {
            name: Set("Fixed".into()),
            upgrade_allowed: Set(false),
            cutoff_quality_id: Set(7),
            items: Set(serde_json::json!([])),
            language: Set("any".into()),
            min_format_score: Set(0),
            cutoff_format_score: Set(0),
            min_upgrade_format_score: Set(1),
            created_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap()
        .id;

        // Monitored, no file on the profile: wanted.
        let bare = movie(&db, 601, root).await.unwrap();
        attach(&db, bare, upgrading, true).await.unwrap();
        // Unmonitored, no file: not wanted.
        let unmonitored = movie(&db, 602, root).await.unwrap();
        attach(&db, unmonitored, upgrading, true).await.unwrap();
        update(
            &db,
            unmonitored,
            Patch {
                monitored: Some(false),
                ..Patch::default()
            },
        )
        .await
        .unwrap();
        // Monitored with a file on a profile that disallows upgrades: not wanted.
        let settled = movie(&db, 603, root).await.unwrap();
        let link = attach(&db, settled, no_upgrade, true).await.unwrap();
        file(&db, settled, "a.mkv", Some(link)).await.unwrap();
        // Monitored with a file on an upgrading profile: wanted.
        let upgradable = movie(&db, 604, root).await.unwrap();
        let link = attach(&db, upgradable, upgrading, true).await.unwrap();
        file(&db, upgradable, "a.mkv", Some(link)).await.unwrap();

        let movies: Vec<i32> = wanted(&db, 10)
            .await
            .unwrap()
            .iter()
            .map(|item| item.movie.model.id)
            .collect();
        assert_eq!(movies, [bare, upgradable]);
        assert_eq!(wanted(&db, 1).await.unwrap().len(), 1);
        assert!(wanted(&db, 0).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_used_root_folder_or_profile_cannot_be_deleted() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let quality = profile(&db, "HD").await;
        let id = movie(&db, 603, root).await.unwrap();
        attach(&db, id, quality, true).await.unwrap();

        assert!(
            root_folders::Entity::delete_by_id(root)
                .exec(&db)
                .await
                .is_err()
        );
        assert!(
            quality_profiles::Entity::delete_by_id(quality)
                .exec(&db)
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use async_trait::async_trait;
    use unseenarr_core::metadata::{Collection, MovieSummary, ReleaseDate, ReleaseKind};

    use super::*;
    use crate::entities::{quality_profiles, root_folders};
    use crate::testing::temp_db;

    fn metadata(tmdb_id: i32, title: &str) -> Metadata {
        Metadata {
            tmdb_id,
            imdb_id: Some(format!("tt{tmdb_id}")),
            title: title.into(),
            original_title: None,
            original_language: Some("fr".into()),
            sort_title: naming::sort_title(title),
            year: 1999,
            overview: None,
            runtime: Some(136),
            status: "released".into(),
            in_cinemas: None,
            digital_release: None,
            physical_release: None,
            poster_path: None,
            genres: vec!["Drama".into()],
        }
    }

    fn new_movie(tmdb_id: i32, title: &str, root: i32) -> NewMovie {
        NewMovie {
            metadata: metadata(tmdb_id, title),
            root_folder_id: root,
            folder_name: naming::movie_folder_name(title, 1999),
            monitored: true,
            minimum_availability: "released".into(),
            collection_id: None,
        }
    }

    async fn root(db: &DatabaseConnection) -> i32 {
        root_folders::ActiveModel {
            path: Set("/movies".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn profile(db: &DatabaseConnection, name: &str) -> i32 {
        quality_profiles::ActiveModel {
            name: Set(name.into()),
            upgrade_allowed: Set(true),
            cutoff_quality_id: Set(7),
            items: Set(serde_json::json!([])),
            language: Set("any".into()),
            min_format_score: Set(0),
            cutoff_format_score: Set(0),
            min_upgrade_format_score: Set(1),
            created_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn tag(db: &DatabaseConnection, label: &str) -> i32 {
        crate::tags::create(db, label.into()).await.unwrap().id
    }

    #[tokio::test]
    async fn create_stores_profiles_with_the_first_as_primary_and_tags() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, uhd) = (profile(&db, "HD").await, profile(&db, "UHD").await);
        let t = tag(&db, "kids").await;

        let movie = create(
            &db,
            new_movie(603, "The Matrix", root),
            &[uhd, hd, uhd],
            &[t, t],
        )
        .await
        .unwrap();
        assert_eq!(movie.model.sort_title, "matrix");
        assert_eq!(movie.model.original_language.as_deref(), Some("fr"));
        assert_eq!(movie.model.folder_name, "The Matrix (1999)");
        assert_eq!(movie.tags, [t]);
        let found: Vec<_> = movie
            .profiles
            .iter()
            .map(|p| (p.quality_profile_id, p.is_primary))
            .collect();
        assert_eq!(found, [(uhd, true), (hd, false)]);
        assert_eq!(list(&db).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn create_refuses_a_duplicate_movie_a_folder_clash_and_unknown_ids() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let hd = profile(&db, "HD").await;
        create(&db, new_movie(603, "The Matrix", root), &[hd], &[])
            .await
            .unwrap();

        assert!(matches!(
            create(&db, new_movie(603, "The Matrix", root), &[hd], &[]).await,
            Err(MovieError::TmdbTaken)
        ));
        // The same folder under another TMDB id, in another case.
        let mut clash = new_movie(604, "the matrix", root);
        clash.folder_name = "THE MATRIX (1999)".into();
        assert!(matches!(
            create(&db, clash, &[hd], &[]).await,
            Err(MovieError::FolderTaken)
        ));
        for (root_id, profiles, tags) in [
            (999, vec![hd], vec![]),
            (root, vec![999], vec![]),
            (root, vec![hd], vec![999]),
        ] {
            assert!(matches!(
                create(&db, new_movie(700, "Other", root_id), &profiles, &tags).await,
                Err(MovieError::UnknownReference)
            ));
        }
        assert!(
            find_by_tmdb_id(&db, 700).await.unwrap().is_none(),
            "nothing stored"
        );
    }

    #[tokio::test]
    async fn create_refuses_nested_folders_in_both_directions() {
        let (db, _dir) = temp_db().await;
        let hd = profile(&db, "HD").await;
        let root_a = root_folders::ActiveModel {
            path: Set("/movies-a".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap()
        .id;
        let mut outer = new_movie(701, "Outer", root_a);
        outer.folder_name = "Outer".into();
        create(&db, outer, &[hd], &[]).await.unwrap();
        let mut inner = new_movie(702, "Inner", root_a);
        inner.folder_name = "outer/Inner".into();
        assert!(matches!(
            create(&db, inner, &[hd], &[]).await,
            Err(MovieError::FolderTaken)
        ));
        assert!(
            folder_holds_other(&db, root_a, "Outer", None)
                .await
                .unwrap()
        );
        assert!(
            !folder_holds_other(&db, root_a, "Outer/Inner", None)
                .await
                .unwrap()
        );

        let root_b = root_folders::ActiveModel {
            path: Set("/movies-b".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap()
        .id;
        let mut inner = new_movie(703, "Inner", root_b);
        inner.folder_name = "Outer/Child".into();
        let inner = create(&db, inner, &[hd], &[]).await.unwrap();
        let mut outer = new_movie(704, "Outer", root_b);
        outer.folder_name = "OUTER".into();
        assert!(matches!(
            create(&db, outer, &[hd], &[]).await,
            Err(MovieError::FolderTaken)
        ));
        assert!(
            folder_holds_other(&db, root_b, "Outer", None)
                .await
                .unwrap()
        );
        assert!(
            !folder_holds_other(&db, root_b, "Outer/Child", Some(inner.model.id))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn create_refuses_an_excluded_movie_and_accepts_it_once_unexcluded() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let hd = profile(&db, "HD").await;
        crate::import_exclusions::exclude_movie(&db, 603, "The Matrix")
            .await
            .unwrap();

        assert!(matches!(
            create(&db, new_movie(603, "The Matrix", root), &[hd], &[]).await,
            Err(MovieError::Excluded)
        ));
        assert!(
            find_by_tmdb_id(&db, 603).await.unwrap().is_none(),
            "nothing stored"
        );

        let rows = crate::import_exclusions::list(&db).await.unwrap();
        assert!(
            crate::import_exclusions::delete(&db, rows[0].id)
                .await
                .unwrap()
        );
        create(&db, new_movie(603, "The Matrix", root), &[hd], &[])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn update_changes_fields_tags_and_the_primary_profile() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, uhd) = (profile(&db, "HD").await, profile(&db, "UHD").await);
        let (a, b) = (tag(&db, "a").await, tag(&db, "b").await);
        let movie = create(&db, new_movie(1, "M", root), &[hd, uhd], &[a])
            .await
            .unwrap();
        let second = movie.profiles[1].id;

        let patched = update(
            &db,
            movie.model.id,
            Patch {
                monitored: Some(false),
                minimum_availability: Some("announced".into()),
                tags: Some(vec![b]),
                primary_profile_id: Some(second),
            },
        )
        .await
        .unwrap();
        assert!(!patched.model.monitored);
        assert_eq!(patched.model.minimum_availability, "announced");
        assert_eq!(patched.tags, [b]);
        assert_eq!(patched.profiles[0].id, second);
        assert!(patched.profiles[0].is_primary && !patched.profiles[1].is_primary);

        // An id of another movie's profile is refused and changes nothing.
        assert!(matches!(
            update(
                &db,
                movie.model.id,
                Patch {
                    monitored: Some(true),
                    primary_profile_id: Some(999),
                    ..Patch::default()
                }
            )
            .await,
            Err(MovieError::UnknownReference)
        ));
        assert!(
            !find(&db, movie.model.id)
                .await
                .unwrap()
                .unwrap()
                .model
                .monitored
        );
        assert!(matches!(
            update(&db, 999, Patch::default()).await,
            Err(MovieError::NotFound)
        ));
    }

    #[tokio::test]
    async fn update_with_profile_rolls_back_the_patch_when_the_attach_fails() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, uhd) = (profile(&db, "HD").await, profile(&db, "UHD").await);
        let t = tag(&db, "kids").await;
        let movie = create(&db, new_movie(1, "M", root), &[hd], &[])
            .await
            .unwrap();
        let id = movie.model.id;

        // Attaching an unknown profile violates the foreign key; the patch
        // that ran before it in the same transaction must be rolled back.
        assert!(matches!(
            update_with_profile(
                &db,
                id,
                Patch {
                    monitored: Some(false),
                    tags: Some(vec![t]),
                    ..Patch::default()
                },
                999,
            )
            .await,
            Err(MovieError::UnknownReference)
        ));
        let stored = find(&db, id).await.unwrap().unwrap();
        assert!(stored.model.monitored, "monitored change rolled back");
        assert!(stored.tags.is_empty(), "tag change rolled back");
        assert_eq!(stored.profiles.len(), 1);

        // Both changes land together, and an already attached profile is not
        // an error.
        let (stored, attached) = update_with_profile(
            &db,
            id,
            Patch {
                monitored: Some(false),
                tags: Some(vec![t]),
                ..Patch::default()
            },
            uhd,
        )
        .await
        .unwrap();
        assert!(attached);
        assert!(!stored.model.monitored);
        assert_eq!(stored.tags, [t]);
        assert_eq!(stored.profiles.len(), 2);
        let (stored, attached) = update_with_profile(&db, id, Patch::default(), uhd)
            .await
            .unwrap();
        assert!(!attached);
        assert_eq!(stored.profiles.len(), 2);
    }

    #[tokio::test]
    async fn profiles_are_added_and_removed_by_the_primary_rule() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, uhd) = (profile(&db, "HD").await, profile(&db, "UHD").await);
        let movie = create(&db, new_movie(1, "M", root), &[hd], &[])
            .await
            .unwrap();
        let id = movie.model.id;
        let primary = movie.profiles[0].id;

        assert!(matches!(
            remove_profile(&db, id, primary).await,
            Err(MovieError::LastProfile)
        ));
        let with_two = add_profile(&db, id, uhd).await.unwrap();
        assert!(matches!(
            add_profile(&db, id, uhd).await,
            Err(MovieError::ProfileTaken)
        ));
        assert!(matches!(
            add_profile(&db, 999, uhd).await,
            Err(MovieError::NotFound)
        ));
        let extra = with_two.profiles[1].id;
        assert!(!with_two.profiles[1].is_primary);

        assert!(matches!(
            remove_profile(&db, id, primary).await,
            Err(MovieError::PrimaryProfile)
        ));
        assert!(matches!(
            remove_profile(&db, id, 999).await,
            Err(MovieError::NotFound)
        ));

        // The file of a removed profile stays as an unmanaged file.
        movie_files::ActiveModel {
            movie_id: Set(id),
            relative_path: Set("a.mkv".into()),
            size: Set(1),
            quality_id: Set(7),
            movie_profile_id: Set(Some(extra)),
            added_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        assert!(
            find(&db, id).await.unwrap().unwrap().profiles[1]
                .file_id
                .is_some()
        );
        let after = remove_profile(&db, id, extra).await.unwrap();
        assert_eq!(after.profiles.len(), 1);
        let files = files_of(&db, id).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].movie_profile_id, None);
        let file = find_file(&db, id, files[0].id).await.unwrap().unwrap();
        assert!(find_file(&db, 999, file.id).await.unwrap().is_none());
        delete_file(&db, file.id).await.unwrap();
        assert!(files_of(&db, id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn remove_profile_refuses_active_downloads_and_allows_finished_ones() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, imported, failed, removed, active) = (
            profile(&db, "HD").await,
            profile(&db, "Imported").await,
            profile(&db, "Failed").await,
            profile(&db, "Removed").await,
            profile(&db, "Active").await,
        );
        let movie = create(
            &db,
            new_movie(1, "M", root),
            &[hd, imported, failed, removed, active],
            &[],
        )
        .await
        .unwrap();
        let id = movie.model.id;
        let link = |quality_profile_id: i32| {
            movie
                .profiles
                .iter()
                .find(|profile| profile.quality_profile_id == quality_profile_id)
                .expect("attached profile")
                .id
        };
        let (imported_link, failed_link, removed_link, active_link) =
            (link(imported), link(failed), link(removed), link(active));
        let mut rows = Vec::new();
        for (key, movie_profile_id, state) in [
            ("done-imported", imported_link, "imported"),
            ("done-failed", failed_link, "failed"),
            ("done-removed", removed_link, "removed"),
        ] {
            let row = crate::downloads::create(
                &db,
                crate::downloads::NewDownload {
                    movie_id: id,
                    movie_profile_id: Some(movie_profile_id),
                    indexer_id: None,
                    download_client_id: None,
                    client_download_id: key.into(),
                    release_title: format!("The.Matrix.{state}"),
                    quality_id: 7,
                    custom_format_score: 0,
                    size: 5,
                    state: state.into(),
                },
            )
            .await
            .unwrap();
            rows.push(row);
        }
        let active_row = crate::downloads::create(
            &db,
            crate::downloads::NewDownload {
                movie_id: id,
                movie_profile_id: Some(active_link),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "active-hash".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 5,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();

        let error = remove_profile(&db, id, active_link).await.unwrap_err();
        match error {
            MovieError::ActiveDownloads(downloads) => {
                assert_eq!(downloads.len(), 1);
                assert_eq!(downloads[0].id, active_row.id);
                assert_eq!(downloads[0].release_title, "The.Matrix.1999.1080p.BluRay");
                assert_eq!(downloads[0].state, "downloading");
            }
            other => panic!("expected active downloads, got {other:?}"),
        }
        let stored = find(&db, id).await.unwrap().unwrap();
        assert_eq!(stored.profiles.len(), 5);
        assert_eq!(
            crate::downloads::find(&db, active_row.id)
                .await
                .unwrap()
                .unwrap()
                .movie_profile_id,
            Some(active_link)
        );

        // Finished rows neither block a detach nor lose their history.
        for (index, (profile_id, row)) in [
            (imported_link, rows[0].id),
            (failed_link, rows[1].id),
            (removed_link, rows[2].id),
        ]
        .into_iter()
        .enumerate()
        {
            let after = remove_profile(&db, id, profile_id).await.unwrap();
            assert_eq!(after.profiles.len(), 4 - index);
            let stored_row = crate::downloads::find(&db, row).await.unwrap().unwrap();
            assert_eq!(stored_row.movie_profile_id, None);
        }
        assert_eq!(
            crate::downloads::find(&db, active_row.id)
                .await
                .unwrap()
                .unwrap()
                .movie_profile_id,
            Some(active_link)
        );
    }

    #[tokio::test]
    async fn remove_profile_refuses_an_active_download_after_it_was_attached() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, uhd) = (profile(&db, "HD").await, profile(&db, "UHD").await);
        let movie = create(&db, new_movie(1, "M", root), &[hd], &[])
            .await
            .unwrap();
        let id = movie.model.id;
        let with_two = add_profile(&db, id, uhd).await.unwrap();
        let extra = with_two.profiles[1].id;
        crate::downloads::create(
            &db,
            crate::downloads::NewDownload {
                movie_id: id,
                movie_profile_id: Some(extra),
                indexer_id: None,
                download_client_id: None,
                client_download_id: "active-hash".into(),
                release_title: "The.Matrix.1999.1080p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 5,
                state: "importFailed".into(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            remove_profile(&db, id, extra).await,
            Err(MovieError::ActiveDownloads(_))
        ));
        let stored = find(&db, id).await.unwrap().unwrap();
        assert_eq!(stored.profiles.len(), 2);
    }

    #[tokio::test]
    async fn delete_removes_the_movie_and_reports_a_missing_one() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let hd = profile(&db, "HD").await;
        let movie = create(&db, new_movie(1, "M", root), &[hd], &[])
            .await
            .unwrap();
        delete(&db, movie.model.id).await.unwrap();
        assert!(find(&db, movie.model.id).await.unwrap().is_none());
        assert!(matches!(
            delete(&db, movie.model.id).await,
            Err(MovieError::NotFound)
        ));
    }

    #[tokio::test]
    async fn bulk_update_changes_every_movie_or_none() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, uhd) = (profile(&db, "HD").await, profile(&db, "UHD").await);
        let (t1, t2, t3) = (
            tag(&db, "a").await,
            tag(&db, "b").await,
            tag(&db, "c").await,
        );
        let a = create(&db, new_movie(1, "A", root), &[hd], &[t1])
            .await
            .unwrap();
        let b = create(&db, new_movie(2, "B", root), &[hd], &[t1, t2])
            .await
            .unwrap();
        let ids = [a.model.id, b.model.id];

        let changed = bulk_update(
            &db,
            &ids,
            &BulkPatch {
                monitored: Some(false),
                minimum_availability: Some("announced".into()),
                add_tags: vec![t3],
                remove_tags: vec![t1],
                quality_profile_id: Some(uhd),
                ..BulkPatch::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(changed.iter().map(|m| m.model.id).collect::<Vec<_>>(), ids);
        assert!(changed.iter().all(|m| !m.model.monitored));
        assert!(
            changed
                .iter()
                .all(|m| m.model.minimum_availability == "announced")
        );
        assert_eq!(changed[0].tags, [t3]);
        assert_eq!(changed[1].tags, [t2, t3]);
        for movie in &changed {
            assert_eq!(movie.profiles.len(), 2);
            assert_eq!(movie.profiles[0].quality_profile_id, uhd);
            assert!(movie.profiles[0].is_primary);
        }

        // `tags` replaces the set on every movie.
        let changed = bulk_update(
            &db,
            &ids,
            &BulkPatch {
                tags: Some(vec![t2]),
                ..BulkPatch::default()
            },
        )
        .await
        .unwrap();
        assert!(changed.iter().all(|m| m.tags == [t2]));

        // One missing id rolls the whole change back.
        assert!(matches!(
            bulk_update(
                &db,
                &[a.model.id, 999],
                &BulkPatch {
                    monitored: Some(true),
                    ..BulkPatch::default()
                },
            )
            .await,
            Err(MovieError::NotFound)
        ));
        assert!(
            !find(&db, a.model.id)
                .await
                .unwrap()
                .unwrap()
                .model
                .monitored
        );
    }

    struct Fixed(Option<MovieDetails>);

    #[async_trait]
    impl MetadataProvider for Fixed {
        async fn search(&self, _: &str) -> Result<Vec<MovieSummary>, MetadataError> {
            unreachable!()
        }
        async fn find_by_imdb_id(&self, _: &str) -> Result<Vec<MovieSummary>, MetadataError> {
            unreachable!()
        }
        async fn details(&self, _: i32) -> Result<MovieDetails, MetadataError> {
            self.0.clone().ok_or(MetadataError::NotFound)
        }
        async fn collection(&self, _: i32) -> Result<Collection, MetadataError> {
            unreachable!()
        }
    }

    fn details(title: &str, date: Option<&str>) -> MovieDetails {
        MovieDetails {
            summary: MovieSummary {
                tmdb_id: 1,
                title: title.into(),
                original_title: String::new(),
                original_language: Some("fr".into()),
                overview: "New overview".into(),
                release_date: date.map(Into::into),
                poster_path: Some("/p.jpg".into()),
            },
            imdb_id: Some("tt1".into()),
            runtime_minutes: Some(120),
            status: "Released".into(),
            genres: vec!["Thriller".into()],
            collection: None,
            release_dates: vec![ReleaseDate {
                country: "US".into(),
                kind: ReleaseKind::Digital,
                date: "2000-01-01T00:00:00.000Z".into(),
                certification: None,
            }],
        }
    }

    #[tokio::test]
    async fn refresh_updates_the_metadata_and_keeps_the_folder_name() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let hd = profile(&db, "HD").await;
        let movie = create(&db, new_movie(1, "Old Title", root), &[hd], &[])
            .await
            .unwrap();
        let id = movie.model.id;
        assert_eq!(genre_labels(&movie.model), ["Drama"]);

        let provider = Fixed(Some(details("New Title", Some("2001-05-05"))));
        let refreshed = refresh(&db, &provider, id).await.unwrap();
        assert_eq!(refreshed.title, "New Title");
        assert_eq!(refreshed.original_language.as_deref(), Some("fr"));
        assert_eq!(refreshed.year, 2001);
        assert_eq!(refreshed.overview.as_deref(), Some("New overview"));
        assert_eq!(
            refreshed.digital_release.as_deref(),
            Some("2000-01-01T00:00:00.000Z")
        );
        assert_eq!(genre_labels(&refreshed), ["Thriller"]);
        assert_eq!(refreshed.folder_name, "Old Title (1999)");

        assert!(matches!(
            refresh(&db, &Fixed(Some(details("X", None))), id).await,
            Err(RefreshError::NoYear)
        ));
        assert!(matches!(
            refresh(&db, &Fixed(None), id).await,
            Err(RefreshError::Provider(MetadataError::NotFound))
        ));
        assert!(matches!(
            refresh(&db, &provider, 999).await,
            Err(RefreshError::NotFound)
        ));
    }

    #[tokio::test]
    async fn find_by_ids_loads_only_the_asked_movies_with_profiles() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let hd = profile(&db, "HD").await;
        let alien = create(&db, new_movie(679, "Alien", root), &[hd], &[])
            .await
            .unwrap();
        let matrix = create(&db, new_movie(603, "The Matrix", root), &[hd], &[])
            .await
            .unwrap();
        create(&db, new_movie(680, "Pulp Fiction", root), &[hd], &[])
            .await
            .unwrap();

        let found = find_by_ids(&db, &[matrix.model.id, 9999, alien.model.id])
            .await
            .unwrap();

        // By sort title as `list` orders them, unknown ids skipped, and
        // relations loaded (the primary profile is present).
        assert_eq!(
            found.iter().map(|m| m.model.id).collect::<Vec<_>>(),
            vec![alien.model.id, matrix.model.id]
        );
        assert!(found.iter().all(|m| !m.profiles.is_empty()));
        assert!(find_by_ids(&db, &[]).await.unwrap().is_empty());
    }

    struct DeleteDuringDetails {
        db: DatabaseConnection,
        id: i32,
    }

    #[async_trait]
    impl MetadataProvider for DeleteDuringDetails {
        async fn search(&self, _: &str) -> Result<Vec<MovieSummary>, MetadataError> {
            unreachable!()
        }
        async fn find_by_imdb_id(&self, _: &str) -> Result<Vec<MovieSummary>, MetadataError> {
            unreachable!()
        }
        async fn details(&self, _: i32) -> Result<MovieDetails, MetadataError> {
            movies::Entity::delete_by_id(self.id)
                .exec(&self.db)
                .await
                .unwrap();
            Ok(details("New", Some("2000-01-01")))
        }
        async fn collection(&self, _: i32) -> Result<Collection, MetadataError> {
            unreachable!()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn refresh_returns_not_found_when_the_movie_was_deleted_during_the_fetch() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let hd = profile(&db, "HD").await;
        let movie = create(&db, new_movie(1, "M", root), &[hd], &[])
            .await
            .unwrap();
        let provider = DeleteDuringDetails {
            db: db.clone(),
            id: movie.model.id,
        };
        assert!(matches!(
            refresh(&db, &provider, movie.model.id).await,
            Err(RefreshError::NotFound)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_remove_profile_sees_an_active_download_committed_first() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, uhd) = (profile(&db, "HD").await, profile(&db, "UHD").await);
        let movie = create(&db, new_movie(1, "M", root), &[hd, uhd], &[])
            .await
            .unwrap();
        let id = movie.model.id;
        let extra = movie.profiles[1].id;
        let hold = crate::begin_immediate(&db).await.unwrap();
        crate::entities::downloads::ActiveModel {
            movie_id: Set(Some(id)),
            movie_profile_id: Set(Some(extra)),
            client_download_id: Set("active-hash".into()),
            release_title: Set("The.Matrix.1999.1080p.BluRay".into()),
            quality_id: Set(7),
            size: Set(5),
            state: Set("downloading".into()),
            grabbed_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&hold)
        .await
        .unwrap();
        let ready = std::sync::Arc::new(tokio::sync::Notify::new());
        let task_ready = ready.clone();
        let task_db = db.clone();
        let removed = tokio::spawn(async move {
            task_ready.notify_one();
            remove_profile(&task_db, id, extra).await
        });
        ready.notified().await;
        hold.commit().await.unwrap();
        assert!(matches!(
            removed.await.unwrap(),
            Err(MovieError::ActiveDownloads(_))
        ));
        let stored = find(&db, id).await.unwrap().unwrap();
        assert_eq!(stored.profiles.len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_remove_profile_keeps_a_primary_profile() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, uhd) = (profile(&db, "HD").await, profile(&db, "UHD").await);
        let movie = create(&db, new_movie(1, "M", root), &[hd, uhd], &[])
            .await
            .unwrap();
        let id = movie.model.id;
        let extra = movie.profiles[1].id;

        let hold = crate::begin_immediate(&db).await.unwrap();
        let task_db = db.clone();
        let removed = tokio::spawn(async move { remove_profile(&task_db, id, extra).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        crate::entities::movie_profiles::Entity::update_many()
            .col_expr(
                crate::entities::movie_profiles::Column::IsPrimary,
                false.into(),
            )
            .filter(crate::entities::movie_profiles::Column::MovieId.eq(id))
            .exec(&hold)
            .await
            .unwrap();
        crate::entities::movie_profiles::Entity::update_many()
            .col_expr(
                crate::entities::movie_profiles::Column::IsPrimary,
                true.into(),
            )
            .filter(crate::entities::movie_profiles::Column::Id.eq(extra))
            .exec(&hold)
            .await
            .unwrap();
        hold.commit().await.unwrap();
        assert!(matches!(
            removed.await.unwrap(),
            Err(MovieError::PrimaryProfile)
        ));
        let stored = find(&db, id).await.unwrap().unwrap();
        assert_eq!(stored.profiles.len(), 2);
        assert_eq!(stored.profiles.iter().filter(|p| p.is_primary).count(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_add_profile_reports_a_deleted_movie_as_not_found() {
        let (db, _dir) = temp_db().await;
        let root = root(&db).await;
        let (hd, uhd) = (profile(&db, "HD").await, profile(&db, "UHD").await);
        let movie = create(&db, new_movie(1, "M", root), &[hd], &[])
            .await
            .unwrap();
        let id = movie.model.id;

        let hold = crate::begin_immediate(&db).await.unwrap();
        let task_db = db.clone();
        let added = tokio::spawn(async move { add_profile(&task_db, id, uhd).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        movies::Entity::delete_by_id(id).exec(&hold).await.unwrap();
        hold.commit().await.unwrap();
        assert!(matches!(added.await.unwrap(), Err(MovieError::NotFound)));
    }
}
