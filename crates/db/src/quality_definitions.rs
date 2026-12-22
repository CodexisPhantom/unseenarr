//! Size limits per quality (docs/04-database.md, "Library tables"). The rows
//! are seeded by a migration; there is one per Radarr quality and media kind
//! (`movie` or `show`) and none is created or deleted afterwards. The plain
//! [`list`], [`find`] and [`update`] read the `movie` rows, as their callers
//! (the Radarr paths) always have; the `_for_kind` variants name the kind.

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set,
};

/// The media kind of the movie rows.
pub const MOVIE: &str = "movie";
/// The media kind of the show rows.
pub const SHOW: &str = "show";

use crate::entities::quality_definitions;

/// What a caller sets on a definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Values {
    pub title: String,
    pub min_size: f64,
    pub preferred_size: Option<f64>,
    pub max_size: Option<f64>,
}

/// Every definition of `media_kind`, by quality id. The caller orders them.
pub async fn list_for_kind(
    db: &impl ConnectionTrait,
    media_kind: &str,
) -> Result<Vec<quality_definitions::Model>, DbErr> {
    quality_definitions::Entity::find()
        .filter(quality_definitions::Column::MediaKind.eq(media_kind))
        .order_by_asc(quality_definitions::Column::QualityId)
        .all(db)
        .await
}

/// Every movie definition, by quality id.
pub async fn list(db: &impl ConnectionTrait) -> Result<Vec<quality_definitions::Model>, DbErr> {
    list_for_kind(db, MOVIE).await
}

/// The definition of one quality for `media_kind`.
pub async fn find_for_kind(
    db: &impl ConnectionTrait,
    media_kind: &str,
    quality_id: i32,
) -> Result<Option<quality_definitions::Model>, DbErr> {
    quality_definitions::Entity::find_by_id((media_kind.to_owned(), quality_id))
        .one(db)
        .await
}

pub async fn find(
    db: &impl ConnectionTrait,
    quality_id: i32,
) -> Result<Option<quality_definitions::Model>, DbErr> {
    find_for_kind(db, MOVIE, quality_id).await
}

/// Replaces the values of the `media_kind` row of one quality. `None` when
/// there is no such row.
pub async fn update_for_kind(
    db: &impl ConnectionTrait,
    media_kind: &str,
    quality_id: i32,
    values: Values,
) -> Result<Option<quality_definitions::Model>, DbErr> {
    let Some(current) = find_for_kind(db, media_kind, quality_id).await? else {
        return Ok(None);
    };
    let mut row: quality_definitions::ActiveModel = current.into();
    row.title = Set(values.title);
    row.min_size = Set(values.min_size);
    row.preferred_size = Set(values.preferred_size);
    row.max_size = Set(values.max_size);
    row.update(db).await.map(Some)
}

/// Replaces the values of one movie definition in one transaction.
pub async fn update(
    db: &DatabaseConnection,
    quality_id: i32,
    values: Values,
) -> Result<Option<quality_definitions::Model>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let updated = update_for_kind(&txn, MOVIE, quality_id, values).await?;
    txn.commit().await?;
    Ok(updated)
}

