//! Named compatibility addresses (docs/04-database.md, "Compatibility
//! addresses"). Each address belongs to one media kind and orders the quality
//! profiles it exposes. A quality profile belongs to at most one address.

use std::collections::{HashMap, HashSet};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set, SqlErr,
};

use crate::entities::{compat_address_profiles, compat_addresses, quality_profiles};

/// A named address with its quality profile ids in address order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub id: i32,
    pub media_kind: String,
    pub slug: String,
    pub profile_ids: Vec<i32>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug)]
pub enum AddressError {
    NotFound,
    SlugTaken,
    KindChange,
    InvalidKind,
    InvalidSlug(&'static str),
    EmptyProfiles,
    DuplicateProfile,
    ProfileNotFound,
    ProfileWrongKind,
    ProfileTaken,
    Db(DbErr),
}

impl From<DbErr> for AddressError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(message))
                if message.contains("compat_address_profiles") =>
            {
                Self::ProfileTaken
            }
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::SlugTaken,
            _ => Self::Db(error),
        }
    }
}

const MAX_SLUG_LEN: usize = 64;

/// Normalizes and validates an address slug: trimmed, lowercased, 1 to 64
/// ASCII lowercase letters, digits or `-`.
pub fn validate_slug(text: &str) -> Result<String, &'static str> {
    let slug = text.trim().to_lowercase();
    if slug.is_empty() {
        return Err("must have 1 to 64 characters");
    }
    if slug.len() > MAX_SLUG_LEN {
        return Err("must have 1 to 64 characters");
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("may hold only letters, digits and `-`");
    }
    Ok(slug)
}

fn check_kind(media_kind: &str) -> Result<(), AddressError> {
    if media_kind == crate::profiles::MOVIE || media_kind == crate::profiles::SHOW {
        Ok(())
    } else {
        Err(AddressError::InvalidKind)
    }
}

async fn load_address(
    db: &impl ConnectionTrait,
    model: compat_addresses::Model,
) -> Result<Address, DbErr> {
    let profile_ids = compat_address_profiles::Entity::find()
        .filter(compat_address_profiles::Column::AddressId.eq(model.id))
        .order_by_asc(compat_address_profiles::Column::Position)
        .order_by_asc(compat_address_profiles::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(|link| link.quality_profile_id)
        .collect();
    Ok(Address {
        id: model.id,
        media_kind: model.media_kind,
        slug: model.slug,
        profile_ids,
        created_at: model.created_at,
        updated_at: model.updated_at,
    })
}

/// Every address, by media kind then slug, with its ordered profiles.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<Address>, DbErr> {
    let models = compat_addresses::Entity::find()
        .order_by_asc(compat_addresses::Column::MediaKind)
        .order_by_asc(compat_addresses::Column::Slug)
        .all(db)
        .await?;
    if models.is_empty() {
        return Ok(Vec::new());
    }
    let links = compat_address_profiles::Entity::find()
        .order_by_asc(compat_address_profiles::Column::AddressId)
        .order_by_asc(compat_address_profiles::Column::Position)
        .order_by_asc(compat_address_profiles::Column::Id)
        .all(db)
        .await?;
    let mut by_address: HashMap<i32, Vec<i32>> = HashMap::new();
    for link in links {
        by_address
            .entry(link.address_id)
            .or_default()
            .push(link.quality_profile_id);
    }
    Ok(models
        .into_iter()
        .map(|model| Address {
            profile_ids: by_address.remove(&model.id).unwrap_or_default(),
            id: model.id,
            media_kind: model.media_kind,
            slug: model.slug,
            created_at: model.created_at,
            updated_at: model.updated_at,
        })
        .collect())
}

pub async fn find(db: &DatabaseConnection, id: i32) -> Result<Option<Address>, DbErr> {
    match compat_addresses::Entity::find_by_id(id).one(db).await? {
        Some(model) => Ok(Some(load_address(db, model).await?)),
        None => Ok(None),
    }
}

