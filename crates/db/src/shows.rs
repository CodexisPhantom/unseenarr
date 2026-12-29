//! Basic show, season, episode and episode file queries (docs/04-database.md, "TV tables (M7)").

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use sea_orm::sea_query::{Expr, OnConflict, Query, SelectStatement};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set, SqlErr, TransactionTrait,
};
use unseenarr_core::metadata::{MetadataError, TvMetadataProvider, usable_alias};
use unseenarr_core::naming;
use unseenarr_core::root_folder;

use crate::downloads::FINAL_STATES;
use crate::entities::{
    download_episodes, downloads, episode_file_episodes, episode_files, episode_profile_searches,
    episodes, movies, quality_profiles, seasons, show_aliases, show_profiles, show_tags, shows,
};

/// Loads one show by id.
pub async fn find(db: &impl ConnectionTrait, id: i32) -> Result<Option<shows::Model>, DbErr> {
    shows::Entity::find_by_id(id).one(db).await
}

/// Loads the shows with one of `ids`, by sort title then id (as [`list`]
/// orders them). Ids with no row are skipped; an empty list loads nothing.
pub async fn find_by_ids(
    db: &impl ConnectionTrait,
    ids: &[i32],
) -> Result<Vec<shows::Model>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    shows::Entity::find()
        .filter(shows::Column::Id.is_in(ids.iter().copied()))
        .order_by_asc(shows::Column::SortTitle)
        .order_by_asc(shows::Column::Id)
        .all(db)
        .await
}

/// Loads one show by its TVDB id.
pub async fn find_by_tvdb_id(
    db: &impl ConnectionTrait,
    tvdb_id: i32,
) -> Result<Option<shows::Model>, DbErr> {
    shows::Entity::find()
        .filter(shows::Column::TvdbId.eq(tvdb_id))
        .one(db)
        .await
}

/// Loads one show by its TMDB id.
pub async fn find_by_tmdb_id(
    db: &impl ConnectionTrait,
    tmdb_id: i32,
) -> Result<Option<shows::Model>, DbErr> {
    shows::Entity::find()
        .filter(shows::Column::TmdbId.eq(tmdb_id))
        .one(db)
        .await
}

/// The show fields the calendar reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarShow {
    pub id: i32,
    pub title: String,
    pub poster_path: Option<String>,
}

/// Shows with their calendar fields, only from the given root folders when
/// scoped.
pub async fn calendar_shows(
    db: &impl ConnectionTrait,
    allowed_root_folders: Option<&[i32]>,
) -> Result<Vec<CalendarShow>, DbErr> {
    let mut query = shows::Entity::find()
        .select_only()
        .column(shows::Column::Id)
        .column(shows::Column::Title)
        .column(shows::Column::PosterPath);
    if let Some(ids) = allowed_root_folders {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        query = query.filter(shows::Column::RootFolderId.is_in(ids.iter().copied()));
    }
    Ok(query
        .into_tuple::<(i32, String, Option<String>)>()
        .all(db)
        .await?
        .into_iter()
        .map(|(id, title, poster_path)| CalendarShow {
            id,
            title,
            poster_path,
        })
        .collect())
}

/// The episode fields the calendar reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEpisode {
    pub id: i32,
    pub show_id: i32,
    pub season_number: i32,
    pub episode_number: i32,
    pub title: String,
    pub air_date: Option<String>,
    pub air_date_utc: Option<String>,
}

/// The episodes of `show_ids` with only their calendar fields.
pub async fn calendar_episodes(
    db: &impl ConnectionTrait,
    show_ids: &[i32],
) -> Result<Vec<CalendarEpisode>, DbErr> {
    if show_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = episodes::Entity::find()
        .select_only()
        .column(episodes::Column::Id)
        .column(episodes::Column::ShowId)
        .column(episodes::Column::SeasonNumber)
        .column(episodes::Column::EpisodeNumber)
        .column(episodes::Column::Title)
        .column(episodes::Column::AirDate)
        .column(episodes::Column::AirDateUtc)
        .filter(episodes::Column::ShowId.is_in(show_ids.iter().copied()))
        .order_by_asc(episodes::Column::ShowId)
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .into_tuple::<(i32, i32, i32, i32, String, Option<String>, Option<String>)>()
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, show_id, season_number, episode_number, title, air_date, air_date_utc)| {
                CalendarEpisode {
                    id,
                    show_id,
                    season_number,
                    episode_number,
                    title,
                    air_date,
                    air_date_utc,
                }
            },
        )
        .collect())
}

/// Every show, by sort title then id.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<shows::Model>, DbErr> {
    shows::Entity::find()
        .order_by_asc(shows::Column::SortTitle)
        .order_by_asc(shows::Column::Id)
        .all(db)
        .await
}

/// Every monitored show in `root_folder_ids`, by sort title then id.
pub async fn list_monitored_in_root_folders(
    db: &impl ConnectionTrait,
    root_folder_ids: &[i32],
) -> Result<Vec<shows::Model>, DbErr> {
    if root_folder_ids.is_empty() {
        return Ok(Vec::new());
    }
    shows::Entity::find()
        .filter(shows::Column::Monitored.eq(true))
        .filter(shows::Column::RootFolderId.is_in(root_folder_ids.iter().copied()))
        .order_by_asc(shows::Column::SortTitle)
        .order_by_asc(shows::Column::Id)
        .all(db)
        .await
}

/// Sets the monitored flag of a show. Returns `None` when missing.
pub async fn set_monitored(
    db: &DatabaseConnection,
    id: i32,
    monitored: bool,
) -> Result<Option<shows::Model>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(current) = shows::Entity::find_by_id(id).one(&txn).await? else {
        return Ok(None);
    };
    let mut show: shows::ActiveModel = current.into();
    show.monitored = Set(monitored);
    let show = show.update(&txn).await?;
    txn.commit().await?;
    Ok(Some(show))
}

/// Every season of a show, by season number.
pub async fn seasons_of(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Vec<seasons::Model>, DbErr> {
    seasons::Entity::find()
        .filter(seasons::Column::ShowId.eq(show_id))
        .order_by_asc(seasons::Column::SeasonNumber)
        .all(db)
        .await
}

/// Every season of the given shows, by show then season number.
pub async fn seasons_of_shows(
    db: &DatabaseConnection,
    show_ids: &[i32],
) -> Result<Vec<seasons::Model>, DbErr> {
    if show_ids.is_empty() {
        return Ok(Vec::new());
    }
    seasons::Entity::find()
        .filter(seasons::Column::ShowId.is_in(show_ids.iter().copied()))
        .order_by_asc(seasons::Column::ShowId)
        .order_by_asc(seasons::Column::SeasonNumber)
        .all(db)
        .await
}

/// Sets the monitored flag of one season and of all its episodes (docs/03,
/// "Monitoring and the wanted episode"). Returns `None` when missing.
pub async fn set_season_monitored(
    db: &DatabaseConnection,
    show_id: i32,
    season_number: i32,
    monitored: bool,
) -> Result<Option<seasons::Model>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let season = set_season_monitored_in(&txn, show_id, season_number, monitored).await?;
    txn.commit().await?;
    Ok(season)
}

/// `set_season_monitored` on an existing connection, so callers can run it
/// inside a larger transaction. The caller commits or rolls back.
async fn set_season_monitored_in<C: ConnectionTrait>(
    db: &C,
    show_id: i32,
    season_number: i32,
    monitored: bool,
) -> Result<Option<seasons::Model>, DbErr> {
    let Some(current) = seasons::Entity::find_by_id((show_id, season_number))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let mut season: seasons::ActiveModel = current.into();
    season.monitored = Set(monitored);
    let season = season.update(db).await?;
    episodes::Entity::update_many()
        .col_expr(episodes::Column::Monitored, monitored.into())
        .filter(episodes::Column::ShowId.eq(show_id))
        .filter(episodes::Column::SeasonNumber.eq(season_number))
        .exec(db)
        .await?;
    Ok(Some(season))
}

/// Every episode of a show, by season then episode number.
pub async fn episodes_of(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Vec<episodes::Model>, DbErr> {
    episodes::Entity::find()
        .filter(episodes::Column::ShowId.eq(show_id))
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(db)
        .await
}

/// Every episode of the given shows, by show, season then episode number.
pub async fn episodes_of_shows(
    db: &DatabaseConnection,
    show_ids: &[i32],
) -> Result<Vec<episodes::Model>, DbErr> {
    if show_ids.is_empty() {
        return Ok(Vec::new());
    }
    episodes::Entity::find()
        .filter(episodes::Column::ShowId.is_in(show_ids.iter().copied()))
        .order_by_asc(episodes::Column::ShowId)
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(db)
        .await
}

/// Every episode of one season, by episode number.
pub async fn episodes_of_season(
    db: &DatabaseConnection,
    show_id: i32,
    season_number: i32,
) -> Result<Vec<episodes::Model>, DbErr> {
    episodes::Entity::find()
        .filter(episodes::Column::ShowId.eq(show_id))
        .filter(episodes::Column::SeasonNumber.eq(season_number))
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(db)
        .await
}

/// Every episode with one of the given ids, by show, season then episode
/// number.
pub async fn episodes_by_ids(
    db: &DatabaseConnection,
    ids: &[i32],
) -> Result<Vec<episodes::Model>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    episodes::Entity::find()
        .filter(episodes::Column::Id.is_in(ids.iter().copied()))
        .order_by_asc(episodes::Column::ShowId)
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(db)
        .await
}

/// Sets the monitored flag of one episode. Returns `None` when missing.
pub async fn set_episode_monitored(
    db: &DatabaseConnection,
    id: i32,
    monitored: bool,
) -> Result<Option<episodes::Model>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let Some(current) = episodes::Entity::find_by_id(id).one(&txn).await? else {
        return Ok(None);
    };
    let mut episode: episodes::ActiveModel = current.into();
    episode.monitored = Set(monitored);
    let episode = episode.update(&txn).await?;
    txn.commit().await?;
    Ok(Some(episode))
}

/// Sets the monitored flag of every episode in one statement.
pub async fn set_episodes_monitored(
    db: &DatabaseConnection,
    ids: &[i32],
    monitored: bool,
) -> Result<(), DbErr> {
    set_episodes_monitored_in(db, ids, monitored).await
}

/// Records when the missing search tried one episode (docs/07,
/// "Missing search order"). An episode id that no longer exists is ignored.
pub async fn mark_episode_searched(
    db: &DatabaseConnection,
    id: i32,
    searched_at: &str,
) -> Result<(), DbErr> {
    mark_episodes_searched(db, &[id], searched_at).await
}

/// Records the same missing-search time on every episode in `ids`.
pub async fn mark_episodes_searched(
    db: &DatabaseConnection,
    ids: &[i32],
    searched_at: &str,
) -> Result<(), DbErr> {
    mark_episodes_searched_in(db, ids, searched_at).await
}

async fn mark_episodes_searched_in(
    conn: &impl ConnectionTrait,
    ids: &[i32],
    searched_at: &str,
) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    episodes::Entity::update_many()
        .col_expr(
            episodes::Column::LastSearchAt,
            Some(searched_at.to_owned()).into(),
        )
        .filter(episodes::Column::Id.is_in(ids.iter().copied()))
        .exec(conn)
        .await?;
    Ok(())
}

/// The missing-search time of each searched episode and show profile pair.
pub async fn profile_episode_search_times(
    db: &DatabaseConnection,
    show_profile_ids: &[i32],
) -> Result<HashMap<(i32, i32), String>, DbErr> {
    if show_profile_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = episode_profile_searches::Entity::find()
        .filter(
            episode_profile_searches::Column::ShowProfileId.is_in(show_profile_ids.iter().copied()),
        )
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            row.last_search_at
                .map(|at| ((row.show_profile_id, row.episode_id), at))
        })
        .collect())
}

/// Records the missing-search time on the episodes and, when the show has a
/// profile link, on each episode and show profile pair, in one transaction.
pub async fn mark_show_episodes_searched(
    db: &DatabaseConnection,
    show_profile_id: Option<i32>,
    episode_ids: &[i32],
    searched_at: &str,
) -> Result<(), DbErr> {
    if episode_ids.is_empty() {
        return Ok(());
    }
    let txn = db.begin().await?;
    if let Some(show_profile_id) = show_profile_id {
        mark_profile_episodes_searched_in(&txn, show_profile_id, episode_ids, searched_at).await?;
    }
    mark_episodes_searched_in(&txn, episode_ids, searched_at).await?;
    txn.commit().await?;
    Ok(())
}

async fn mark_profile_episodes_searched_in(
    conn: &impl ConnectionTrait,
    show_profile_id: i32,
    episode_ids: &[i32],
    searched_at: &str,
) -> Result<(), DbErr> {
    let mut seen = std::collections::HashSet::new();
    let models: Vec<_> = episode_ids
        .iter()
        .filter(|episode_id| seen.insert(**episode_id))
        .map(|episode_id| episode_profile_searches::ActiveModel {
            show_profile_id: Set(show_profile_id),
            episode_id: Set(*episode_id),
            last_search_at: Set(Some(searched_at.to_owned())),
        })
        .collect();
    if models.is_empty() {
        return Ok(());
    }
    episode_profile_searches::Entity::insert_many(models)
        .on_conflict(
            OnConflict::columns([
                episode_profile_searches::Column::ShowProfileId,
                episode_profile_searches::Column::EpisodeId,
            ])
            .update_column(episode_profile_searches::Column::LastSearchAt)
            .to_owned(),
        )
        .exec_without_returning(conn)
        .await?;
    Ok(())
}

/// `set_episodes_monitored` on an existing connection, so callers can run
/// it inside a larger transaction. The caller commits or rolls back.
async fn set_episodes_monitored_in<C: ConnectionTrait>(
    db: &C,
    ids: &[i32],
    monitored: bool,
) -> Result<(), DbErr> {
    if ids.is_empty() {
        return Ok(());
    }
    episodes::Entity::update_many()
        .col_expr(episodes::Column::Monitored, monitored.into())
        .filter(episodes::Column::Id.is_in(ids.iter().copied()))
        .exec(db)
        .await?;
    Ok(())
}

/// Every file of a show, by path.
pub async fn files_of(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Vec<episode_files::Model>, DbErr> {
    episode_files::Entity::find()
        .filter(episode_files::Column::ShowId.eq(show_id))
        .order_by_asc(episode_files::Column::RelativePath)
        .all(db)
        .await
}

/// Every file of the given shows, by show then path.
pub async fn files_of_shows(
    db: &DatabaseConnection,
    show_ids: &[i32],
) -> Result<Vec<episode_files::Model>, DbErr> {
    if show_ids.is_empty() {
        return Ok(Vec::new());
    }
    episode_files::Entity::find()
        .filter(episode_files::Column::ShowId.is_in(show_ids.iter().copied()))
        .order_by_asc(episode_files::Column::ShowId)
        .order_by_asc(episode_files::Column::RelativePath)
        .all(db)
        .await
}

/// `SELECT pick FROM link WHERE by = value`, the id side of a link-table lookup.
fn linked_ids<L: EntityTrait>(pick: L::Column, by: L::Column, value: i32) -> SelectStatement {
    Query::select()
        .column(pick)
        .from(L::default())
        .and_where(by.eq(value))
        .to_owned()
}

/// Every file covering an episode, by path.
pub async fn files_of_episode(
    db: &DatabaseConnection,
    episode_id: i32,
) -> Result<Vec<episode_files::Model>, DbErr> {
    episode_files::Entity::find()
        .filter(
            episode_files::Column::Id.in_subquery(linked_ids::<episode_file_episodes::Entity>(
                episode_file_episodes::Column::EpisodeFileId,
                episode_file_episodes::Column::EpisodeId,
                episode_id,
            )),
        )
        .order_by_asc(episode_files::Column::RelativePath)
        .all(db)
        .await
}

/// Every episode-file link of the given shows' files, for season statistics.
pub async fn file_links_of(
    db: &DatabaseConnection,
    show_ids: &[i32],
) -> Result<Vec<episode_file_episodes::Model>, DbErr> {
    if show_ids.is_empty() {
        return Ok(Vec::new());
    }
    episode_file_episodes::Entity::find()
        .filter(
            episode_file_episodes::Column::EpisodeFileId.in_subquery(
                Query::select()
                    .column(episode_files::Column::Id)
                    .from(episode_files::Entity)
                    .and_where(episode_files::Column::ShowId.is_in(show_ids.iter().copied()))
                    .to_owned(),
            ),
        )
        .all(db)
        .await
}

/// Every episode a file covers, by season then episode number.
pub async fn episodes_of_file(
    db: &DatabaseConnection,
    episode_file_id: i32,
) -> Result<Vec<episodes::Model>, DbErr> {
    episodes::Entity::find()
        .filter(
            episodes::Column::Id.in_subquery(linked_ids::<episode_file_episodes::Entity>(
                episode_file_episodes::Column::EpisodeId,
                episode_file_episodes::Column::EpisodeFileId,
                episode_file_id,
            )),
        )
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(db)
        .await
}

/// One quality profile of a show. The primary profile comes first when a
/// caller orders by [`profiles_of`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileLink {
    pub id: i32,
    pub quality_profile_id: i32,
    pub is_primary: bool,
}

impl From<show_profiles::Model> for ProfileLink {
    fn from(link: show_profiles::Model) -> Self {
        Self {
            id: link.id,
            quality_profile_id: link.quality_profile_id,
            is_primary: link.is_primary,
        }
    }
}

