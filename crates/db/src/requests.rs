//! Native requests (docs/04-database.md, "Request tables", ADR 0013,
//! issue #395): the per-library limit rows, the effective limits and the
//! expiry transition the scheduled task runs. Creating and deciding
//! requests belongs to the endpoints of #396.

use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, Set, SqlErr, Statement,
};
use unseenarr_core::request::State;

use crate::entities::{media_requests, request_limits};
use crate::settings::Overrides;

/// Setting for the most open requests one user may hold in one library
/// (`docs/10-configuration.md`). `0` means unlimited.
pub const MAX_OPEN_PER_USER_KEY: &str = "requests.max_open_per_user";
/// Default for [`MAX_OPEN_PER_USER_KEY`].
pub const DEFAULT_MAX_OPEN_PER_USER: i64 = 20;
/// Setting for how many days a `pending` request stays open before it
/// expires (`docs/10-configuration.md`), applied when the request is
/// created. `0` means requests never expire.
pub const EXPIRY_DAYS_KEY: &str = "requests.expiry_days";
/// Default for [`EXPIRY_DAYS_KEY`].
pub const DEFAULT_EXPIRY_DAYS: i64 = 7;
/// Largest effective expiry window whose seconds fit in a `u64`.
pub const MAX_EXPIRY_DAYS_FOR_SECONDS: i64 = (u64::MAX / 86_400) as i64;

/// The per-library override row for `library_id`, if one exists. A `None`
/// column in the row means the global setting applies.
pub async fn limit_for_library(
    db: &impl ConnectionTrait,
    library_id: i32,
) -> Result<Option<request_limits::Model>, DbErr> {
    request_limits::Entity::find_by_id(library_id).one(db).await
}

/// Writes the per-library override row, replacing any existing one. A
/// negative value is refused by the table check.
pub async fn set_limit(
    db: &impl ConnectionTrait,
    library_id: i32,
    max_open_per_user: Option<i32>,
    expiry_days: Option<i32>,
) -> Result<request_limits::Model, DbErr> {
    let active = request_limits::ActiveModel {
        library_id: Set(library_id),
        max_open_per_user: Set(max_open_per_user),
        expiry_days: Set(expiry_days),
    };
    request_limits::Entity::insert(active)
        .on_conflict(
            OnConflict::column(request_limits::Column::LibraryId)
                .update_columns([
                    request_limits::Column::MaxOpenPerUser,
                    request_limits::Column::ExpiryDays,
                ])
                .to_owned(),
        )
        .exec_without_returning(db)
        .await?;
    Ok(limit_for_library(db, library_id)
        .await?
        .expect("the row was just written or updated"))
}

async fn global_number(
    db: &DatabaseConnection,
    overrides: &Overrides,
    key: &str,
    default: i64,
) -> Result<i64, DbErr> {
    let from_env = overrides
        .get(key)
        .and_then(|raw| raw.expose().trim().parse::<i64>().ok());
    let value = match from_env {
        Some(value) => Some(value),
        None => crate::settings::get_i64(db, key).await?,
    };
    Ok(value.unwrap_or(default).max(0))
}

/// How many open requests one user may hold in `library_id`: the
/// per-library override when its column is set, else the
/// `requests.max_open_per_user` setting (environment override first), else
/// the default. `0` means unlimited.
pub async fn effective_max_open_per_user(
    db: &DatabaseConnection,
    overrides: &Overrides,
    library_id: i32,
) -> Result<i64, DbErr> {
    if let Some(expiry) = limit_for_library(db, library_id).await?
        && let Some(value) = expiry.max_open_per_user
    {
        return Ok(i64::from(value).max(0));
    }
    global_number(
        db,
        overrides,
        MAX_OPEN_PER_USER_KEY,
        DEFAULT_MAX_OPEN_PER_USER,
    )
    .await
}

/// How many days a request created in `library_id` stays open: the
/// per-library override when its column is set, else the
/// `requests.expiry_days` setting (environment override first), else the
/// default. `0` means requests never expire.
pub async fn effective_expiry_days(
    db: &DatabaseConnection,
    overrides: &Overrides,
    library_id: i32,
) -> Result<i64, DbErr> {
    if let Some(row) = limit_for_library(db, library_id).await?
        && let Some(value) = row.expiry_days
    {
        return Ok(i64::from(value).clamp(0, MAX_EXPIRY_DAYS_FOR_SECONDS));
    }
    global_number(db, overrides, EXPIRY_DAYS_KEY, DEFAULT_EXPIRY_DAYS)
        .await
        .map(|days| days.min(MAX_EXPIRY_DAYS_FOR_SECONDS))
}

