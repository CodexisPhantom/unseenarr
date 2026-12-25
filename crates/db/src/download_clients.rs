//! Download clients and their tags (docs/04-database.md, "Integration
//! tables"). The password arrives and leaves encrypted: this module never
//! sees plain text.

use std::collections::HashMap;
use std::fmt;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set, SqlErr, TransactionTrait, sea_query::Expr,
};

use crate::entities::{download_client_tags, download_clients, downloads};

/// An client with the ids of its tags, sorted.
#[derive(Debug, Clone, PartialEq)]
pub struct Client {
    pub model: download_clients::Model,
    pub tags: Vec<i32>,
}

/// What a caller sets on an client.
#[derive(Clone, PartialEq)]
pub struct Values {
    pub name: String,
    pub kind: String,
    pub url: String,
    pub username: Option<String>,
    /// The encrypted password, as `secret::encrypt` returns it.
    pub password: Option<String>,
    /// The encrypted API key, as `secret::encrypt` returns it.
    pub api_key: Option<String>,
    pub category: String,
    pub remote_path: Option<String>,
    pub local_path: Option<String>,
    pub enabled: bool,
    /// Delete an imported torrent and its data once its seeding limits are
    /// reached (qBittorrent only; SABnzbd has no seeding).
    pub remove_completed: bool,
    /// 1 to 50. The lower number wins when several clients serve a movie.
    pub priority: i32,
    pub tags: Vec<i32>,
}

// Manual `Debug`: the derived one would print the stored password and API
// key (ADR 0011).
impl fmt::Debug for Values {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Values")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field("username", &self.username)
            .field(
                "password",
                &self.password.as_ref().map(|_| crate::secret::REDACTED),
            )
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| crate::secret::REDACTED),
            )
            .field("category", &self.category)
            .field("remote_path", &self.remote_path)
            .field("local_path", &self.local_path)
            .field("enabled", &self.enabled)
            .field("remove_completed", &self.remove_completed)
            .field("priority", &self.priority)
            .field("tags", &self.tags)
            .finish()
    }
}

#[derive(Debug)]
pub enum ClientError {
    NotFound,
    NameTaken,
    /// A tag id does not exist.
    UnknownTag,
    /// A download outside the final states references the client.
    ActiveDownloads(Vec<downloads::Model>),
    Db(DbErr),
}

impl From<DbErr> for ClientError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::NameTaken,
            Some(SqlErr::ForeignKeyConstraintViolation(_)) => Self::UnknownTag,
            _ => Self::Db(error),
        }
    }
}

/// Every client, by name.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<Client>, DbErr> {
    let models = download_clients::Entity::find()
        .order_by_asc(download_clients::Column::Name)
        .all(db)
        .await?;
    let mut tags: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in download_client_tags::Entity::find()
        .order_by_asc(download_client_tags::Column::TagId)
        .all(db)
        .await?
    {
        tags.entry(link.download_client_id)
            .or_default()
            .push(link.tag_id);
    }
    Ok(models
        .into_iter()
        .map(|model| Client {
            tags: tags.remove(&model.id).unwrap_or_default(),
            model,
        })
        .collect())
}

pub async fn find(db: &impl ConnectionTrait, id: i32) -> Result<Option<Client>, DbErr> {
    let Some(model) = download_clients::Entity::find_by_id(id).one(db).await? else {
        return Ok(None);
    };
    let tags = tags_of(db, id).await?;
    Ok(Some(Client { model, tags }))
}

async fn tags_of(db: &impl ConnectionTrait, id: i32) -> Result<Vec<i32>, DbErr> {
    Ok(download_client_tags::Entity::find()
        .filter(download_client_tags::Column::DownloadClientId.eq(id))
        .order_by_asc(download_client_tags::Column::TagId)
        .all(db)
        .await?
        .into_iter()
        .map(|link| link.tag_id)
        .collect())
}

async fn set_tags(txn: &impl ConnectionTrait, id: i32, tags: &[i32]) -> Result<(), ClientError> {
    download_client_tags::Entity::delete_many()
        .filter(download_client_tags::Column::DownloadClientId.eq(id))
        .exec(txn)
        .await?;
    let mut unique = tags.to_vec();
    unique.sort_unstable();
    unique.dedup();
    for tag_id in unique {
        download_client_tags::ActiveModel {
            download_client_id: Set(id),
            tag_id: Set(tag_id),
        }
        .insert(txn)
        .await?;
    }
    Ok(())
}