/// Every profile of `show_id`, primary first then by id.
pub async fn profiles_of(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Vec<show_profiles::Model>, DbErr> {
    show_profiles::Entity::find()
        .filter(show_profiles::Column::ShowId.eq(show_id))
        .order_by_desc(show_profiles::Column::IsPrimary)
        .order_by_asc(show_profiles::Column::Id)
        .all(db)
        .await
}

/// Every profile of the given shows, primary first within each show.
pub async fn profiles_of_shows(
    db: &DatabaseConnection,
    show_ids: &[i32],
) -> Result<Vec<show_profiles::Model>, DbErr> {
    if show_ids.is_empty() {
        return Ok(Vec::new());
    }
    show_profiles::Entity::find()
        .filter(show_profiles::Column::ShowId.is_in(show_ids.iter().copied()))
        .order_by_asc(show_profiles::Column::ShowId)
        .order_by_desc(show_profiles::Column::IsPrimary)
        .order_by_asc(show_profiles::Column::Id)
        .all(db)
        .await
}

/// The primary profile of a show, if it has one.
pub async fn primary_profile(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Option<show_profiles::Model>, DbErr> {
    show_profiles::Entity::find()
        .filter(show_profiles::Column::ShowId.eq(show_id))
        .filter(show_profiles::Column::IsPrimary.eq(true))
        .one(db)
        .await
}

/// The link of `quality_profile_id` on a show, if attached.
pub async fn profile_link(
    db: &DatabaseConnection,
    show_id: i32,
    quality_profile_id: i32,
) -> Result<Option<show_profiles::Model>, DbErr> {
    show_profiles::Entity::find()
        .filter(show_profiles::Column::ShowId.eq(show_id))
        .filter(show_profiles::Column::QualityProfileId.eq(quality_profile_id))
        .one(db)
        .await
}

/// The tag ids of a show, sorted.
pub async fn tag_ids_of(db: &DatabaseConnection, show_id: i32) -> Result<Vec<i32>, DbErr> {
    Ok(show_tags::Entity::find()
        .filter(show_tags::Column::ShowId.eq(show_id))
        .order_by_asc(show_tags::Column::TagId)
        .all(db)
        .await?
        .into_iter()
        .map(|link| link.tag_id)
        .collect())
}

/// The tag links of the given shows.
pub async fn tag_links_of_shows(
    db: &DatabaseConnection,
    show_ids: &[i32],
) -> Result<Vec<show_tags::Model>, DbErr> {
    if show_ids.is_empty() {
        return Ok(Vec::new());
    }
    show_tags::Entity::find()
        .filter(show_tags::Column::ShowId.is_in(show_ids.iter().copied()))
        .order_by_asc(show_tags::Column::TagId)
        .all(db)
        .await
}

/// The aliases of a show, by title.
pub async fn aliases_of(db: &DatabaseConnection, show_id: i32) -> Result<Vec<String>, DbErr> {
    Ok(show_aliases::Entity::find()
        .filter(show_aliases::Column::ShowId.eq(show_id))
        .order_by_asc(show_aliases::Column::Title)
        .all(db)
        .await?
        .into_iter()
        .map(|alias| alias.title)
        .collect())
}

fn alias_key(title: &str) -> String {
    title.trim().to_lowercase()
}

fn clean_aliases(titles: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for title in titles {
        let title = title.trim();
        if title.is_empty() || !usable_alias(title) || !seen.insert(alias_key(title)) {
            continue;
        }
        out.push(title.to_owned());
    }
    out
}

/// The aliases of every show that no other show claims by title, original
/// title or alias. Compared by normalized title, so case, punctuation and
/// diacritics do not hide a collision. Only shows with an alias appear.
pub fn matching_aliases_by_show(
    show_rows: &[shows::Model],
    alias_rows: &[show_aliases::Model],
) -> HashMap<i32, Vec<String>> {
    let mut owners: HashMap<String, HashSet<i32>> = HashMap::new();
    let mut claim = |title: &str, id: i32| {
        let key = naming::normalize_title(title);
        if !key.is_empty() {
            owners.entry(key).or_default().insert(id);
        }
    };
    for show in show_rows {
        claim(&show.title, show.id);
        if let Some(original) = &show.original_title {
            claim(original, show.id);
        }
    }
    for row in alias_rows {
        claim(&row.title, row.show_id);
    }
    let mut seen: HashMap<i32, HashSet<String>> = HashMap::new();
    let mut by_show: HashMap<i32, Vec<String>> = HashMap::new();
    for row in alias_rows {
        let key = naming::normalize_title(&row.title);
        if key.is_empty() || !seen.entry(row.show_id).or_default().insert(key.clone()) {
            continue;
        }
        if owners
            .get(&key)
            .is_some_and(|ids| ids.iter().all(|id| *id == row.show_id))
        {
            by_show
                .entry(row.show_id)
                .or_default()
                .push(row.title.clone());
        }
    }
    by_show
}

/// The aliases of `show_id` that no other show claims by title, original
/// title or alias.
pub fn matching_aliases(
    show_id: i32,
    show_rows: &[shows::Model],
    alias_rows: &[show_aliases::Model],
) -> Vec<String> {
    matching_aliases_by_show(show_rows, alias_rows)
        .remove(&show_id)
        .unwrap_or_default()
}

/// The unambiguous aliases of one show, loaded with every show in the
/// library so a collision with another show's titles or aliases is excluded.
pub async fn unambiguous_aliases_of(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Vec<String>, DbErr> {
    let show_rows = list(db).await?;
    let ids: Vec<i32> = show_rows.iter().map(|show| show.id).collect();
    let alias_rows = aliases_of_shows(db, &ids).await?;
    Ok(matching_aliases(show_id, &show_rows, &alias_rows))
}

async fn insert_alias_rows(
    db: &impl ConnectionTrait,
    show_id: i32,
    titles: &[String],
    source: &str,
) -> Result<(), DbErr> {
    let existing = show_aliases::Entity::find()
        .filter(show_aliases::Column::ShowId.eq(show_id))
        .all(db)
        .await?;
    let mut existing_keys: HashSet<String> =
        existing.iter().map(|row| alias_key(&row.title)).collect();
    for title in clean_aliases(titles.iter().cloned()) {
        if !existing_keys.insert(alias_key(&title)) {
            continue;
        }
        show_aliases::ActiveModel {
            show_id: Set(show_id),
            title: Set(title),
            source: Set(source.to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await?;
    }
    Ok(())
}

/// Adds an alias to a show as a user alias. An alias the metadata provider
/// supplied becomes a user alias instead, so a later refresh keeps it.
pub async fn add_alias(
    db: &DatabaseConnection,
    show_id: i32,
    title: &str,
) -> Result<shows::Model, ShowError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(ShowError::InvalidAlias);
    }
    let txn = crate::begin_immediate(db).await?;
    if shows::Entity::find_by_id(show_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(ShowError::NotFound);
    }
    let key = alias_key(title);
    let rows = show_aliases::Entity::find()
        .filter(show_aliases::Column::ShowId.eq(show_id))
        .all(&txn)
        .await?;
    if let Some(existing) = rows.into_iter().find(|row| alias_key(&row.title) == key) {
        if existing.source == "user" {
            return Err(ShowError::AliasTaken);
        }
        let mut row: show_aliases::ActiveModel = existing.into();
        row.source = Set("user".into());
        row.update(&txn).await?;
    } else {
        show_aliases::ActiveModel {
            show_id: Set(show_id),
            title: Set(title.to_owned()),
            source: Set("user".into()),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    let show = find(&txn, show_id).await?.ok_or(ShowError::NotFound)?;
    txn.commit().await?;
    Ok(show)
}

/// Removes an alias of a show, whatever its source.
pub async fn remove_alias(
    db: &DatabaseConnection,
    show_id: i32,
    title: &str,
) -> Result<shows::Model, ShowError> {
    let title = title.trim();
    let txn = crate::begin_immediate(db).await?;
    if shows::Entity::find_by_id(show_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(ShowError::NotFound);
    }
    let key = alias_key(title);
    let ids: Vec<i32> = show_aliases::Entity::find()
        .filter(show_aliases::Column::ShowId.eq(show_id))
        .all(&txn)
        .await?
        .into_iter()
        .filter(|row| alias_key(&row.title) == key)
        .map(|row| row.id)
        .collect();
    if ids.is_empty() {
        return Err(ShowError::NotFound);
    }
    show_aliases::Entity::delete_many()
        .filter(show_aliases::Column::Id.is_in(ids))
        .exec(&txn)
        .await?;
    let show = find(&txn, show_id).await?.ok_or(ShowError::NotFound)?;
    txn.commit().await?;
    Ok(show)
}

/// The alias rows of the given shows.
pub async fn aliases_of_shows(
    db: &DatabaseConnection,
    show_ids: &[i32],
) -> Result<Vec<show_aliases::Model>, DbErr> {
    if show_ids.is_empty() {
        return Ok(Vec::new());
    }
    show_aliases::Entity::find()
        .filter(show_aliases::Column::ShowId.is_in(show_ids.iter().copied()))
        .order_by_asc(show_aliases::Column::Title)
        .all(db)
        .await
}

/// Values to insert one imported episode file with its episode links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEpisodeFile {
    pub show_id: i32,
    /// The show profile this file is the managed file of, or `None` for an
    /// unmanaged file.
    pub show_profile_id: Option<i32>,
    /// From the show folder, with `/` between the parts.
    pub relative_path: String,
    pub size: i64,
    pub quality_id: i32,
    pub release_group: Option<String>,
    pub scene_name: Option<String>,
    /// Radarr indexer flags of the release the file came from. `None` when
    /// unknown.
    pub indexer_flags: Option<Vec<i32>>,
    pub episode_ids: Vec<i32>,
}

/// One file of a show being adopted with its existing files on disk: the
/// path is relative to the show folder, and `episodes` holds the
/// `(season, episode)` pairs it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptedEpisodeFile {
    pub relative_path: String,
    pub size: i64,
    pub quality_id: i32,
    pub release_group: Option<String>,
    pub scene_name: Option<String>,
    /// Radarr indexer flags of the release the file came from. `None` when
    /// unknown.
    pub indexer_flags: Option<Vec<i32>>,
    pub languages: Vec<String>,
    pub episodes: Vec<(i32, i32)>,
}

/// Records one imported episode file and the episodes it covers, in one
/// transaction. The caller has already placed the file on disk.
pub async fn create_episode_file(
    db: &DatabaseConnection,
    new: &NewEpisodeFile,
) -> Result<episode_files::Model, DbErr> {
    let txn = db.begin().await?;
    let indexer_flags = new
        .indexer_flags
        .as_ref()
        .map(|flags| serde_json::json!(flags));
    let file = episode_files::ActiveModel {
        show_id: Set(new.show_id),
        relative_path: Set(new.relative_path.clone()),
        size: Set(new.size),
        quality_id: Set(new.quality_id),
        release_group: Set(new.release_group.clone()),
        scene_name: Set(new.scene_name.clone()),
        indexer_flags: Set(indexer_flags),
        show_profile_id: Set(new.show_profile_id),
        added_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    let mut seen = std::collections::HashSet::new();
    for episode_id in &new.episode_ids {
        if seen.insert(*episode_id) {
            episode_file_episodes::ActiveModel {
                episode_file_id: Set(file.id),
                episode_id: Set(*episode_id),
            }
            .insert(&txn)
            .await?;
        }
    }
    txn.commit().await?;
    Ok(file)
}

/// Stores `files` of an existing show under the show profile `show_profile_id`
/// with their episode links and returns the ids it inserted. For each episode
/// the largest file covering it becomes the managed file of that profile; the
/// others stay unmanaged. An existing managed file of the profile counts, so
/// a larger new file replaces it and an equal or smaller one stays unmanaged.
/// A file whose path the show already has keeps its row; null indexer flags
/// are filled from `files` and stored flags are kept. A file that covers an
/// unknown episode is skipped, so a second call with the same files adds
/// nothing (instance import merge).
pub async fn adopt_episode_files(
    db: &DatabaseConnection,
    show_id: i32,
    show_profile_id: i32,
    files: &[AdoptedEpisodeFile],
) -> Result<Vec<i32>, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    if shows::Entity::find_by_id(show_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(ShowError::NotFound);
    }
    let link = show_profiles::Entity::find_by_id(show_profile_id)
        .one(&txn)
        .await?
        .ok_or(ShowError::NotFound)?;
    if link.show_id != show_id {
        return Err(ShowError::UnknownReference);
    }
    let episode_ids: HashMap<(i32, i32), i32> = episodes::Entity::find()
        .filter(episodes::Column::ShowId.eq(show_id))
        .all(&txn)
        .await?
        .into_iter()
        .map(|episode| ((episode.season_number, episode.episode_number), episode.id))
        .collect();
    let mut known: Vec<episode_files::Model> = episode_files::Entity::find()
        .filter(episode_files::Column::ShowId.eq(show_id))
        .all(&txn)
        .await?;
    let mut inserted = Vec::new();
    let mut candidates = Vec::new();
    for file in files {
        if let Some(index) = known
            .iter()
            .position(|row| row.relative_path == file.relative_path)
        {
            let existing = known[index].clone();
            if existing.show_profile_id.is_none() {
                candidates.push(existing.id);
            }
            if existing.indexer_flags.is_none() && file.indexer_flags.is_some() {
                let mut update: episode_files::ActiveModel = existing.into();
                update.indexer_flags = Set(file
                    .indexer_flags
                    .as_ref()
                    .map(|flags| serde_json::json!(flags)));
                known[index] = update.update(&txn).await?;
            }
            continue;
        }
        let mut links: Vec<i32> = Vec::new();
        let mut unknown = false;
        for key in &file.episodes {
            match episode_ids.get(key) {
                Some(id) if !links.contains(id) => links.push(*id),
                Some(_) => {}
                None => unknown = true,
            }
        }
        if unknown || links.is_empty() {
            continue;
        }
        let languages = (!file.languages.is_empty()).then(|| serde_json::json!(file.languages));
        let indexer_flags = file
            .indexer_flags
            .as_ref()
            .map(|flags| serde_json::json!(flags));
        let stored = episode_files::ActiveModel {
            show_id: Set(show_id),
            relative_path: Set(file.relative_path.clone()),
            size: Set(file.size),
            quality_id: Set(file.quality_id),
            release_group: Set(file.release_group.clone()),
            scene_name: Set(file.scene_name.clone()),
            languages: Set(languages),
            indexer_flags: Set(indexer_flags),
            show_profile_id: Set(None),
            added_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
        for episode_id in links {
            episode_file_episodes::ActiveModel {
                episode_file_id: Set(stored.id),
                episode_id: Set(episode_id),
            }
            .insert(&txn)
            .await?;
        }
        inserted.push(stored.id);
        candidates.push(stored.id);
        known.push(stored);
    }
    assign_profile_files(&txn, show_id, show_profile_id, &candidates).await?;
    txn.commit().await?;
    Ok(inserted)
}

/// Makes the selection of the candidate files and the profile's current
/// files the managed files of `show_profile_id`, leaving other candidates
/// unmanaged.
async fn assign_profile_files(
    db: &impl ConnectionTrait,
    show_id: i32,
    show_profile_id: i32,
    candidate_ids: &[i32],
) -> Result<(), DbErr> {
    let candidate_ids: HashSet<i32> = candidate_ids.iter().copied().collect();
    let rows = episode_files::Entity::find()
        .filter(episode_files::Column::ShowId.eq(show_id))
        .all(db)
        .await?;
    let candidates: HashSet<i32> = rows
        .iter()
        .filter(|row| {
            row.show_profile_id == Some(show_profile_id) || candidate_ids.contains(&row.id)
        })
        .map(|row| row.id)
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let mut episodes_by_file: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in episode_file_episodes::Entity::find()
        .filter(episode_file_episodes::Column::EpisodeFileId.is_in(candidates.iter().copied()))
        .all(db)
        .await?
    {
        episodes_by_file
            .entry(link.episode_file_id)
            .or_default()
            .push(link.episode_id);
    }
    let episode_order: HashMap<i32, usize> = episodes::Entity::find()
        .filter(episodes::Column::ShowId.eq(show_id))
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .order_by_asc(episodes::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .enumerate()
        .map(|(index, episode)| (episode.id, index))
        .collect();
    let files: Vec<(i32, i64, Vec<i32>)> = rows
        .iter()
        .filter(|row| candidates.contains(&row.id))
        .map(|row| {
            (
                row.id,
                row.size,
                episodes_by_file.remove(&row.id).unwrap_or_default(),
            )
        })
        .collect();
    let selected: HashSet<i32> = select_profile_files(&episode_order, &files)
        .into_iter()
        .collect();
    for row in rows.into_iter().filter(|row| candidates.contains(&row.id)) {
        let target = selected.contains(&row.id).then_some(show_profile_id);
        if row.show_profile_id == target {
            continue;
        }
        let mut update: episode_files::ActiveModel = row.into();
        update.show_profile_id = Set(target);
        update.update(db).await?;
    }
    Ok(())
}

struct FileChoice {
    covered: usize,
    file: Option<(i64, i32)>,
    prev: Option<Rc<FileChoice>>,
}

impl FileChoice {
    fn files(&self) -> Vec<(i64, i32)> {
        let mut files = Vec::new();
        let mut node = Some(self);
        while let Some(choice) = node {
            if let Some(file) = choice.file {
                files.push(file);
            }
            node = choice.prev.as_deref();
        }
        files
    }
}

fn file_order(a: &(i64, i32), b: &(i64, i32)) -> std::cmp::Ordering {
    b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1))
}

fn prefer_choice(a: &Rc<FileChoice>, b: &Rc<FileChoice>) -> bool {
    if a.covered != b.covered {
        return a.covered > b.covered;
    }
    let mut a_files = a.files();
    let mut b_files = b.files();
    a_files.sort_by(file_order);
    b_files.sort_by(file_order);
    for (left, right) in a_files.iter().zip(&b_files) {
        if left.0 != right.0 {
            return left.0 > right.0;
        }
        if left.1 != right.1 {
            return left.1 < right.1;
        }
    }
    a_files.len() > b_files.len()
}

/// Picks the managed files of one show profile among `files`, each holding
/// `(file id, size, episode ids)`. The selection never gives one episode two
/// files. It covers every episode a non-overlapping selection can cover, then
/// prefers the larger file at the first size where two selections differ and
/// the lower file id for an equal size. A file covers consecutive episodes
/// of a season (docs/03-domain-model.md), so each file is an interval.
pub(crate) fn select_profile_files(
    episode_order: &HashMap<i32, usize>,
    files: &[(i32, i64, Vec<i32>)],
) -> Vec<i32> {
    let episode_count = episode_order
        .values()
        .copied()
        .max()
        .map_or(0, |last| last + 1);
    if episode_count == 0 {
        return Vec::new();
    }
    let mut intervals = Vec::new();
    for (id, size, episode_ids) in files {
        let mut indices: Vec<usize> = episode_ids
            .iter()
            .filter_map(|episode_id| episode_order.get(episode_id).copied())
            .collect();
        indices.sort_unstable();
        indices.dedup();
        let (Some(&start), Some(&end)) = (indices.first(), indices.last()) else {
            continue;
        };
        intervals.push((*id, *size, start, end, indices.len()));
    }
    let mut ending: Vec<Vec<usize>> = vec![Vec::new(); episode_count];
    for (index, (_, _, _, end, _)) in intervals.iter().enumerate() {
        ending[*end].push(index);
    }
    let mut dp: Vec<Rc<FileChoice>> = Vec::with_capacity(episode_count + 1);
    dp.push(Rc::new(FileChoice {
        covered: 0,
        file: None,
        prev: None,
    }));
    for end in 0..episode_count {
        let mut best = dp[end].clone();
        for &index in &ending[end] {
            let (id, size, start, _, covered) = intervals[index];
            let prev = dp[start].clone();
            let candidate = Rc::new(FileChoice {
                covered: prev.covered + covered,
                file: Some((size, id)),
                prev: Some(prev),
            });
            if prefer_choice(&candidate, &best) {
                best = candidate;
            }
        }
        dp.push(best);
    }
    let mut selected = Vec::new();
    let mut current = Some(dp[episode_count].clone());
    while let Some(choice) = current {
        if let Some((_, id)) = choice.file {
            selected.push(id);
        }
        current = choice.prev.clone();
    }
    selected.sort_unstable();
    selected
}

/// Makes `file_id` the managed file of the show profile `profile_id` and
/// clears the previous one; `None` only clears. The file must belong to
/// the profile's show.
pub async fn set_managed_file(
    db: &DatabaseConnection,
    show_profile_id: i32,
    file_id: Option<i32>,
) -> Result<(), ShowError> {
    let txn = crate::begin_immediate(db).await?;
    let link = show_profiles::Entity::find_by_id(show_profile_id)
        .one(&txn)
        .await?
        .ok_or(ShowError::NotFound)?;
    if let Some(id) = file_id
        && episode_files::Entity::find_by_id(id)
            .filter(episode_files::Column::ShowId.eq(link.show_id))
            .one(&txn)
            .await?
            .is_none()
    {
        return Err(ShowError::UnknownReference);
    }
    for old in episode_files::Entity::find()
        .filter(episode_files::Column::ShowProfileId.eq(show_profile_id))
        .all(&txn)
        .await?
    {
        let mut old: episode_files::ActiveModel = old.into();
        old.show_profile_id = Set(None);
        old.update(&txn).await?;
    }
    if let Some(id) = file_id {
        let current = episode_files::Entity::find_by_id(id)
            .one(&txn)
            .await?
            .ok_or(ShowError::NotFound)?;
        let mut target: episode_files::ActiveModel = current.into();
        target.show_profile_id = Set(Some(show_profile_id));
        target.update(&txn).await?;
    }
    txn.commit().await?;
    Ok(())
}

/// Makes one episode file unmanaged, keeping its episode links.
pub async fn unmanage_episode_file(db: &DatabaseConnection, file_id: i32) -> Result<(), DbErr> {
    episode_files::Entity::update_many()
        .col_expr(
            episode_files::Column::ShowProfileId,
            Expr::value(Option::<i32>::None),
        )
        .filter(episode_files::Column::Id.eq(file_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Adds missing episode links to an existing file. Existing links stay.
pub async fn link_episodes(
    db: &DatabaseConnection,
    file_id: i32,
    episode_ids: &[i32],
) -> Result<(), DbErr> {
    if episode_ids.is_empty() {
        return Ok(());
    }
    let existing: std::collections::HashSet<i32> = episode_file_episodes::Entity::find()
        .filter(episode_file_episodes::Column::EpisodeFileId.eq(file_id))
        .all(db)
        .await?
        .into_iter()
        .map(|link| link.episode_id)
        .collect();
    for episode_id in episode_ids {
        if existing.contains(episode_id) {
            continue;
        }
        episode_file_episodes::ActiveModel {
            episode_file_id: Set(file_id),
            episode_id: Set(*episode_id),
        }
        .insert(db)
        .await?;
    }
    Ok(())
}

/// Replaces the episode file row `old_id` with a new row and its episode
/// links in one transaction. A failed insert keeps the old row.
pub async fn replace_episode_file(
    db: &DatabaseConnection,
    old_id: i32,
    new: &NewEpisodeFile,
) -> Result<episode_files::Model, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    let old = episode_files::Entity::find_by_id(old_id)
        .one(&txn)
        .await?
        .ok_or(ShowError::NotFound)?;
    if old.show_id != new.show_id {
        return Err(ShowError::UnknownReference);
    }
    if let Some(profile_id) = new.show_profile_id {
        let link = show_profiles::Entity::find_by_id(profile_id)
            .one(&txn)
            .await?
            .ok_or(ShowError::NotFound)?;
        if link.show_id != old.show_id {
            return Err(ShowError::UnknownReference);
        }
    }
    episode_files::Entity::delete_by_id(old.id)
        .exec(&txn)
        .await?;
    let indexer_flags = new
        .indexer_flags
        .as_ref()
        .map(|flags| serde_json::json!(flags));
    let file = episode_files::ActiveModel {
        show_id: Set(new.show_id),
        relative_path: Set(new.relative_path.clone()),
        size: Set(new.size),
        quality_id: Set(new.quality_id),
        release_group: Set(new.release_group.clone()),
        scene_name: Set(new.scene_name.clone()),
        indexer_flags: Set(indexer_flags),
        show_profile_id: Set(new.show_profile_id),
        added_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    let mut seen = std::collections::HashSet::new();
    for episode_id in &new.episode_ids {
        if seen.insert(*episode_id) {
            episode_file_episodes::ActiveModel {
                episode_file_id: Set(file.id),
                episode_id: Set(*episode_id),
            }
            .insert(&txn)
            .await?;
        }
    }
    txn.commit().await?;
    Ok(file)
}

/// The values of claiming an unmanaged episode file for a show profile.
#[derive(Debug, Clone, Copy)]
pub struct ClaimEpisodeFile<'a> {
    pub file_id: i32,
    pub show_profile_id: i32,
    pub size: i64,
    pub quality_id: i32,
    pub release_group: Option<&'a str>,
    pub scene_name: Option<&'a str>,
    /// Radarr indexer flags of the claiming release. They replace the stored
    /// flags, as the other release fields do. `None` when unknown.
    pub indexer_flags: Option<&'a [i32]>,
}

/// Makes an unmanaged episode file the managed file of `show_profile_id`
/// and stores the import metadata with it. The file keeps its id and
/// episode links, and the profile's other episode files stay managed.
pub async fn claim_episode_file(
    db: &DatabaseConnection,
    file_id: i32,
    show_profile_id: i32,
    size: i64,
    quality_id: i32,
    release_group: Option<&str>,
    scene_name: Option<&str>,
) -> Result<episode_files::Model, ShowError> {
    claim_episode_file_with_flags(
        db,
        ClaimEpisodeFile {
            file_id,
            show_profile_id,
            size,
            quality_id,
            release_group,
            scene_name,
            indexer_flags: None,
        },
    )
    .await
}

/// [`claim_episode_file`] with the indexer flags of the release.
pub async fn claim_episode_file_with_flags(
    db: &DatabaseConnection,
    claim: ClaimEpisodeFile<'_>,
) -> Result<episode_files::Model, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    let link = show_profiles::Entity::find_by_id(claim.show_profile_id)
        .one(&txn)
        .await?
        .ok_or(ShowError::NotFound)?;
    let file = episode_files::Entity::find_by_id(claim.file_id)
        .one(&txn)
        .await?
        .ok_or(ShowError::NotFound)?;
    if file.show_id != link.show_id {
        return Err(ShowError::UnknownReference);
    }
    if file.show_profile_id.is_some() {
        return Err(ShowError::ProfileTaken);
    }
    let indexer_flags = claim.indexer_flags.map(|flags| serde_json::json!(flags));
    let mut target: episode_files::ActiveModel = file.into();
    target.show_profile_id = Set(Some(claim.show_profile_id));
    target.size = Set(claim.size);
    target.quality_id = Set(claim.quality_id);
    target.release_group = Set(claim.release_group.map(str::to_owned));
    target.scene_name = Set(claim.scene_name.map(str::to_owned));
    target.indexer_flags = Set(indexer_flags);
    let target = target.update(&txn).await?;
    txn.commit().await?;
    Ok(target)
}

/// Loads one file of a show.
pub async fn find_file(
    db: &DatabaseConnection,
    show_id: i32,
    file_id: i32,
) -> Result<Option<episode_files::Model>, DbErr> {
    episode_files::Entity::find_by_id(file_id)
        .filter(episode_files::Column::ShowId.eq(show_id))
        .one(db)
        .await
}

/// Sets the quality stored on an episode file of a show. Returns `None`
/// when the show has no such file.
pub async fn set_file_quality(
    db: &DatabaseConnection,
    show_id: i32,
    file_id: i32,
    quality_id: i32,
) -> Result<Option<episode_files::Model>, DbErr> {
    let Some(current) = find_file(db, show_id, file_id).await? else {
        return Ok(None);
    };
    let mut file: episode_files::ActiveModel = current.into();
    file.quality_id = Set(quality_id);
    Ok(Some(file.update(db).await?))
}

/// Forgets one episode file; its episode links go with it. Returns `false`
/// when no row matched, so a concurrent delete can tell it lost the race.
pub async fn delete_episode_file(db: &DatabaseConnection, file_id: i32) -> Result<bool, DbErr> {
    let result = episode_files::Entity::delete_by_id(file_id)
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// Detaches episodes from a file (an upgrade replaced it for those
/// episodes). A file left covering nothing is the caller's to delete.
pub async fn unlink_episodes(
    db: &DatabaseConnection,
    file_id: i32,
    episode_ids: &[i32],
) -> Result<(), DbErr> {
    if !episode_ids.is_empty() {
        episode_file_episodes::Entity::delete_many()
            .filter(episode_file_episodes::Column::EpisodeFileId.eq(file_id))
            .filter(episode_file_episodes::Column::EpisodeId.is_in(episode_ids.iter().copied()))
            .exec(db)
            .await?;
    }
    Ok(())
}

/// The quality profile id behind a `show_profiles` link, when the link
/// still exists.
pub async fn link_quality_profile_id(
    db: &impl ConnectionTrait,
    link_id: i32,
) -> Result<Option<i32>, DbErr> {
    Ok(show_profiles::Entity::find_by_id(link_id)
        .one(db)
        .await?
        .map(|link| link.quality_profile_id))
}

/// Detaches the given show profile links of a show in one transaction and
/// deletes the listed episode files managed by those profiles. Links of
/// other profiles and their files stay. When the primary link is detached,
/// the first remaining link by id becomes primary. A link id that is not
/// of this show is ignored.
pub async fn detach_profiles(
    db: &DatabaseConnection,
    show_id: i32,
    profile_link_ids: &[i32],
    delete_file_ids: &[i32],
) -> Result<shows::Model, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    if shows::Entity::find_by_id(show_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(ShowError::NotFound);
    }
    if !delete_file_ids.is_empty() {
        episode_files::Entity::delete_many()
            .filter(episode_files::Column::ShowId.eq(show_id))
            .filter(episode_files::Column::Id.is_in(delete_file_ids.iter().copied()))
            .exec(&txn)
            .await?;
    }
    if !profile_link_ids.is_empty() {
        show_profiles::Entity::delete_many()
            .filter(show_profiles::Column::ShowId.eq(show_id))
            .filter(show_profiles::Column::Id.is_in(profile_link_ids.iter().copied()))
            .exec(&txn)
            .await?;
    }
    let remaining = show_profiles::Entity::find()
        .filter(show_profiles::Column::ShowId.eq(show_id))
        .order_by_asc(show_profiles::Column::Id)
        .all(&txn)
        .await?;
    if !remaining.is_empty() && !remaining.iter().any(|link| link.is_primary) {
        let primary_id = remaining[0].id;
        show_profiles::Entity::update_many()
            .col_expr(show_profiles::Column::IsPrimary, true.into())
            .filter(show_profiles::Column::Id.eq(primary_id))
            .exec(&txn)
            .await?;
    }
    let show = find(&txn, show_id).await?.ok_or(ShowError::NotFound)?;
    txn.commit().await?;
    Ok(show)
}

/// Every episode a download targets, by season then episode number.
pub async fn episodes_of_download(
    db: &DatabaseConnection,
    download_id: i32,
) -> Result<Vec<episodes::Model>, DbErr> {
    episodes::Entity::find()
        .filter(
            episodes::Column::Id.in_subquery(linked_ids::<download_episodes::Entity>(
                download_episodes::Column::EpisodeId,
                download_episodes::Column::DownloadId,
                download_id,
            )),
        )
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(db)
        .await
}

/// The episode ids the given downloads target, grouped by download id,
/// each list by season then episode number (as [`episodes_of_download`]
/// orders one download). Downloads with no episode links are absent from
/// the map. Two queries however many downloads, so a page of history
/// rows resolves all of its downloads at once instead of one query per
/// download.
pub async fn episode_ids_of_downloads(
    db: &DatabaseConnection,
    download_ids: &[i32],
) -> Result<HashMap<i32, Vec<i32>>, DbErr> {
    if download_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let links = download_episodes::Entity::find()
        .filter(download_episodes::Column::DownloadId.is_in(download_ids.iter().copied()))
        .all(db)
        .await?;
    if links.is_empty() {
        return Ok(HashMap::new());
    }
    let episode_ids: Vec<i32> = links
        .iter()
        .map(|link| link.episode_id)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    // Episodes arrive in season/episode order; rank each id by it, then
    // order every download's list by that rank.
    let rank: HashMap<i32, usize> = episodes_by_ids(db, &episode_ids)
        .await?
        .iter()
        .enumerate()
        .map(|(index, episode)| (episode.id, index))
        .collect();
    let mut grouped: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in links {
        if rank.contains_key(&link.episode_id) {
            grouped
                .entry(link.download_id)
                .or_default()
                .push(link.episode_id);
        }
    }
    for ids in grouped.values_mut() {
        ids.sort_by_key(|id| rank.get(id).copied().unwrap_or(usize::MAX));
        ids.dedup();
    }
    Ok(grouped)
}

/// A show with its seasons and episodes, as the metadata provider lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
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
    pub network: Option<String>,
    pub poster_path: Option<String>,
    /// The series type proposed from the metadata: `anime` for an animated
    /// show with Japanese as its original language or the `anime` keyword,
    /// else `standard`.
    pub proposed_series_type: String,
    pub alternative_titles: Vec<String>,
    pub seasons: Vec<SeasonMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonMetadata {
    pub season_number: i32,
    pub episodes: Vec<EpisodeMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeMetadata {
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub episode_number: i32,
    /// The absolute number the provider gave, or, for a TMDB-sourced
    /// episode, the derived running count. A TVDB-sourced episode without
    /// a provider number keeps `None`. Season 0 keeps `None` unless the
    /// provider numbers its specials.
    pub absolute_number: Option<i32>,
    pub title: String,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    /// Moment form of `air_date`. Neither provider sends a moment, so the
    /// fetch path stores the air date at midnight UTC. `None` without an
    /// air date.
    pub air_date_utc: Option<String>,
    pub runtime: Option<i32>,
}

/// What a caller sets on a new show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewShow {
    pub metadata: Metadata,
    pub metadata_provider: String,
    pub root_folder_id: i32,
    pub folder_name: String,
    /// Whether episode files sit in season folders (docs/09): the caller's
    /// choice on an add, the value read from disk on adoption.
    pub season_folder: bool,
    /// `standard`, `daily` or `anime`: how release names are matched to
    /// episodes (docs/03-domain-model.md, "Series types and numbering").
    pub series_type: String,
    pub monitored: bool,
    pub monitor_new_items: String,
    /// `all`, `future`, `missing` or `none`: the monitored flags of the
    /// seasons and episodes this add creates. Specials (season 0) are never
    /// monitored. Independent of `monitor_new_items`, which only decides how
    /// later refreshes monitor new episodes.
    pub monitor_option: String,
    /// The quality profiles attached to the new show. The first is primary.
    /// Empty attaches the seeded default show profile (`Any`).
    pub quality_profile_ids: Vec<i32>,
    /// The tags attached to the new show.
    pub tag_ids: Vec<i32>,
}

#[derive(Debug)]
pub enum ShowError {
    NotFound,
    /// The provider has no first air date for the show, so there is no year.
    NoYear,
    /// The show has no id for its numbering provider, so there is
    /// nothing to refresh from.
    NoNumberingId,
    /// The show is in the library already.
    TmdbTaken,
    /// The show has this alias already.
    AliasTaken,
    /// The alias title is empty.
    InvalidAlias,
    /// A show with the same TVDB id is in the library already.
    TvdbTaken,
    /// The show is on the import exclusion list, by TMDB or TVDB id.
    Excluded,
    /// Another show or movie of the root folder uses this folder or a nested folder, ignoring case.
    FolderTaken,
    /// A root folder, quality profile or tag id does not exist.
    UnknownReference,
    /// The quality profile is attached to the show already.
    ProfileTaken,
    /// The primary profile stays while another profile exists; make another
    /// profile primary first.
    PrimaryProfile,
    /// A show keeps at least one profile.
    LastProfile,
    /// A download outside the final states references the show profile.
    ActiveDownloads(Vec<crate::entities::downloads::Model>),
    Provider(MetadataError),
    Db(DbErr),
}

impl From<DbErr> for ShowError {
    fn from(error: DbErr) -> Self {
        Self::Db(error)
    }
}

impl From<MetadataError> for ShowError {
    fn from(error: MetadataError) -> Self {
        Self::Provider(error)
    }
}

fn some(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

fn minutes(value: Option<u32>) -> Result<Option<i32>, ShowError> {
    value
        .map(|minutes| {
            i32::try_from(minutes).map_err(|_| {
                ShowError::Provider(MetadataError::Unavailable("runtime out of range".into()))
            })
        })
        .transpose()
}

/// The stored UTC moment for a provider air date: the date at midnight
/// UTC. Returns `None` for anything that is not a `YYYY-MM-DD` date.
fn air_date_utc_of(date: &str) -> Option<String> {
    let day = date.get(..10)?;
    let well_formed = day.bytes().enumerate().all(|(index, byte)| {
        matches!(index, 4 | 7) && byte == b'-' || !matches!(index, 4 | 7) && byte.is_ascii_digit()
    });
    well_formed.then(|| format!("{day}T00:00:00Z"))
}

/// Fills `air_date_utc` from the air date, for both providers. Fills a
/// missing absolute number from the running count over the regular
/// seasons only when `derive_absolute` is set, which is the TMDB-sourced
/// case. A provider absolute number always wins, including a value that
/// repeats or skips: the column is not unique (docs/04). A TVDB-sourced
/// episode without a provider number keeps `None`, so an absolute-only
/// release name cannot match an episode TVDB left unnumbered. Specials
/// (season 0) never count and stay `None` unless the provider numbered
/// them.
fn fill_derived_numbers(seasons: &mut [SeasonMetadata], derive_absolute: bool) {
    let mut next_absolute: i32 = 0;
    for season in seasons.iter_mut() {
        for episode in &mut season.episodes {
            if episode.air_date_utc.is_none() {
                episode.air_date_utc = episode.air_date.as_deref().and_then(air_date_utc_of);
            }
            if season.season_number == 0 || !derive_absolute {
                continue;
            }
            next_absolute = next_absolute.saturating_add(1);
            if episode.absolute_number.is_none() {
                episode.absolute_number = Some(next_absolute);
            }
        }
    }
}

impl Metadata {
    fn assemble(
        details: unseenarr_core::metadata::ShowDetails,
        seasons: Vec<SeasonMetadata>,
    ) -> Result<Self, ShowError> {
        let summary = &details.summary;
        let year = summary.year().ok_or(ShowError::NoYear)?;
        let proposed_series_type = details.proposed_series_type().to_owned();
        let mut seasons = seasons;
        seasons.sort_by_key(|season| season.season_number);
        // The TMDB client sets a real `tmdb_id` on every episode and never
        // an absolute number. The TVDB client sets `tmdb_id` to 0 and
        // sends `absoluteNumber` when it has one. That marker holds on
        // both fetch paths, including TMDB answering a by-TVDB-id fetch
        // through the trait defaults, so it decides derivation here.
        // TVDB values stay as given and a missing one stays missing
        // (docs/04).
        let derive_absolute = seasons
            .iter()
            .flat_map(|season| &season.episodes)
            .any(|episode| episode.tmdb_id != 0);
        fill_derived_numbers(&mut seasons, derive_absolute);
        Ok(Self {
            tmdb_id: summary.tmdb_id,
            tvdb_id: details.tvdb_id,
            imdb_id: details.imdb_id.clone(),
            title: summary.title.clone(),
            original_title: some(&summary.original_title),
            original_language: summary.original_language.clone(),
            sort_title: naming::sort_title(&summary.title),
            year,
            overview: some(&summary.overview),
            runtime: minutes(details.runtime_minutes)?,
            status: details.show_status().to_owned(),
            network: details.network.clone(),
            poster_path: summary.poster_path.clone(),
            proposed_series_type,
            alternative_titles: clean_aliases(details.alternative_titles),
            seasons,
        })
    }

    fn episodes_of(
        season_episodes: Vec<unseenarr_core::metadata::EpisodeDetails>,
    ) -> Result<Vec<EpisodeMetadata>, ShowError> {
        let mut episodes = Vec::new();
        for episode in season_episodes {
            episodes.push(EpisodeMetadata {
                tmdb_id: episode.tmdb_id,
                tvdb_id: episode.tvdb_id,
                episode_number: episode.episode_number,
                absolute_number: episode.absolute_number,
                title: episode.title,
                overview: some(&episode.overview),
                air_date: episode.air_date.filter(|date| !date.is_empty()),
                air_date_utc: None,
                runtime: minutes(episode.runtime_minutes)?,
            });
        }
        episodes.sort_by_key(|episode| episode.episode_number);
        Ok(episodes)
    }

    /// Reads the show and every season it lists from the provider.
    pub async fn fetch(provider: &dyn TvMetadataProvider, tmdb_id: i32) -> Result<Self, ShowError> {
        let details = provider.show_details(tmdb_id).await?;
        let mut seasons = Vec::new();
        for listed in &details.seasons {
            let season = provider.season(tmdb_id, listed.season_number).await?;
            seasons.push(SeasonMetadata {
                season_number: listed.season_number,
                episodes: Self::episodes_of(season.episodes)?,
            });
        }
        Self::assemble(details, seasons)
    }

    /// Reads the show and its seasons by TVDB id from the provider.
    pub async fn fetch_by_tvdb_id(
        provider: &dyn TvMetadataProvider,
        tvdb_id: i32,
    ) -> Result<Self, ShowError> {
        let details = provider.show_details_by_tvdb_id(tvdb_id).await?;
        let mut seasons = Vec::new();
        if !details.seasons.is_empty() {
            for listed in details.seasons.clone() {
                let season = provider
                    .season_by_tvdb_id(tvdb_id, listed.season_number)
                    .await?;
                seasons.push(SeasonMetadata {
                    season_number: listed.season_number,
                    episodes: Self::episodes_of(season.episodes)?,
                });
            }
        } else {
            let mut found_any = false;
            for n in 0..100 {
                match provider.season_by_tvdb_id(tvdb_id, n).await {
                    Ok(season) => {
                        if season.episodes.is_empty() {
                            continue;
                        }
                        found_any = true;
                        seasons.push(SeasonMetadata {
                            season_number: n,
                            episodes: Self::episodes_of(season.episodes)?,
                        });
                    }
                    Err(MetadataError::NotFound) => {
                        if found_any {
                            break;
                        }
                        continue;
                    }
                    Err(error) => return Err(ShowError::Provider(error)),
                }
            }
        }
        let mut meta = Self::assemble(details, seasons)?;
        if meta.tvdb_id.is_none() {
            meta.tvdb_id = Some(tvdb_id);
        }
        Ok(meta)
    }

    /// The provider whose numbering this metadata carries. A fetch by
    /// TVDB id can be answered by TMDB (its client resolves TVDB ids),
    /// so the id kind the caller asked with does not always name the
    /// numbering that was stored. The episodes do: a TMDB-sourced
    /// episode carries a TMDB id and a TVDB-sourced one never does (the
    /// same marker [`Metadata::assemble`] derives absolute numbers
    /// from). With no episodes to tell, `requested` stands.
    pub fn numbering_provider<'a>(&self, requested: &'a str) -> &'a str {
        let mut any_episode = false;
        for season in &self.seasons {
            for episode in &season.episodes {
                any_episode = true;
                if episode.tmdb_id != 0 {
                    return "tmdb";
                }
            }
        }
        if any_episode { "tvdb" } else { requested }
    }
}

fn new_season_monitored(monitor_new_items: &str, season_number: i32) -> bool {
    monitor_new_items == "all" && season_number != 0
}

/// An episode counts as aired when its `air_date_utc` is in the past, or when
/// that is absent and its `air_date` is before today (UTC). No air date means
/// not aired (to be announced). Dates compare lexicographically as
/// `YYYY-MM-DD`.
fn aired(air_date_utc: Option<&str>, air_date: Option<&str>, today: &str) -> bool {
    let date = air_date_utc
        .and_then(|utc| utc.get(..10))
        .or_else(|| air_date.and_then(|date| date.get(..10)));
    date.is_some_and(|date| date < today)
}

fn new_episode_monitored(
    monitor_option: &str,
    season_number: i32,
    air_date_utc: Option<&str>,
    air_date: Option<&str>,
    today: &str,
) -> bool {
    if season_number == 0 {
        return false;
    }
    match monitor_option {
        "all" => true,
        "future" => !aired(air_date_utc, air_date, today),
        // Missing means without a file (docs/03). A show being added has
        // no episode files yet, so every non-special episode qualifies,
        // future ones included.
        "missing" => true,
        _ => false,
    }
}

fn new_episode(
    show_id: i32,
    season_number: i32,
    episode: &EpisodeMetadata,
    monitored: bool,
    now: &str,
) -> episodes::ActiveModel {
    episodes::ActiveModel {
        show_id: Set(show_id),
        season_number: Set(season_number),
        episode_number: Set(episode.episode_number),
        absolute_number: Set(episode.absolute_number),
        title: Set(episode.title.clone()),
        overview: Set(episode.overview.clone()),
        air_date: Set(episode.air_date.clone()),
        air_date_utc: Set(episode.air_date_utc.clone()),
        runtime: Set(episode.runtime),
        tvdb_id: Set(episode.tvdb_id),
        tmdb_id: Set(if episode.tmdb_id == 0 {
            None
        } else {
            Some(episode.tmdb_id)
        }),
        monitored: Set(monitored),
        added_at: Set(now.to_owned()),
        updated_at: Set(now.to_owned()),
        ..Default::default()
    }
}

/// Adds a show with its seasons and episodes in one transaction.
pub async fn create(db: &DatabaseConnection, new: NewShow) -> Result<shows::Model, ShowError> {
    create_with_season_flags(db, new, &[]).await
}

/// Adds a show in one transaction, with explicit monitored flags for the
/// given seasons: a listed season and all its episodes start out with that
/// flag, overriding the `monitor_option` rule for that season. Seasons not
/// listed follow `monitor_option`. A repeated season number keeps its last
/// flag. Everything is stored or nothing is.
pub async fn create_with_season_flags(
    db: &DatabaseConnection,
    new: NewShow,
    season_flags: &[(i32, bool)],
) -> Result<shows::Model, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    check_can_create(&txn, &new).await?;
    let (show, _, _) = insert_show(&txn, new, season_flags).await?;
    txn.commit().await?;
    Ok(show)
}

/// Adds a show with its existing episode files in one transaction, as
/// library adoption does: the show row, its seasons and episodes, the
/// files and their episode links are stored together or not at all.
/// The largest file of each episode becomes the managed file of the primary
/// profile; the others stay unmanaged (docs/09-filesystem.md).
/// `new.season_folder` is the value read from disk (docs/09-filesystem.md).
/// A file that covers an episode the metadata does not list fails the
/// whole create. With `monitor_option` `missing`, the episodes a file
/// covers are unmonitored in the same transaction (they are not missing
/// any more), so a failure there rolls the whole create back too.
pub async fn create_with_episode_files(
    db: &DatabaseConnection,
    new: NewShow,
    files: &[AdoptedEpisodeFile],
) -> Result<shows::Model, ShowError> {
    create_with_episode_files_and_flags(db, new, &[], files).await
}

/// [`create_with_episode_files`] with explicit monitored flags for the
/// given seasons, as an instance import carries them from the source: a
/// listed season and all its episodes start out with that flag, overriding
/// the `monitor_option` rule for that season.
///
/// The largest file of each episode becomes the managed file of the primary
/// profile; the others stay unmanaged (docs/09-filesystem.md).
pub async fn create_with_episode_files_and_flags(
    db: &DatabaseConnection,
    new: NewShow,
    season_flags: &[(i32, bool)],
    files: &[AdoptedEpisodeFile],
) -> Result<shows::Model, ShowError> {
    let unmonitor_covered = new.monitor_option == "missing";
    let txn = crate::begin_immediate(db).await?;
    check_can_create(&txn, &new).await?;
    let (show, episode_ids, primary_profile_id) = insert_show(&txn, new, season_flags).await?;
    let mut file_ids = Vec::new();
    for file in files {
        let languages = (!file.languages.is_empty()).then(|| serde_json::json!(file.languages));
        let indexer_flags = file
            .indexer_flags
            .as_ref()
            .map(|flags| serde_json::json!(flags));
        let stored = episode_files::ActiveModel {
            show_id: Set(show.id),
            relative_path: Set(file.relative_path.clone()),
            size: Set(file.size),
            quality_id: Set(file.quality_id),
            release_group: Set(file.release_group.clone()),
            scene_name: Set(file.scene_name.clone()),
            languages: Set(languages),
            indexer_flags: Set(indexer_flags),
            show_profile_id: Set(None),
            added_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
        let mut seen = HashSet::new();
        for key in &file.episodes {
            if !seen.insert(*key) {
                continue;
            }
            let episode_id = episode_ids.get(key).ok_or_else(|| {
                ShowError::Db(DbErr::Custom(format!(
                    "adopted file {} covers unknown episode S{:02}E{:02}",
                    file.relative_path, key.0, key.1
                )))
            })?;
            episode_file_episodes::ActiveModel {
                episode_file_id: Set(stored.id),
                episode_id: Set(*episode_id),
            }
            .insert(&txn)
            .await?;
        }
        file_ids.push(stored.id);
    }
    assign_profile_files(&txn, show.id, primary_profile_id, &file_ids).await?;
    if unmonitor_covered {
        let covered: Vec<i32> = files
            .iter()
            .flat_map(|file| &file.episodes)
            .filter_map(|key| episode_ids.get(key))
            .copied()
            .collect();
        set_episodes_monitored_in(&txn, &covered, false).await?;
    }
    txn.commit().await?;
    Ok(show)
}

/// Whether a show other than `except_show_id` has `folder_name` or a folder
/// inside or around it in `root_folder_id`, ignoring case and path separator.
/// Movies in a legacy mixed root folder count too.
pub async fn folder_taken(
    db: &impl ConnectionTrait,
    root_folder_id: i32,
    folder_name: &str,
    except_show_id: Option<i32>,
) -> Result<bool, DbErr> {
    let show_rows = shows::Entity::find()
        .select_only()
        .column(shows::Column::Id)
        .column(shows::Column::FolderName)
        .filter(shows::Column::RootFolderId.eq(root_folder_id))
        .into_tuple::<(i32, String)>()
        .all(db)
        .await?;
    if show_rows.into_iter().any(|(id, name)| {
        Some(id) != except_show_id && root_folder::folders_nested(folder_name, &name)
    }) {
        return Ok(true);
    }
    let movie_rows = movies::Entity::find()
        .select_only()
        .column(movies::Column::Id)
        .column(movies::Column::FolderName)
        .filter(movies::Column::RootFolderId.eq(root_folder_id))
        .into_tuple::<(i32, String)>()
        .all(db)
        .await?;
    Ok(movie_rows
        .into_iter()
        .any(|(_, name)| root_folder::folders_nested(folder_name, &name)))
}

/// Whether a show other than `except_show_id` lives at `folder_name` or in a
/// folder inside it in `root_folder_id`, ignoring case and path separator.
/// Deleting `folder_name` would remove its files. Movies in a legacy mixed root
/// folder count too.
pub async fn folder_holds_other(
    db: &impl ConnectionTrait,
    root_folder_id: i32,
    folder_name: &str,
    except_show_id: Option<i32>,
) -> Result<bool, DbErr> {
    let show_rows = shows::Entity::find()
        .select_only()
        .column(shows::Column::Id)
        .column(shows::Column::FolderName)
        .filter(shows::Column::RootFolderId.eq(root_folder_id))
        .into_tuple::<(i32, String)>()
        .all(db)
        .await?;
    if show_rows.into_iter().any(|(id, name)| {
        Some(id) != except_show_id && root_folder::folder_contains(folder_name, &name)
    }) {
        return Ok(true);
    }
    let movie_rows = movies::Entity::find()
        .select_only()
        .column(movies::Column::Id)
        .column(movies::Column::FolderName)
        .filter(movies::Column::RootFolderId.eq(root_folder_id))
        .into_tuple::<(i32, String)>()
        .all(db)
        .await?;
    Ok(movie_rows
        .into_iter()
        .any(|(_, name)| root_folder::folder_contains(folder_name, &name)))
}

/// The taken, excluded and folder checks every add path goes through (see
/// `movies::create_with_files`). A metadata TMDB id of 0 means absent.
async fn check_can_create(db: &impl ConnectionTrait, new: &NewShow) -> Result<(), ShowError> {
    let metadata = &new.metadata;
    if metadata.tmdb_id != 0 && find_by_tmdb_id(db, metadata.tmdb_id).await?.is_some() {
        return Err(ShowError::TmdbTaken);
    }
    if let Some(tvdb) = metadata.tvdb_id
        && find_by_tvdb_id(db, tvdb).await?.is_some()
    {
        return Err(ShowError::TvdbTaken);
    }
    if crate::import_exclusions::is_show_excluded(
        db,
        (metadata.tmdb_id != 0).then_some(metadata.tmdb_id),
        metadata.tvdb_id,
    )
    .await?
    {
        return Err(ShowError::Excluded);
    }
    if folder_taken(db, new.root_folder_id, &new.folder_name, None).await? {
        return Err(ShowError::FolderTaken);
    }
    Ok(())
}

/// Inserts the show, its seasons and its episodes on `db`, and returns
/// the show with the id of every inserted episode by `(season, episode)`
/// and the primary `show_profiles` id.
async fn insert_show<C: ConnectionTrait>(
    db: &C,
    new: NewShow,
    season_flags: &[(i32, bool)],
) -> Result<(shows::Model, HashMap<(i32, i32), i32>, i32), ShowError> {
    let flag_overrides: HashMap<i32, bool> = season_flags.iter().copied().collect();
    let now = crate::now();
    let quality_profile_ids = new.quality_profile_ids.clone();
    let tag_ids = new.tag_ids.clone();
    let mut meta = new.metadata;
    let seasons = std::mem::take(&mut meta.seasons);
    let aliases = clean_aliases(std::mem::take(&mut meta.alternative_titles));
    let mut episode_ids: HashMap<(i32, i32), i32> = HashMap::new();
    let show = shows::ActiveModel {
        tvdb_id: Set(meta.tvdb_id),
        tmdb_id: Set(if meta.tmdb_id == 0 {
            None
        } else {
            Some(meta.tmdb_id)
        }),
        imdb_id: Set(meta.imdb_id),
        metadata_provider: Set(new.metadata_provider.clone()),
        title: Set(meta.title),
        original_title: Set(meta.original_title),
        original_language: Set(meta.original_language),
        sort_title: Set(meta.sort_title),
        year: Set(meta.year),
        overview: Set(meta.overview),
        runtime: Set(meta.runtime),
        status: Set(meta.status),
        series_type: Set(new.series_type.clone()),
        network: Set(meta.network),
        poster_path: Set(meta.poster_path),
        season_folder: Set(new.season_folder),
        root_folder_id: Set(new.root_folder_id),
        folder_name: Set(new.folder_name),
        monitored: Set(new.monitored),
        monitor_new_items: Set(new.monitor_new_items.clone()),
        refreshed_at: Set(None),
        added_at: Set(now.clone()),
        updated_at: Set(now.clone()),
        ..Default::default()
    }
    .insert(db)
    .await
    .map_err(|error| match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(message)) => {
            if message.contains("tvdb_id") {
                ShowError::TvdbTaken
            } else {
                ShowError::TmdbTaken
            }
        }
        _ => error.into(),
    })?;
    // One or more show profiles: the caller's list, or the seeded default
    // show profile when the caller named none (the add paths that carry no
    // profile choice). The first profile is primary.
    let mut wanted = unique(&quality_profile_ids);
    if wanted.is_empty() {
        wanted.push(default_show_profile_id(db).await?);
    }
    let (first, rest) = wanted.split_first().ok_or_else(|| {
        ShowError::Db(DbErr::Custom(
            "a new show needs at least one show profile".into(),
        ))
    })?;
    let primary = insert_profile(db, show.id, *first, true).await?;
    for profile_id in rest {
        insert_profile(db, show.id, *profile_id, false).await?;
    }
    set_tags(db, show.id, &tag_ids).await?;
    insert_alias_rows(db, show.id, &aliases, "metadata").await?;
    for season in &seasons {
        let override_flag = flag_overrides.get(&season.season_number).copied();
        let season_monitored = override_flag
            .unwrap_or_else(|| season.season_number != 0 && new.monitor_option != "none");
        // The season row comes first: episodes reference it.
        seasons::ActiveModel {
            show_id: Set(show.id),
            season_number: Set(season.season_number),
            monitored: Set(season_monitored),
        }
        .insert(db)
        .await?;
        for episode in &season.episodes {
            let monitored = override_flag.unwrap_or_else(|| {
                new_episode_monitored(
                    &new.monitor_option,
                    season.season_number,
                    episode.air_date_utc.as_deref(),
                    episode.air_date.as_deref(),
                    &now[..10],
                )
            });
            let inserted = new_episode(show.id, season.season_number, episode, monitored, &now)
                .insert(db)
                .await?;
            episode_ids.insert((season.season_number, episode.episode_number), inserted.id);
        }
    }
    Ok((show, episode_ids, primary.id))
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

async fn insert_profile(
    db: &impl ConnectionTrait,
    show_id: i32,
    quality_profile_id: i32,
    is_primary: bool,
) -> Result<show_profiles::Model, ShowError> {
    show_profiles::ActiveModel {
        show_id: Set(show_id),
        quality_profile_id: Set(quality_profile_id),
        is_primary: Set(is_primary),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await
    .map_err(|error| match error.sql_err() {
        Some(SqlErr::UniqueConstraintViolation(_)) => ShowError::ProfileTaken,
        Some(SqlErr::ForeignKeyConstraintViolation(_)) => ShowError::UnknownReference,
        _ => error.into(),
    })
}

async fn set_tags(
    db: &impl ConnectionTrait,
    show_id: i32,
    tag_ids: &[i32],
) -> Result<(), ShowError> {
    show_tags::Entity::delete_many()
        .filter(show_tags::Column::ShowId.eq(show_id))
        .exec(db)
        .await?;
    for tag_id in unique(tag_ids) {
        show_tags::ActiveModel {
            show_id: Set(show_id),
            tag_id: Set(tag_id),
        }
        .insert(db)
        .await
        .map_err(|error| match error.sql_err() {
            Some(SqlErr::ForeignKeyConstraintViolation(_)) => ShowError::UnknownReference,
            _ => error.into(),
        })?;
    }
    Ok(())
}

/// The quality profile a show with no profile choice starts with: the
/// seeded default show profile (`Any` of the `show` kind), else the first
/// show profile by name.
async fn default_show_profile_id(db: &impl ConnectionTrait) -> Result<i32, ShowError> {
    let profiles = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::MediaKind.eq("show"))
        .order_by_asc(quality_profiles::Column::Name)
        .order_by_asc(quality_profiles::Column::Id)
        .all(db)
        .await?;
    profiles
        .iter()
        .find(|profile| profile.name == "Any")
        .or_else(|| profiles.first())
        .map(|profile| profile.id)
        .ok_or_else(|| {
            ShowError::Db(DbErr::Custom(
                "no show quality profile exists to attach to a new show".into(),
            ))
        })
}

async fn add_profile_in(
    db: &impl ConnectionTrait,
    show_id: i32,
    quality_profile_id: i32,
) -> Result<show_profiles::Model, ShowError> {
    if shows::Entity::find_by_id(show_id).one(db).await?.is_none() {
        return Err(ShowError::NotFound);
    }
    insert_profile(db, show_id, quality_profile_id, false).await
}

/// Attaches a quality profile to a show as a non-primary profile and returns
/// its `show_profiles` row.
pub async fn add_profile_link(
    db: &DatabaseConnection,
    show_id: i32,
    quality_profile_id: i32,
) -> Result<show_profiles::Model, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    let link = add_profile_in(&txn, show_id, quality_profile_id).await?;
    txn.commit().await?;
    Ok(link)
}

/// Attaches a quality profile to a show as a non-primary profile.
pub async fn add_profile(
    db: &DatabaseConnection,
    show_id: i32,
    quality_profile_id: i32,
) -> Result<shows::Model, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    add_profile_in(&txn, show_id, quality_profile_id).await?;
    let show = find(&txn, show_id).await?.ok_or(ShowError::NotFound)?;
    txn.commit().await?;
    Ok(show)
}