/// How many open (`pending`, `approved`, `failed`) requests `user_id`
/// holds in `library_id`. Requesters whose account was deleted have no id
/// left to count.
pub async fn count_open(
    db: &DatabaseConnection,
    user_id: &str,
    library_id: i32,
) -> Result<i64, DbErr> {
    let mut open: Option<Condition> = None;
    for state in State::OPEN {
        let condition = media_requests::Column::State.eq(state.as_str());
        open = Some(match open {
            Some(existing) => existing.add(condition),
            None => Condition::any().add(condition),
        });
    }
    let open = open.expect("there is always an open state");
    let count = media_requests::Entity::find()
        .filter(media_requests::Column::RequesterId.eq(user_id))
        .filter(media_requests::Column::LibraryId.eq(library_id))
        .filter(open)
        .count(db)
        .await?;
    Ok(i64::try_from(count).unwrap_or(i64::MAX))
}

/// One request by id, if it exists.
pub async fn find(
    db: &DatabaseConnection,
    id: i32,
) -> Result<Option<media_requests::Model>, DbErr> {
    media_requests::Entity::find_by_id(id).one(db).await
}

/// What a caller creates a request with. Title, year and ids are the
/// snapshot the endpoint copied from the provider lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRequest {
    pub target_kind: String,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub library_id: i32,
    pub root_folder_id: Option<i32>,
    pub quality_profile_id: Option<i32>,
    pub quality_profile_name: Option<String>,
    pub message: Option<String>,
    pub requester_id: Option<String>,
    pub requester_name: String,
    pub expires_at: Option<String>,
}

/// Why creating a request failed.
#[derive(Debug)]
pub enum RequestError {
    /// An open request for the same title in the same library exists (the
    /// partial unique indexes refused the insert).
    AlreadyOpen,
    /// The requester already holds `max_open_per_user` open requests in
    /// this library (the insert's own count refused the row).
    LimitReached,
    Db(DbErr),
}

impl From<DbErr> for RequestError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::AlreadyOpen,
            _ => Self::Db(error),
        }
    }
}

/// Inserts a `pending` request, refusing it when the requester already
/// holds `max_open_per_user` open requests in the library (`0` is
/// unlimited). The count and the insert are one statement, so two
/// creations racing for the last open slot cannot both pass a
/// check-then-insert sequence.
pub async fn create(
    db: &DatabaseConnection,
    new: NewRequest,
    max_open_per_user: i64,
) -> Result<media_requests::Model, RequestError> {
    let now = crate::now();
    let values: Vec<sea_orm::Value> = vec![
        new.target_kind.into(),
        new.tmdb_id.into(),
        new.tvdb_id.into(),
        new.title.into(),
        new.year.into(),
        new.library_id.into(),
        new.root_folder_id.into(),
        new.quality_profile_id.into(),
        new.quality_profile_name.into(),
        new.message.into(),
        new.requester_id.clone().into(),
        new.requester_name.into(),
        new.expires_at.into(),
        now.clone().into(),
        now.into(),
        max_open_per_user.into(),
        new.requester_id.into(),
        new.library_id.into(),
        max_open_per_user.into(),
    ];
    let inserted = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO media_requests (\
                target_kind, tmdb_id, tvdb_id, title, year, library_id, \
                root_folder_id, quality_profile_id, quality_profile_name, \
                message, requester_id, requester_name, state, expires_at, \
                created_at, updated_at) \
             SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?, ?, ? \
             WHERE ? <= 0 OR (\
                SELECT COUNT(*) FROM media_requests \
                WHERE requester_id = ? AND library_id = ? \
                  AND state IN ('pending', 'approved', 'failed')) < ? \
             RETURNING id",
            values,
        ))
        .await?;
    let Some(inserted) = inserted else {
        return Err(RequestError::LimitReached);
    };
    let id: i32 = inserted.try_get("", "id")?;
    find(db, id)
        .await?
        .ok_or_else(|| RequestError::Db(DbErr::Custom("request insert returned no row".into())))
}

