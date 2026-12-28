//! History: what happened to a movie, kept for the activity view
//! (docs/04-database.md).

use std::collections::{BTreeSet, HashMap};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Select, Set,
    sea_query::{Expr, ExprTrait, Query},
};

use crate::entities::{downloads, history, movie_profiles, movies, show_profiles, shows};

/// Records that a release was sent to a download client. `data` is the JSON
/// payload the activity view shows.
pub async fn record_grabbed(
    db: &DatabaseConnection,
    movie_id: i32,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, Some(movie_id), "grabbed", data).await
}

/// Records that a TV release was sent to a download client. `show_id` is
/// the show the release belongs to and `episode_id` its first episode,
/// when the caller knows them; the payload keeps every covered episode.
pub async fn record_grabbed_show(
    db: &DatabaseConnection,
    show_id: Option<i32>,
    episode_id: Option<i32>,
    data: String,
) -> Result<history::Model, DbErr> {
    record_target(db, None, show_id, episode_id, "show", "grabbed", data).await
}

/// Records that a completed download was imported into the library.
pub async fn record_imported(
    db: &DatabaseConnection,
    movie_id: i32,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, Some(movie_id), "imported", data).await
}

/// Records that a TV download was imported into the library.
pub async fn record_imported_show(
    db: &DatabaseConnection,
    show_id: Option<i32>,
    episode_id: Option<i32>,
    data: String,
) -> Result<history::Model, DbErr> {
    record_target(db, None, show_id, episode_id, "show", "imported", data).await
}

/// Records that a download failed (stalled, lost, client error, or an
/// import that could not run).
pub async fn record_failed(
    db: &DatabaseConnection,
    movie_id: i32,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, Some(movie_id), "failed", data).await
}

/// Records that a TV download failed.
pub async fn record_failed_show(
    db: &DatabaseConnection,
    show_id: Option<i32>,
    episode_id: Option<i32>,
    data: String,
) -> Result<history::Model, DbErr> {
    record_target(db, None, show_id, episode_id, "show", "failed", data).await
}

/// Records that a release was added to a movie's blocklist.
pub async fn record_blocklisted(
    db: &DatabaseConnection,
    movie_id: i32,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, Some(movie_id), "blocklisted", data).await
}

/// Records that a TV release was blocklisted.
pub async fn record_blocklisted_show(
    db: &DatabaseConnection,
    show_id: Option<i32>,
    episode_id: Option<i32>,
    data: String,
) -> Result<history::Model, DbErr> {
    record_target(db, None, show_id, episode_id, "show", "blocklisted", data).await
}

/// Records that a movie file was deleted from the library.
pub async fn record_file_deleted(
    db: &DatabaseConnection,
    movie_id: i32,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, Some(movie_id), "deleted", data).await
}

/// Records that one episode file was deleted. A multi-episode file is one
/// row; `episode_id` is its first covered episode and the payload lists all
/// covered episodes.
pub async fn record_file_deleted_show(
    db: &DatabaseConnection,
    show_id: i32,
    episode_id: Option<i32>,
    data: String,
) -> Result<history::Model, DbErr> {
    record_target(db, None, Some(show_id), episode_id, "show", "deleted", data).await
}

/// The imported entries of a movie, oldest first.
pub async fn imported(
    db: &DatabaseConnection,
    movie_id: i32,
) -> Result<Vec<history::Model>, DbErr> {
    history::Entity::find()
        .filter(history::Column::MovieId.eq(movie_id))
        .filter(history::Column::Event.eq("imported"))
        .order_by_asc(history::Column::Id)
        .all(db)
        .await
}

/// The imported entries of a show, oldest first. Rows written before the
/// show columns existed resolve their show through the payload, episode or
/// download like the history listing.
pub async fn imported_show(
    db: &DatabaseConnection,
    show_id: i32,
) -> Result<Vec<history::Model>, DbErr> {
    history::Entity::find()
        .filter(Expr::cust(resolved_series_sql()).eq(show_id))
        .filter(history::Column::Event.eq("imported"))
        .order_by_asc(history::Column::Id)
        .all(db)
        .await
}

/// Deletes rows created before `cutoff`, in the stored timestamp format
/// (`crate::now`). Returns the number of rows deleted. The daily retention
/// task calls it, and only when `history.retention_days` is above zero.
pub async fn prune_older_than(db: &DatabaseConnection, cutoff: &str) -> Result<u64, DbErr> {
    let result = history::Entity::delete_many()
        .filter(history::Column::CreatedAt.lt(cutoff))
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}

/// Which library a history listing is about. Each row stores its
/// `media_kind`, so deleting a movie or show nulls the target columns
/// without changing the row's kind: a deleted movie stays a movie row and
/// never appears in the Sonarr history, and a deleted show stays a show
/// row. Rows written before `media_kind` existed classify a row as show
/// when it has a show or episode id, its payload names a show, or its
/// payload download belongs to a show; every other row is a movie row.
/// The movie listing keeps the `movie_id IS NOT NULL` rule, so the Radarr
/// history does not change.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    #[default]
    All,
    Movies,
    Shows,
}