/// Attaches a quality profile from a named compatibility address to a show
/// as a non-primary profile, after checking inside the transaction that the
/// show still has none of the address's profiles. Returns
/// [`ShowError::ProfileTaken`] when any of them is already attached or the
/// requested one is.
pub async fn attach_address_profile(
    db: &DatabaseConnection,
    show_id: i32,
    quality_profile_id: i32,
    address_profile_ids: &[i32],
) -> Result<shows::Model, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    if shows::Entity::find_by_id(show_id)
        .one(&txn)
        .await?
        .is_none()
    {
        return Err(ShowError::NotFound);
    }
    let profiles = show_profiles::Entity::find()
        .filter(show_profiles::Column::ShowId.eq(show_id))
        .all(&txn)
        .await?;
    if profiles
        .iter()
        .any(|profile| address_profile_ids.contains(&profile.quality_profile_id))
    {
        return Err(ShowError::ProfileTaken);
    }
    insert_profile(&txn, show_id, quality_profile_id, false).await?;
    let show = find(&txn, show_id).await?.ok_or(ShowError::NotFound)?;
    txn.commit().await?;
    Ok(show)
}

/// Detaches a profile. Its episode files stay as unmanaged files and its
/// finished downloads keep their rows with `show_profile_id` null (the
/// schema's `ON DELETE SET NULL`). The primary profile cannot go while
/// another exists, and the last one never. Refused while a download outside
/// the final states references the profile.
pub async fn remove_profile(
    db: &DatabaseConnection,
    show_id: i32,
    show_profile_id: i32,
) -> Result<shows::Model, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    let profiles = show_profiles::Entity::find()
        .filter(show_profiles::Column::ShowId.eq(show_id))
        .all(&txn)
        .await?;
    let target = profiles
        .iter()
        .find(|profile| profile.id == show_profile_id)
        .ok_or(ShowError::NotFound)?;
    if profiles.len() == 1 {
        return Err(ShowError::LastProfile);
    }
    if target.is_primary {
        return Err(ShowError::PrimaryProfile);
    }
    let active = crate::downloads::list_active_for_show_profile(&txn, show_profile_id).await?;
    if !active.is_empty() {
        return Err(ShowError::ActiveDownloads(active));
    }
    show_profiles::Entity::delete_by_id(show_profile_id)
        .exec(&txn)
        .await?;
    let show = find(&txn, show_id).await?.ok_or(ShowError::NotFound)?;
    txn.commit().await?;
    Ok(show)
}