/// An open request for the same title in `library_id`, if one exists. A
/// show matches on either id it carries, so a request by TMDB id blocks a
/// later one by the TVDB id the lookup revealed, and the other way round.
pub async fn open_for_target(
    db: &DatabaseConnection,
    target_kind: &str,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    library_id: i32,
) -> Result<Option<media_requests::Model>, DbErr> {
    let mut open: Option<Condition> = None;
    for state in State::OPEN {
        let condition = media_requests::Column::State.eq(state.as_str());
        open = Some(match open {
            Some(existing) => existing.add(condition),
            None => Condition::any().add(condition),
        });
    }
    let mut title: Option<Condition> = None;
    if let Some(tmdb_id) = tmdb_id {
        title = Some(match title {
            Some(existing) => existing.add(media_requests::Column::TmdbId.eq(tmdb_id)),
            None => Condition::any().add(media_requests::Column::TmdbId.eq(tmdb_id)),
        });
    }
    if let Some(tvdb_id) = tvdb_id {
        title = Some(match title {
            Some(existing) => existing.add(media_requests::Column::TvdbId.eq(tvdb_id)),
            None => Condition::any().add(media_requests::Column::TvdbId.eq(tvdb_id)),
        });
    }
    let Some(title) = title else {
        return Ok(None);
    };
    media_requests::Entity::find()
        .filter(media_requests::Column::TargetKind.eq(target_kind))
        .filter(media_requests::Column::LibraryId.eq(library_id))
        .filter(open.expect("there is always an open state"))
        .filter(title)
        .one(db)
        .await
}

/// The caller's own requests, newest first.
pub async fn list_for_user(
    db: &DatabaseConnection,
    user_id: &str,
) -> Result<Vec<media_requests::Model>, DbErr> {
    media_requests::Entity::find()
        .filter(media_requests::Column::RequesterId.eq(user_id))
        .order_by_desc(media_requests::Column::CreatedAt)
        .order_by_desc(media_requests::Column::Id)
        .all(db)
        .await
}

fn inbox_rank(state: &str) -> u8 {
    match State::parse(state) {
        Some(State::Pending) => 0,
        Some(State::Approved) => 1,
        Some(State::Failed) => 2,
        _ => 3,
    }
}

/// The approver inbox: requests of `library_ids` (`None` means every
/// library), `pending` first, then by state rank, newest first within a
/// rank.
pub async fn list_for_libraries(
    db: &DatabaseConnection,
    library_ids: Option<&[i32]>,
) -> Result<Vec<media_requests::Model>, DbErr> {
    if let Some(ids) = library_ids
        && ids.is_empty()
    {
        return Ok(Vec::new());
    }
    let mut query = media_requests::Entity::find();
    if let Some(ids) = library_ids {
        query = query.filter(media_requests::Column::LibraryId.is_in(ids.iter().copied()));
    }
    let mut rows = query.all(db).await?;
    rows.sort_by(|left, right| {
        inbox_rank(&left.state)
            .cmp(&inbox_rank(&right.state))
            .then_with(|| right.created_at.cmp(&left.created_at))
            .then_with(|| right.id.cmp(&left.id))
    });
    Ok(rows)
}

/// One conditional state change: the update repeats the expected state, so
/// a request decided between the read and the update is left alone.
/// Returns whether the row changed.
async fn transition(
    db: &DatabaseConnection,
    id: i32,
    from: State,
    to: State,
    extra: &[(media_requests::Column, sea_orm::sea_query::Value)],
) -> Result<bool, DbErr> {
    let mut update = media_requests::Entity::update_many()
        .col_expr(media_requests::Column::State, Expr::value(to.as_str()))
        .col_expr(media_requests::Column::UpdatedAt, Expr::value(crate::now()));
    for (column, value) in extra {
        update = update.col_expr(*column, Expr::value(value.clone()));
    }
    let changed = update
        .filter(media_requests::Column::Id.eq(id))
        .filter(media_requests::Column::State.eq(from.as_str()))
        .exec(db)
        .await?;
    Ok(changed.rows_affected == 1)
}