/// Replaces the values of several definitions in one transaction: every row is
/// written or none is. `None` when one of the ids has no row.
pub async fn update_all(
    db: &DatabaseConnection,
    updates: Vec<(i32, Values)>,
) -> Result<Option<Vec<quality_definitions::Model>>, DbErr> {
    let txn = crate::begin_immediate(db).await?;
    let mut updated = Vec::with_capacity(updates.len());
    for (quality_id, values) in updates {
        let Some(row) = update_for_kind(&txn, MOVIE, quality_id, values).await? else {
            return Ok(None);
        };
        updated.push(row);
    }
    txn.commit().await?;
    Ok(Some(updated))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use unseenarr_core::quality::Quality;

    use super::*;
    use crate::testing::temp_db;

    /// A response of `GET /api/v3/qualitydefinition`, recorded from a new
    /// Radarr 7.0.3 (see docs/07-release-scoring.md).
    const RADARR: &str = include_str!("../../../fixtures/radarr/qualitydefinition.json");

    fn number(value: &Value) -> Option<f64> {
        value.as_f64()
    }

    #[tokio::test]
    async fn the_seed_equals_radarrs_defaults_for_every_quality() {
        let (db, _dir) = temp_db().await;
        let seeded = list(&db).await.unwrap();
        let recorded: Vec<Value> = serde_json::from_str(RADARR).unwrap();

        assert_eq!(seeded.len(), Quality::ALL.len());
        assert_eq!(recorded.len(), Quality::ALL.len());
        for quality in Quality::ALL {
            let row = seeded
                .iter()
                .find(|row| row.quality_id == quality.id())
                .unwrap_or_else(|| panic!("no row for {}", quality.name()));
            let radarr = recorded
                .iter()
                .find(|entry| entry["quality"]["id"] == quality.id())
                .unwrap_or_else(|| panic!("Radarr has no {}", quality.name()));
            assert_eq!(radarr["quality"]["name"], quality.name());
            assert_eq!(row.title, radarr["title"].as_str().unwrap());
            assert_eq!(Some(row.min_size), number(&radarr["minSize"]));
            assert_eq!(row.preferred_size, number(&radarr["preferredSize"]));
            assert_eq!(row.max_size, number(&radarr["maxSize"]));
        }
    }

    #[tokio::test]
    async fn the_show_rows_carry_sonarrs_defaults_for_every_tv_quality() {
        let (db, _dir) = temp_db().await;
        let seeded = list_for_kind(&db, SHOW).await.unwrap();
        // Sonarr's DefaultQualityDefinitions, at Radarr ids (docs/07).
        let expected: &[(i32, f64, Option<f64>, Option<f64>)] = &[
            (0, 1.0, Some(95.0), Some(199.9)),
            (1, 2.0, Some(95.0), Some(100.0)),
            (12, 2.0, Some(95.0), Some(100.0)),
            (8, 2.0, Some(95.0), Some(100.0)),
            (2, 2.0, Some(95.0), Some(100.0)),
            (20, 2.0, Some(95.0), Some(100.0)),
            (21, 2.0, Some(95.0), Some(100.0)),
            (4, 3.0, Some(95.0), Some(125.0)),
            (9, 4.0, Some(95.0), Some(125.0)),
            (10, 4.0, Some(95.0), None),
            (14, 3.0, Some(95.0), Some(130.0)),
            (5, 3.0, Some(95.0), Some(130.0)),
            (6, 4.0, Some(95.0), Some(130.0)),
            (15, 4.0, Some(95.0), Some(130.0)),
            (3, 4.0, Some(95.0), Some(130.0)),
            (7, 4.0, Some(95.0), Some(155.0)),
            (30, 35.0, Some(95.0), None),
            (16, 35.0, Some(95.0), Some(199.9)),
            (17, 35.0, Some(95.0), None),
            (18, 35.0, Some(95.0), None),
            (19, 35.0, Some(95.0), None),
            (31, 35.0, Some(95.0), None),
        ];
        assert_eq!(seeded.len(), expected.len());
        for (quality_id, min_size, preferred, max) in expected {
            let row = seeded
                .iter()
                .find(|row| row.quality_id == *quality_id)
                .unwrap_or_else(|| panic!("no show row for quality {quality_id}"));
            assert_eq!(row.media_kind, SHOW);
            let quality = Quality::from_id(*quality_id).unwrap();
            assert!(quality.is_tv(), "{quality_id} is not a TV quality");
            assert_eq!(row.title, quality.name(), "{quality_id}");
            assert_eq!(&row.min_size, min_size, "{quality_id}");
            assert_eq!(&row.preferred_size, preferred, "{quality_id}");
            assert_eq!(&row.max_size, max, "{quality_id}");
        }
        // The kinds are separate rows: changing the show row leaves the
        // movie row of the same quality alone.
        update_for_kind(
            &db,
            SHOW,
            7,
            Values {
                title: "Bluray-1080p".into(),
                min_size: 42.0,
                preferred_size: None,
                max_size: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(find(&db, 7).await.unwrap().unwrap().min_size, 0.0);
    }

    #[tokio::test]
    async fn update_replaces_the_values_and_reports_a_missing_row() {
        let (db, _dir) = temp_db().await;
        let id = Quality::Bluray1080p.id();
        let changed = update(
            &db,
            id,
            Values {
                title: "Blu-ray 1080p".into(),
                min_size: 12.5,
                preferred_size: None,
                max_size: Some(90.0),
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(changed.max_size, Some(90.0));
        assert_eq!(find(&db, id).await.unwrap().unwrap(), changed);
        assert!(
            update(
                &db,
                999,
                Values {
                    title: "x".into(),
                    min_size: 0.0,
                    preferred_size: None,
                    max_size: None,
                },
            )
            .await
            .unwrap()
            .is_none()
        );
    }
}