/// The editable parts of a show. `None` keeps the stored value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Patch {
    pub monitored: Option<bool>,
    /// `standard`, `daily` or `anime`.
    pub series_type: Option<String>,
    pub season_folder: Option<bool>,
    pub monitor_new_items: Option<String>,
    /// Replaces the whole tag set.
    pub tags: Option<Vec<i32>>,
    /// A `show_profiles` id of this show.
    pub primary_profile_id: Option<i32>,
}

/// Changes the editable parts of a show.
pub async fn update(
    db: &DatabaseConnection,
    id: i32,
    patch: Patch,
) -> Result<shows::Model, ShowError> {
    update_with_seasons(db, id, patch, &[]).await
}

/// Changes the editable parts of a show and the monitored flags of the
/// given seasons in one transaction: either everything is stored or
/// nothing is. Each season flag cascades to its episodes. Returns
/// `NotFound` when the show or any listed season is missing (the
/// transaction is rolled back either way).
pub async fn update_with_seasons(
    db: &DatabaseConnection,
    id: i32,
    patch: Patch,
    seasons: &[(i32, bool)],
) -> Result<shows::Model, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    let show = update_with_seasons_in(&txn, id, &patch, seasons).await?;
    txn.commit().await?;
    Ok(show)
}

/// The body of [`update_with_seasons`] on an existing transaction, so
/// callers can run it for many shows inside one larger transaction. The
/// caller commits or rolls back.
async fn update_with_seasons_in(
    txn: &sea_orm::DatabaseTransaction,
    id: i32,
    patch: &Patch,
    seasons: &[(i32, bool)],
) -> Result<shows::Model, ShowError> {
    let current = shows::Entity::find_by_id(id)
        .one(txn)
        .await?
        .ok_or(ShowError::NotFound)?;
    let mut show: shows::ActiveModel = current.into();
    if let Some(monitored) = patch.monitored {
        show.monitored = Set(monitored);
    }
    if let Some(season_folder) = patch.season_folder {
        show.season_folder = Set(season_folder);
    }
    if let Some(series_type) = &patch.series_type {
        show.series_type = Set(series_type.clone());
    }
    if let Some(monitor_new_items) = &patch.monitor_new_items {
        show.monitor_new_items = Set(monitor_new_items.clone());
    }
    show.updated_at = Set(crate::now());
    let show = show.update(txn).await?;
    if let Some(tags) = &patch.tags {
        set_tags(txn, id, tags).await?;
    }
    if let Some(profile_id) = patch.primary_profile_id {
        let profiles = show_profiles::Entity::find()
            .filter(show_profiles::Column::ShowId.eq(id))
            .all(txn)
            .await?;
        if !profiles.iter().any(|p| p.id == profile_id) {
            return Err(ShowError::UnknownReference);
        }
        make_primary(txn, id, profile_id).await?;
    }
    for &(season_number, monitored) in seasons {
        set_season_monitored_in(txn, id, season_number, monitored)
            .await?
            .ok_or(ShowError::NotFound)?;
    }
    Ok(show)
}