fn decided(by: &str, by_name: &str) -> [(media_requests::Column, sea_orm::sea_query::Value); 3] {
    let now = crate::now();
    [
        (media_requests::Column::DecidedBy, by.to_owned().into()),
        (
            media_requests::Column::DecidedByName,
            by_name.to_owned().into(),
        ),
        (media_requests::Column::DecidedAt, now.into()),
    ]
}

/// Moves a request out of `from` into `approved`, recording who decided.
pub async fn mark_approved(
    db: &DatabaseConnection,
    id: i32,
    from: State,
    decided_by: &str,
    decided_by_name: &str,
) -> Result<bool, DbErr> {
    transition(
        db,
        id,
        from,
        State::Approved,
        &decided(decided_by, decided_by_name),
    )
    .await
}

/// Moves a `pending` request to `denied`, recording who decided and the
/// optional reason.
pub async fn mark_denied(
    db: &DatabaseConnection,
    id: i32,
    decided_by: &str,
    decided_by_name: &str,
    reason: Option<&str>,
) -> Result<bool, DbErr> {
    let mut extra = decided(decided_by, decided_by_name).to_vec();
    extra.push((
        media_requests::Column::DenyReason,
        reason.map(str::to_owned).into(),
    ));
    transition(db, id, State::Pending, State::Denied, &extra).await
}

/// Moves a `pending` request to `cancelled`.
pub async fn mark_cancelled(db: &DatabaseConnection, id: i32) -> Result<bool, DbErr> {
    transition(db, id, State::Pending, State::Cancelled, &[]).await
}

/// Moves an `approved` request to `fulfilled`, linked to the movie or show
/// the add produced (or that already held the title). Clears any earlier
/// failure reason.
pub async fn mark_fulfilled(
    db: &DatabaseConnection,
    id: i32,
    movie_id: Option<i32>,
    show_id: Option<i32>,
) -> Result<bool, DbErr> {
    transition(
        db,
        id,
        State::Approved,
        State::Fulfilled,
        &[
            (media_requests::Column::MovieId, movie_id.into()),
            (media_requests::Column::ShowId, show_id.into()),
            (
                media_requests::Column::FailureReason,
                Option::<String>::None.into(),
            ),
        ],
    )
    .await
}

/// Moves an `approved` request to `failed` with the reason named.
pub async fn mark_failed(db: &DatabaseConnection, id: i32, reason: &str) -> Result<bool, DbErr> {
    transition(
        db,
        id,
        State::Approved,
        State::Failed,
        &[(
            media_requests::Column::FailureReason,
            Some(reason.to_owned()).into(),
        )],
    )
    .await
}

/// Moves every due `pending` request to `expired` and returns the rows
/// that changed, oldest expiry first. Due means `expires_at` is set and
/// not after `now` (the stored timestamp format compares as text).
/// Approved and failed requests never expire: the decision already
/// happened. Each update repeats the state and expiry conditions, so a
/// request decided between the read and the update is left alone.
pub async fn expire_due(
    db: &DatabaseConnection,
    now: &str,
) -> Result<Vec<media_requests::Model>, DbErr> {
    let due = media_requests::Entity::find()
        .filter(media_requests::Column::State.eq(State::Pending.as_str()))
        .filter(media_requests::Column::ExpiresAt.is_not_null())
        .filter(media_requests::Column::ExpiresAt.lte(now))
        .order_by_asc(media_requests::Column::ExpiresAt)
        .order_by_asc(media_requests::Column::Id)
        .all(db)
        .await?;
    let mut expired = Vec::new();
    for row in due {
        let changed = media_requests::Entity::update_many()
            .col_expr(
                media_requests::Column::State,
                sea_orm::sea_query::Expr::value(State::Expired.as_str()),
            )
            .col_expr(
                media_requests::Column::UpdatedAt,
                sea_orm::sea_query::Expr::value(now),
            )
            .filter(media_requests::Column::Id.eq(row.id))
            .filter(media_requests::Column::State.eq(State::Pending.as_str()))
            .filter(media_requests::Column::ExpiresAt.lte(now))
            .exec(db)
            .await?;
        if changed.rows_affected == 1 {
            expired.push(media_requests::Model {
                state: State::Expired.as_str().to_owned(),
                updated_at: now.to_owned(),
                ..row
            });
        }
    }
    Ok(expired)
}