/// Narrows a history listing. Every set field must match; `None` (and an
/// empty list) does not narrow. All filtering (including the resolved
/// episode, series and client-download filters below) happens in SQL, so
/// a listing only reads the page it returns plus a `COUNT` of matches.
#[derive(Debug, Default, Clone)]
pub struct Filter {
    pub movie_id: Option<i32>,
    /// Rows of this show, by the `show_id` column. Rows written before the
    /// column existed do not match here; `series_ids` resolves those.
    pub show_id: Option<i32>,
    /// Rows of these movies (the compat `movieIds` list).
    pub movie_ids: Vec<i32>,
    pub event: Option<String>,
    /// Rows of these events (the compat `eventType` list, already mapped
    /// to the stored event names).
    pub events: Vec<String>,
    pub kind: Kind,
    /// Oldest first instead of newest first (`sortDirection=ascending`).
    pub ascending: bool,
    /// Rows whose resolved client download id matches: the payload's
    /// `clientDownloadId`, else the `client_download_id` of the download
    /// the payload names (the compat `downloadId`).
    pub client_download_id: Option<String>,
    /// Rows that cover this episode: the `episode_id` column, any entry in
    /// the payload's `episodeIds` list, else the first episode (by season,
    /// then episode number) of the payload's download. Show rows only.
    pub episode_id: Option<i32>,
    /// Rows whose resolved series id is in this list (the Sonarr compat
    /// `seriesIds`), resolved as the `show_id` column, else the payload's
    /// `showId`, else the show of the resolved episode, else the payload
    /// download's show. Show rows only; an empty list does not narrow.
    pub series_ids: Vec<i32>,
    /// Rows whose resolved quality profile id is in this list (the named
    /// compatibility address's profiles). An empty list does not narrow.
    pub quality_profile_ids: Vec<i32>,
}

/// SQL for a show history row's resolved episode id (see
/// [`Filter::episode_id`]). `data` names the outer `history` row; no
/// table joined here has a column of that name.
const RESOLVED_EPISODE_SQL: &str = "COALESCE(history.episode_id, json_extract(data, '$.episodeIds[0]'), \
    (SELECT episodes.id FROM download_episodes \
    JOIN episodes ON episodes.id = download_episodes.episode_id \
    WHERE download_episodes.download_id = json_extract(data, '$.downloadId') \
    ORDER BY episodes.season_number, episodes.episode_number, episodes.id LIMIT 1))";

/// SQL for a show history row's resolved series id (see
/// [`Filter::series_ids`]), with the same precedence the Sonarr compat
/// handler resolves in memory.
fn resolved_series_sql() -> String {
    format!(
        "COALESCE(history.show_id, json_extract(data, '$.showId'), \
        (SELECT episodes.show_id FROM episodes WHERE episodes.id = {RESOLVED_EPISODE_SQL}), \
        (SELECT downloads.show_id FROM downloads \
        WHERE downloads.id = json_extract(data, '$.downloadId')))"
    )
}

/// SQL for a history row's resolved client download id (see
/// [`Filter::client_download_id`]).
const RESOLVED_CLIENT_DOWNLOAD_SQL: &str = "COALESCE(\
    NULLIF(json_extract(data, '$.clientDownloadId'), ''), \
    (SELECT downloads.client_download_id FROM downloads \
    WHERE downloads.id = json_extract(data, '$.downloadId')))";

/// SQL for a history row's quality profile id: the `qualityProfileId`
/// recorded in the payload, else the profile behind the payload's profile
/// link id or internal download id. Named compatibility addresses filter
/// with it so an address sees only the events of its own profiles.
const RESOLVED_QUALITY_PROFILE_SQL: &str = "COALESCE(\
    json_extract(data, '$.qualityProfileId'), \
    (SELECT movie_profiles.quality_profile_id FROM movie_profiles \
    WHERE movie_profiles.id = json_extract(data, '$.movieProfileId')), \
    (SELECT show_profiles.quality_profile_id FROM show_profiles \
    WHERE show_profiles.id = json_extract(data, '$.showProfileId')), \
    (SELECT movie_profiles.quality_profile_id FROM downloads \
    JOIN movie_profiles ON movie_profiles.id = downloads.movie_profile_id \
    WHERE downloads.id = json_extract(data, '$.downloadId')), \
    (SELECT show_profiles.quality_profile_id FROM downloads \
    JOIN show_profiles ON show_profiles.id = downloads.show_profile_id \
    WHERE downloads.id = json_extract(data, '$.downloadId')), \
    (SELECT CASE WHEN COUNT(*) = 1 THEN MIN(quality_profile_id) END \
    FROM movie_profiles WHERE movie_id = history.movie_id), \
    (SELECT CASE WHEN COUNT(*) = 1 THEN MIN(quality_profile_id) END \
    FROM show_profiles WHERE show_id = COALESCE(history.show_id, json_extract(data, '$.showId'))))";

impl Filter {
    fn apply(&self, mut query: Select<history::Entity>) -> Select<history::Entity> {
        if let Some(movie_id) = self.movie_id {
            query = query.filter(history::Column::MovieId.eq(movie_id));
        }
        if let Some(show_id) = self.show_id {
            query = query.filter(history::Column::ShowId.eq(show_id));
        }
        if !self.movie_ids.is_empty() {
            query = query.filter(history::Column::MovieId.is_in(self.movie_ids.iter().copied()));
        }
        if let Some(event) = &self.event {
            query = query.filter(history::Column::Event.eq(event.as_str()));
        }
        if !self.events.is_empty() {
            query =
                query.filter(history::Column::Event.is_in(self.events.iter().map(String::as_str)));
        }
        query = match self.kind {
            Kind::All => query,
            Kind::Movies => query.filter(history::Column::MovieId.is_not_null()),
            Kind::Shows => query.filter(history::Column::MediaKind.eq("show")),
        };
        if let Some(episode_id) = self.episode_id {
            query = query.filter(
                Condition::any()
                    .add(Expr::cust(RESOLVED_EPISODE_SQL).eq(episode_id))
                    .add(Expr::cust_with_values(
                        "EXISTS (SELECT 1 FROM json_each(data, '$.episodeIds') \
                 WHERE json_each.value = ?)",
                        [episode_id],
                    )),
            );
        }
        if !self.series_ids.is_empty() {
            query = query
                .filter(Expr::cust(resolved_series_sql()).is_in(self.series_ids.iter().copied()));
        }
        if let Some(client_download_id) = &self.client_download_id {
            query = query
                .filter(Expr::cust(RESOLVED_CLIENT_DOWNLOAD_SQL).eq(client_download_id.clone()));
        }
        if !self.quality_profile_ids.is_empty() {
            query = query.filter(
                Expr::cust(RESOLVED_QUALITY_PROFILE_SQL)
                    .is_in(self.quality_profile_ids.iter().copied()),
            );
        }
        query
    }
}