/// Makes the profile attachment `profile_id` of show `id` the primary one.
/// At most one primary row can exist, so the old one is cleared first.
async fn make_primary(
    txn: &sea_orm::DatabaseTransaction,
    id: i32,
    profile_id: i32,
) -> Result<(), ShowError> {
    show_profiles::Entity::update_many()
        .col_expr(show_profiles::Column::IsPrimary, false.into())
        .filter(show_profiles::Column::ShowId.eq(id))
        .exec(txn)
        .await?;
    show_profiles::Entity::update_many()
        .col_expr(show_profiles::Column::IsPrimary, true.into())
        .filter(show_profiles::Column::Id.eq(profile_id))
        .exec(txn)
        .await?;
    Ok(())
}

/// The editable parts of many shows at once. `None` and empty tag lists
/// keep the stored value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkPatch {
    pub monitored: Option<bool>,
    pub season_folder: Option<bool>,
    pub monitor_new_items: Option<String>,
    /// Replaces the whole tag set when set, as [`Patch::tags`] does.
    pub tags: Option<Vec<i32>>,
    /// Tag ids added to every show's tag set.
    pub add_tags: Vec<i32>,
    /// Tag ids removed from every show's tag set. An id in both lists is
    /// removed (the caller validates that the lists hold existing tag ids).
    pub remove_tags: Vec<i32>,
    /// A `quality_profiles` id made the primary profile of every show,
    /// attached first when the show does not have it yet. With
    /// `keep_primary_profile` the profile is attached as non-primary instead
    /// and the current primary stays.
    pub quality_profile_id: Option<i32>,
    /// Attach `quality_profile_id` without changing which profile is primary.
    pub keep_primary_profile: bool,
    /// `standard`, `daily` or `anime`, set on every show.
    pub series_type: Option<String>,
}

/// Applies `patch` to every show in `ids` in one transaction, then sets the
/// monitored flag of each `(season_number, monitored)` pair on every show
/// that has that season (a repeated season number keeps its last flag).
/// Either every show changes or none does. Returns the changed shows in
/// `ids` order. `NotFound` when a show is missing.
pub async fn bulk_update(
    db: &DatabaseConnection,
    ids: &[i32],
    patch: &BulkPatch,
    seasons: &[(i32, bool)],
) -> Result<Vec<shows::Model>, ShowError> {
    let flags: Vec<(i32, bool)> = {
        let mut seen: Vec<(i32, bool)> = Vec::new();
        for &(season_number, monitored) in seasons {
            if let Some(entry) = seen.iter_mut().find(|entry| entry.0 == season_number) {
                entry.1 = monitored;
            } else {
                seen.push((season_number, monitored));
            }
        }
        seen
    };
    let txn = crate::begin_immediate(db).await?;
    let mut updated = Vec::with_capacity(ids.len());
    for &id in ids {
        let current = shows::Entity::find_by_id(id)
            .one(&txn)
            .await?
            .ok_or(ShowError::NotFound)?;
        let mut show: shows::ActiveModel = current.into();
        if let Some(monitored) = patch.monitored {
            show.monitored = Set(monitored);
        }
        if let Some(season_folder) = patch.season_folder {
            show.season_folder = Set(season_folder);
        }
        if let Some(series_type) = &patch.series_type {
            show.series_type = Set(series_type.clone());
        }
        if let Some(monitor_new_items) = &patch.monitor_new_items {
            show.monitor_new_items = Set(monitor_new_items.clone());
        }
        show.updated_at = Set(crate::now());
        updated.push(show.update(&txn).await?);
        if let Some(tags) = &patch.tags {
            set_tags(&txn, id, tags).await?;
        } else if !patch.add_tags.is_empty() || !patch.remove_tags.is_empty() {
            let mut kept = tag_ids_of_in(&txn, id).await?;
            kept.retain(|tag| !patch.remove_tags.contains(tag));
            for tag in &patch.add_tags {
                if !patch.remove_tags.contains(tag) && !kept.contains(tag) {
                    kept.push(*tag);
                }
            }
            set_tags(&txn, id, &kept).await?;
        }
        if let Some(quality_profile_id) = patch.quality_profile_id {
            let existing = show_profiles::Entity::find()
                .filter(show_profiles::Column::ShowId.eq(id))
                .filter(show_profiles::Column::QualityProfileId.eq(quality_profile_id))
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
                        show_profiles::Entity::update_many()
                            .col_expr(show_profiles::Column::IsPrimary, false.into())
                            .filter(show_profiles::Column::ShowId.eq(id))
                            .exec(&txn)
                            .await?;
                        insert_profile(&txn, id, quality_profile_id, true).await?;
                    }
                }
            }
        }
        for &(season_number, monitored) in &flags {
            set_season_monitored_in(&txn, id, season_number, monitored).await?;
        }
    }
    txn.commit().await?;
    Ok(updated)
}

/// One series entry of a season pass change: the patch applied to that
/// series and the monitored flags of its listed seasons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeasonPassPatch {
    pub id: i32,
    pub patch: Patch,
    pub seasons: Vec<(i32, bool)>,
}

/// Applies every entry in one transaction: either every series changes or
/// none does. Each season flag cascades to its episodes. Returns the
/// changed shows in entry order. `NotFound` when a show or any listed
/// season is missing (the transaction is rolled back either way).
pub async fn bulk_update_with_seasons(
    db: &DatabaseConnection,
    entries: &[SeasonPassPatch],
) -> Result<Vec<shows::Model>, ShowError> {
    let txn = crate::begin_immediate(db).await?;
    let mut updated = Vec::with_capacity(entries.len());
    for entry in entries {
        updated.push(update_with_seasons_in(&txn, entry.id, &entry.patch, &entry.seasons).await?);
    }
    txn.commit().await?;
    Ok(updated)
}

async fn tag_ids_of_in(
    txn: &sea_orm::DatabaseTransaction,
    show_id: i32,
) -> Result<Vec<i32>, ShowError> {
    Ok(show_tags::Entity::find()
        .filter(show_tags::Column::ShowId.eq(show_id))
        .order_by_asc(show_tags::Column::TagId)
        .all(txn)
        .await?
        .into_iter()
        .map(|link| link.tag_id)
        .collect())
}

/// Deletes the show row; seasons, episodes, files, downloads and their links
/// go with it through `ON DELETE CASCADE`.
pub async fn delete(db: &impl ConnectionTrait, id: i32) -> Result<(), ShowError> {
    if shows::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        == 0
    {
        return Err(ShowError::NotFound);
    }
    Ok(())
}

/// Every show that is still airing, by sort title then id.
pub async fn list_continuing(db: &DatabaseConnection) -> Result<Vec<shows::Model>, DbErr> {
    shows::Entity::find()
        .filter(shows::Column::Status.eq("continuing"))
        .order_by_asc(shows::Column::SortTitle)
        .order_by_asc(shows::Column::Id)
        .all(db)
        .await
}

/// Fetches the show again from its numbering provider (`metadata_provider`)
/// and stores the new metadata. The caller passes that one provider, never
/// the fallback chain: another provider could number the same show
/// differently, and renumbering episodes would detach their files
/// (docs/03-domain-model.md, "Metadata provider and numbering"). Provider
/// ids the answer does not carry stay stored instead of being erased.
/// Monitoring flags of stored seasons and episodes stay. An episode the
/// provider dropped is deleted, unless it has a file or an active download:
/// then it is only unmonitored.
pub async fn refresh(
    db: &DatabaseConnection,
    provider: &dyn TvMetadataProvider,
    id: i32,
) -> Result<shows::Model, ShowError> {
    let initial = find(db, id).await?.ok_or(ShowError::NotFound)?;
    let mut meta = match initial.metadata_provider.as_str() {
        "tvdb" => {
            Metadata::fetch_by_tvdb_id(provider, initial.tvdb_id.ok_or(ShowError::NoNumberingId)?)
                .await?
        }
        "tmdb" => {
            Metadata::fetch(provider, initial.tmdb_id.ok_or(ShowError::NoNumberingId)?).await?
        }
        _ => return Err(ShowError::NoNumberingId),
    };

    let aliases = clean_aliases(std::mem::take(&mut meta.alternative_titles));
    let txn = crate::begin_immediate(db).await?;
    let current = shows::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or(ShowError::NotFound)?;
    let now = crate::now();
    let monitor_all = current.monitor_new_items == "all";
    let mut season_flags: HashMap<i32, bool> = seasons::Entity::find()
        .filter(seasons::Column::ShowId.eq(id))
        .all(&txn)
        .await?
        .into_iter()
        .map(|season| (season.season_number, season.monitored))
        .collect();
    let mut stored: HashMap<(i32, i32), episodes::Model> = episodes::Entity::find()
        .filter(episodes::Column::ShowId.eq(id))
        .all(&txn)
        .await?
        .into_iter()
        .map(|episode| ((episode.season_number, episode.episode_number), episode))
        .collect();

    // `episodes.tmdb_id` is unique and the provider may renumber episodes, so
    // clear the stored ids first. The loop below sets the current ones.
    episodes::Entity::update_many()
        .col_expr(episodes::Column::TmdbId, Expr::value(Option::<i32>::None))
        .filter(episodes::Column::ShowId.eq(id))
        .exec(&txn)
        .await?;
    episodes::Entity::update_many()
        .col_expr(episodes::Column::TvdbId, Expr::value(Option::<i32>::None))
        .filter(episodes::Column::ShowId.eq(id))
        .exec(&txn)
        .await?;

    // The provider ids the answer itself assigns, to any episode. A
    // stored id is kept only when the answer omits it outright: keeping
    // an id the answer gave to another episode would either mislabel
    // this row or break the unique index when that episode is stored.
    let claimed_tmdb: std::collections::HashSet<i32> = meta
        .seasons
        .iter()
        .flat_map(|season| &season.episodes)
        .map(|episode| episode.tmdb_id)
        .filter(|value| *value != 0)
        .collect();
    let claimed_tvdb: std::collections::HashSet<i32> = meta
        .seasons
        .iter()
        .flat_map(|season| &season.episodes)
        .filter_map(|episode| episode.tvdb_id)
        .collect();

    for season in &meta.seasons {
        let season_monitored = match season_flags.get(&season.season_number) {
            Some(monitored) => *monitored,
            None => {
                let monitored =
                    new_season_monitored(&current.monitor_new_items, season.season_number);
                seasons::ActiveModel {
                    show_id: Set(id),
                    season_number: Set(season.season_number),
                    monitored: Set(monitored),
                }
                .insert(&txn)
                .await?;
                season_flags.insert(season.season_number, monitored);
                monitored
            }
        };
        for episode in &season.episodes {
            match stored.remove(&(season.season_number, episode.episode_number)) {
                Some(row) => {
                    let (kept_tmdb, kept_tvdb) = (row.tmdb_id, row.tvdb_id);
                    let mut row: episodes::ActiveModel = row.into();
                    row.title = Set(episode.title.clone());
                    row.overview = Set(episode.overview.clone());
                    row.absolute_number = Set(episode.absolute_number);
                    row.air_date = Set(episode.air_date.clone());
                    row.air_date_utc = Set(episode.air_date_utc.clone());
                    row.runtime = Set(episode.runtime);
                    row.tmdb_id = Set(if episode.tmdb_id == 0 {
                        kept_tmdb.filter(|value| !claimed_tmdb.contains(value))
                    } else {
                        Some(episode.tmdb_id)
                    });
                    row.tvdb_id = Set(episode
                        .tvdb_id
                        .or_else(|| kept_tvdb.filter(|value| !claimed_tvdb.contains(value))));
                    row.updated_at = Set(now.clone());
                    row.update(&txn).await?;
                }
                None => {
                    let monitored = monitor_all && season_monitored;
                    new_episode(id, season.season_number, episode, monitored, &now)
                        .insert(&txn)
                        .await?;
                }
            }
        }
    }

    // What is left in `stored` is gone from the provider.
    let active_downloads = Query::select()
        .column(downloads::Column::Id)
        .from(downloads::Entity)
        .and_where(downloads::Column::State.is_not_in(FINAL_STATES.iter().copied()))
        .to_owned();
    let gone: Vec<(i32, Option<i32>, Option<i32>)> = stored
        .values()
        .map(|episode| (episode.id, episode.tmdb_id, episode.tvdb_id))
        .collect();
    for (episode_id, kept_tmdb, kept_tvdb) in gone {
        let has_file = episode_file_episodes::Entity::find()
            .filter(episode_file_episodes::Column::EpisodeId.eq(episode_id))
            .one(&txn)
            .await?
            .is_some();
        let has_download = download_episodes::Entity::find()
            .filter(download_episodes::Column::EpisodeId.eq(episode_id))
            .filter(download_episodes::Column::DownloadId.in_subquery(active_downloads.clone()))
            .one(&txn)
            .await?
            .is_some();
        if has_file || has_download {
            // The row stays for its file or download, so its provider
            // ids stay too (cleared above, restored here) unless the
            // answer assigned them to another episode.
            episodes::ActiveModel {
                id: Set(episode_id),
                tmdb_id: Set(kept_tmdb.filter(|value| !claimed_tmdb.contains(value))),
                tvdb_id: Set(kept_tvdb.filter(|value| !claimed_tvdb.contains(value))),
                monitored: Set(false),
                updated_at: Set(now.clone()),
                ..Default::default()
            }
            .update(&txn)
            .await?;
        } else {
            // Finished downloads still link the episode; drop the links first.
            download_episodes::Entity::delete_many()
                .filter(download_episodes::Column::EpisodeId.eq(episode_id))
                .exec(&txn)
                .await?;
            episodes::Entity::delete_by_id(episode_id)
                .exec(&txn)
                .await?;
        }
    }

    let listed_seasons: std::collections::HashSet<i32> = meta
        .seasons
        .iter()
        .map(|season| season.season_number)
        .collect();
    for season_number in season_flags.keys().copied().collect::<Vec<_>>() {
        if listed_seasons.contains(&season_number) {
            continue;
        }
        let has_episode = episodes::Entity::find()
            .filter(episodes::Column::ShowId.eq(id))
            .filter(episodes::Column::SeasonNumber.eq(season_number))
            .one(&txn)
            .await?
            .is_some();
        if !has_episode {
            seasons::Entity::delete_by_id((id, season_number))
                .exec(&txn)
                .await?;
        }
    }

    let (kept_tvdb, kept_tmdb, kept_imdb, kept_language) = (
        current.tvdb_id,
        current.tmdb_id,
        current.imdb_id.clone(),
        current.original_language.clone(),
    );
    let mut show: shows::ActiveModel = current.into();
    show.title = Set(meta.title);
    show.original_title = Set(meta.original_title);
    show.original_language = Set(meta.original_language.or(kept_language));
    show.sort_title = Set(meta.sort_title);
    show.year = Set(meta.year);
    show.overview = Set(meta.overview);
    show.runtime = Set(meta.runtime);
    show.status = Set(meta.status);
    show.network = Set(meta.network);
    show.poster_path = Set(meta.poster_path);
    show.tvdb_id = Set(meta.tvdb_id.or(kept_tvdb));
    show.tmdb_id = Set((meta.tmdb_id != 0).then_some(meta.tmdb_id).or(kept_tmdb));
    show.imdb_id = Set(meta.imdb_id.or(kept_imdb));
    show.refreshed_at = Set(Some(now.clone()));
    show.updated_at = Set(now);
    let show = show.update(&txn).await?;
    show_aliases::Entity::delete_many()
        .filter(show_aliases::Column::ShowId.eq(id))
        .filter(show_aliases::Column::Source.eq("metadata"))
        .exec(&txn)
        .await?;
    insert_alias_rows(&txn, id, &aliases, "metadata").await?;
    txn.commit().await?;
    Ok(show)
}

