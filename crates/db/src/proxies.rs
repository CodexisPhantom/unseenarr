//! Named proxies for indexer traffic (issue #719, docs/04-database.md). The
//! proxy URL can carry credentials, so it arrives encrypted and leaves the
//! repository only as ciphertext; the API decrypts it where it is needed.

use std::collections::HashMap;
use std::fmt;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set, SqlErr, Statement, sea_query::Expr,
};

use crate::entities::{indexers, proxies};
use crate::secret::{Secret, SecretKey};
use crate::settings::Overrides;

/// The proxy entry migrated from the old global proxy and updated by the
/// legacy proxy environment variables.
pub const DEFAULT_NAME: &str = "Default";
/// The legacy setting key that `UNSEENARR_SETTING_PROXY_URL` overrides.
pub const LEGACY_URL_KEY: &str = "proxy.url";
/// The legacy setting key that `UNSEENARR_SETTING_PROXY_BYPASS_LOCAL`
/// overrides.
pub const LEGACY_BYPASS_LOCAL_KEY: &str = "proxy.bypass_local";

/// The `Proxy` response fields the legacy environment variables set on the
/// `Default` proxy. Those fields are read-only until the variables are gone.
pub fn overridden_fields(overrides: &Overrides, name: &str) -> Vec<&'static str> {
    if name != DEFAULT_NAME {
        return Vec::new();
    }
    let mut fields = Vec::new();
    if overrides.contains(LEGACY_URL_KEY) {
        fields.push("url");
    }
    if overrides.contains(LEGACY_BYPASS_LOCAL_KEY) {
        fields.push("bypassLocal");
    }
    fields
}

/// A proxy with the number of indexers assigned to it.
#[derive(Debug, Clone, PartialEq)]
pub struct Proxy {
    pub model: proxies::Model,
    pub indexer_count: i64,
}

/// What a caller sets on a proxy.
#[derive(Clone, PartialEq)]
pub struct Values {
    pub name: String,
    /// The encrypted URL, as `secret::encrypt` returns it.
    pub url: String,
    pub bypass_local: bool,
}

// Manual `Debug`: the stored URL is a secret.
impl fmt::Debug for Values {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Values")
            .field("name", &self.name)
            .field("url", &crate::secret::REDACTED)
            .field("bypass_local", &self.bypass_local)
            .finish()
    }
}

#[derive(Debug)]
pub enum ProxyError {
    NotFound,
    NameTaken,
    /// Indexers use the proxy and the delete chose no replacement.
    InUse {
        indexer_count: i64,
    },
    ReplacementIsSelf,
    ReplacementNotFound,
    Db(DbErr),
}

impl From<DbErr> for ProxyError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::NameTaken,
            _ => Self::Db(error),
        }
    }
}

fn check_url(url: &str) -> Result<(), DbErr> {
    if crate::secret::is_ciphertext(url) {
        Ok(())
    } else {
        Err(DbErr::Custom("proxy url is not encrypted".into()))
    }
}

/// Every proxy, by name, with how many indexers use it.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<Proxy>, DbErr> {
    let models = proxies::Entity::find()
        .order_by_asc(proxies::Column::Name)
        .all(db)
        .await?;
    // Only `proxy_id` is read, so the count works on any schema version that
    // has the proxy column, including the schema a migration test stops at.
    let mut counts: HashMap<i32, i64> = HashMap::new();
    for row in db
        .query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT proxy_id, COUNT(*) AS count FROM indexers \
             WHERE proxy_id IS NOT NULL GROUP BY proxy_id"
                .to_owned(),
        ))
        .await?
    {
        counts.insert(row.try_get("", "proxy_id")?, row.try_get("", "count")?);
    }
    Ok(models
        .into_iter()
        .map(|model| Proxy {
            indexer_count: counts.remove(&model.id).unwrap_or(0),
            model,
        })
        .collect())
}

pub async fn find(db: &impl ConnectionTrait, id: i32) -> Result<Option<proxies::Model>, DbErr> {
    proxies::Entity::find_by_id(id).one(db).await
}

/// How many indexers are assigned to `id`.
pub async fn usage_count(db: &impl ConnectionTrait, id: i32) -> Result<i64, DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT COUNT(*) AS count FROM indexers WHERE proxy_id = ?",
            [id.into()],
        ))
        .await?;
    match row {
        Some(row) => row.try_get("", "count"),
        None => Ok(0),
    }
}

