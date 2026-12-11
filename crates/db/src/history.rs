//! History: what happened to a movie, kept for the activity view
//! (docs/04-database.md).

use std::collections::{BTreeSet, HashMap};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, Select, Set,
};

use crate::entities::{history, movies, shows};

/// Records that a release was sent to a download client. `data` is the JSON
/// payload the activity view shows.
pub async fn record_grabbed(
    db: &DatabaseConnection,
    movie_id: i32,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, Some(movie_id), "grabbed", data).await
}

/// Records that a TV release was sent to a download client.
pub async fn record_grabbed_show(
    db: &DatabaseConnection,
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, None, "grabbed", data).await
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
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, None, "imported", data).await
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
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, None, "failed", data).await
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
    data: String,
) -> Result<history::Model, DbErr> {
    record(db, None, "blocklisted", data).await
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

/// Which library a history listing is about. Movie rows carry a
/// `movie_id`; show rows never do (a deleted movie's rows lose theirs to
/// the foreign key and then read as show rows here, which the compat
/// handlers name in their defaults).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    #[default]
    All,
    Movies,
    Shows,
}

/// Narrows a history listing. Every set field must match; `None` (and an
/// empty list) does not narrow.
#[derive(Debug, Default, Clone)]
pub struct Filter {
    pub movie_id: Option<i32>,
    /// Rows of these movies (the compat `movieIds` list).
    pub movie_ids: Vec<i32>,
    pub event: Option<String>,
    /// Rows of these events (the compat `eventType` list, already mapped
    /// to the stored event names).
    pub events: Vec<String>,
    pub kind: Kind,
}

impl Filter {
    fn apply(&self, mut query: Select<history::Entity>) -> Select<history::Entity> {
        if let Some(movie_id) = self.movie_id {
            query = query.filter(history::Column::MovieId.eq(movie_id));
        }
        if !self.movie_ids.is_empty() {
            query = query.filter(history::Column::MovieId.is_in(self.movie_ids.iter().copied()));
        }
        if let Some(event) = &self.event {
            query = query.filter(history::Column::Event.eq(event.as_str()));
        }
        if !self.events.is_empty() {
            query = query.filter(history::Column::Event.is_in(self.events.iter().map(String::as_str)));
        }
        query = match self.kind {
            Kind::All => query,
            Kind::Movies => query.filter(history::Column::MovieId.is_not_null()),
            Kind::Shows => query.filter(history::Column::MovieId.is_null()),
        };
        query
    }
}

/// One history row with the movie or show it belongs to, when that row is
/// still in the library. A deleted movie leaves `movie_id` null (the
/// foreign key sets it null); the payload may still name the title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub entry: history::Model,
    pub movie_title: Option<String>,
    pub movie_year: Option<i32>,
    /// From the payload (`showId`), when the writer recorded one.
    pub show_id: Option<i32>,
    pub show_title: Option<String>,
}

/// One page of matching rows, newest first, and the number of matches.
/// `page` starts at 1. When `allowed_root_folders` is set, only rows of
/// movies in those folders are visible; rows without a movie (TV events,
/// and events whose movie was deleted) stay hidden from a scoped caller,
/// so a scoped account cannot probe other libraries. `None` sees all.
pub async fn list_page(
    db: &DatabaseConnection,
    filter: &Filter,
    allowed_root_folders: Option<&BTreeSet<i32>>,
    page: u64,
    page_size: u64,
) -> Result<(Vec<Entry>, u64), DbErr> {
    let allowed_movie_ids = match allowed_root_folders {
        None => None,
        Some(allowed) if allowed.is_empty() => return Ok((Vec::new(), 0)),
        Some(allowed) => {
            let folders: Vec<i32> = allowed.iter().copied().collect();
            let rows = movies::Entity::find()
                .filter(movies::Column::RootFolderId.is_in(folders))
                .all(db)
                .await?;
            Some(rows.into_iter().map(|movie| movie.id).collect::<Vec<i32>>())
        }
    };

    let mut query = filter.apply(history::Entity::find());
    // Show rows have no movie to scope by folder; a caller listing only
    // shows filters by show itself (the Sonarr compat handler), so the
    // folder restriction applies to movie and mixed listings only.
    if filter.kind != Kind::Shows
        && let Some(movie_ids) = &allowed_movie_ids
    {
        if movie_ids.is_empty() {
            return Ok((Vec::new(), 0));
        }
        query = query.filter(history::Column::MovieId.is_in(movie_ids.iter().copied()));
    }
    let query = query.order_by_desc(history::Column::Id);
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
    let show_ids: Vec<i32> = parsed
        .iter()
        .filter_map(|data| {
            data.get("showId")
                .and_then(serde_json::Value::as_i64)
                .and_then(|id| i32::try_from(id).ok())
        })
        .collect();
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
            let show_id = data
                .get("showId")
                .and_then(serde_json::Value::as_i64)
                .and_then(|id| i32::try_from(id).ok());
            let show = show_id.and_then(|id| show_map.get(&id));
            Entry {
                movie_title: movie
                    .map(|movie| movie.title.clone())
                    .or_else(|| data_string(&data, "movieTitle")),
                movie_year: movie.map(|movie| movie.year),
                show_id,
                show_title: show
                    .map(|show| show.title.clone())
                    .or_else(|| data_string(&data, "showTitle")),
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
    history::ActiveModel {
        movie_id: Set(movie_id),
        event: Set(event.into()),
        data: Set(data),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await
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
                    sort_title: title.to_lowercase(),
                    year: 1999,
                    overview: None,
                    runtime: None,
                    status: "released".into(),
                    in_cinemas: None,
                    digital_release: None,
                    physical_release: None,
                    poster_path: None,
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

    async fn seed_show(db: &DatabaseConnection) -> i32 {
        let folder = root_folders::ActiveModel {
            path: Set("/shows".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        shows::ActiveModel {
            tvdb_id: Set(Some(78804)),
            tmdb_id: Set(None),
            metadata_provider: Set("tvdb".into()),
            title: Set("Example Show".into()),
            sort_title: Set("example show".into()),
            year: Set(2026),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            root_folder_id: Set(folder.id),
            folder_name: Set("Example Show".into()),
            monitored: Set(true),
            monitor_new_items: Set("all".into()),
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
        let show_id = seed_show(&db).await;

        record_grabbed(&db, first, "{}".into()).await.unwrap();
        record_grabbed(&db, second, "{}".into()).await.unwrap();
        record_failed_show(
            &db,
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
        // are not folder-scoped by movie, and the event list narrows.
        let shows = Filter {
            kind: Kind::Shows,
            ..Default::default()
        };
        let (rows, total) = list_page(&db, &shows, Some(&allowed), 1, 50)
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
}