#[cfg(test)]
mod tests {
    use sea_orm::{ActiveModelTrait, ConnectionTrait, Statement};

    use super::*;
    use crate::entities::libraries;
    use crate::testing::{insert_user, temp_db};

    const PAST: &str = "2026-01-01T00:00:00.000Z";
    const NOW: &str = "2026-01-02T00:00:00.000Z";
    const FUTURE: &str = "2026-02-01T00:00:00.000Z";

    /// A movie request in the default library with no requester account,
    /// no root folder and no profile.
    async fn insert(
        db: &DatabaseConnection,
        tmdb_id: i32,
        state: State,
        expires_at: Option<&str>,
    ) -> Result<media_requests::Model, DbErr> {
        let library_id = libraries::Entity::find()
            .order_by_asc(libraries::Column::Id)
            .one(db)
            .await?
            .expect("the Default library exists")
            .id;
        media_requests::ActiveModel {
            target_kind: Set("movie".into()),
            tmdb_id: Set(Some(tmdb_id)),
            title: Set(format!("Movie {tmdb_id}")),
            library_id: Set(library_id),
            requester_name: Set("Requester".into()),
            state: Set(state.as_str().into()),
            expires_at: Set(expires_at.map(str::to_owned)),
            created_at: Set(PAST.into()),
            updated_at: Set(PAST.into()),
            ..Default::default()
        }
        .insert(db)
        .await
    }

    async fn state_of(db: &DatabaseConnection, id: i32) -> String {
        find(db, id).await.unwrap().unwrap().state
    }