/// One history row with the movie or show it belongs to, when that row is
/// still in the library. A deleted movie leaves `movie_id` null (the
/// foreign key sets it null); the payload may still name the title. A
/// deleted show or episode leaves its column null the same way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub entry: history::Model,
    pub movie_title: Option<String>,
    pub movie_year: Option<i32>,
    /// The `show_id` column first, else the payload (`showId`).
    pub show_id: Option<i32>,
    pub show_title: Option<String>,
    pub show_year: Option<i32>,
    /// The `episode_id` column first, else the payload's first episode.
    pub episode_id: Option<i32>,
}

/// One page of matching rows and the number of matches: newest first,
/// or oldest first when [`Filter::ascending`] is set. `page` starts at 1
/// and `page_size` must be at least 1. The total comes from a `COUNT`
/// of the same filtered query, so paging never reads rows outside the
/// page. When `allowed_root_folders` is set, only rows of the caller's
/// libraries are visible: movie rows by their movie's folder, show rows
/// by their resolved series' folder (see [`Filter::series_ids`]). Rows
/// without a movie stay hidden from a scoped movie or mixed listing as
/// before, and a show row whose series cannot be resolved (payload,
/// episode and download all silent) stays hidden from a scoped show
/// listing, so a scoped account cannot probe other libraries. `None`
/// sees all.
pub async fn list_page(
    db: &DatabaseConnection,
    filter: &Filter,
    allowed_root_folders: Option<&BTreeSet<i32>>,
    page: u64,
    page_size: u64,
) -> Result<(Vec<Entry>, u64), DbErr> {
    if let Some(allowed) = allowed_root_folders
        && allowed.is_empty()
    {
        return Ok((Vec::new(), 0));
    }

    let mut query = filter.apply(history::Entity::find());
    if let Some(allowed) = allowed_root_folders {
        let folders: Vec<i32> = allowed.iter().copied().collect();
        let mut movies_in_folders = Query::select();
        movies_in_folders
            .column(movies::Column::Id)
            .from(movies::Entity)
            .and_where(movies::Column::RootFolderId.is_in(folders.clone()));
        let mut shows_in_folders = Query::select();
        shows_in_folders
            .column(shows::Column::Id)
            .from(shows::Entity)
            .and_where(shows::Column::RootFolderId.is_in(folders));
        query = match filter.kind {
            Kind::Shows => {
                query.filter(Expr::cust(resolved_series_sql()).in_subquery(shows_in_folders))
            }
            Kind::Movies => query.filter(history::Column::MovieId.in_subquery(movies_in_folders)),
            // A mixed listing shows the caller's movie rows and show rows.
            Kind::All => query.filter(
                Condition::any()
                    .add(history::Column::MovieId.in_subquery(movies_in_folders))
                    .add(Expr::cust(resolved_series_sql()).in_subquery(shows_in_folders)),
            ),
        };
    }
    let query = if filter.ascending {
        query.order_by_asc(history::Column::Id)
    } else {
        query.order_by_desc(history::Column::Id)
    };
    let paginator = query.paginate(db, page_size);
    let total = paginator.num_items().await?;
    let rows = paginator.fetch_page(page.saturating_sub(1)).await?;

    let movie_ids: Vec<i32> = rows.iter().filter_map(|row| row.movie_id).collect();
    let movie_map: HashMap<i32, movies::Model> = if movie_ids.is_empty() {
        HashMap::new()
    } else {
        movies::Entity::find()
            .filter(movies::Column::Id.is_in(movie_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|movie| (movie.id, movie))
            .collect()
    };

    let parsed: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| serde_json::from_str(&row.data).unwrap_or(serde_json::Value::Null))
        .collect();
    let mut show_ids: Vec<i32> = rows.iter().filter_map(|row| row.show_id).collect();
    show_ids.extend(parsed.iter().filter_map(|data| {
        data.get("showId")
            .and_then(serde_json::Value::as_i64)
            .and_then(|id| i32::try_from(id).ok())
    }));
    let show_map: HashMap<i32, shows::Model> = if show_ids.is_empty() {
        HashMap::new()
    } else {
        shows::Entity::find()
            .filter(shows::Column::Id.is_in(show_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|show| (show.id, show))
            .collect()
    };

    let entries = rows
        .into_iter()
        .zip(parsed)
        .map(|(entry, data)| {
            let movie = entry.movie_id.and_then(|id| movie_map.get(&id));
            let show_id = entry.show_id.or_else(|| {
                data.get("showId")
                    .and_then(serde_json::Value::as_i64)
                    .and_then(|id| i32::try_from(id).ok())
            });
            let show = show_id.and_then(|id| show_map.get(&id));
            let episode_id = entry.episode_id.or_else(|| {
                data.get("episodeIds")
                    .and_then(serde_json::Value::as_array)
                    .and_then(|ids| ids.first())
                    .and_then(serde_json::Value::as_i64)
                    .and_then(|id| i32::try_from(id).ok())
            });
            Entry {
                movie_title: movie
                    .map(|movie| movie.title.clone())
                    .or_else(|| data_string(&data, "movieTitle")),
                movie_year: movie.map(|movie| movie.year),
                show_id,
                show_title: show
                    .map(|show| show.title.clone())
                    .or_else(|| data_string(&data, "showTitle")),
                show_year: show.map(|show| show.year),
                episode_id,
                entry,
            }
        })
        .collect();
    Ok((entries, total))
}

fn data_string(data: &serde_json::Value, key: &str) -> Option<String> {
    data.get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

async fn record(
    db: &DatabaseConnection,
    movie_id: Option<i32>,
    event: &str,
    data: String,
) -> Result<history::Model, DbErr> {
    record_target(db, movie_id, None, None, "movie", event, data).await
}

async fn record_target(
    db: &DatabaseConnection,
    movie_id: Option<i32>,
    show_id: Option<i32>,
    episode_id: Option<i32>,
    media_kind: &str,
    event: &str,
    data: String,
) -> Result<history::Model, DbErr> {
    let data = enrich_profile_id(db, data, movie_id, show_id).await;
    history::ActiveModel {
        movie_id: Set(movie_id),
        show_id: Set(show_id),
        episode_id: Set(episode_id),
        media_kind: Set(media_kind.into()),
        event: Set(event.into()),
        data: Set(data),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// Records the quality profile id in the history payload when the event
/// names a download or profile link but the caller did not include it. The
/// named compatibility addresses need it to filter history by profile.
async fn enrich_profile_id(
    db: &impl ConnectionTrait,
    data: String,
    movie_id: Option<i32>,
    show_id: Option<i32>,
) -> String {
    let Ok(serde_json::Value::Object(mut payload)) =
        serde_json::from_str::<serde_json::Value>(&data)
    else {
        return data;
    };
    if payload.contains_key("qualityProfileId") {
        return data;
    }
    let profile_id = if let Some(profile_id) = payload
        .get("movieProfileId")
        .or_else(|| payload.get("showProfileId"))
        .and_then(serde_json::Value::as_i64)
        .and_then(|id| i32::try_from(id).ok())
    {
        if payload.contains_key("movieProfileId") {
            movie_profiles::Entity::find_by_id(profile_id)
                .one(db)
                .await
                .ok()
                .flatten()
                .map(|link| link.quality_profile_id)
        } else {
            show_profiles::Entity::find_by_id(profile_id)
                .one(db)
                .await
                .ok()
                .flatten()
                .map(|link| link.quality_profile_id)
        }
    } else if let Some(download_id) = payload
        .get("downloadId")
        .and_then(serde_json::Value::as_i64)
        .and_then(|id| i32::try_from(id).ok())
    {
        match downloads::Entity::find_by_id(download_id)
            .one(db)
            .await
            .ok()
            .flatten()
        {
            Some(download) => {
                if let Some(link_id) = download.movie_profile_id {
                    movie_profiles::Entity::find_by_id(link_id)
                        .one(db)
                        .await
                        .ok()
                        .flatten()
                        .map(|link| link.quality_profile_id)
                } else if let Some(link_id) = download.show_profile_id {
                    show_profiles::Entity::find_by_id(link_id)
                        .one(db)
                        .await
                        .ok()
                        .flatten()
                        .map(|link| link.quality_profile_id)
                } else {
                    None
                }
            }
            None => None,
        }
    } else if let Some(movie_id) = movie_id {
        let links = movie_profiles::Entity::find()
            .filter(movie_profiles::Column::MovieId.eq(movie_id))
            .all(db)
            .await
            .ok()
            .unwrap_or_default();
        (links.len() == 1).then(|| links[0].quality_profile_id)
    } else if let Some(show_id) = show_id {
        let links = show_profiles::Entity::find()
            .filter(show_profiles::Column::ShowId.eq(show_id))
            .all(db)
            .await
            .ok()
            .unwrap_or_default();
        (links.len() == 1).then(|| links[0].quality_profile_id)
    } else {
        None
    };
    let Some(profile_id) = profile_id else {
        return data;
    };
    payload.insert("qualityProfileId".into(), profile_id.into());
    serde_json::Value::Object(payload).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{quality_profiles, root_folders};
    use crate::movies::{Metadata, NewMovie};
    use crate::testing::temp_db;

    async fn seed_movie(
        db: &DatabaseConnection,
        tmdb_id: i32,
        path: &str,
        title: &str,
    ) -> (i32, i32) {
        let folder = root_folders::ActiveModel {
            path: Set(path.into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        let profile = quality_profiles::Entity::find()
            .one(db)
            .await
            .unwrap()
            .unwrap();
        let movie = crate::movies::create(
            db,
            NewMovie {
                metadata: Metadata {
                    tmdb_id,
                    imdb_id: None,
                    title: title.to_owned(),
                    original_title: None,
                    original_language: None,
                    sort_title: title.to_lowercase(),
                    year: 1999,
                    overview: None,
                    runtime: None,
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: None,
                    physical_release: None,
                    poster_path: None,
                    genres: Vec::new(),
                },
                collection_id: None,
                root_folder_id: folder.id,
                folder_name: title.to_owned(),
                monitored: true,
                minimum_availability: "released".into(),
            },
            &[profile.id],
            &[],
        )
        .await
        .unwrap();
        (movie.model.id, folder.id)
    }

    async fn seed_show(
        db: &DatabaseConnection,
        path: &str,
        tvdb_id: i32,
        title: &str,
    ) -> (i32, i32) {
        let folder = root_folders::ActiveModel {
            path: Set(path.into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        let show = shows::ActiveModel {
            tvdb_id: Set(Some(tvdb_id)),
            tmdb_id: Set(None),
            metadata_provider: Set("tvdb".into()),
            title: Set(title.into()),
            sort_title: Set(title.to_lowercase()),
            year: Set(2026),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            root_folder_id: Set(folder.id),
            folder_name: Set(title.into()),
            monitored: Set(true),
            monitor_new_items: Set("all".into()),
            added_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        (show.id, folder.id)
    }

    async fn seed_episode(
        db: &DatabaseConnection,
        show_id: i32,
        season_number: i32,
        episode_number: i32,
    ) -> i32 {
        use crate::entities::episodes;
        episodes::ActiveModel {
            show_id: Set(show_id),
            season_number: Set(season_number),
            episode_number: Set(episode_number),
            title: Set(format!("Episode {episode_number}")),
            monitored: Set(true),
            added_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn prune_deletes_only_rows_before_the_cutoff() {
        let (db, _dir) = temp_db().await;
        for stamp in [
            "2026-01-01T00:00:00.000Z",
            "2026-06-01T00:00:00.000Z",
            "2026-12-01T00:00:00.000Z",
        ] {
            history::ActiveModel {
                event: Set("grabbed".into()),
                data: Set("{}".into()),
                created_at: Set(stamp.into()),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap();
        }

        let removed = prune_older_than(&db, "2026-06-01T00:00:00.000Z")
            .await
            .unwrap();
        assert_eq!(removed, 1);

        let (_, total) = list_page(&db, &Filter::default(), None, 1, 50)
            .await
            .unwrap();
        assert_eq!(total, 2);
    }

    #[tokio::test]
    async fn rows_are_listed_newest_first_filtered_and_paged() {
        let (db, _dir) = temp_db().await;
        let (first, _) = seed_movie(&db, 603, "/movies", "The Matrix").await;
        let (second, _) = seed_movie(&db, 604, "/movies2", "The Matrix Reloaded").await;

        record_grabbed(&db, first, "{\"releaseTitle\":\"A\"}".into())
            .await
            .unwrap();
        record_imported(&db, first, "{\"relativePath\":\"m.mkv\"}".into())
            .await
            .unwrap();
        record_failed(&db, first, "{\"message\":\"stalled\"}".into())
            .await
            .unwrap();
        record_blocklisted(&db, first, "{\"releaseTitle\":\"A\"}".into())
            .await
            .unwrap();
        record_grabbed(&db, second, "{\"releaseTitle\":\"B\"}".into())
            .await
            .unwrap();

        let (page, total) = list_page(&db, &Filter::default(), None, 1, 2)
            .await
            .unwrap();
        assert_eq!(total, 5);
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].entry.event, "grabbed");
        assert_eq!(page[0].movie_title.as_deref(), Some("The Matrix Reloaded"));
        assert_eq!(page[1].entry.event, "blocklisted");
        assert_eq!(page[1].movie_title.as_deref(), Some("The Matrix"));

        let (second_page, total) = list_page(&db, &Filter::default(), None, 3, 2)
            .await
            .unwrap();
        assert_eq!(total, 5);
        assert_eq!(second_page.len(), 1);
        assert_eq!(second_page[0].entry.event, "grabbed");

        let by_movie = Filter {
            movie_id: Some(first),
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &by_movie, None, 1, 50).await.unwrap();
        assert_eq!(total, 4);
        assert!(rows.iter().all(|row| row.entry.movie_id == Some(first)));

        let by_event = Filter {
            event: Some("failed".into()),
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &by_event, None, 1, 50).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].entry.event, "failed");

        let both = Filter {
            movie_id: Some(second),
            event: Some("failed".into()),
            ..Default::default()
        };
        assert_eq!(list_page(&db, &both, None, 1, 50).await.unwrap().1, 0);

        let imported_rows = imported(&db, first).await.unwrap();
        assert_eq!(imported_rows.len(), 1);
        assert_eq!(imported_rows[0].event, "imported");
    }

    #[tokio::test]
    async fn scoped_listing_hides_other_libraries_and_movieless_rows() {
        let (db, _dir) = temp_db().await;
        let (first, first_folder) = seed_movie(&db, 603, "/movies", "The Matrix").await;
        let (second, _) = seed_movie(&db, 604, "/movies2", "Other Movie").await;
        let (show_id, show_folder) = seed_show(&db, "/shows", 78804, "Example Show").await;

        record_grabbed(&db, first, "{}".into()).await.unwrap();
        record_grabbed(&db, second, "{}".into()).await.unwrap();
        record_failed_show(
            &db,
            None,
            None,
            format!("{{\"showId\":{show_id},\"message\":\"lost\"}}"),
        )
        .await
        .unwrap();

        // Unscoped: every row, and the TV row names its show from the payload.
        let (rows, total) = list_page(&db, &Filter::default(), None, 1, 50)
            .await
            .unwrap();
        assert_eq!(total, 3);
        let tv = rows
            .iter()
            .find(|row| row.entry.event == "failed")
            .expect("the TV failure");
        assert_eq!(tv.show_id, Some(show_id));
        assert_eq!(tv.show_title.as_deref(), Some("Example Show"));

        // Scoped to the first movie's folder: only its row is visible.
        let allowed: BTreeSet<i32> = [first_folder].into_iter().collect();
        let (rows, total) = list_page(&db, &Filter::default(), Some(&allowed), 1, 50)
            .await
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].entry.movie_id, Some(first));

        let empty: BTreeSet<i32> = BTreeSet::new();
        assert_eq!(
            list_page(&db, &Filter::default(), Some(&empty), 1, 50)
                .await
                .unwrap()
                .1,
            0
        );

        // Kind and list filters (the compat history listings): show rows
        // are scoped by their resolved series' folder, and the event list
        // narrows. The show lives in another folder than the movie's, so
        // the movie folder sees no show rows.
        let shows = Filter {
            kind: Kind::Shows,
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &shows, Some(&allowed), 1, 50).await.unwrap();
        assert_eq!(total, 0);
        assert!(rows.is_empty());
        let show_allowed: BTreeSet<i32> = [show_folder].into_iter().collect();
        let (rows, total) = list_page(&db, &shows, Some(&show_allowed), 1, 50)
            .await
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].entry.event, "failed");
        let movies = Filter {
            kind: Kind::Movies,
            events: vec!["grabbed".into()],
            ..Default::default()
        };
        assert_eq!(list_page(&db, &movies, None, 1, 50).await.unwrap().1, 2);
        let by_ids = Filter {
            movie_ids: vec![second],
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &by_ids, None, 1, 50).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].entry.movie_id, Some(second));
    }

    #[tokio::test]
    async fn resolved_filters_match_in_sql_and_page_in_both_directions() {
        use crate::downloads::{NewDownload, NewShowDownload, create, create_for_show};
        use crate::entities::seasons;

        let (db, _dir) = temp_db().await;
        let (movie, _) = seed_movie(&db, 603, "/movies", "The Matrix").await;
        let (show_a, folder_a) = seed_show(&db, "/shows-a", 78804, "Show A").await;
        let (show_b, folder_b) = seed_show(&db, "/shows-b", 78805, "Show B").await;
        for show_id in [show_a, show_b] {
            seasons::ActiveModel {
                show_id: Set(show_id),
                season_number: Set(1),
                monitored: Set(true),
            }
            .insert(&db)
            .await
            .unwrap();
        }
        let ep_a1 = seed_episode(&db, show_a, 1, 1).await;
        let ep_a2 = seed_episode(&db, show_a, 1, 2).await;
        let ep_b1 = seed_episode(&db, show_b, 1, 1).await;
        // Links are stored out of episode order on purpose: the first
        // episode of a download is its earliest by season and number.
        let download_a = create_for_show(
            &db,
            NewShowDownload {
                show_id: show_a,
                show_profile_id: None,
                episode_ids: vec![ep_a2, ep_a1],
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-a".into(),
                release_title: "Show.A.S01.1080p".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 1_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();
        let download_b = create_for_show(
            &db,
            NewShowDownload {
                show_id: show_b,
                show_profile_id: None,
                episode_ids: vec![ep_b1],
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-b".into(),
                release_title: "Show.B.S01.1080p".into(),
                quality_id: 3,
                custom_format_score: 0,
                size: 1_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();

        // No showId and no episodeIds: both resolve through the download.
        let grabbed = record_grabbed_show(
            &db,
            None,
            None,
            format!("{{\"downloadId\":{}}}", download_a.id),
        )
        .await
        .unwrap();
        // The series resolves through the payload episode.
        let imported =
            record_imported_show(&db, None, None, format!("{{\"episodeIds\":[{ep_a2}]}}"))
                .await
                .unwrap();
        // Every source present; the payload client id wins over the
        // download row's.
        let failed_b = record_failed_show(
            &db,
            None,
            None,
            format!(
                "{{\"showId\":{show_b},\"episodeIds\":[{ep_b1}],\"downloadId\":{},\"clientDownloadId\":\"payload-b\"}}",
                download_b.id
            ),
        )
        .await
        .unwrap();
        let unresolved = record_grabbed_show(&db, None, None, "{}".into())
            .await
            .unwrap();
        // The payload showId wins over the download's show.
        let payload_wins = record_failed_show(
            &db,
            None,
            None,
            format!("{{\"showId\":{show_b},\"downloadId\":{}}}", download_a.id),
        )
        .await
        .unwrap();

        let shows_only = |extra: Filter| Filter {
            kind: Kind::Shows,
            ..extra
        };
        let ids_of = |rows: &[Entry]| rows.iter().map(|row| row.entry.id).collect::<Vec<i32>>();

        // Both directions page in SQL with a correct total.
        let ascending = Filter {
            ascending: true,
            ..shows_only(Filter::default())
        };
        let (page, total) = list_page(&db, &ascending, None, 1, 2).await.unwrap();
        assert_eq!(total, 5);
        assert_eq!(ids_of(&page), vec![grabbed.id, imported.id]);
        let (page, total) = list_page(&db, &ascending, None, 3, 2).await.unwrap();
        assert_eq!(total, 5);
        assert_eq!(ids_of(&page), vec![payload_wins.id]);
        let descending = shows_only(Filter::default());
        let (page, _) = list_page(&db, &descending, None, 3, 2).await.unwrap();
        assert_eq!(ids_of(&page), vec![grabbed.id]);

        // Series filter, by each resolution source and by precedence.
        for (series_ids, want) in [
            (vec![show_a], vec![imported.id, grabbed.id]),
            (vec![show_b], vec![payload_wins.id, failed_b.id]),
            (
                vec![show_a, show_b],
                vec![payload_wins.id, failed_b.id, imported.id, grabbed.id],
            ),
        ] {
            let filter = Filter {
                series_ids,
                ..descending.clone()
            };
            let (rows, total) = list_page(&db, &filter, None, 1, 50).await.unwrap();
            assert_eq!(ids_of(&rows), want);
            assert_eq!(total, u64::try_from(want.len()).unwrap());
        }

        // Episode filter: payload first, else the download's first episode.
        for (episode_id, want) in [
            (ep_a1, vec![payload_wins.id, grabbed.id]),
            (ep_a2, vec![imported.id]),
            (ep_b1, vec![failed_b.id]),
        ] {
            let filter = Filter {
                episode_id: Some(episode_id),
                ..descending.clone()
            };
            let (rows, total) = list_page(&db, &filter, None, 1, 50).await.unwrap();
            assert_eq!(ids_of(&rows), want);
            assert_eq!(total, u64::try_from(want.len()).unwrap());
        }

        // Client download filter: payload id, else the download row's.
        for (client_download_id, want) in [
            ("hash-a", vec![payload_wins.id, grabbed.id]),
            ("payload-b", vec![failed_b.id]),
            ("hash-b", vec![]),
        ] {
            let filter = Filter {
                client_download_id: Some(client_download_id.to_owned()),
                ..descending.clone()
            };
            let (rows, total) = list_page(&db, &filter, None, 1, 50).await.unwrap();
            assert_eq!(ids_of(&rows), want);
            assert_eq!(total, u64::try_from(want.len()).unwrap());
        }

        // Scoped to folder A: only resolved-A rows, however they resolved.
        // The payload-wins row stays out despite its folder-A download,
        // and the unresolved row stays out entirely.
        let allowed_a: BTreeSet<i32> = [folder_a].into_iter().collect();
        let (rows, total) = list_page(&db, &descending, Some(&allowed_a), 1, 1)
            .await
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(ids_of(&rows), vec![imported.id]);
        let (rows, _) = list_page(&db, &descending, Some(&allowed_a), 2, 1)
            .await
            .unwrap();
        assert_eq!(ids_of(&rows), vec![grabbed.id]);
        let allowed_b: BTreeSet<i32> = [folder_b].into_iter().collect();
        let scoped_series = Filter {
            series_ids: vec![show_a],
            ..descending.clone()
        };
        assert_eq!(
            list_page(&db, &scoped_series, Some(&allowed_b), 1, 50)
                .await
                .unwrap()
                .1,
            0
        );
        let scoped_episode = Filter {
            episode_id: Some(ep_a1),
            ..descending.clone()
        };
        let (rows, total) = list_page(&db, &scoped_episode, Some(&allowed_a), 1, 50)
            .await
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(ids_of(&rows), vec![grabbed.id]);
        assert_eq!(unresolved.event, "grabbed");

        // Movie rows resolve the client download id the same way.
        let movie_download = create(
            &db,
            NewDownload {
                movie_id: movie,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: None,
                client_download_id: "hash-movie".into(),
                release_title: "The.Matrix.1080p".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 1_000,
                state: "downloading".into(),
            },
        )
        .await
        .unwrap();
        let via_download = record_grabbed(
            &db,
            movie,
            format!("{{\"downloadId\":{}}}", movie_download.id),
        )
        .await
        .unwrap();
        let via_payload =
            record_imported(&db, movie, "{\"clientDownloadId\":\"hash-movie\"}".into())
                .await
                .unwrap();
        record_failed(
            &db,
            movie,
            format!(
                "{{\"downloadId\":{},\"clientDownloadId\":\"other\"}}",
                movie_download.id
            ),
        )
        .await
        .unwrap();
        let by_client = Filter {
            kind: Kind::Movies,
            client_download_id: Some("hash-movie".into()),
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &by_client, None, 1, 50).await.unwrap();
        assert_eq!(total, 2);
        assert_eq!(ids_of(&rows), vec![via_payload.id, via_download.id]);
    }

    #[tokio::test]
    async fn episode_filter_matches_every_episode_in_a_multi_episode_row() {
        let (db, _dir) = temp_db().await;
        let (show_id, _) = seed_show(&db, "/shows", 78804, "Example Show").await;
        crate::entities::seasons::ActiveModel {
            show_id: Set(show_id),
            season_number: Set(1),
            monitored: Set(true),
        }
        .insert(&db)
        .await
        .unwrap();
        let first = seed_episode(&db, show_id, 1, 1).await;
        let second = seed_episode(&db, show_id, 1, 2).await;
        let imported = record_imported_show(
            &db,
            Some(show_id),
            Some(first),
            format!("{{\"episodeIds\":[{first},{second}]}}"),
        )
        .await
        .unwrap();
        let deleted = record_file_deleted_show(
            &db,
            show_id,
            Some(first),
            format!("{{\"fileId\":1,\"episodeIds\":[{first},{second}]}}"),
        )
        .await
        .unwrap();

        for episode_id in [first, second] {
            let filter = Filter {
                kind: Kind::Shows,
                episode_id: Some(episode_id),
                ..Default::default()
            };
            let (rows, total) = list_page(&db, &filter, None, 1, 50).await.unwrap();
            assert_eq!(total, 2, "episode {episode_id} must match both rows");
            assert_eq!(
                rows.iter().map(|row| row.entry.id).collect::<Vec<_>>(),
                vec![deleted.id, imported.id]
            );
        }
    }

    #[tokio::test]
    async fn show_and_episode_columns_carry_the_target_without_a_payload() {
        let (db, _dir) = temp_db().await;
        let (show_id, show_folder) = seed_show(&db, "/shows", 78804, "Example Show").await;
        crate::entities::seasons::ActiveModel {
            show_id: Set(show_id),
            season_number: Set(1),
            monitored: Set(true),
        }
        .insert(&db)
        .await
        .unwrap();
        let episode_id = seed_episode(&db, show_id, 1, 1).await;

        // No showId or episodeIds in the payload: the columns alone say
        // which show and episode this event belongs to.
        let row = record_failed_show(&db, Some(show_id), Some(episode_id), "{}".into())
            .await
            .unwrap();
        assert_eq!(row.show_id, Some(show_id));
        assert_eq!(row.episode_id, Some(episode_id));
        assert_eq!(row.movie_id, None);

        let (rows, total) = list_page(&db, &Filter::default(), None, 1, 50)
            .await
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].show_id, Some(show_id));
        assert_eq!(rows[0].show_title.as_deref(), Some("Example Show"));
        assert_eq!(rows[0].show_year, Some(2026));
        assert_eq!(rows[0].episode_id, Some(episode_id));

        let by_show = Filter {
            show_id: Some(show_id),
            ..Default::default()
        };
        assert_eq!(list_page(&db, &by_show, None, 1, 50).await.unwrap().1, 1);
        let by_other_show = Filter {
            show_id: Some(show_id + 100),
            ..Default::default()
        };
        assert_eq!(
            list_page(&db, &by_other_show, None, 1, 50).await.unwrap().1,
            0
        );
        let by_episode = Filter {
            kind: Kind::Shows,
            episode_id: Some(episode_id),
            ..Default::default()
        };
        assert_eq!(list_page(&db, &by_episode, None, 1, 50).await.unwrap().1, 1);

        // The columns scope the row to its show's library, with no payload
        // to resolve.
        let allowed: BTreeSet<i32> = [show_folder].into_iter().collect();
        let shows = Filter {
            kind: Kind::Shows,
            ..Default::default()
        };
        assert_eq!(
            list_page(&db, &shows, Some(&allowed), 1, 50)
                .await
                .unwrap()
                .1,
            1
        );
        assert_eq!(
            list_page(&db, &Filter::default(), Some(&allowed), 1, 50)
                .await
                .unwrap()
                .1,
            1
        );

        // Deleting the show sets both columns null; the row stays as a
        // payload-only record.
        crate::shows::delete(&db, show_id).await.unwrap();
        let (rows, total) = list_page(&db, &Filter::default(), None, 1, 50)
            .await
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].entry.show_id, None);
        assert_eq!(rows[0].entry.episode_id, None);
        assert_eq!(rows[0].show_id, None);
    }

    #[tokio::test]
    async fn imported_show_finds_rows_without_a_show_id() {
        use crate::entities::seasons;

        let (db, _dir) = temp_db().await;
        let (show_id, _) = seed_show(&db, "/shows", 78804, "Example Show").await;
        let (other_id, _) = seed_show(&db, "/shows-other", 78805, "Other Show").await;
        seasons::ActiveModel {
            show_id: Set(show_id),
            season_number: Set(1),
            monitored: Set(true),
        }
        .insert(&db)
        .await
        .unwrap();
        let episode_id = seed_episode(&db, show_id, 1, 1).await;
        let by_payload = record_imported_show(&db, None, None, format!("{{\"showId\":{show_id}}}"))
            .await
            .unwrap();
        let by_episode = record_imported_show(
            &db,
            None,
            None,
            format!("{{\"episodeIds\":[{episode_id}]}}"),
        )
        .await
        .unwrap();
        let direct = record_imported_show(&db, Some(show_id), None, "{}".into())
            .await
            .unwrap();
        record_imported_show(&db, None, None, format!("{{\"showId\":{other_id}}}"))
            .await
            .unwrap();

        let rows = imported_show(&db, show_id).await.unwrap();
        assert_eq!(
            rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![by_payload.id, by_episode.id, direct.id]
        );
    }

    #[tokio::test]
    async fn deleted_movie_rows_stay_out_of_show_listings_and_deleted_show_rows_stay() {
        let (db, _dir) = temp_db().await;
        let (movie_id, _) = seed_movie(&db, 603, "/movies", "The Matrix").await;
        let (show_id, _) = seed_show(&db, "/shows", 78804, "Example Show").await;
        let movie_row = record_imported(&db, movie_id, "{\"movieTitle\":\"The Matrix\"}".into())
            .await
            .unwrap();
        let show_row = record_grabbed_show(
            &db,
            Some(show_id),
            None,
            format!("{{\"showId\":{show_id}}}"),
        )
        .await
        .unwrap();
        let bare_show_row = record_failed_show(&db, Some(show_id), None, "{}".into())
            .await
            .unwrap();
        assert_eq!(movie_row.media_kind, "movie");
        assert_eq!(show_row.media_kind, "show");
        assert_eq!(bare_show_row.media_kind, "show");

        crate::movies::delete(&db, movie_id).await.unwrap();
        crate::shows::delete(&db, show_id).await.unwrap();

        let (all, total) = list_page(&db, &Filter::default(), None, 1, 50)
            .await
            .unwrap();
        assert_eq!(total, 3);
        let movie = all
            .iter()
            .find(|row| row.entry.id == movie_row.id)
            .expect("the deleted movie row stays in the native history");
        assert_eq!(movie.entry.movie_id, None);
        assert_eq!(movie.entry.media_kind, "movie");

        let shows = Filter {
            kind: Kind::Shows,
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &shows, None, 1, 50).await.unwrap();
        assert_eq!(total, 2);
        assert!(rows.iter().all(|row| row.entry.media_kind == "show"));
        let bare = rows
            .iter()
            .find(|row| row.entry.id == bare_show_row.id)
            .expect("the bare deleted show row");
        assert_eq!(bare.entry.show_id, None);
        assert_eq!(bare.show_id, None);
        let named = rows
            .iter()
            .find(|row| row.entry.id == show_row.id)
            .expect("the payload-named deleted show row");
        assert_eq!(named.entry.show_id, None);
        assert_eq!(named.show_id, Some(show_id));

        // The movie listing keeps the old rule, so the Radarr history does
        // not gain rows whose movie was deleted.
        let movies = Filter {
            kind: Kind::Movies,
            ..Default::default()
        };
        assert_eq!(list_page(&db, &movies, None, 1, 50).await.unwrap().1, 0);
    }
}