/// The address of `media_kind` whose slug matches case-insensitively, with
/// its ordered profile ids.
pub async fn find_by_kind_slug(
    db: &DatabaseConnection,
    media_kind: &str,
    slug: &str,
) -> Result<Option<Address>, DbErr> {
    let slug = slug.trim().to_lowercase();
    let Some(model) = compat_addresses::Entity::find()
        .filter(compat_addresses::Column::MediaKind.eq(media_kind))
        .filter(compat_addresses::Column::Slug.eq(slug))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(load_address(db, model).await?))
}

fn validate_profile_ids(profile_ids: &[i32]) -> Result<(), AddressError> {
    if profile_ids.is_empty() {
        return Err(AddressError::EmptyProfiles);
    }
    let mut seen = HashSet::with_capacity(profile_ids.len());
    if profile_ids.iter().any(|id| !seen.insert(*id)) {
        return Err(AddressError::DuplicateProfile);
    }
    Ok(())
}

async fn check_profiles(
    db: &impl ConnectionTrait,
    media_kind: &str,
    profile_ids: &[i32],
    except_address_id: Option<i32>,
) -> Result<(), AddressError> {
    validate_profile_ids(profile_ids)?;
    let profiles = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::Id.is_in(profile_ids.iter().copied()))
        .all(db)
        .await?;
    if profiles.len() != profile_ids.len() {
        return Err(AddressError::ProfileNotFound);
    }
    if profiles
        .iter()
        .any(|profile| profile.media_kind != media_kind)
    {
        return Err(AddressError::ProfileWrongKind);
    }
    let owners = compat_address_profiles::Entity::find()
        .filter(
            compat_address_profiles::Column::QualityProfileId.is_in(profile_ids.iter().copied()),
        )
        .all(db)
        .await?;
    if owners
        .iter()
        .any(|link| Some(link.address_id) != except_address_id)
    {
        return Err(AddressError::ProfileTaken);
    }
    Ok(())
}

async fn slug_taken(
    db: &impl ConnectionTrait,
    media_kind: &str,
    slug: &str,
    except_id: Option<i32>,
) -> Result<bool, DbErr> {
    Ok(compat_addresses::Entity::find()
        .filter(compat_addresses::Column::MediaKind.eq(media_kind))
        .filter(compat_addresses::Column::Slug.eq(slug))
        .all(db)
        .await?
        .iter()
        .any(|model| Some(model.id) != except_id))
}