    #[tokio::test]
    async fn expire_due_expires_only_due_pending_requests() {
        let (db, _dir) = temp_db().await;
        let due = insert(&db, 1, State::Pending, Some(PAST)).await.unwrap();
        let due_at_now = insert(&db, 2, State::Pending, Some(NOW)).await.unwrap();
        let not_yet = insert(&db, 3, State::Pending, Some(FUTURE)).await.unwrap();
        let no_expiry = insert(&db, 4, State::Pending, None).await.unwrap();
        let approved = insert(&db, 5, State::Approved, Some(PAST)).await.unwrap();
        let failed = insert(&db, 6, State::Failed, Some(PAST)).await.unwrap();
        let denied = insert(&db, 7, State::Denied, Some(PAST)).await.unwrap();
        let cancelled = insert(&db, 8, State::Cancelled, Some(PAST)).await.unwrap();
        let fulfilled = insert(&db, 9, State::Fulfilled, Some(PAST)).await.unwrap();

        let expired = expire_due(&db, NOW).await.unwrap();
        assert_eq!(
            expired.iter().map(|row| row.id).collect::<Vec<_>>(),
            [due.id, due_at_now.id]
        );
        assert_eq!(expired[0].state, State::Expired.as_str());
        assert_eq!(expired[0].updated_at, NOW);
        assert_eq!(expired[0].created_at, PAST);

        assert_eq!(state_of(&db, due.id).await, "expired");
        assert_eq!(state_of(&db, due_at_now.id).await, "expired");
        assert_eq!(state_of(&db, not_yet.id).await, "pending");
        assert_eq!(state_of(&db, no_expiry.id).await, "pending");
        assert_eq!(state_of(&db, approved.id).await, "approved");
        assert_eq!(state_of(&db, failed.id).await, "failed");
        assert_eq!(state_of(&db, denied.id).await, "denied");
        assert_eq!(state_of(&db, cancelled.id).await, "cancelled");
        assert_eq!(state_of(&db, fulfilled.id).await, "fulfilled");

        // A second run finds nothing left to expire.
        assert!(expire_due(&db, NOW).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn deleting_a_user_nulls_requester_and_decider_but_keeps_the_names() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "requester").await;
        insert_user(&db, "decider").await;
        let library_id = crate::libraries::default_id(&db).await.unwrap().unwrap();
        let row = media_requests::ActiveModel {
            target_kind: Set("show".into()),
            tvdb_id: Set(Some(2001)),
            title: Set("A Show".into()),
            library_id: Set(library_id),
            requester_id: Set(Some("requester".into())),
            requester_name: Set("Rita Requester".into()),
            state: Set(State::Denied.as_str().into()),
            decided_by: Set(Some("decider".into())),
            decided_by_name: Set(Some("Dan Decider".into())),
            deny_reason: Set(Some("not for the kids".into())),
            created_at: Set(PAST.into()),
            updated_at: Set(PAST.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        assert!(crate::users::delete(&db, "requester").await.unwrap());
        assert!(crate::users::delete(&db, "decider").await.unwrap());

        let kept = find(&db, row.id).await.unwrap().unwrap();
        assert_eq!(kept.requester_id, None);
        assert_eq!(kept.requester_name, "Rita Requester");
        assert_eq!(kept.decided_by, None);
        assert_eq!(kept.decided_by_name.as_deref(), Some("Dan Decider"));
        assert_eq!(kept.deny_reason.as_deref(), Some("not for the kids"));
    }

    #[tokio::test]
    async fn the_table_checks_hold_and_one_open_request_per_title_wins() {
        let (db, _dir) = temp_db().await;
        let library_id = crate::libraries::default_id(&db).await.unwrap().unwrap();
        let backend = db.get_database_backend();
        let sql = |extra: &str| {
            format!(
                "INSERT INTO media_requests (target_kind, tmdb_id, tvdb_id, title, library_id, requester_name, state, created_at, updated_at) \
                 VALUES ({extra}, {library_id}, 'Requester', 'pending', '{PAST}', '{PAST}')"
            )
        };

        // A movie sets a TMDB id only, and must set one.
        assert!(
            db.execute_raw(Statement::from_string(
                backend,
                sql("'movie', 10, 20, 'Both'")
            ))
            .await
            .is_err()
        );
        assert!(
            db.execute_raw(Statement::from_string(
                backend,
                sql("'movie', NULL, NULL, 'None'")
            ))
            .await
            .is_err()
        );
        assert!(
            db.execute_raw(Statement::from_string(
                backend,
                sql("'movie', NULL, 20, 'Tvdb'")
            ))
            .await
            .is_err()
        );
        // A show sets a TVDB id, a TMDB id, or both, but not neither.
        assert!(
            db.execute_raw(Statement::from_string(
                backend,
                sql("'show', NULL, NULL, 'None'")
            ))
            .await
            .is_err()
        );
        db.execute_raw(Statement::from_string(
            backend,
            sql("'show', 30, NULL, 'TmdbOnly'"),
        ))
        .await
        .unwrap();
        db.execute_raw(Statement::from_string(
            backend,
            sql("'show', 31, 32, 'Both'"),
        ))
        .await
        .unwrap();

        // One open request per title and library, whoever requests it.
        let first = insert(&db, 40, State::Pending, None).await.unwrap();
        assert!(insert(&db, 40, State::Pending, None).await.is_err());
        assert!(insert(&db, 40, State::Failed, None).await.is_err());

        // Once the first is denied, the title is free again.
        db.execute_raw(Statement::from_string(
            backend,
            format!(
                "UPDATE media_requests SET state = 'denied' WHERE id = {}",
                first.id
            ),
        ))
        .await
        .unwrap();
        insert(&db, 40, State::Pending, None).await.unwrap();

        // The same title in another library is a different request.
        let kids = crate::libraries::create(&db, "Kids".into()).await.unwrap();
        media_requests::ActiveModel {
            target_kind: Set("movie".into()),
            tmdb_id: Set(Some(40)),
            title: Set("Movie 40".into()),
            library_id: Set(kids.library.id),
            requester_name: Set("Requester".into()),
            state: Set(State::Pending.as_str().into()),
            created_at: Set(PAST.into()),
            updated_at: Set(PAST.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_request_cannot_link_both_a_movie_and_a_show() {
        let (db, _dir) = temp_db().await;
        let backend = db.get_database_backend();
        let exec = |sql: String| db.execute_raw(Statement::from_string(backend, sql));
        exec(
            "INSERT INTO root_folders (path, library_id, created_at) \
             VALUES ('/movies', 1, '2026-01-01T00:00:00.000Z')"
                .into(),
        )
        .await
        .unwrap();
        exec(
            "INSERT INTO movies (tmdb_id, title, sort_title, year, status, root_folder_id, folder_name, monitored, minimum_availability, added_at, updated_at) \
             VALUES (603, 'The Matrix', 'matrix', 1999, 'released', 1, 'The Matrix (1999)', 1, 'released', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')"
                .into(),
        )
        .await
        .unwrap();
        exec(
            "INSERT INTO shows (tmdb_id, metadata_provider, title, sort_title, year, status, series_type, root_folder_id, folder_name, monitored, added_at, updated_at) \
             VALUES (1001, 'tmdb', 'A Show', 'a show', 2020, 'continuing', 'standard', 1, 'A Show', 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')"
                .into(),
        )
        .await
        .unwrap();
        let linked = |movie_id: &str, show_id: &str| {
            format!(
                "INSERT INTO media_requests (target_kind, tmdb_id, title, library_id, requester_name, state, movie_id, show_id, created_at, updated_at) \
                 VALUES ('movie', 603, 'The Matrix', 1, 'Requester', 'fulfilled', {movie_id}, {show_id}, '{PAST}', '{PAST}')"
            )
        };
        exec(linked("1", "NULL")).await.unwrap();
        exec(linked("NULL", "1")).await.unwrap();
        assert!(exec(linked("1", "1")).await.is_err());
    }

    #[tokio::test]
    async fn limits_fall_back_from_library_row_to_setting_to_default() {
        let (db, _dir) = temp_db().await;
        let library_id = crate::libraries::default_id(&db).await.unwrap().unwrap();
        let empty = Overrides::default();
        assert_eq!(
            effective_max_open_per_user(&db, &empty, library_id)
                .await
                .unwrap(),
            DEFAULT_MAX_OPEN_PER_USER
        );
        assert_eq!(
            effective_expiry_days(&db, &empty, library_id)
                .await
                .unwrap(),
            DEFAULT_EXPIRY_DAYS
        );

        crate::settings::set_i64(&db, MAX_OPEN_PER_USER_KEY, 3)
            .await
            .unwrap();
        crate::settings::set_i64(&db, EXPIRY_DAYS_KEY, 0)
            .await
            .unwrap();
        assert_eq!(
            effective_max_open_per_user(&db, &empty, library_id)
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            effective_expiry_days(&db, &empty, library_id)
                .await
                .unwrap(),
            0
        );

        // The environment wins over the stored global setting.
        let env = Overrides::from_vars([(
            "UNSEENARR_SETTING_REQUESTS_MAX_OPEN_PER_USER".to_owned(),
            "9".to_owned(),
        )]);
        assert_eq!(
            effective_max_open_per_user(&db, &env, library_id)
                .await
                .unwrap(),
            9
        );

        // A set per-library column wins over both, and upsert replaces it.
        let row = set_limit(&db, library_id, Some(5), None).await.unwrap();
        assert_eq!(row.max_open_per_user, Some(5));
        assert_eq!(row.expiry_days, None);
        assert_eq!(
            effective_max_open_per_user(&db, &env, library_id)
                .await
                .unwrap(),
            5
        );
        // An unset column still falls back to the global setting.
        assert_eq!(
            effective_expiry_days(&db, &empty, library_id)
                .await
                .unwrap(),
            0
        );

        // A library with no row of its own uses the environment value.
        let kids = crate::libraries::create(&db, "Kids".into()).await.unwrap();
        assert_eq!(
            effective_max_open_per_user(&db, &env, kids.library.id)
                .await
                .unwrap(),
            9
        );
        set_limit(&db, kids.library.id, None, Some(30))
            .await
            .unwrap();
        assert_eq!(
            effective_expiry_days(&db, &empty, kids.library.id)
                .await
                .unwrap(),
            30
        );
        assert_eq!(
            effective_max_open_per_user(&db, &env, kids.library.id)
                .await
                .unwrap(),
            9
        );
        assert!(
            set_limit(&db, kids.library.id, Some(-1), None)
                .await
                .is_err()
        );

        let huge = Overrides::from_vars([(
            "UNSEENARR_SETTING_REQUESTS_EXPIRY_DAYS".to_owned(),
            i64::MAX.to_string(),
        )]);
        assert_eq!(
            effective_expiry_days(&db, &huge, library_id).await.unwrap(),
            MAX_EXPIRY_DAYS_FOR_SECONDS
        );
    }

    #[tokio::test]
    async fn count_open_counts_only_open_states_for_the_user_and_library() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "fan").await;
        let library_id = crate::libraries::default_id(&db).await.unwrap().unwrap();
        for (state, tmdb_id) in [
            (State::Pending, 51),
            (State::Approved, 52),
            (State::Failed, 53),
            (State::Denied, 54),
            (State::Expired, 55),
        ] {
            let mut active: media_requests::ActiveModel =
                insert(&db, tmdb_id, state, None).await.unwrap().into();
            active.requester_id = Set(Some("fan".into()));
            active.update(&db).await.unwrap();
        }
        insert(&db, 56, State::Pending, None).await.unwrap();

        assert_eq!(count_open(&db, "fan", library_id).await.unwrap(), 3);
        assert_eq!(
            count_open(&db, "someone-else", library_id).await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn create_refuses_past_the_open_limit_inside_the_insert_itself() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "fan").await;
        let library_id = crate::libraries::default_id(&db).await.unwrap().unwrap();
        let new = |tmdb_id: i32| NewRequest {
            target_kind: "movie".to_owned(),
            tmdb_id: Some(tmdb_id),
            tvdb_id: None,
            title: format!("Movie {tmdb_id}"),
            year: None,
            library_id,
            root_folder_id: None,
            quality_profile_id: None,
            quality_profile_name: None,
            message: None,
            requester_id: Some("fan".to_owned()),
            requester_name: "Fan".to_owned(),
            expires_at: None,
        };

        let first = create(&db, new(61), 1).await.unwrap();
        assert_eq!(first.state, State::Pending.as_str());
        assert!(matches!(
            create(&db, new(62), 1).await.unwrap_err(),
            RequestError::LimitReached
        ));
        // Zero is unlimited, as everywhere the limit is read.
        create(&db, new(62), 0).await.unwrap();
        assert_eq!(count_open(&db, "fan", library_id).await.unwrap(), 2);
        // The one-open-per-title indexes still refuse a duplicate.
        assert!(matches!(
            create(&db, new(61), 0).await.unwrap_err(),
            RequestError::AlreadyOpen
        ));
    }

    #[tokio::test]
    async fn a_library_with_requests_cannot_be_deleted() {
        let (db, _dir) = temp_db().await;
        let kids = crate::libraries::create(&db, "Kids".into()).await.unwrap();
        let row = media_requests::ActiveModel {
            target_kind: Set("movie".into()),
            tmdb_id: Set(Some(70)),
            title: Set("Movie 70".into()),
            library_id: Set(kids.library.id),
            requester_name: Set("Requester".into()),
            state: Set(State::Pending.as_str().into()),
            created_at: Set(PAST.into()),
            updated_at: Set(PAST.into()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();

        assert!(matches!(
            crate::libraries::delete(&db, kids.library.id).await,
            Err(crate::libraries::LibraryError::InUse)
        ));

        media_requests::Entity::delete_by_id(row.id)
            .exec(&db)
            .await
            .unwrap();
        crate::libraries::delete(&db, kids.library.id)
            .await
            .unwrap();
        assert!(
            crate::libraries::find(&db, kids.library.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_existing_database_gains_the_request_tables_empty() {
        use sea_orm_migration::MigratorTrait;

        let dir = tempfile::tempdir().unwrap();
        let db = crate::open(dir.path()).await.unwrap();
        // The schema m0030 left behind: no request tables yet.
        crate::migration::Migrator::up(&db, Some(30)).await.unwrap();
        assert_eq!(crate::applied_schema_version(&db).await.unwrap(), 30);
        db.close().await.unwrap();

        // Reopening runs m0031 on top of the older schema.
        let db = crate::connect(dir.path()).await.unwrap();
        assert_eq!(
            crate::applied_schema_version(&db).await.unwrap(),
            crate::current_schema_version()
        );
        assert_eq!(media_requests::Entity::find().count(&db).await.unwrap(), 0);
        assert_eq!(request_limits::Entity::find().count(&db).await.unwrap(), 0);
        let library_id = crate::libraries::default_id(&db).await.unwrap().unwrap();
        insert(&db, 60, State::Pending, None).await.unwrap();
        assert_eq!(count_open(&db, "nobody", library_id).await.unwrap(), 0);
        db.close().await.unwrap();
    }
}