/// Refuses a plain-text secret at the write boundary (ADR 0011). `None`
/// means unset. The error names only the field, never the value.
fn check_encrypted(value: &Option<String>, field: &str) -> Result<(), DbErr> {
    match value {
        None => Ok(()),
        Some(stored) if crate::secret::is_ciphertext(stored) => Ok(()),
        Some(_) => Err(DbErr::Custom(format!(
            "download client {field} is not encrypted"
        ))),
    }
}

fn check_secrets(values: &Values) -> Result<(), DbErr> {
    check_encrypted(&values.password, "password")?;
    check_encrypted(&values.api_key, "api_key")
}

pub async fn create(db: &DatabaseConnection, values: Values) -> Result<Client, ClientError> {
    check_secrets(&values)?;
    let txn = db.begin().await?;
    let model = download_clients::ActiveModel {
        name: Set(values.name),
        kind: Set(values.kind),
        url: Set(values.url),
        username: Set(values.username),
        password: Set(values.password),
        api_key: Set(values.api_key),
        category: Set(values.category),
        remote_path: Set(values.remote_path),
        local_path: Set(values.local_path),
        enabled: Set(values.enabled),
        remove_completed: Set(values.remove_completed),
        priority: Set(values.priority),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    set_tags(&txn, model.id, &values.tags).await?;
    txn.commit().await?;
    find(db, model.id).await?.ok_or(ClientError::NotFound)
}

/// Replaces every editable field and the tag set in one transaction.
pub async fn update(
    db: &DatabaseConnection,
    id: i32,
    values: Values,
) -> Result<Client, ClientError> {
    let txn = crate::begin_immediate(db).await?;
    let updated = update_in(&txn, id, values).await?;
    txn.commit().await?;
    Ok(updated)
}

/// [`update`] on an existing transaction. The caller commits or rolls back.
pub async fn update_in(
    db: &impl ConnectionTrait,
    id: i32,
    values: Values,
) -> Result<Client, ClientError> {
    check_secrets(&values)?;
    let mut client: download_clients::ActiveModel = download_clients::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(ClientError::NotFound)?
        .into();
    client.name = Set(values.name);
    client.kind = Set(values.kind);
    client.url = Set(values.url);
    client.username = Set(values.username);
    client.password = Set(values.password);
    client.api_key = Set(values.api_key);
    client.category = Set(values.category);
    client.remote_path = Set(values.remote_path);
    client.local_path = Set(values.local_path);
    client.enabled = Set(values.enabled);
    client.remove_completed = Set(values.remove_completed);
    client.priority = Set(values.priority);
    client.update(db).await?;
    set_tags(db, id, &values.tags).await?;
    find(db, id).await?.ok_or(ClientError::NotFound)
}

/// Stores the client's consecutive unreachable poll count. Rows that are
/// gone are ignored.
pub async fn set_unreachable_polls(
    db: &DatabaseConnection,
    id: i32,
    unreachable_polls: i32,
) -> Result<(), DbErr> {
    download_clients::Entity::update_many()
        .col_expr(
            download_clients::Column::UnreachablePolls,
            Expr::value(unreachable_polls),
        )
        .filter(download_clients::Column::Id.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), ClientError> {
    let txn = crate::begin_immediate(db).await?;
    let active = crate::downloads::list_active_for_client(&txn, id).await?;
    if !active.is_empty() {
        return Err(ClientError::ActiveDownloads(active));
    }
    if download_clients::Entity::delete_by_id(id)
        .exec(&txn)
        .await?
        .rows_affected
        == 0
    {
        return Err(ClientError::NotFound);
    }
    txn.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{movies, root_folders, tags};
    use crate::testing::temp_db;

    fn values(name: &str) -> Values {
        Values {
            name: name.into(),
            kind: "qbittorrent".into(),
            url: "http://qbittorrent:8080".into(),
            username: Some("admin".into()),
            password: Some("v1:pw-needle-5678:y".into()),
            api_key: Some("v1:key-needle-9012:y".into()),
            category: "radarr".into(),
            remote_path: None,
            local_path: None,
            enabled: true,
            remove_completed: false,
            priority: 25,
            tags: vec![],
        }
    }

    async fn tag(db: &DatabaseConnection, label: &str) -> i32 {
        tags::ActiveModel {
            label: Set(label.into()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    async fn seed_movie(db: &DatabaseConnection) -> i32 {
        let root = root_folders::ActiveModel {
            path: Set("/movies".into()),
            created_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        movies::ActiveModel {
            tmdb_id: Set(603),
            title: Set("The Matrix".into()),
            sort_title: Set("matrix".into()),
            year: Set(1999),
            status: Set("released".into()),
            root_folder_id: Set(root.id),
            folder_name: Set("The Matrix (1999)".into()),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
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
    async fn delete_refuses_active_downloads_and_keeps_finished_history() {
        let (db, _dir) = temp_db().await;
        let tag_id = tag(&db, "movies").await;
        let mut client_values = values("Local");
        client_values.tags = vec![tag_id];
        let client = create(&db, client_values).await.unwrap();
        let movie_id = seed_movie(&db).await;
        let mut finished = Vec::new();
        for (key, state) in [
            ("done-imported", "imported"),
            ("done-failed", "failed"),
            ("done-removed", "removed"),
        ] {
            let row = crate::downloads::create(
                &db,
                crate::downloads::NewDownload {
                    movie_id,
                    movie_profile_id: None,
                    indexer_id: None,
                    download_client_id: Some(client.model.id),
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
            finished.push(row.id);
        }
        let active = crate::downloads::create(
            &db,
            crate::downloads::NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: Some(client.model.id),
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
        let queued = crate::downloads::create(
            &db,
            crate::downloads::NewDownload {
                movie_id,
                movie_profile_id: None,
                indexer_id: None,
                download_client_id: Some(client.model.id),
                client_download_id: "queued-hash".into(),
                release_title: "The.Matrix.1999.2160p.BluRay".into(),
                quality_id: 7,
                custom_format_score: 0,
                size: 5,
                state: "queued".into(),
            },
        )
        .await
        .unwrap();

        let error = delete(&db, client.model.id).await.unwrap_err();
        match error {
            ClientError::ActiveDownloads(downloads) => {
                assert_eq!(downloads.len(), 2);
                assert_eq!(downloads[0].id, active.id);
                assert_eq!(downloads[0].release_title, "The.Matrix.1999.1080p.BluRay");
                assert_eq!(downloads[0].state, "downloading");
                assert_eq!(downloads[1].id, queued.id);
                assert_eq!(downloads[1].release_title, "The.Matrix.1999.2160p.BluRay");
                assert_eq!(downloads[1].state, "queued");
            }
            other => panic!("expected active downloads, got {other:?}"),
        }
        let stored = find(&db, client.model.id).await.unwrap().unwrap();
        assert_eq!(stored.tags, [tag_id]);
        for row in [active.id, queued.id] {
            assert_eq!(
                crate::downloads::find(&db, row)
                    .await
                    .unwrap()
                    .unwrap()
                    .download_client_id,
                Some(client.model.id)
            );
        }

        // Only finished rows remain: the delete succeeds and keeps them as history.
        for row in [active.id, queued.id] {
            crate::downloads::mark_removed(&db, row, false, "Removed from queue")
                .await
                .unwrap()
                .unwrap();
        }
        delete(&db, client.model.id).await.unwrap();
        assert!(find(&db, client.model.id).await.unwrap().is_none());
        assert!(
            download_client_tags::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
        for row in finished.into_iter().chain([active.id, queued.id]) {
            let stored = crate::downloads::find(&db, row).await.unwrap().unwrap();
            assert_eq!(stored.download_client_id, None);
        }
    }

    #[tokio::test]
    async fn create_update_list_and_delete() {
        let (db, _dir) = temp_db().await;
        let (a, b) = (tag(&db, "a").await, tag(&db, "b").await);

        let mut with_tags = values("Beta");
        with_tags.tags = vec![b, a, a];
        let beta = create(&db, with_tags).await.unwrap();
        assert_eq!(beta.tags, [a, b]);
        create(&db, values("Alpha")).await.unwrap();
        assert!(matches!(
            create(&db, values("Alpha")).await,
            Err(ClientError::NameTaken)
        ));
        let mut unknown = values("Gamma");
        unknown.tags = vec![999];
        assert!(matches!(
            create(&db, unknown).await,
            Err(ClientError::UnknownTag)
        ));
        assert!(
            find(&db, beta.model.id).await.unwrap().is_some()
                && list(&db).await.unwrap().len() == 2,
            "a failed create leaves nothing behind"
        );

        let names: Vec<_> = list(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.model.name)
            .collect();
        assert_eq!(names, ["Alpha", "Beta"]);

        let mut changed = values("Beta");
        changed.category = "movies".into();
        changed.remove_completed = true;
        changed.priority = 10;
        changed.tags = vec![a];
        let updated = update(&db, beta.model.id, changed).await.unwrap();
        assert_eq!(
            (updated.model.category.as_str(), updated.tags),
            ("movies", vec![a])
        );
        assert!(updated.model.remove_completed);
        assert_eq!(updated.model.priority, 10);
        assert_eq!(beta.model.priority, 25);
        assert!(matches!(
            update(&db, 999, values("x")).await,
            Err(ClientError::NotFound)
        ));

        delete(&db, beta.model.id).await.unwrap();
        assert!(matches!(
            delete(&db, beta.model.id).await,
            Err(ClientError::NotFound)
        ));
        let links = download_client_tags::Entity::find().all(&db).await.unwrap();
        assert!(links.is_empty(), "tag links are deleted with the client");
    }

    #[tokio::test]
    async fn set_unreachable_polls_persists_the_count() {
        let (db, _dir) = temp_db().await;
        let created = create(&db, values("Polls")).await.unwrap();
        assert_eq!(created.model.unreachable_polls, 0);
        set_unreachable_polls(&db, created.model.id, 3)
            .await
            .unwrap();
        assert_eq!(
            find(&db, created.model.id)
                .await
                .unwrap()
                .unwrap()
                .model
                .unreachable_polls,
            3
        );
        set_unreachable_polls(&db, created.model.id, 0)
            .await
            .unwrap();
        assert_eq!(
            find(&db, created.model.id)
                .await
                .unwrap()
                .unwrap()
                .model
                .unreachable_polls,
            0
        );
    }

    #[tokio::test]
    async fn plain_text_secrets_are_refused_and_debug_redacts_them() {
        let (db, _dir) = temp_db().await;

        for (name, plain) in [("PlainPw", "pw-hunter2"), ("PlainKey", "key-hunter2")] {
            let mut refused_values = values(name);
            if name == "PlainPw" {
                refused_values.password = Some(plain.into());
            } else {
                refused_values.api_key = Some(plain.into());
            }
            let debug = format!("{refused_values:?}");
            assert!(!debug.contains(plain), "{debug}");
            let refused = create(&db, refused_values).await.unwrap_err();
            assert!(
                !format!("{refused:?}").contains(plain),
                "the error must not carry the value: {refused:?}"
            );
        }
        assert!(
            list(&db).await.unwrap().is_empty(),
            "a refused create leaves nothing behind"
        );

        let created = create(&db, values("Encrypted")).await.unwrap();
        let model_debug = format!("{:?}", created.model);
        assert!(!model_debug.contains("pw-needle-5678"), "{model_debug}");
        assert!(!model_debug.contains("key-needle-9012"), "{model_debug}");
        assert!(
            model_debug.contains(crate::secret::REDACTED),
            "{model_debug}"
        );

        let mut plain_update = values("Encrypted");
        plain_update.password = Some("pw-hunter2".into());
        assert!(update(&db, created.model.id, plain_update).await.is_err());
        assert_eq!(
            find(&db, created.model.id)
                .await
                .unwrap()
                .unwrap()
                .model
                .password
                .as_deref(),
            Some("v1:pw-needle-5678:y"),
            "a refused update keeps the stored password"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_delete_sees_an_active_download_committed_first() {
        let (db, _dir) = temp_db().await;
        let client = create(&db, values("Local")).await.unwrap();
        let movie_id = seed_movie(&db).await;
        let hold = crate::begin_immediate(&db).await.unwrap();
        downloads::ActiveModel {
            movie_id: Set(Some(movie_id)),
            movie_profile_id: Set(None),
            download_client_id: Set(Some(client.model.id)),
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
        let id = client.model.id;
        let ready = std::sync::Arc::new(tokio::sync::Notify::new());
        let task_ready = ready.clone();
        let task_db = db.clone();
        let removed = tokio::spawn(async move {
            task_ready.notify_one();
            delete(&task_db, id).await
        });
        ready.notified().await;
        hold.commit().await.unwrap();
        assert!(matches!(
            removed.await.unwrap(),
            Err(ClientError::ActiveDownloads(_))
        ));
        assert!(find(&db, id).await.unwrap().is_some());
        assert_eq!(
            crate::downloads::list_active_for_client(&db, id)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn poll_count_is_a_noop_when_the_client_is_deleted_concurrently() {
        let (db, _dir) = temp_db().await;
        let created = create(&db, values("Polling")).await.unwrap();
        let id = created.model.id;
        let hold = crate::begin_immediate(&db).await.unwrap();
        let task_db = db.clone();
        let updated = tokio::spawn(async move { set_unreachable_polls(&task_db, id, 3).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        download_clients::Entity::delete_by_id(id)
            .exec(&hold)
            .await
            .unwrap();
        hold.commit().await.unwrap();
        updated.await.unwrap().unwrap();
        assert!(find(&db, id).await.unwrap().is_none());
        set_unreachable_polls(&db, 999, 3).await.unwrap();
    }
}