/// Stores the root folder and folder name of a show after its folder moved.
/// Re-checks the target folder name inside the write transaction and answers
/// [`ShowError::FolderTaken`] when another title took it meanwhile.
pub async fn set_location(
    db: &DatabaseConnection,
    id: i32,
    root_folder_id: i32,
    folder_name: &str,
) -> Result<(), ShowError> {
    let txn = crate::begin_immediate(db).await?;
    if folder_taken(&txn, root_folder_id, folder_name, Some(id)).await? {
        txn.rollback().await?;
        return Err(ShowError::FolderTaken);
    }
    let updated = shows::Entity::update_many()
        .col_expr(shows::Column::RootFolderId, Expr::value(root_folder_id))
        .col_expr(
            shows::Column::FolderName,
            Expr::value(folder_name.to_owned()),
        )
        .col_expr(shows::Column::UpdatedAt, Expr::value(crate::now()))
        .filter(shows::Column::Id.eq(id))
        .exec(&txn)
        .await?;
    if updated.rows_affected == 0 {
        txn.rollback().await?;
        return Err(ShowError::NotFound);
    }
    txn.commit().await?;
    Ok(())
}

/// Stores the new path of an episode file after it was renamed or moved
/// inside the show folder.
pub async fn set_file_relative_path(
    db: &DatabaseConnection,
    file_id: i32,
    relative_path: &str,
) -> Result<(), DbErr> {
    episode_files::Entity::update_many()
        .col_expr(
            episode_files::Column::RelativePath,
            Expr::value(relative_path.to_owned()),
        )
        .filter(episode_files::Column::Id.eq(file_id))
        .exec(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{downloads, movies, root_folders};
    use crate::testing::temp_db;
    use unseenarr_core::metadata::{
        EpisodeDetails, MetadataError, SeasonDetails, ShowDetails, ShowSummary, TvMetadataProvider,
    };

    struct RefreshProvider;

    #[async_trait::async_trait]
    impl TvMetadataProvider for RefreshProvider {
        async fn search_shows(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
            Ok(Vec::new())
        }

        async fn find_shows_by_imdb_id(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
            Ok(Vec::new())
        }

        async fn find_shows_by_tvdb_id(&self, _: i32) -> Result<Vec<ShowSummary>, MetadataError> {
            Ok(Vec::new())
        }

        async fn show_details(&self, _: i32) -> Result<ShowDetails, MetadataError> {
            Ok(ShowDetails {
                summary: ShowSummary {
                    tmdb_id: 10,
                    tvdb_id: None,
                    title: "alpha".into(),
                    original_title: "alpha".into(),
                    original_language: None,
                    overview: String::new(),
                    first_air_date: Some("2020-01-01".into()),
                    poster_path: None,
                    genres: Vec::new(),
                },
                tvdb_id: None,
                imdb_id: None,
                status: "Ended".into(),
                runtime_minutes: None,
                network: None,
                genres: Vec::new(),
                keywords: Vec::new(),
                alternative_titles: Vec::new(),
                seasons: Vec::new(),
            })
        }

        async fn season(&self, _: i32, _: i32) -> Result<SeasonDetails, MetadataError> {
            Ok(SeasonDetails {
                season_number: 1,
                episodes: Vec::<EpisodeDetails>::new(),
            })
        }
    }

    /// episode differently per path, so a test can tell which provider's
    /// numbering a refresh stored.
    struct NumberingProvider {
        calls: std::sync::Mutex<Vec<&'static str>>,
    }

    impl NumberingProvider {
        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }

        fn note(&self, call: &'static str) {
            self.calls.lock().unwrap().push(call);
        }

        fn details() -> ShowDetails {
            ShowDetails {
                summary: ShowSummary {
                    tmdb_id: 10,
                    tvdb_id: None,
                    title: "alpha".into(),
                    original_title: "alpha".into(),
                    original_language: None,
                    overview: String::new(),
                    first_air_date: Some("2020-01-01".into()),
                    poster_path: None,
                    genres: Vec::new(),
                },
                tvdb_id: None,
                imdb_id: None,
                status: "Ended".into(),
                runtime_minutes: None,
                network: None,
                genres: Vec::new(),
                keywords: Vec::new(),
                alternative_titles: Vec::new(),
                seasons: vec![unseenarr_core::metadata::SeasonSummary {
                    season_number: 1,
                    title: "Season 1".into(),
                    overview: String::new(),
                    air_date: None,
                    poster_path: None,
                    episode_count: 1,
                }],
            }
        }

        fn season(title: &str, tvdb_id: Option<i32>, tmdb_id: i32) -> SeasonDetails {
            SeasonDetails {
                season_number: 1,
                episodes: vec![EpisodeDetails {
                    tmdb_id,
                    tvdb_id,
                    absolute_number: None,
                    episode_number: 1,
                    title: title.into(),
                    overview: String::new(),
                    air_date: Some("2020-01-02".into()),
                    runtime_minutes: None,
                }],
            }
        }
    }

    #[async_trait::async_trait]
    impl TvMetadataProvider for NumberingProvider {
        async fn search_shows(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
            self.note("search_shows");
            Ok(Vec::new())
        }

        async fn find_shows_by_imdb_id(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
            self.note("find_shows_by_imdb_id");
            Ok(Vec::new())
        }

        async fn find_shows_by_tvdb_id(&self, _: i32) -> Result<Vec<ShowSummary>, MetadataError> {
            self.note("find_shows_by_tvdb_id");
            Ok(Vec::new())
        }

        async fn show_details(&self, _: i32) -> Result<ShowDetails, MetadataError> {
            self.note("show_details");
            Ok(Self::details())
        }

        async fn season(&self, _: i32, _: i32) -> Result<SeasonDetails, MetadataError> {
            self.note("season");
            Ok(Self::season("tmdb episode", None, 101))
        }

        async fn show_details_by_tvdb_id(&self, _: i32) -> Result<ShowDetails, MetadataError> {
            self.note("show_details_by_tvdb_id");
            // Like the TVDB client, this answer names no TMDB ids: the
            // show summary's is 0 and its episodes carry none.
            let mut details = Self::details();
            details.summary.tmdb_id = 0;
            Ok(details)
        }

        async fn season_by_tvdb_id(&self, _: i32, _: i32) -> Result<SeasonDetails, MetadataError> {
            self.note("season_by_tvdb_id");
            Ok(Self::season("tvdb episode", Some(201), 0))
        }
    }

    /// A TMDB answer where episode 1 carries no TMDB id and episode 2
    /// carries the id episode 1 used to have (the provider renumbered
    /// the season), so keeping episode 1's old id would collide with
    /// episode 2's.
    struct ClaimingProvider;

    #[async_trait::async_trait]
    impl TvMetadataProvider for ClaimingProvider {
        async fn search_shows(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
            Ok(Vec::new())
        }

        async fn find_shows_by_imdb_id(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
            Ok(Vec::new())
        }

        async fn find_shows_by_tvdb_id(&self, _: i32) -> Result<Vec<ShowSummary>, MetadataError> {
            Ok(Vec::new())
        }

        async fn show_details(&self, _: i32) -> Result<ShowDetails, MetadataError> {
            Ok(NumberingProvider::details())
        }

        async fn season(&self, _: i32, _: i32) -> Result<SeasonDetails, MetadataError> {
            Ok(SeasonDetails {
                season_number: 1,
                episodes: vec![
                    EpisodeDetails {
                        tmdb_id: 0,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        episode_number: 1,
                        title: "renumbered first".into(),
                        overview: String::new(),
                        air_date: Some("2020-01-02".into()),
                        runtime_minutes: None,
                    },
                    EpisodeDetails {
                        tmdb_id: 101,
                        tvdb_id: Some(201),
                        absolute_number: Some(2),
                        episode_number: 2,
                        title: "renumbered second".into(),
                        overview: String::new(),
                        air_date: Some("2020-01-03".into()),
                        runtime_minutes: None,
                    },
                ],
            })
        }
    }

    const NOW: &str = "2026-11-24T10:00:00.000Z";

    async fn root_folder(db: &DatabaseConnection) -> i32 {
        root_folders::ActiveModel {
            path: Set("/shows".into()),
            created_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn show(
        db: &DatabaseConnection,
        tvdb: Option<i32>,
        tmdb: Option<i32>,
        sort_title: &str,
        root: i32,
    ) -> i32 {
        shows::ActiveModel {
            tvdb_id: Set(tvdb),
            tmdb_id: Set(tmdb),
            metadata_provider: Set(if tvdb.is_some() { "tvdb" } else { "tmdb" }.into()),
            title: Set(sort_title.into()),
            sort_title: Set(sort_title.into()),
            year: Set(2020),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            folder_name: Set(format!("{sort_title} (2020)")),
            monitored: Set(true),
            root_folder_id: Set(root),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn show_with_provider(
        db: &DatabaseConnection,
        provider: &str,
        tvdb: Option<i32>,
        tmdb: Option<i32>,
        root: i32,
    ) -> i32 {
        shows::ActiveModel {
            tvdb_id: Set(tvdb),
            tmdb_id: Set(tmdb),
            metadata_provider: Set(provider.into()),
            title: Set("alpha".into()),
            sort_title: Set("alpha".into()),
            year: Set(2020),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            folder_name: Set("alpha (2020)".into()),
            monitored: Set(true),
            root_folder_id: Set(root),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn season(db: &DatabaseConnection, show_id: i32, number: i32, monitored: bool) {
        seasons::ActiveModel {
            show_id: Set(show_id),
            season_number: Set(number),
            monitored: Set(monitored),
        }
        .insert(db)
        .await
        .unwrap();
    }

    async fn episode(
        db: &DatabaseConnection,
        show_id: i32,
        season: i32,
        number: i32,
        monitored: bool,
    ) -> i32 {
        episodes::ActiveModel {
            show_id: Set(show_id),
            season_number: Set(season),
            episode_number: Set(number),
            title: Set(format!("S{season:02}E{number:02}")),
            monitored: Set(monitored),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn file(db: &DatabaseConnection, show_id: i32, path: &str) -> i32 {
        episode_files::ActiveModel {
            show_id: Set(show_id),
            relative_path: Set(path.into()),
            size: Set(1_000),
            quality_id: Set(7),
            added_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn link_file(db: &DatabaseConnection, file_id: i32, episode_id: i32) {
        episode_file_episodes::ActiveModel {
            episode_file_id: Set(file_id),
            episode_id: Set(episode_id),
        }
        .insert(db)
        .await
        .unwrap();
    }

    async fn link_download(db: &DatabaseConnection, download_id: i32, episode_id: i32) {
        download_episodes::ActiveModel {
            download_id: Set(download_id),
            episode_id: Set(episode_id),
        }
        .insert(db)
        .await
        .unwrap();
    }

    /// `sea-orm` has no typed error for CHECK violations; SQLite words them like this.
    fn check_violation(error: &DbErr) -> bool {
        error.to_string().contains("CHECK constraint failed")
    }

    #[tokio::test]
    async fn finds_shows_by_provider_id_and_lists_by_sort_title() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let alpha = show(&db, Some(1), Some(10), "alpha", root).await;
        show(&db, None, Some(20), "zeta", root).await;

        assert_eq!(find(&db, alpha).await.unwrap().unwrap().id, alpha);
        assert_eq!(find_by_tvdb_id(&db, 1).await.unwrap().unwrap().id, alpha);
        assert!(find_by_tvdb_id(&db, 999).await.unwrap().is_none());
        assert_eq!(
            find_by_tmdb_id(&db, 20).await.unwrap().unwrap().sort_title,
            "zeta"
        );
        assert!(find_by_tmdb_id(&db, 999).await.unwrap().is_none());

        let listed = list(&db).await.unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|s| s.sort_title.clone())
                .collect::<Vec<_>>(),
            ["alpha", "zeta"]
        );
        let updated = set_monitored(&db, alpha, false).await.unwrap().unwrap();
        assert!(!updated.monitored);
        assert!(set_monitored(&db, 999, false).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn find_by_ids_loads_only_the_asked_shows_by_sort_title() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let zeta = show(&db, Some(1), Some(10), "zeta", root).await;
        let alpha = show(&db, Some(2), Some(20), "alpha", root).await;
        show(&db, Some(3), Some(30), "beta", root).await;

        let found = find_by_ids(&db, &[zeta, 9999, alpha]).await.unwrap();

        assert_eq!(
            found.iter().map(|show| show.id).collect::<Vec<_>>(),
            vec![alpha, zeta]
        );
        assert!(find_by_ids(&db, &[]).await.unwrap().is_empty());
    }

    async fn profile(db: &DatabaseConnection, name: &str) -> i32 {
        quality_profiles::ActiveModel {
            name: Set(name.into()),
            media_kind: Set("show".into()),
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

    async fn attach_profile(
        db: &DatabaseConnection,
        show_id: i32,
        quality_profile_id: i32,
        is_primary: bool,
    ) {
        show_profiles::ActiveModel {
            show_id: Set(show_id),
            quality_profile_id: Set(quality_profile_id),
            is_primary: Set(is_primary),
            created_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn bulk_update_changes_every_show_and_named_seasons_or_none() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let (any, hd) = (
            profile(&db, "Bulk Any").await,
            profile(&db, "Bulk HD").await,
        );
        let alpha = show(&db, Some(1), None, "alpha", root).await;
        let beta = show(&db, Some(2), None, "beta", root).await;
        attach_profile(&db, alpha, any, true).await;
        attach_profile(&db, beta, any, true).await;
        season(&db, alpha, 1, true).await;
        season(&db, alpha, 2, true).await;
        season(&db, beta, 1, true).await;
        let a1 = episode(&db, alpha, 1, 1, true).await;
        let a2 = episode(&db, alpha, 2, 1, true).await;
        let b1 = episode(&db, beta, 1, 1, true).await;
        let tag = crate::tags::create(&db, "kids".into()).await.unwrap();
        show_tags::ActiveModel {
            show_id: Set(alpha),
            tag_id: Set(tag.id),
        }
        .insert(&db)
        .await
        .unwrap();
        let ids = [alpha, beta];

        let changed = bulk_update(
            &db,
            &ids,
            &BulkPatch {
                monitored: Some(false),
                monitor_new_items: Some("none".into()),
                remove_tags: vec![tag.id],
                quality_profile_id: Some(hd),
                ..BulkPatch::default()
            },
            &[(1, false), (3, false)],
        )
        .await
        .unwrap();
        assert_eq!(changed.iter().map(|s| s.id).collect::<Vec<_>>(), ids);
        assert!(changed.iter().all(|s| !s.monitored));
        assert!(changed.iter().all(|s| s.monitor_new_items == "none"));
        assert!(tag_ids_of(&db, alpha).await.unwrap().is_empty());
        for show_id in ids {
            let links = profiles_of(&db, show_id).await.unwrap();
            assert_eq!(links.len(), 2);
            assert_eq!(links[0].quality_profile_id, hd);
            assert!(links[0].is_primary);
        }
        // Season 1 is off everywhere it exists (episodes cascade); season 3
        // exists nowhere and is skipped; alpha season 2 is untouched.
        let alpha_seasons = seasons_of(&db, alpha).await.unwrap();
        assert_eq!(
            alpha_seasons
                .iter()
                .map(|s| (s.season_number, s.monitored))
                .collect::<Vec<_>>(),
            [(1, false), (2, true)]
        );
        let by_id = episodes_by_ids(&db, &[a1, a2, b1]).await.unwrap();
        assert_eq!(
            by_id.iter().map(|e| e.monitored).collect::<Vec<_>>(),
            [false, true, false]
        );

        // One missing show rolls the whole change back.
        assert!(matches!(
            bulk_update(
                &db,
                &[alpha, 999],
                &BulkPatch {
                    monitored: Some(true),
                    ..BulkPatch::default()
                },
                &[],
            )
            .await,
            Err(ShowError::NotFound)
        ));
        assert!(!find(&db, alpha).await.unwrap().unwrap().monitored);
    }

    #[tokio::test]
    async fn bulk_update_with_seasons_changes_every_show_or_none() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let alpha = show(&db, Some(1), None, "alpha", root).await;
        let beta = show(&db, Some(2), None, "beta", root).await;
        season(&db, alpha, 1, true).await;
        season(&db, beta, 1, true).await;
        episode(&db, alpha, 1, 1, true).await;
        episode(&db, beta, 1, 1, true).await;

        let changed = bulk_update_with_seasons(
            &db,
            &[
                SeasonPassPatch {
                    id: alpha,
                    patch: Patch {
                        monitored: Some(false),
                        ..Patch::default()
                    },
                    seasons: vec![(1, false)],
                },
                SeasonPassPatch {
                    id: beta,
                    patch: Patch {
                        monitored: Some(false),
                        ..Patch::default()
                    },
                    seasons: vec![(1, false)],
                },
            ],
        )
        .await
        .unwrap();
        assert_eq!(
            changed.iter().map(|show| show.id).collect::<Vec<_>>(),
            [alpha, beta]
        );
        assert!(changed.iter().all(|show| !show.monitored));
        for show_id in [alpha, beta] {
            let seasons = seasons_of(&db, show_id).await.unwrap();
            assert_eq!(
                seasons
                    .iter()
                    .map(|season| season.monitored)
                    .collect::<Vec<_>>(),
                [false]
            );
            let episodes = episodes_of(&db, show_id).await.unwrap();
            assert_eq!(
                episodes
                    .iter()
                    .map(|episode| episode.monitored)
                    .collect::<Vec<_>>(),
                [false]
            );
        }

        // The second entry names a season beta does not have, so the
        // whole change rolls back and alpha keeps its stored flags.
        assert!(matches!(
            bulk_update_with_seasons(
                &db,
                &[
                    SeasonPassPatch {
                        id: alpha,
                        patch: Patch {
                            monitored: Some(true),
                            ..Patch::default()
                        },
                        seasons: vec![(1, true)],
                    },
                    SeasonPassPatch {
                        id: beta,
                        patch: Patch {
                            monitored: Some(true),
                            ..Patch::default()
                        },
                        seasons: vec![(99, true)],
                    },
                ],
            )
            .await,
            Err(ShowError::NotFound)
        ));
        assert!(!find(&db, alpha).await.unwrap().unwrap().monitored);
        let seasons = seasons_of(&db, alpha).await.unwrap();
        assert_eq!(
            seasons
                .iter()
                .map(|season| season.monitored)
                .collect::<Vec<_>>(),
            [false]
        );
        let episodes = episodes_of(&db, alpha).await.unwrap();
        assert_eq!(
            episodes
                .iter()
                .map(|episode| episode.monitored)
                .collect::<Vec<_>>(),
            [false]
        );
    }

    #[tokio::test]
    async fn season_monitoring_cascades_to_its_episodes() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show(&db, Some(1), None, "alpha", root).await;
        season(&db, id, 0, true).await;
        season(&db, id, 1, true).await;
        let e2 = episode(&db, id, 1, 2, true).await;
        let e1 = episode(&db, id, 1, 1, true).await;

        let seasons = seasons_of(&db, id).await.unwrap();
        assert_eq!(
            seasons.iter().map(|s| s.season_number).collect::<Vec<_>>(),
            [0, 1]
        );
        let all = episodes_of(&db, id).await.unwrap();
        assert_eq!(all.iter().map(|e| e.id).collect::<Vec<_>>(), [e1, e2]);
        let s1 = episodes_of_season(&db, id, 1).await.unwrap();
        assert_eq!(s1.len(), 2);
        assert!(episodes_of_season(&db, id, 0).await.unwrap().is_empty());

        let updated = set_season_monitored(&db, id, 1, false)
            .await
            .unwrap()
            .unwrap();
        assert!(!updated.monitored);
        let seasons = seasons_of(&db, id).await.unwrap();
        assert!(seasons[0].monitored);
        assert!(!seasons[1].monitored);
        // The season flag sets the flag of all its episodes.
        assert!(
            episodes_of(&db, id)
                .await
                .unwrap()
                .iter()
                .all(|episode| !episode.monitored)
        );
        assert!(
            set_season_monitored(&db, id, 9, false)
                .await
                .unwrap()
                .is_none()
        );

        // One episode can still be monitored on its own.
        let updated = set_episode_monitored(&db, e1, true).await.unwrap().unwrap();
        assert!(updated.monitored);
        assert!(!episodes_of(&db, id).await.unwrap()[1].monitored);
        assert!(
            set_episode_monitored(&db, 999, false)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn refresh_removes_empty_unlisted_seasons_and_keeps_seasons_with_files() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show(&db, None, Some(10), "alpha", root).await;
        season(&db, id, 1, true).await;
        season(&db, id, 2, true).await;
        let episode_id = episode(&db, id, 2, 1, true).await;
        let file_id = file(&db, id, "S02E01.mkv").await;
        link_file(&db, file_id, episode_id).await;

        refresh(&db, &RefreshProvider, id).await.unwrap();

        let seasons = seasons_of(&db, id).await.unwrap();
        assert_eq!(
            seasons
                .iter()
                .map(|season| season.season_number)
                .collect::<Vec<_>>(),
            [2]
        );
    }

    #[tokio::test]
    async fn refresh_asks_only_the_numbering_provider() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        // Numbered by TVDB, with a TMDB id stored beside it: the refresh
        // must not renumber it from TMDB.
        let tvdb_show = show_with_provider(&db, "tvdb", Some(5), Some(10), root).await;
        season(&db, tvdb_show, 1, true).await;
        let stored_episode = episode(&db, tvdb_show, 1, 1, true).await;
        // The episode's TMDB id and the show's IMDb id are stored, but
        // the TVDB answer carries neither kind of id.
        let row = episodes_by_ids(&db, &[stored_episode])
            .await
            .unwrap()
            .pop()
            .unwrap();
        let mut row: episodes::ActiveModel = row.into();
        row.tmdb_id = Set(Some(99));
        row.update(&db).await.unwrap();
        let row = find(&db, tvdb_show).await.unwrap().unwrap();
        let mut row: shows::ActiveModel = row.into();
        row.imdb_id = Set(Some("tt9".into()));
        row.update(&db).await.unwrap();
        let provider = NumberingProvider {
            calls: std::sync::Mutex::new(Vec::new()),
        };

        let refreshed = refresh(&db, &provider, tvdb_show).await.unwrap();

        assert_eq!(
            provider.calls(),
            ["show_details_by_tvdb_id", "season_by_tvdb_id"]
        );
        assert_eq!(refreshed.tvdb_id, Some(5));
        // Kept, not erased: the TVDB answer named no TMDB or IMDb id.
        assert_eq!(refreshed.tmdb_id, Some(10));
        assert_eq!(refreshed.imdb_id.as_deref(), Some("tt9"));
        let episodes = episodes_of(&db, tvdb_show).await.unwrap();
        assert_eq!(episodes.len(), 1);
        assert_eq!(episodes[0].id, stored_episode);
        assert_eq!(episodes[0].title, "tvdb episode");
        assert_eq!(episodes[0].tvdb_id, Some(201));
        assert_eq!(episodes[0].tmdb_id, Some(99));
    }

    #[tokio::test]
    async fn refresh_keeps_provider_ids_the_answer_omits() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        // Numbered by TMDB; its TVDB id and its episode's TVDB id are
        // stored, but the TMDB answer carries neither.
        let tmdb_show = show_with_provider(&db, "tmdb", Some(7), Some(10), root).await;
        season(&db, tmdb_show, 1, true).await;
        let stored_episode = episode(&db, tmdb_show, 1, 1, true).await;
        let row = episodes_by_ids(&db, &[stored_episode])
            .await
            .unwrap()
            .pop()
            .unwrap();
        let mut row: episodes::ActiveModel = row.into();
        row.tvdb_id = Set(Some(99));
        row.update(&db).await.unwrap();
        let provider = NumberingProvider {
            calls: std::sync::Mutex::new(Vec::new()),
        };

        let refreshed = refresh(&db, &provider, tmdb_show).await.unwrap();

        assert_eq!(provider.calls(), ["show_details", "season"]);
        assert_eq!(refreshed.tvdb_id, Some(7));
        assert_eq!(refreshed.tmdb_id, Some(10));
        let episodes = episodes_of(&db, tmdb_show).await.unwrap();
        assert_eq!(episodes[0].title, "tmdb episode");
        assert_eq!(episodes[0].tvdb_id, Some(99));
    }

    #[tokio::test]
    async fn refresh_keeps_the_stored_original_language_when_the_answer_has_none() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show_with_provider(&db, "tvdb", Some(5), Some(10), root).await;
        let row = find(&db, id).await.unwrap().unwrap();
        let mut row: shows::ActiveModel = row.into();
        row.original_language = Set(Some("ja".into()));
        row.update(&db).await.unwrap();
        let provider = NumberingProvider {
            calls: std::sync::Mutex::new(Vec::new()),
        };

        let refreshed = refresh(&db, &provider, id).await.unwrap();

        assert_eq!(refreshed.original_language.as_deref(), Some("ja"));
        assert_eq!(
            provider.calls(),
            ["show_details_by_tvdb_id", "season_by_tvdb_id"]
        );
    }

    #[tokio::test]
    async fn refresh_without_an_id_for_the_numbering_provider_fails() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let provider = NumberingProvider {
            calls: std::sync::Mutex::new(Vec::new()),
        };
        let no_tvdb = show_with_provider(&db, "tvdb", None, Some(10), root).await;
        let no_tmdb = show_with_provider(&db, "tmdb", Some(5), None, root).await;

        assert!(matches!(
            refresh(&db, &provider, no_tvdb).await,
            Err(ShowError::NoNumberingId)
        ));
        assert!(matches!(
            refresh(&db, &provider, no_tmdb).await,
            Err(ShowError::NoNumberingId)
        ));
        assert!(provider.calls().is_empty());
    }

    #[tokio::test]
    async fn refresh_keeps_the_ids_of_a_dropped_episode_its_file_keeps() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        // Numbered by TMDB. The refresh provider lists no seasons, so
        // it drops this episode; its file keeps the row (unmonitored).
        let id = show(&db, None, Some(10), "alpha", root).await;
        season(&db, id, 1, true).await;
        let episode_id = episode(&db, id, 1, 1, true).await;
        let row = episodes_by_ids(&db, &[episode_id])
            .await
            .unwrap()
            .pop()
            .unwrap();
        let mut row: episodes::ActiveModel = row.into();
        row.tmdb_id = Set(Some(101));
        row.tvdb_id = Set(Some(99));
        row.update(&db).await.unwrap();
        let row = find(&db, id).await.unwrap().unwrap();
        let mut row: shows::ActiveModel = row.into();
        row.tvdb_id = Set(Some(7));
        row.imdb_id = Set(Some("tt9".into()));
        row.update(&db).await.unwrap();
        let file_id = file(&db, id, "S01E01.mkv").await;
        link_file(&db, file_id, episode_id).await;

        let refreshed = refresh(&db, &RefreshProvider, id).await.unwrap();

        assert_eq!(refreshed.tvdb_id, Some(7));
        assert_eq!(refreshed.imdb_id.as_deref(), Some("tt9"));
        let episodes = episodes_of(&db, id).await.unwrap();
        assert_eq!(episodes.len(), 1);
        assert_eq!(episodes[0].id, episode_id);
        assert!(!episodes[0].monitored);
        // Cleared on the way through by the renumber guard, then
        // restored because the row stayed.
        assert_eq!(episodes[0].tmdb_id, Some(101));
        assert_eq!(episodes[0].tvdb_id, Some(99));
    }

    #[tokio::test]
    async fn refresh_does_not_keep_an_id_the_answer_gave_to_another_episode() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show_with_provider(&db, "tmdb", Some(7), Some(10), root).await;
        season(&db, id, 1, true).await;
        let first = episode(&db, id, 1, 1, true).await;
        let second = episode(&db, id, 1, 2, true).await;
        for (episode_id, tmdb_id, tvdb_id) in [(first, 101, 99), (second, 202, 98)] {
            let row = episodes_by_ids(&db, &[episode_id])
                .await
                .unwrap()
                .pop()
                .unwrap();
            let mut row: episodes::ActiveModel = row.into();
            row.tmdb_id = Set(Some(tmdb_id));
            row.tvdb_id = Set(Some(tvdb_id));
            row.update(&db).await.unwrap();
        }

        refresh(&db, &ClaimingProvider, id).await.unwrap();

        let episodes = episodes_of(&db, id).await.unwrap();
        assert_eq!(episodes.len(), 2);
        // Episode 1's old TMDB id now belongs to episode 2, so it is
        // not kept (keeping it would break the unique index); its
        // TVDB id, which the answer omits outright, stays.
        assert_eq!(episodes[0].id, first);
        assert_eq!(episodes[0].tmdb_id, None);
        assert_eq!(episodes[0].tvdb_id, Some(99));
        assert_eq!(episodes[1].id, second);
        assert_eq!(episodes[1].tmdb_id, Some(101));
        assert_eq!(episodes[1].tvdb_id, Some(201));
    }

    #[tokio::test]
    async fn an_episode_file_covers_several_episodes() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show(&db, Some(1), None, "alpha", root).await;
        season(&db, id, 1, true).await;
        let e1 = episode(&db, id, 1, 1, true).await;
        let e2 = episode(&db, id, 1, 2, true).await;

        let f = file(&db, id, "b.mkv").await;
        link_file(&db, f, e1).await;
        link_file(&db, f, e2).await;

        assert_eq!(files_of(&db, id).await.unwrap().len(), 1);
        assert_eq!(files_of_episode(&db, e1).await.unwrap().len(), 1);
        assert_eq!(files_of_episode(&db, e2).await.unwrap().len(), 1);
        let covered = episodes_of_file(&db, f).await.unwrap();
        assert_eq!(covered.iter().map(|e| e.id).collect::<Vec<_>>(), [e1, e2]);

        let g = file(&db, id, "a.mkv").await;
        link_file(&db, g, e1).await;
        let by_path = files_of(&db, id).await.unwrap();
        assert_eq!(by_path.iter().map(|x| x.id).collect::<Vec<_>>(), [g, f]);
        let of_ep = files_of_episode(&db, e1).await.unwrap();
        assert_eq!(of_ep.iter().map(|x| x.id).collect::<Vec<_>>(), [g, f]);
    }

    #[tokio::test]
    async fn deleting_a_show_cascades_to_its_rows() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show(&db, Some(1), None, "alpha", root).await;
        season(&db, id, 1, true).await;
        let e1 = episode(&db, id, 1, 1, true).await;
        let e2 = episode(&db, id, 1, 2, true).await;
        let f = file(&db, id, "a.mkv").await;
        link_file(&db, f, e1).await;
        link_file(&db, f, e2).await;
        let dl = downloads::ActiveModel {
            movie_id: Set(None),
            show_id: Set(Some(id)),
            client_download_id: Set("hash-tv".into()),
            release_title: Set("Show.S01E01.1080p".into()),
            quality_id: Set(7),
            size: Set(1),
            state: Set("downloading".into()),
            grabbed_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        link_download(&db, dl.id, e1).await;

        shows::Entity::delete_by_id(id).exec(&db).await.unwrap();

        assert!(seasons::Entity::find().all(&db).await.unwrap().is_empty());
        assert!(episodes::Entity::find().all(&db).await.unwrap().is_empty());
        assert!(
            episode_files::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            episode_file_episodes::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            download_episodes::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(downloads::Entity::find().all(&db).await.unwrap().is_empty());
    }

    async fn matrix_movie(db: &DatabaseConnection, root: i32) -> i32 {
        movies::ActiveModel {
            tmdb_id: Set(603),
            title: Set("The Matrix".into()),
            sort_title: Set("matrix".into()),
            year: Set(1999),
            status: Set("released".into()),
            root_folder_id: Set(root),
            folder_name: Set("The Matrix (1999)".into()),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn insert_download(
        db: &DatabaseConnection,
        movie_id: Option<i32>,
        show_id: Option<i32>,
        hash: &str,
    ) -> Result<downloads::Model, DbErr> {
        downloads::ActiveModel {
            movie_id: Set(movie_id),
            show_id: Set(show_id),
            client_download_id: Set(hash.into()),
            release_title: Set(hash.into()),
            quality_id: Set(7),
            size: Set(1_000),
            state: Set("downloading".into()),
            grabbed_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(db)
        .await
    }

    #[tokio::test]
    async fn a_movie_download_has_no_show() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let movie = matrix_movie(&db, root).await;

        let download = insert_download(&db, Some(movie), None, "hash-movie")
            .await
            .unwrap();

        assert_eq!((download.movie_id, download.show_id), (Some(movie), None));
    }

    #[tokio::test]
    async fn a_show_download_lists_its_episodes() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let show_id = show(&db, Some(1), None, "alpha", root).await;
        season(&db, show_id, 1, true).await;
        let ep = episode(&db, show_id, 1, 1, true).await;
        let download = insert_download(&db, None, Some(show_id), "hash-show")
            .await
            .unwrap();
        link_download(&db, download.id, ep).await;

        let eps = episodes_of_download(&db, download.id).await.unwrap();

        assert_eq!(eps.iter().map(|e| e.id).collect::<Vec<_>>(), [ep]);
    }

    #[tokio::test]
    async fn episode_ids_of_downloads_groups_and_orders_in_one_call() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let show_id = show(&db, Some(1), None, "alpha", root).await;
        season(&db, show_id, 1, true).await;
        season(&db, show_id, 2, true).await;
        let e1 = episode(&db, show_id, 1, 1, true).await;
        let e2 = episode(&db, show_id, 1, 2, true).await;
        let e3 = episode(&db, show_id, 2, 1, true).await;
        let pack = insert_download(&db, None, Some(show_id), "hash-pack")
            .await
            .unwrap();
        // Links stored out of episode order on purpose.
        link_download(&db, pack.id, e3).await;
        link_download(&db, pack.id, e1).await;
        link_download(&db, pack.id, e2).await;
        let single = insert_download(&db, None, Some(show_id), "hash-single")
            .await
            .unwrap();
        link_download(&db, single.id, e2).await;
        let unlinked = insert_download(&db, None, Some(show_id), "hash-none")
            .await
            .unwrap();

        let grouped = episode_ids_of_downloads(&db, &[pack.id, single.id, unlinked.id, 9999])
            .await
            .unwrap();

        assert_eq!(grouped.get(&pack.id), Some(&vec![e1, e2, e3]));
        assert_eq!(grouped.get(&single.id), Some(&vec![e2]));
        assert!(!grouped.contains_key(&unlinked.id));
        assert!(episode_ids_of_downloads(&db, &[]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_download_with_a_movie_and_a_show_is_rejected() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let movie = matrix_movie(&db, root).await;
        let show_id = show(&db, Some(1), None, "alpha", root).await;

        let error = insert_download(&db, Some(movie), Some(show_id), "hash-both")
            .await
            .unwrap_err();

        assert!(
            check_violation(&error),
            "expected the target check, got {error}"
        );
    }

    #[tokio::test]
    async fn a_download_with_no_target_is_rejected() {
        let (db, _dir) = temp_db().await;

        let error = insert_download(&db, None, None, "hash-neither")
            .await
            .unwrap_err();

        assert!(
            check_violation(&error),
            "expected the target check, got {error}"
        );
    }

    fn episode_meta(absolute_number: Option<i32>, air_date: Option<&str>) -> EpisodeMetadata {
        EpisodeMetadata {
            tmdb_id: 0,
            tvdb_id: None,
            episode_number: 1,
            absolute_number,
            title: "Episode".into(),
            overview: None,
            air_date: air_date.map(str::to_owned),
            air_date_utc: None,
            runtime: None,
        }
    }

    #[test]
    fn derived_numbers_skip_specials_and_keep_provider_values() {
        let mut seasons = vec![
            SeasonMetadata {
                season_number: 0,
                episodes: vec![episode_meta(None, Some("2020-01-01"))],
            },
            SeasonMetadata {
                season_number: 1,
                episodes: vec![
                    episode_meta(None, Some("2020-01-08")),
                    episode_meta(Some(9), Some("2020-01-15")),
                ],
            },
            SeasonMetadata {
                season_number: 2,
                episodes: vec![episode_meta(None, None)],
            },
        ];
        fill_derived_numbers(&mut seasons, true);

        // The special counts for nothing and keeps no number.
        assert_eq!(seasons[0].episodes[0].absolute_number, None);
        assert_eq!(
            seasons[0].episodes[0].air_date_utc.as_deref(),
            Some("2020-01-01T00:00:00Z")
        );
        assert_eq!(seasons[1].episodes[0].absolute_number, Some(1));
        // The provider value wins over the running count.
        assert_eq!(seasons[1].episodes[1].absolute_number, Some(9));
        // The count still advances past the numbered episode.
        assert_eq!(seasons[2].episodes[0].absolute_number, Some(3));
        assert_eq!(seasons[2].episodes[0].air_date_utc, None);
    }

    #[test]
    fn without_derivation_a_missing_absolute_number_stays_missing() {
        let mut seasons = vec![SeasonMetadata {
            season_number: 1,
            episodes: vec![
                episode_meta(None, Some("2020-01-01")),
                episode_meta(Some(7), Some("2020-01-08")),
            ],
        }];
        fill_derived_numbers(&mut seasons, false);

        // TVDB-sourced: no invented number, provider value kept. The UTC
        // fill still runs for both episodes.
        assert_eq!(seasons[0].episodes[0].absolute_number, None);
        assert_eq!(seasons[0].episodes[1].absolute_number, Some(7));
        assert_eq!(
            seasons[0].episodes[0].air_date_utc.as_deref(),
            Some("2020-01-01T00:00:00Z")
        );
        assert_eq!(
            seasons[0].episodes[1].air_date_utc.as_deref(),
            Some("2020-01-08T00:00:00Z")
        );
    }

    #[test]
    fn air_date_utc_needs_a_plain_date() {
        assert_eq!(
            air_date_utc_of("2020-01-01").as_deref(),
            Some("2020-01-01T00:00:00Z")
        );
        assert_eq!(air_date_utc_of("2020-1-01"), None);
        assert_eq!(air_date_utc_of("soon"), None);
        assert_eq!(air_date_utc_of(""), None);
    }

    #[tokio::test]
    async fn a_show_needs_a_tvdb_or_a_tmdb_id() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let error = shows::ActiveModel {
            metadata_provider: Set("tvdb".into()),
            title: Set("t".into()),
            sort_title: Set("t".into()),
            year: Set(2020),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            folder_name: Set("t".into()),
            monitored: Set(true),
            root_folder_id: Set(root),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap_err();

        assert!(
            check_violation(&error),
            "expected the id check, got {error}"
        );
    }

    #[tokio::test]
    async fn a_show_rejects_an_unknown_series_type() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let mut model = shows::ActiveModel {
            tvdb_id: Set(Some(1)),
            metadata_provider: Set("tvdb".into()),
            title: Set("t".into()),
            sort_title: Set("t".into()),
            year: Set(2020),
            status: Set("continuing".into()),
            series_type: Set("miniseries".into()),
            folder_name: Set("t".into()),
            monitored: Set(true),
            root_folder_id: Set(root),
            added_at: Set(NOW.into()),
            updated_at: Set(NOW.into()),
            ..Default::default()
        };

        let error = model.clone().insert(&db).await.unwrap_err();
        assert!(
            check_violation(&error),
            "expected the type check, got {error}"
        );

        model.series_type = Set("anime".into());
        model.insert(&db).await.unwrap();
    }

    fn new_show(tmdb_id: i32, tvdb_id: Option<i32>, root: i32) -> NewShow {
        NewShow {
            metadata: Metadata {
                tmdb_id,
                tvdb_id,
                imdb_id: None,
                title: format!("Show {tmdb_id}"),
                original_title: None,
                original_language: None,
                sort_title: format!("show {tmdb_id}"),
                year: 2020,
                overview: None,
                runtime: None,
                status: "continuing".into(),
                network: None,
                poster_path: None,
                proposed_series_type: "standard".into(),
                alternative_titles: Vec::new(),
                seasons: Vec::new(),
            },
            metadata_provider: if tvdb_id.is_some() {
                "tvdb".into()
            } else {
                "tmdb".into()
            },
            root_folder_id: root,
            folder_name: format!("Show {tmdb_id} (2020)"),
            season_folder: true,
            series_type: "standard".into(),
            monitored: true,
            monitor_new_items: "all".into(),
            monitor_option: "all".into(),
            quality_profile_ids: Vec::new(),
            tag_ids: Vec::new(),
        }
    }

    struct MutateDuringFetch {
        db: DatabaseConnection,
        id: i32,
        delete: bool,
    }

    #[async_trait::async_trait]
    impl TvMetadataProvider for MutateDuringFetch {
        async fn search_shows(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
            Ok(Vec::new())
        }

        async fn find_shows_by_imdb_id(&self, _: &str) -> Result<Vec<ShowSummary>, MetadataError> {
            Ok(Vec::new())
        }

        async fn find_shows_by_tvdb_id(&self, _: i32) -> Result<Vec<ShowSummary>, MetadataError> {
            Ok(Vec::new())
        }

        async fn show_details(&self, _: i32) -> Result<ShowDetails, MetadataError> {
            if self.delete {
                shows::Entity::delete_by_id(self.id)
                    .exec(&self.db)
                    .await
                    .unwrap();
            } else {
                shows::Entity::update_many()
                    .col_expr(
                        shows::Column::MonitorNewItems,
                        sea_orm::sea_query::Expr::value("none"),
                    )
                    .filter(shows::Column::Id.eq(self.id))
                    .exec(&self.db)
                    .await
                    .unwrap();
            }
            Ok(NumberingProvider::details())
        }

        async fn season(&self, _: i32, _: i32) -> Result<SeasonDetails, MetadataError> {
            Ok(NumberingProvider::season("new", None, 101))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_adds_with_the_same_tvdb_id_report_tvdb_taken() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let hold = crate::begin_immediate(&db).await.unwrap();
        let first_db = db.clone();
        let second_db = db.clone();
        let first = tokio::spawn(async move {
            create_with_season_flags(&first_db, new_show(101, Some(501), root), &[]).await
        });
        let second = tokio::spawn(async move {
            create_with_season_flags(&second_db, new_show(102, Some(501), root), &[]).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        hold.rollback().await.unwrap();
        let (first, second) = (first.await.unwrap(), second.await.unwrap());
        let mut created = 0;
        let mut taken = 0;
        for result in [first, second] {
            match result {
                Ok(_) => created += 1,
                Err(ShowError::TvdbTaken) => taken += 1,
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
        assert_eq!((created, taken), (1, 1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_adds_with_the_same_folder_report_folder_taken() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let hold = crate::begin_immediate(&db).await.unwrap();
        let first_db = db.clone();
        let second_db = db.clone();
        let mut first_show = new_show(111, Some(511), root);
        first_show.folder_name = "Shared Show".into();
        let mut second_show = new_show(112, Some(512), root);
        second_show.folder_name = "SHARED SHOW".into();
        let first =
            tokio::spawn(async move { create_with_season_flags(&first_db, first_show, &[]).await });
        let second =
            tokio::spawn(
                async move { create_with_season_flags(&second_db, second_show, &[]).await },
            );
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        hold.rollback().await.unwrap();
        let (first, second) = (first.await.unwrap(), second.await.unwrap());
        let mut created = 0;
        let mut taken = 0;
        for result in [first, second] {
            match result {
                Ok(_) => created += 1,
                Err(ShowError::FolderTaken) => taken += 1,
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
        assert_eq!((created, taken), (1, 1));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn add_waits_for_a_concurrent_exclusion() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let hold = crate::begin_immediate(&db).await.unwrap();
        let create_db = db.clone();
        let create = tokio::spawn(async move {
            create_with_season_flags(&create_db, new_show(201, Some(601), root), &[]).await
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        use crate::entities::import_exclusions;
        import_exclusions::ActiveModel {
            kind: Set(crate::import_exclusions::SHOW.into()),
            tmdb_id: Set(Some(201)),
            tvdb_id: Set(Some(601)),
            title: Set("Excluded Show".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&hold)
        .await
        .unwrap();
        hold.commit().await.unwrap();
        assert!(matches!(create.await.unwrap(), Err(ShowError::Excluded)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn refresh_uses_the_monitor_setting_stored_after_the_fetch() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show_with_provider(&db, "tmdb", None, Some(10), root).await;
        let provider = MutateDuringFetch {
            db: db.clone(),
            id,
            delete: false,
        };
        let refreshed = refresh(&db, &provider, id).await.unwrap();
        assert_eq!(refreshed.monitor_new_items, "none");
        let episodes = episodes_of(&db, id).await.unwrap();
        assert_eq!(episodes.len(), 1);
        assert!(!episodes[0].monitored);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn refresh_returns_not_found_when_the_show_was_deleted_during_the_fetch() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show_with_provider(&db, "tmdb", None, Some(10), root).await;
        let provider = MutateDuringFetch {
            db: db.clone(),
            id,
            delete: true,
        };
        assert!(matches!(
            refresh(&db, &provider, id).await,
            Err(ShowError::NotFound)
        ));
    }

    #[tokio::test]
    async fn remove_profile_refuses_active_downloads_and_allows_finished_ones() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show(&db, Some(1), None, "alpha", root).await;
        let (any, imported, failed, removed, active) = (
            profile(&db, "AnyProfile").await,
            profile(&db, "Imported").await,
            profile(&db, "Failed").await,
            profile(&db, "Removed").await,
            profile(&db, "Active").await,
        );
        attach_profile(&db, id, any, true).await;
        for quality_profile_id in [imported, failed, removed, active] {
            attach_profile(&db, id, quality_profile_id, false).await;
        }
        let links = profiles_of(&db, id).await.unwrap();
        let link = |quality_profile_id: i32| {
            links
                .iter()
                .find(|profile| profile.quality_profile_id == quality_profile_id)
                .expect("attached profile")
                .id
        };
        let (imported_link, failed_link, removed_link, active_link) =
            (link(imported), link(failed), link(removed), link(active));
        season(&db, id, 1, true).await;
        let episode_id = episode(&db, id, 1, 1, true).await;
        let mut finished = Vec::new();
        for (key, show_profile_id, state) in [
            ("done-imported", imported_link, "imported"),
            ("done-failed", failed_link, "failed"),
            ("done-removed", removed_link, "removed"),
        ] {
            let row = crate::downloads::create_for_show(
                &db,
                crate::downloads::NewShowDownload {
                    show_id: id,
                    show_profile_id: Some(show_profile_id),
                    episode_ids: vec![episode_id],
                    indexer_id: None,
                    download_client_id: None,
                    client_download_id: key.into(),
                    release_title: format!("Example.Show.S01E01.{state}"),
                    quality_id: 7,
                    custom_format_score: 0,
                    size: 5,
                    state: state.into(),
                },
            )
            .await
            .unwrap();
            finished.push((show_profile_id, row.id));
        }
        let active_row = crate::downloads::create_for_show(
            &db,
            crate::downloads::NewShowDownload {
                show_id: id,
                show_profile_id: Some(active_link),
                episode_ids: vec![episode_id],
                indexer_id: None,
                download_client_id: None,
                client_download_id: "active-hash".into(),
                release_title: "Example.Show.S01E01.1080p.WEB-DL".into(),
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
            ShowError::ActiveDownloads(downloads) => {
                assert_eq!(downloads.len(), 1);
                assert_eq!(downloads[0].id, active_row.id);
                assert_eq!(
                    downloads[0].release_title,
                    "Example.Show.S01E01.1080p.WEB-DL"
                );
                assert_eq!(downloads[0].state, "downloading");
            }
            other => panic!("expected active downloads, got {other:?}"),
        }
        assert_eq!(profiles_of(&db, id).await.unwrap().len(), 5);
        assert_eq!(
            crate::downloads::find(&db, active_row.id)
                .await
                .unwrap()
                .unwrap()
                .show_profile_id,
            Some(active_link)
        );

        for (index, (show_profile_id, row_id)) in finished.into_iter().enumerate() {
            remove_profile(&db, id, show_profile_id).await.unwrap();
            assert_eq!(profiles_of(&db, id).await.unwrap().len(), 4 - index);
            let stored_row = crate::downloads::find(&db, row_id).await.unwrap().unwrap();
            assert_eq!(stored_row.show_profile_id, None);
        }
        assert_eq!(
            crate::downloads::find(&db, active_row.id)
                .await
                .unwrap()
                .unwrap()
                .show_profile_id,
            Some(active_link)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_remove_profile_sees_an_active_download_committed_first() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show(&db, Some(1), None, "alpha", root).await;
        let (any, hd) = (profile(&db, "AnyProfile").await, profile(&db, "HD").await);
        attach_profile(&db, id, any, true).await;
        attach_profile(&db, id, hd, false).await;
        let extra = profiles_of(&db, id)
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.quality_profile_id == hd)
            .unwrap()
            .id;
        let hold = crate::begin_immediate(&db).await.unwrap();
        downloads::ActiveModel {
            show_id: Set(Some(id)),
            show_profile_id: Set(Some(extra)),
            client_download_id: Set("active-hash".into()),
            release_title: Set("Example.Show.S01E01.1080p.WEB-DL".into()),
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
            Err(ShowError::ActiveDownloads(_))
        ));
        assert_eq!(profiles_of(&db, id).await.unwrap().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_remove_profile_keeps_a_primary_profile() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show(&db, Some(1), None, "alpha", root).await;
        let (any, hd) = (profile(&db, "AnyProfile").await, profile(&db, "HD").await);
        attach_profile(&db, id, any, true).await;
        attach_profile(&db, id, hd, false).await;
        let extra = profiles_of(&db, id)
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.quality_profile_id == hd)
            .unwrap()
            .id;

        let hold = crate::begin_immediate(&db).await.unwrap();
        let task_db = db.clone();
        let removed = tokio::spawn(async move { remove_profile(&task_db, id, extra).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        show_profiles::Entity::update_many()
            .col_expr(show_profiles::Column::IsPrimary, false.into())
            .filter(show_profiles::Column::ShowId.eq(id))
            .exec(&hold)
            .await
            .unwrap();
        show_profiles::Entity::update_many()
            .col_expr(show_profiles::Column::IsPrimary, true.into())
            .filter(show_profiles::Column::Id.eq(extra))
            .exec(&hold)
            .await
            .unwrap();
        hold.commit().await.unwrap();
        assert!(matches!(
            removed.await.unwrap(),
            Err(ShowError::PrimaryProfile)
        ));
        let profiles = profiles_of(&db, id).await.unwrap();
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles.iter().filter(|p| p.is_primary).count(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_add_profile_reports_a_deleted_show_as_not_found() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show(&db, Some(1), None, "alpha", root).await;
        let (any, hd) = (profile(&db, "AnyProfile").await, profile(&db, "HD").await);
        attach_profile(&db, id, any, true).await;

        let hold = crate::begin_immediate(&db).await.unwrap();
        let task_db = db.clone();
        let added = tokio::spawn(async move { add_profile(&task_db, id, hd).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        shows::Entity::delete_by_id(id).exec(&hold).await.unwrap();
        hold.commit().await.unwrap();
        assert!(matches!(added.await.unwrap(), Err(ShowError::NotFound)));
    }

    #[tokio::test]
    async fn mark_show_episodes_searched_writes_both_rows_or_neither() {
        let (db, _dir) = temp_db().await;
        let root = root_folder(&db).await;
        let id = show(&db, Some(1), None, "alpha", root).await;
        let any = profile(&db, "Search Any").await;
        attach_profile(&db, id, any, true).await;
        season(&db, id, 1, true).await;
        let first = episode(&db, id, 1, 1, true).await;
        let link = profiles_of(&db, id).await.unwrap()[0].id;
        let searched_at = "2026-01-02T00:00:00.000Z";

        let failed =
            mark_show_episodes_searched(&db, Some(link), &[first, i32::MAX], searched_at).await;
        assert!(failed.is_err(), "the unknown episode fails the write");
        assert!(
            profile_episode_search_times(&db, &[link])
                .await
                .unwrap()
                .is_empty(),
            "the valid pair is rolled back with the failed one"
        );
        let episode = episodes::Entity::find_by_id(first)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            episode.last_search_at, None,
            "the episode time is written in the same transaction"
        );

        mark_show_episodes_searched(&db, Some(link), &[first], searched_at)
            .await
            .unwrap();
        assert_eq!(
            profile_episode_search_times(&db, &[link])
                .await
                .unwrap()
                .get(&(link, first))
                .map(String::as_str),
            Some(searched_at)
        );
        let episode = episodes::Entity::find_by_id(first)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(episode.last_search_at.as_deref(), Some(searched_at));
    }
}