pub async fn create(db: &DatabaseConnection, values: Values) -> Result<proxies::Model, ProxyError> {
    check_url(&values.url)?;
    Ok(proxies::ActiveModel {
        name: Set(values.name),
        url: Set(values.url),
        bypass_local: Set(values.bypass_local),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// Replaces every editable field in one transaction.
pub async fn update(
    db: &DatabaseConnection,
    id: i32,
    values: Values,
) -> Result<proxies::Model, ProxyError> {
    check_url(&values.url)?;
    let txn = crate::begin_immediate(db).await?;
    let result = update_in(&txn, id, values).await;
    match result {
        Ok(model) => {
            txn.commit().await?;
            Ok(model)
        }
        Err(error) => {
            let _ = txn.rollback().await;
            Err(error)
        }
    }
}

/// [`update`] on an existing transaction. The caller commits or rolls back.
pub async fn update_in(
    db: &impl ConnectionTrait,
    id: i32,
    values: Values,
) -> Result<proxies::Model, ProxyError> {
    check_url(&values.url)?;
    let mut proxy: proxies::ActiveModel = find(db, id).await?.ok_or(ProxyError::NotFound)?.into();
    proxy.name = Set(values.name);
    proxy.url = Set(values.url);
    proxy.bypass_local = Set(values.bypass_local);
    Ok(proxy.update(db).await?)
}

/// Deletes a proxy. `replacement` is `None` when the delete did not choose a
/// replacement, `Some(None)` to clear the proxy of every indexer using it and
/// `Some(Some(id))` to move them to another proxy first. A proxy in use is
/// never deleted without one.
pub async fn delete(
    db: &DatabaseConnection,
    id: i32,
    replacement: Option<Option<i32>>,
) -> Result<(), ProxyError> {
    let txn = crate::begin_immediate(db).await?;
    let result: Result<(), ProxyError> = async {
        if proxies::Entity::find_by_id(id).one(&txn).await?.is_none() {
            return Err(ProxyError::NotFound);
        }
        if let Some(Some(target)) = replacement {
            if target == id {
                return Err(ProxyError::ReplacementIsSelf);
            }
            if proxies::Entity::find_by_id(target)
                .one(&txn)
                .await?
                .is_none()
            {
                return Err(ProxyError::ReplacementNotFound);
            }
        }
        let using = indexers::Entity::find()
            .filter(indexers::Column::ProxyId.eq(id))
            .all(&txn)
            .await?
            .len() as i64;
        if using > 0 {
            match replacement {
                None => {
                    return Err(ProxyError::InUse {
                        indexer_count: using,
                    });
                }
                Some(None) => {
                    indexers::Entity::update_many()
                        .col_expr(indexers::Column::ProxyId, Expr::value(Option::<i32>::None))
                        .filter(indexers::Column::ProxyId.eq(id))
                        .exec(&txn)
                        .await?;
                }
                Some(Some(target)) => {
                    indexers::Entity::update_many()
                        .col_expr(indexers::Column::ProxyId, Expr::value(Some(target)))
                        .filter(indexers::Column::ProxyId.eq(id))
                        .exec(&txn)
                        .await?;
                }
            }
        }
        let deleted = proxies::Entity::delete_by_id(id).exec(&txn).await?;
        if deleted.rows_affected == 0 {
            return Err(ProxyError::NotFound);
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            txn.commit().await?;
            Ok(())
        }
        Err(error) => {
            let _ = txn.rollback().await;
            Err(error)
        }
    }
}

fn environment_bypass(overrides: &Overrides) -> Option<bool> {
    overrides.get(LEGACY_BYPASS_LOCAL_KEY).map(|value| {
        !matches!(
            value.expose().to_ascii_lowercase().as_str(),
            "false" | "0" | "no"
        )
    })
}

/// Applies the legacy proxy environment variables (`proxy.url` and
/// `proxy.bypass_local`, from `UNSEENARR_SETTING_PROXY_URL` and
/// `UNSEENARR_SETTING_PROXY_BYPASS_LOCAL`) to the `Default` proxy at startup.
///
/// The environment URL wins over the stored one and creates `Default` when no
/// stored proxy exists. When no URL is set, a `Default` placeholder left by
/// the proxy migration (empty URL) is removed and its indexers are cleared so
/// they connect directly, as before the migration. The URL is stored
/// encrypted like any proxy entered through the API.
pub async fn apply_environment(
    db: &DatabaseConnection,
    secrets: &SecretKey,
    overrides: &Overrides,
) -> Result<(), DbErr> {
    let url = overrides.get(LEGACY_URL_KEY).map(Secret::expose);
    let bypass = environment_bypass(overrides);
    let txn = crate::begin_immediate(db).await?;
    let result: Result<(), DbErr> = async {
        let existing = proxies::Entity::find()
            .filter(proxies::Column::Name.eq(DEFAULT_NAME))
            .one(&txn)
            .await?;
        match (url, existing) {
            (Some(url), Some(row)) => {
                let bypass = bypass.unwrap_or(row.bypass_local);
                let mut active: proxies::ActiveModel = row.into();
                active.url = Set(crate::secret::encrypt(secrets, &Secret::new(url)));
                active.bypass_local = Set(bypass);
                active.update(&txn).await?;
            }
            (Some(url), None) => {
                proxies::ActiveModel {
                    name: Set(DEFAULT_NAME.into()),
                    url: Set(crate::secret::encrypt(secrets, &Secret::new(url))),
                    bypass_local: Set(bypass.unwrap_or(true)),
                    created_at: Set(crate::now()),
                    ..Default::default()
                }
                .insert(&txn)
                .await?;
            }
            (None, Some(row)) if row.url.is_empty() => {
                indexers::Entity::update_many()
                    .col_expr(indexers::Column::ProxyId, Expr::value(Option::<i32>::None))
                    .filter(indexers::Column::ProxyId.eq(row.id))
                    .exec(&txn)
                    .await?;
                proxies::Entity::delete_by_id(row.id).exec(&txn).await?;
            }
            (None, Some(row)) => {
                if let Some(bypass) = bypass {
                    let mut active: proxies::ActiveModel = row.into();
                    active.bypass_local = Set(bypass);
                    active.update(&txn).await?;
                }
            }
            (None, None) => {}
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            txn.commit().await?;
            Ok(())
        }
        Err(error) => {
            let _ = txn.rollback().await;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::testing::temp_db;

    fn values(name: &str) -> Values {
        Values {
            name: name.into(),
            url: "v1:needle-1234:y".into(),
            bypass_local: true,
        }
    }

    async fn indexer(db: &DatabaseConnection, name: &str, proxy_id: Option<i32>) -> i32 {
        crate::indexers::create(
            db,
            crate::indexers::Values {
                name: name.into(),
                kind: "torznab".into(),
                url: "http://indexer.test/api".into(),
                api_key: String::new(),
                categories: json!([]),
                tv_categories: json!([]),
                priority: 25,
                proxy_id,
                enabled: true,
                enable_rss: true,
                enable_automatic_search: true,
                enable_interactive_search: true,
                enable_cross_seed: false,
                minimum_delay_seconds: 0,
                query_limit: 0,
                query_limit_period: "day".into(),
                grab_limit: 0,
                grab_limit_period: "day".into(),
                request_timeout_seconds: crate::indexers::DEFAULT_REQUEST_TIMEOUT_SECONDS,
                minimum_seeders: None,
                seed_ratio: None,
                seed_time_minutes: None,
                season_pack_seed_time_minutes: None,
                seed_rule: "both".into(),
                prefer_magnet: true,
                definition_id: None,
                settings: serde_json::json!({}),
                tags: vec![],
            },
        )
        .await
        .unwrap()
        .model
        .id
    }

    #[tokio::test]
    async fn create_update_list_and_delete() {
        let (db, _dir) = temp_db().await;
        let beta = create(&db, values("Beta")).await.unwrap();
        create(&db, values("Alpha")).await.unwrap();
        assert!(matches!(
            create(&db, values("Alpha")).await,
            Err(ProxyError::NameTaken)
        ));
        let names: Vec<_> = list(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|proxy| proxy.model.name)
            .collect();
        assert_eq!(names, ["Alpha", "Beta"]);

        let mut changed = values("Beta");
        changed.url = "v1:changed:y".into();
        changed.bypass_local = false;
        let updated = update(&db, beta.id, changed).await.unwrap();
        assert_eq!(updated.url, "v1:changed:y");
        assert!(!updated.bypass_local);
        assert!(matches!(
            update(&db, 999, values("Missing")).await,
            Err(ProxyError::NotFound)
        ));
        delete(&db, beta.id, None).await.unwrap();
        assert!(matches!(
            delete(&db, beta.id, None).await,
            Err(ProxyError::NotFound)
        ));
    }

    #[tokio::test]
    async fn plain_text_url_is_refused_and_debug_redacts_it() {
        let (db, _dir) = temp_db().await;
        let mut plain = values("Plain");
        plain.url = "http://user:needle-1234@proxy.example:8080".into();
        assert!(!format!("{plain:?}").contains("needle-1234"));
        assert!(create(&db, plain).await.is_err());
        assert!(list(&db).await.unwrap().is_empty());
        let created = create(&db, values("Encrypted")).await.unwrap();
        assert!(!format!("{created:?}").contains("needle-1234"));
    }

    #[tokio::test]
    async fn a_proxy_in_use_is_only_deleted_after_a_replacement_is_chosen() {
        let (db, _dir) = temp_db().await;
        let first = create(&db, values("First")).await.unwrap();
        let second = create(&db, values("Second")).await.unwrap();
        let indexer_id = indexer(&db, "Indexer", Some(first.id)).await;
        let listed = list(&db).await.unwrap();
        let first_listed = listed.iter().find(|p| p.model.id == first.id).unwrap();
        assert_eq!(first_listed.indexer_count, 1);
        let second_listed = listed.iter().find(|p| p.model.id == second.id).unwrap();
        assert_eq!(second_listed.indexer_count, 0);

        assert!(matches!(
            delete(&db, first.id, None).await,
            Err(ProxyError::InUse { indexer_count: 1 })
        ));
        assert!(matches!(
            delete(&db, first.id, Some(Some(first.id))).await,
            Err(ProxyError::ReplacementIsSelf)
        ));
        assert!(matches!(
            delete(&db, first.id, Some(Some(999))).await,
            Err(ProxyError::ReplacementNotFound)
        ));
        assert!(find(&db, first.id).await.unwrap().is_some());

        delete(&db, first.id, Some(Some(second.id))).await.unwrap();
        assert!(find(&db, first.id).await.unwrap().is_none());
        assert_eq!(
            crate::indexers::find(&db, indexer_id)
                .await
                .unwrap()
                .unwrap()
                .model
                .proxy_id,
            Some(second.id)
        );

        delete(&db, second.id, Some(None)).await.unwrap();
        assert_eq!(
            crate::indexers::find(&db, indexer_id)
                .await
                .unwrap()
                .unwrap()
                .model
                .proxy_id,
            None
        );
    }

    #[tokio::test]
    async fn environment_proxy_creates_and_updates_the_default_row_encrypted() {
        let (db, _dir) = temp_db().await;
        let key = SecretKey::derive("test secret");
        let environment = Overrides::from_vars([(
            "UNSEENARR_SETTING_PROXY_URL".to_owned(),
            "socks5://user:needle@proxy.example:1080".to_owned(),
        )]);
        apply_environment(&db, &key, &environment).await.unwrap();
        let rows = list(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
        let id = rows[0].model.id;
        assert_eq!(rows[0].model.name, "Default");
        assert!(rows[0].model.bypass_local);
        assert!(crate::secret::is_ciphertext(&rows[0].model.url));
        assert!(!rows[0].model.url.contains("needle"));
        assert_eq!(
            crate::secret::decrypt(&key, &rows[0].model.url)
                .unwrap()
                .expose(),
            "socks5://user:needle@proxy.example:1080"
        );

        let changed = Overrides::from_vars([
            (
                "UNSEENARR_SETTING_PROXY_URL".to_owned(),
                "http://proxy2.example:3128".to_owned(),
            ),
            (
                "UNSEENARR_SETTING_PROXY_BYPASS_LOCAL".to_owned(),
                "false".to_owned(),
            ),
        ]);
        assert_eq!(
            overridden_fields(&changed, DEFAULT_NAME),
            ["url", "bypassLocal"]
        );
        assert!(overridden_fields(&changed, "Work").is_empty());
        apply_environment(&db, &key, &changed).await.unwrap();
        let rows = list(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].model.id, id);
        assert!(!rows[0].model.bypass_local);
        assert_eq!(
            crate::secret::decrypt(&key, &rows[0].model.url)
                .unwrap()
                .expose(),
            "http://proxy2.example:3128"
        );

        // Without environment overrides an existing Default proxy stays.
        apply_environment(&db, &key, &Overrides::default())
            .await
            .unwrap();
        let rows = list(&db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].model.id, id);
        assert_eq!(
            crate::secret::decrypt(&key, &rows[0].model.url)
                .unwrap()
                .expose(),
            "http://proxy2.example:3128"
        );
    }
}
