//! AI providers (docs/04-database.md, "AI provider table"). The API key
//! arrives encrypted and is never returned by this module.

use std::fmt;

use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, QueryOrder, Set,
    SqlErr,
};

use crate::entities::ai_providers;

/// What a caller sets on a provider.
#[derive(Clone, PartialEq)]
pub struct Values {
    pub name: String,
    pub kind: String,
    pub url: String,
    /// The encrypted key, as `secret::encrypt` returns it. `None` means no
    /// key is stored.
    pub api_key: Option<String>,
    pub model: String,
    pub enabled: bool,
}

// Manual `Debug`: the derived one would print the stored API key (ADR 0011).
impl fmt::Debug for Values {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Values")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("url", &self.url)
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| crate::secret::REDACTED),
            )
            .field("model", &self.model)
            .field("enabled", &self.enabled)
            .finish()
    }
}

#[derive(Debug)]
pub enum ProviderError {
    NotFound,
    NameTaken,
    Db(DbErr),
}

impl From<DbErr> for ProviderError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::NameTaken,
            _ => Self::Db(error),
        }
    }
}

/// Every provider, by name.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<ai_providers::Model>, DbErr> {
    ai_providers::Entity::find()
        .order_by_asc(ai_providers::Column::Name)
        .all(db)
        .await
}

pub async fn find(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<ai_providers::Model>, DbErr> {
    ai_providers::Entity::find_by_id(id).one(db).await
}

/// Refuses a plain-text key at the write boundary (ADR 0011). `None` means
/// no key. The error names only the field, never the value.
fn check_api_key(value: &Option<String>) -> Result<(), DbErr> {
    match value {
        None => Ok(()),
        Some(stored) if crate::secret::is_ciphertext(stored) => Ok(()),
        Some(_) => Err(DbErr::Custom("ai provider api_key is not encrypted".into())),
    }
}

pub async fn create(
    db: &DatabaseConnection,
    values: Values,
) -> Result<ai_providers::Model, ProviderError> {
    check_api_key(&values.api_key)?;
    Ok(ai_providers::ActiveModel {
        name: Set(values.name),
        kind: Set(values.kind),
        url: Set(values.url),
        api_key: Set(values.api_key),
        model: Set(values.model),
        enabled: Set(values.enabled),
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
) -> Result<ai_providers::Model, ProviderError> {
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
) -> Result<ai_providers::Model, ProviderError> {
    check_api_key(&values.api_key)?;
    let mut provider: ai_providers::ActiveModel =
        find(db, id).await?.ok_or(ProviderError::NotFound)?.into();
    provider.name = Set(values.name);
    provider.kind = Set(values.kind);
    provider.url = Set(values.url);
    provider.api_key = Set(values.api_key);
    provider.model = Set(values.model);
    provider.enabled = Set(values.enabled);
    Ok(provider.update(db).await?)
}

pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), ProviderError> {
    if ai_providers::Entity::delete_by_id(id)
        .exec(db)
        .await?
        .rows_affected
        == 0
    {
        return Err(ProviderError::NotFound);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp_db;

    fn values(name: &str) -> Values {
        Values {
            name: name.into(),
            kind: "openai_compatible".into(),
            url: "https://api.openai.example/v1".into(),
            api_key: Some("v1:needle-1234:y".into()),
            model: "gpt-test".into(),
            enabled: true,
        }
    }

    #[tokio::test]
    async fn create_update_list_and_delete() {
        let (db, _dir) = temp_db().await;
        let beta = create(&db, values("Beta")).await.unwrap();
        create(&db, values("Alpha")).await.unwrap();
        assert!(matches!(
            create(&db, values("Alpha")).await,
            Err(ProviderError::NameTaken)
        ));

        let names: Vec<_> = list(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|provider| provider.name)
            .collect();
        assert_eq!(names, ["Alpha", "Beta"]);

        let mut changed = values("Beta");
        changed.model = "gpt-changed".into();
        changed.enabled = false;
        let updated = update(&db, beta.id, changed).await.unwrap();
        assert_eq!(updated.model, "gpt-changed");
        assert!(!updated.enabled);
        assert!(matches!(
            update(&db, 999, values("x")).await,
            Err(ProviderError::NotFound)
        ));

        // Clearing the key stores null.
        let mut without_key = values("Beta");
        without_key.api_key = None;
        assert_eq!(
            update(&db, beta.id, without_key).await.unwrap().api_key,
            None
        );

        delete(&db, beta.id).await.unwrap();
        assert!(matches!(
            delete(&db, beta.id).await,
            Err(ProviderError::NotFound)
        ));
    }

    #[tokio::test]
    async fn plain_text_keys_are_refused_and_debug_redacts_them() {
        let (db, _dir) = temp_db().await;

        let mut plain = values("Plain");
        plain.api_key = Some("hunter2-plain".into());
        let debug = format!("{plain:?}");
        assert!(!debug.contains("hunter2-plain"), "{debug}");
        assert!(debug.contains(crate::secret::REDACTED), "{debug}");
        let refused = create(&db, plain).await.unwrap_err();
        assert!(
            !format!("{refused:?}").contains("hunter2-plain"),
            "the error must not carry the value: {refused:?}"
        );
        assert!(list(&db).await.unwrap().is_empty());

        let created = create(&db, values("Encrypted")).await.unwrap();
        let model_debug = format!("{created:?}");
        assert!(!model_debug.contains("needle-1234"), "{model_debug}");
        assert!(
            model_debug.contains(crate::secret::REDACTED),
            "{model_debug}"
        );

        let mut plain_update = values("Encrypted");
        plain_update.api_key = Some("hunter2-plain".into());
        assert!(update(&db, created.id, plain_update).await.is_err());
        assert_eq!(
            find(&db, created.id)
                .await
                .unwrap()
                .unwrap()
                .api_key
                .as_deref(),
            Some("v1:needle-1234:y"),
            "a refused update keeps the stored key"
        );
    }
}