/// Creates an address with its ordered quality profiles.
pub async fn create(
    db: &DatabaseConnection,
    media_kind: &str,
    slug: String,
    profile_ids: &[i32],
) -> Result<Address, AddressError> {
    check_kind(media_kind)?;
    let slug = validate_slug(&slug).map_err(AddressError::InvalidSlug)?;
    let txn = crate::begin_immediate(db).await?;
    if slug_taken(&txn, media_kind, &slug, None).await? {
        return Err(AddressError::SlugTaken);
    }
    check_profiles(&txn, media_kind, profile_ids, None).await?;
    let now = crate::now();
    let model = compat_addresses::ActiveModel {
        media_kind: Set(media_kind.to_owned()),
        slug: Set(slug),
        created_at: Set(now.clone()),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    for (position, quality_profile_id) in profile_ids.iter().enumerate() {
        compat_address_profiles::ActiveModel {
            address_id: Set(model.id),
            quality_profile_id: Set(*quality_profile_id),
            position: Set(i32::try_from(position).unwrap_or(i32::MAX)),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(load_address(db, model).await?)
}

/// Replaces an address's slug and ordered quality profiles. Changing the
/// profile list changes no title and no file.
pub async fn update(
    db: &DatabaseConnection,
    id: i32,
    media_kind: &str,
    slug: String,
    profile_ids: &[i32],
) -> Result<Address, AddressError> {
    check_kind(media_kind)?;
    let slug = validate_slug(&slug).map_err(AddressError::InvalidSlug)?;
    let txn = crate::begin_immediate(db).await?;
    let current = compat_addresses::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or(AddressError::NotFound)?;
    if current.media_kind != media_kind {
        return Err(AddressError::KindChange);
    }
    if slug_taken(&txn, media_kind, &slug, Some(id)).await? {
        return Err(AddressError::SlugTaken);
    }
    check_profiles(&txn, media_kind, profile_ids, Some(id)).await?;
    let mut active: compat_addresses::ActiveModel = current.into();
    active.media_kind = Set(media_kind.to_owned());
    active.slug = Set(slug);
    active.updated_at = Set(crate::now());
    let model = active.update(&txn).await?;
    compat_address_profiles::Entity::delete_many()
        .filter(compat_address_profiles::Column::AddressId.eq(id))
        .exec(&txn)
        .await?;
    for (position, quality_profile_id) in profile_ids.iter().enumerate() {
        compat_address_profiles::ActiveModel {
            address_id: Set(id),
            quality_profile_id: Set(*quality_profile_id),
            position: Set(i32::try_from(position).unwrap_or(i32::MAX)),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(load_address(db, model).await?)
}

/// Deletes an address and its profile links. Titles and files stay.
pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), AddressError> {
    let result = compat_addresses::Entity::delete_by_id(id).exec(db).await?;
    if result.rows_affected == 0 {
        return Err(AddressError::NotFound);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{self, Values as ProfileValues};
    use crate::testing::temp_db;

    async fn profile(db: &DatabaseConnection, name: &str, kind: &str) -> i32 {
        profiles::create(
            db,
            ProfileValues {
                name: name.to_owned(),
                media_kind: kind.to_owned(),
                upgrade_allowed: true,
                cutoff_quality_id: 7,
                items: serde_json::json!([]),
                language: "any".to_owned(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_format_score: 1,
                protocol_preference: None,
                quality_sizes: None,
                format_scores: Vec::new(),
            },
        )
        .await
        .unwrap()
        .id
    }

    #[tokio::test]
    async fn address_orders_profiles_and_refuses_shared_or_mismatched_ones() {
        let (db, _dir) = temp_db().await;
        let hd = profile(&db, "HD", profiles::MOVIE).await;
        let anime = profile(&db, "Anime HD", profiles::MOVIE).await;
        let show = profile(&db, "HD Show", profiles::SHOW).await;

        let created = create(&db, profiles::MOVIE, "HD".into(), &[anime, hd])
            .await
            .unwrap();
        assert_eq!(created.slug, "hd");
        assert_eq!(created.profile_ids, vec![anime, hd]);

        assert!(matches!(
            create(&db, profiles::MOVIE, "4K".into(), &[hd]).await,
            Err(AddressError::ProfileTaken)
        ));
        assert!(matches!(
            create(&db, profiles::MOVIE, "Bad".into(), &[show]).await,
            Err(AddressError::ProfileWrongKind)
        ));
        assert!(matches!(
            create(&db, profiles::MOVIE, "Empty".into(), &[]).await,
            Err(AddressError::EmptyProfiles)
        ));

        let reordered = update(&db, created.id, profiles::MOVIE, "hd".into(), &[hd, anime])
            .await
            .unwrap();
        assert_eq!(reordered.profile_ids, vec![hd, anime]);
        assert_eq!(
            find_by_kind_slug(&db, profiles::MOVIE, "HD")
                .await
                .unwrap()
                .unwrap()
                .id,
            created.id
        );

        delete(&db, created.id).await.unwrap();
        assert!(matches!(
            delete(&db, created.id).await,
            Err(AddressError::NotFound)
        ));
        assert_eq!(profiles::find(&db, hd).await.unwrap().unwrap().id, hd);

        let first = create(&db, profiles::MOVIE, "first".into(), &[hd])
            .await
            .unwrap();
        let error = compat_address_profiles::ActiveModel {
            address_id: Set(first.id),
            quality_profile_id: Set(hd),
            position: Set(0),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap_err();
        assert!(matches!(
            AddressError::from(error),
            AddressError::ProfileTaken
        ));
    }
}
