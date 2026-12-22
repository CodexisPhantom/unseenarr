//! Users beyond what the auth library stores: the `disabled` flag, roles and
//! direct grants (docs/15-permissions.md).

use std::collections::{BTreeMap, BTreeSet};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, Set, SqlErr, Statement, TransactionTrait,
};

use crate::auth_schema::{account, passkey, session, two_factor, user};
use crate::entities::{
    roles, user_permission_libraries, user_permissions, user_role_libraries, user_roles,
};

/// A role assignment with its library scope (`None` = all libraries).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleAssignment {
    pub role_id: i32,
    pub library_ids: Option<BTreeSet<i32>>,
}

/// A direct permission grant with its library scope (`None` = all libraries).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionGrant {
    pub permission: String,
    pub library_ids: Option<BTreeSet<i32>>,
}

/// A user with the roles and direct grants stored for them.
#[derive(Debug, Clone)]
pub struct UserDetail {
    pub user: user::Model,
    pub disabled: bool,
    /// Ordered by name.
    pub roles: Vec<roles::Model>,
    /// Per-role library scope (`None` = all libraries, `Some(ids)` = those
    /// libraries sorted).
    pub role_scopes: BTreeMap<i32, Option<Vec<i32>>>,
    /// The direct grants, not the effective set.
    pub permissions: BTreeSet<String>,
    /// Per-permission library scope (`None` = all libraries, `Some(ids)` =
    /// those libraries sorted).
    pub permission_scopes: BTreeMap<String, Option<Vec<i32>>>,
}

#[derive(Debug)]
pub enum UserError {
    NotFound,
    EmailTaken,
    NoPasswordAccount,
    LastOwner,
    Db(DbErr),
}

/// Why an ownership transfer was refused.
#[derive(Debug)]
pub enum TransferError {
    NotFound,
    TargetDisabled,
    NotOwner,
    Db(DbErr),
}

impl From<DbErr> for TransferError {
    fn from(error: DbErr) -> Self {
        Self::Db(error)
    }
}

impl From<DbErr> for UserError {
    fn from(error: DbErr) -> Self {
        if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) {
            Self::EmailTaken
        } else {
            Self::Db(error)
        }
    }
}

/// Ids of the disabled users. The auth policy loads them at startup.
pub async fn disabled_ids(db: &impl ConnectionTrait) -> Result<BTreeSet<String>, DbErr> {
    let rows = db
        .query_all_raw(Statement::from_string(
            db.get_database_backend(),
            r#"SELECT id FROM "user" WHERE disabled = 1"#,
        ))
        .await?;
    rows.iter().map(|row| row.try_get("", "id")).collect()
}

/// Whether one user is disabled. The session extractor checks this on every
/// request, so a session that survived the flag being set still stops here.
/// A user with no row reports false, as the role and grant queries do.
pub async fn is_disabled(db: &impl ConnectionTrait, id: &str) -> Result<bool, DbErr> {
    Ok(disabled_flag(db, id).await?.unwrap_or(false))
}

async fn disabled_flag(db: &impl ConnectionTrait, id: &str) -> Result<Option<bool>, DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            r#"SELECT disabled FROM "user" WHERE id = ?"#,
            [id.into()],
        ))
        .await?;
    row.map(|row| row.try_get::<bool>("", "disabled"))
        .transpose()
}

pub async fn set_disabled(
    db: &impl ConnectionTrait,
    id: &str,
    disabled: bool,
) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        db.get_database_backend(),
        r#"UPDATE "user" SET disabled = ? WHERE id = ?"#,
        [disabled.into(), id.into()],
    ))
    .await?;
    Ok(())
}

/// Every user, ordered by name.
pub async fn list(db: &impl ConnectionTrait) -> Result<Vec<UserDetail>, DbErr> {
    let users = user::Entity::find()
        .order_by_asc(user::Column::Name)
        .all(db)
        .await?;
    let disabled = disabled_ids(db).await?;
    let all_roles: BTreeMap<i32, roles::Model> = roles::Entity::find()
        .order_by_asc(roles::Column::Name)
        .all(db)
        .await?
        .into_iter()
        .map(|role| (role.id, role))
        .collect();
    let mut role_rows: BTreeMap<String, Vec<user_roles::Model>> = BTreeMap::new();
    for row in user_roles::Entity::find().all(db).await? {
        role_rows.entry(row.user_id.clone()).or_default().push(row);
    }
    let mut role_libs: BTreeMap<(String, i32), Vec<i32>> = BTreeMap::new();
    for row in user_role_libraries::Entity::find()
        .order_by_asc(user_role_libraries::Column::LibraryId)
        .all(db)
        .await?
    {
        role_libs
            .entry((row.user_id, row.role_id))
            .or_default()
            .push(row.library_id);
    }
    let mut grant_rows: BTreeMap<String, Vec<user_permissions::Model>> = BTreeMap::new();
    for row in user_permissions::Entity::find().all(db).await? {
        grant_rows.entry(row.user_id.clone()).or_default().push(row);
    }
    let mut grant_libs: BTreeMap<(String, String), Vec<i32>> = BTreeMap::new();
    for row in user_permission_libraries::Entity::find()
        .order_by_asc(user_permission_libraries::Column::LibraryId)
        .all(db)
        .await?
    {
        grant_libs
            .entry((row.user_id, row.permission))
            .or_default()
            .push(row.library_id);
    }
    Ok(users
        .into_iter()
        .map(|user| {
            let mut roles = Vec::new();
            let mut role_scopes = BTreeMap::new();
            for assignment in role_rows.remove(&user.id).unwrap_or_default() {
                if let Some(role) = all_roles.get(&assignment.role_id) {
                    let scope = if role.is_owner || assignment.all_libraries {
                        None
                    } else {
                        Some(
                            role_libs
                                .remove(&(user.id.clone(), assignment.role_id))
                                .unwrap_or_default(),
                        )
                    };
                    role_scopes.insert(role.id, scope);
                    roles.push(role.clone());
                }
            }
            roles.sort_by(|a, b| a.name.cmp(&b.name));

            let mut permissions = BTreeSet::new();
            let mut permission_scopes = BTreeMap::new();
            for grant in grant_rows.remove(&user.id).unwrap_or_default() {
                let scope = if grant.all_libraries {
                    None
                } else {
                    Some(
                        grant_libs
                            .remove(&(user.id.clone(), grant.permission.clone()))
                            .unwrap_or_default(),
                    )
                };
                permission_scopes.insert(grant.permission.clone(), scope);
                permissions.insert(grant.permission);
            }

            UserDetail {
                disabled: disabled.contains(&user.id),
                roles,
                role_scopes,
                permissions,
                permission_scopes,
                user,
            }
        })
        .collect())
}

pub async fn find(db: &impl ConnectionTrait, id: &str) -> Result<Option<UserDetail>, DbErr> {
    Ok(list(db)
        .await?
        .into_iter()
        .find(|detail| detail.user.id == id))
}

/// Enabled users who hold the Owner role.
pub async fn enabled_owners(db: &impl ConnectionTrait) -> Result<Vec<String>, DbErr> {
    Ok(list(db)
        .await?
        .into_iter()
        .filter(|detail| !detail.disabled && detail.roles.iter().any(|role| role.is_owner))
        .map(|detail| detail.user.id)
        .collect())
}

/// Changes name and email. Fails with `EmailTaken` on a duplicate email.
pub async fn update_profile(
    db: &DatabaseConnection,
    id: &str,
    name: Option<String>,
    email: Option<String>,
) -> Result<(), UserError> {
    let mut model: user::ActiveModel = user::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(UserError::NotFound)?
        .into();
    if let Some(name) = name {
        model.name = Set(name);
    }
    if let Some(email) = email {
        model.email = Set(Some(email));
    }
    model.updated_at = Set(sea_orm::prelude::ChronoUtc::now());
    model.update(db).await?;
    Ok(())
}

/// Replaces the roles of a user, each scoped to all libraries.
pub async fn set_roles(
    db: &DatabaseConnection,
    id: &str,
    role_ids: &BTreeSet<i32>,
) -> Result<(), DbErr> {
    let assignments: Vec<RoleAssignment> = role_ids
        .iter()
        .map(|&role_id| RoleAssignment {
            role_id,
            library_ids: None,
        })
        .collect();
    set_role_assignments(db, id, &assignments).await
}

async fn replace_role_assignments(
    conn: &impl ConnectionTrait,
    id: &str,
    assignments: &[RoleAssignment],
) -> Result<(), DbErr> {
    user_roles::Entity::delete_many()
        .filter(user_roles::Column::UserId.eq(id))
        .exec(conn)
        .await?;
    if !assignments.is_empty() {
        user_roles::Entity::insert_many(assignments.iter().map(|entry| user_roles::ActiveModel {
            user_id: Set(id.to_owned()),
            role_id: Set(entry.role_id),
            all_libraries: Set(entry.library_ids.is_none()),
        }))
        .exec(conn)
        .await?;
        let mut library_rows = Vec::new();
        for entry in assignments {
            if let Some(libs) = &entry.library_ids {
                for &library_id in libs {
                    library_rows.push(user_role_libraries::ActiveModel {
                        user_id: Set(id.to_owned()),
                        role_id: Set(entry.role_id),
                        library_id: Set(library_id),
                    });
                }
            }
        }
        if !library_rows.is_empty() {
            user_role_libraries::Entity::insert_many(library_rows)
                .exec(conn)
                .await?;
        }
    }
    Ok(())
}

/// Replaces the roles of a user with their per-library scopes.
pub async fn set_role_assignments(
    db: &DatabaseConnection,
    id: &str,
    assignments: &[RoleAssignment],
) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    replace_role_assignments(&txn, id, assignments).await?;
    txn.commit().await
}

/// One user edit. Every field present is applied or none of them is.
#[derive(Debug, Default)]
pub struct UserUpdate {
    pub name: Option<String>,
    pub email: Option<String>,
    pub role_assignments: Option<Vec<RoleAssignment>>,
    pub password_hash: Option<String>,
    pub disabled: Option<bool>,
    pub delete_sessions: bool,
}

/// Applies a [`UserUpdate`] in one transaction: profile, roles, password,
/// the disabled flag and session deletion land together or not at all.
/// Fails with `NoPasswordAccount` when a new password hash is given but the
/// user has no credential account to store it on.
pub async fn update(
    db: &DatabaseConnection,
    id: &str,
    update: &UserUpdate,
) -> Result<(), UserError> {
    let txn = crate::begin_immediate(db).await?;
    update_in(&txn, id, update).await?;
    txn.commit().await?;
    Ok(())
}

/// Applies a [`UserUpdate`] on `conn` without opening a transaction.
pub async fn update_in(
    conn: &impl ConnectionTrait,
    id: &str,
    update: &UserUpdate,
) -> Result<(), UserError> {
    if update.name.is_some() || update.email.is_some() {
        let mut model: user::ActiveModel = user::Entity::find_by_id(id)
            .one(conn)
            .await?
            .ok_or(UserError::NotFound)?
            .into();
        if let Some(name) = &update.name {
            model.name = Set(name.clone());
        }
        if let Some(email) = &update.email {
            model.email = Set(Some(email.clone()));
        }
        model.updated_at = Set(sea_orm::prelude::ChronoUtc::now());
        model.update(conn).await?;
    } else if user::Entity::find_by_id(id).one(conn).await?.is_none() {
        return Err(UserError::NotFound);
    }
    if let Some(assignments) = &update.role_assignments {
        replace_role_assignments(conn, id, assignments).await?;
    }
    if let Some(hash) = &update.password_hash
        && !set_password_in(conn, id, hash).await?
    {
        return Err(UserError::NoPasswordAccount);
    }
    if let Some(disabled) = update.disabled {
        set_disabled(conn, id, disabled).await?;
    }
    if update.delete_sessions {
        delete_sessions_in(conn, id).await?;
    }
    Ok(())
}

/// Ends the sessions a sign-up opened and assigns the first roles, in one
/// transaction. Used when an admin creates a user: either both land or the
/// caller removes the new account and can retry.
pub async fn finish_created_user(
    db: &DatabaseConnection,
    id: &str,
    assignments: &[RoleAssignment],
) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    delete_sessions_in(&txn, id).await?;
    replace_role_assignments(&txn, id, assignments).await?;
    txn.commit().await
}

/// The hash of the password of the credential account, `None` when the user
/// has no password.
pub async fn password_hash(db: &DatabaseConnection, id: &str) -> Result<Option<String>, DbErr> {
    Ok(account::Entity::find()
        .filter(account::Column::UserId.eq(id))
        .filter(account::Column::ProviderId.eq("credential"))
        .one(db)
        .await?
        .and_then(|account| account.password))
}

/// Gives the Owner role to `to` and takes it from `from`, which keeps
/// `keep_role` instead if one is given. The source is an enabled Owner and
/// the target is an enabled user, both checked inside one immediate
/// transaction.
pub async fn transfer_owner(
    db: &DatabaseConnection,
    from: &str,
    to: &str,
    keep_role: Option<i32>,
) -> Result<(), TransferError> {
    let txn = crate::begin_immediate(db).await?;
    let owner_role = roles::Entity::find()
        .filter(roles::Column::IsOwner.eq(true))
        .one(&txn)
        .await?
        .ok_or_else(|| DbErr::Custom("the Owner role is missing".into()))?;
    if disabled_flag(&txn, from).await? != Some(false) {
        txn.rollback().await?;
        return Err(TransferError::NotOwner);
    }
    let removed = user_roles::Entity::delete_by_id((from.to_owned(), owner_role.id))
        .exec(&txn)
        .await?;
    if removed.rows_affected != 1 {
        txn.rollback().await?;
        return Err(TransferError::NotOwner);
    }
    match disabled_flag(&txn, to).await? {
        None => {
            txn.rollback().await?;
            return Err(TransferError::NotFound);
        }
        Some(true) => {
            txn.rollback().await?;
            return Err(TransferError::TargetDisabled);
        }
        Some(false) => {}
    }
    if user_roles::Entity::find_by_id((to.to_owned(), owner_role.id))
        .one(&txn)
        .await?
        .is_none()
    {
        user_roles::ActiveModel {
            user_id: Set(to.to_owned()),
            role_id: Set(owner_role.id),
            all_libraries: Set(true),
        }
        .insert(&txn)
        .await?;
    }
    if let Some(role_id) = keep_role
        && user_roles::Entity::find_by_id((from.to_owned(), role_id))
            .one(&txn)
            .await?
            .is_none()
    {
        user_roles::ActiveModel {
            user_id: Set(from.to_owned()),
            role_id: Set(role_id),
            all_libraries: Set(true),
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(())
}

/// Replaces the direct grants of a user, each scoped to all libraries.
pub async fn set_permissions(
    db: &DatabaseConnection,
    id: &str,
    permissions: &BTreeSet<String>,
) -> Result<(), DbErr> {
    let grants: Vec<PermissionGrant> = permissions
        .iter()
        .map(|permission| PermissionGrant {
            permission: permission.clone(),
            library_ids: None,
        })
        .collect();
    set_scoped_permissions(db, id, &grants).await
}

/// Replaces the direct grants of a user with their per-library scopes.
pub async fn set_scoped_permissions(
    db: &DatabaseConnection,
    id: &str,
    grants: &[PermissionGrant],
) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    set_scoped_permissions_in(&txn, id, grants).await?;
    txn.commit().await
}

/// Replaces the direct grants of a user on `conn` without opening a transaction.
pub async fn set_scoped_permissions_in(
    conn: &impl ConnectionTrait,
    id: &str,
    grants: &[PermissionGrant],
) -> Result<(), DbErr> {
    user_permissions::Entity::delete_many()
        .filter(user_permissions::Column::UserId.eq(id))
        .exec(conn)
        .await?;
    if !grants.is_empty() {
        user_permissions::Entity::insert_many(grants.iter().map(|entry| {
            user_permissions::ActiveModel {
                user_id: Set(id.to_owned()),
                permission: Set(entry.permission.clone()),
                all_libraries: Set(entry.library_ids.is_none()),
            }
        }))
        .exec(conn)
        .await?;
        let mut library_rows = Vec::new();
        for entry in grants {
            if let Some(libs) = &entry.library_ids {
                for &library_id in libs {
                    library_rows.push(user_permission_libraries::ActiveModel {
                        user_id: Set(id.to_owned()),
                        permission: Set(entry.permission.clone()),
                        library_id: Set(library_id),
                    });
                }
            }
        }
        if !library_rows.is_empty() {
            user_permission_libraries::Entity::insert_many(library_rows)
                .exec(conn)
                .await?;
        }
    }
    Ok(())
}

async fn set_password_in(conn: &impl ConnectionTrait, id: &str, hash: &str) -> Result<bool, DbErr> {
    let updated = account::Entity::update_many()
        .col_expr(account::Column::Password, hash.into())
        .col_expr(
            account::Column::UpdatedAt,
            sea_orm::prelude::ChronoUtc::now().into(),
        )
        .filter(account::Column::UserId.eq(id))
        .filter(account::Column::ProviderId.eq("credential"))
        .exec(conn)
        .await?;
    Ok(updated.rows_affected > 0)
}

/// Stores a new password hash on the credential account. Returns false when
/// the user has none.
pub async fn set_password(db: &DatabaseConnection, id: &str, hash: &str) -> Result<bool, DbErr> {
    set_password_in(db, id, hash).await
}

/// Whether the user has a second factor: an enrolled authenticator app or at
/// least one passkey. The `auth.require_two_factor` setting counts either
/// (docs/11-security.md).
pub async fn has_second_factor(db: &DatabaseConnection, id: &str) -> Result<bool, DbErr> {
    let enrolled = user::Entity::find_by_id(id)
        .one(db)
        .await?
        .and_then(|found| found.two_factor_enabled)
        .unwrap_or(false);
    if enrolled {
        return Ok(true);
    }
    let passkeys = passkey::Entity::find()
        .filter(passkey::Column::UserId.eq(id))
        .count(db)
        .await?;
    Ok(passkeys > 0)
}

async fn reset_two_factor_in(conn: &impl ConnectionTrait, id: &str) -> Result<(), DbErr> {
    two_factor::Entity::delete_many()
        .filter(two_factor::Column::UserId.eq(id))
        .exec(conn)
        .await?;
    user::Entity::update_many()
        .col_expr(user::Column::TwoFactorEnabled, false.into())
        .filter(user::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(())
}

/// Clears the authenticator enrolment (the secret and every recovery code),
/// the enabled flag and every session, in one transaction. The
/// Owner-assisted reset (#325) then lets the user sign in with the password
/// alone and enrol again. Passkeys stay.
pub async fn reset_two_factor(db: &DatabaseConnection, id: &str) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    reset_two_factor_in(&txn, id).await?;
    delete_sessions_in(&txn, id).await?;
    txn.commit().await
}

async fn delete_sessions_in(conn: &impl ConnectionTrait, id: &str) -> Result<(), DbErr> {
    session::Entity::delete_many()
        .filter(session::Column::UserId.eq(id))
        .exec(conn)
        .await?;
    Ok(())
}

/// Signs the user out everywhere.
pub async fn delete_sessions(db: &DatabaseConnection, id: &str) -> Result<(), DbErr> {
    delete_sessions_in(db, id).await
}

/// Deletes the user. Sessions, accounts, roles and grants go with it. The
/// last enabled Owner is refused inside the write transaction.
pub async fn delete(db: &DatabaseConnection, id: &str) -> Result<bool, UserError> {
    let txn = crate::begin_immediate(db).await?;
    match delete_in(&txn, id).await {
        Ok(true) => {
            txn.commit().await?;
            Ok(true)
        }
        Ok(false) => {
            txn.rollback().await?;
            Ok(false)
        }
        Err(error) => {
            txn.rollback().await?;
            Err(error)
        }
    }
}

/// Deletes the user on `conn` without opening a transaction. Returns false
/// when no user has this id. The last enabled Owner is refused.
pub async fn delete_in(conn: &impl ConnectionTrait, id: &str) -> Result<bool, UserError> {
    let users = list(conn).await?;
    let Some(target) = users.iter().find(|detail| detail.user.id == id) else {
        return Ok(false);
    };
    let target_is_enabled_owner = !target.disabled && target.roles.iter().any(|role| role.is_owner);
    let another_enabled_owner = users.iter().any(|detail| {
        detail.user.id != id && !detail.disabled && detail.roles.iter().any(|role| role.is_owner)
    });
    if target_is_enabled_owner && !another_enabled_owner {
        return Err(UserError::LastOwner);
    }
    let deleted = user::Entity::delete_by_id(id)
        .exec(conn)
        .await?
        .rows_affected
        > 0;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::create;
    use crate::testing::{insert_user, temp_db};

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[tokio::test]
    async fn roles_grants_and_the_disabled_flag_round_trip() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let member = create(&db, "Member", None, &set(&[]))
            .await
            .unwrap()
            .role
            .id;
        let viewer = create(&db, "Viewer", None, &set(&[]))
            .await
            .unwrap()
            .role
            .id;

        set_roles(&db, "u1", &[member, viewer].into())
            .await
            .unwrap();
        set_permissions(&db, "u1", &set(&["queue:manage"]))
            .await
            .unwrap();
        set_disabled(&db, "u1", true).await.unwrap();

        let found = find(&db, "u1").await.unwrap().unwrap();
        assert!(found.disabled);
        assert_eq!(found.permissions, set(&["queue:manage"]));
        assert_eq!(
            found.roles.iter().map(|r| &*r.name).collect::<Vec<_>>(),
            ["Member", "Viewer"]
        );
        assert_eq!(disabled_ids(&db).await.unwrap(), set(&["u1"]));

        // Replacing, not adding.
        set_roles(&db, "u1", &[viewer].into()).await.unwrap();
        set_permissions(&db, "u1", &set(&[])).await.unwrap();
        set_disabled(&db, "u1", false).await.unwrap();
        let found = find(&db, "u1").await.unwrap().unwrap();
        assert_eq!(found.roles.len(), 1);
        assert!(found.permissions.is_empty() && !found.disabled);
        assert!(find(&db, "u2").await.unwrap().unwrap().roles.is_empty());
    }

    #[tokio::test]
    async fn owners_count_only_when_enabled() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let owner = crate::roles::list(&db).await.unwrap()[0].role.id;
        set_roles(&db, "u1", &[owner].into()).await.unwrap();
        assert_eq!(enabled_owners(&db).await.unwrap(), ["u1"]);
        set_disabled(&db, "u1", true).await.unwrap();
        assert!(enabled_owners(&db).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn deleting_the_last_enabled_owner_is_refused() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let owner = crate::roles::list(&db).await.unwrap()[0].role.id;
        set_roles(&db, "u1", &[owner].into()).await.unwrap();
        set_roles(&db, "u2", &[owner].into()).await.unwrap();
        assert!(matches!(delete(&db, "missing").await, Ok(false)));
        set_disabled(&db, "u2", true).await.unwrap();
        assert!(matches!(delete(&db, "u2").await, Ok(true)));
        assert!(matches!(delete(&db, "u1").await, Err(UserError::LastOwner)));
        assert_eq!(enabled_owners(&db).await.unwrap(), ["u1"]);
    }

    #[tokio::test]
    async fn concurrent_deletes_leave_one_enabled_owner() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let owner = crate::roles::list(&db).await.unwrap()[0].role.id;
        set_roles(&db, "u1", &[owner].into()).await.unwrap();
        set_roles(&db, "u2", &[owner].into()).await.unwrap();

        let (first, second) = tokio::join!(delete(&db, "u1"), delete(&db, "u2"));
        let successes =
            usize::from(matches!(&first, Ok(true))) + usize::from(matches!(&second, Ok(true)));
        let refusals = usize::from(matches!(&first, Err(UserError::LastOwner)))
            + usize::from(matches!(&second, Err(UserError::LastOwner)));
        assert_eq!(successes, 1, "{first:?} {second:?}");
        assert_eq!(refusals, 1, "{first:?} {second:?}");
        assert_eq!(enabled_owners(&db).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn transfer_owner_refuses_a_disabled_or_missing_target() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let owner = crate::roles::list(&db).await.unwrap()[0].role.id;
        set_roles(&db, "u1", &[owner].into()).await.unwrap();
        set_disabled(&db, "u2", true).await.unwrap();

        assert!(matches!(
            transfer_owner(&db, "u1", "u2", None).await,
            Err(TransferError::TargetDisabled)
        ));
        assert_eq!(enabled_owners(&db).await.unwrap(), ["u1"]);
        assert!(matches!(
            transfer_owner(&db, "u1", "missing", None).await,
            Err(TransferError::NotFound)
        ));

        set_disabled(&db, "u2", false).await.unwrap();
        transfer_owner(&db, "u1", "u2", None).await.unwrap();
        assert_eq!(enabled_owners(&db).await.unwrap(), ["u2"]);
    }
    #[tokio::test]
    async fn transfer_owner_refuses_a_source_that_is_not_an_enabled_owner() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let owner = crate::roles::list(&db).await.unwrap()[0].role.id;
        set_roles(&db, "u1", &[owner].into()).await.unwrap();

        assert!(matches!(
            transfer_owner(&db, "missing", "u2", None).await,
            Err(TransferError::NotOwner)
        ));
        set_disabled(&db, "u1", true).await.unwrap();
        assert!(matches!(
            transfer_owner(&db, "u1", "u2", None).await,
            Err(TransferError::NotOwner)
        ));
        set_disabled(&db, "u1", false).await.unwrap();
        set_roles(&db, "u1", &BTreeSet::new()).await.unwrap();
        assert!(matches!(
            transfer_owner(&db, "u1", "u2", None).await,
            Err(TransferError::NotOwner)
        ));
        assert_eq!(find(&db, "u2").await.unwrap().unwrap().roles.len(), 0);
    }

    #[tokio::test]
    async fn concurrent_transfers_from_one_owner_leave_one_owner() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        insert_user(&db, "u3").await;
        let owner = crate::roles::list(&db).await.unwrap()[0].role.id;
        set_roles(&db, "u1", &[owner].into()).await.unwrap();

        let (first, second) = tokio::join!(
            transfer_owner(&db, "u1", "u2", None),
            transfer_owner(&db, "u1", "u3", None)
        );
        let successes =
            usize::from(matches!(&first, Ok(()))) + usize::from(matches!(&second, Ok(())));
        let refusals = usize::from(matches!(&first, Err(TransferError::NotOwner)))
            + usize::from(matches!(&second, Err(TransferError::NotOwner)));
        assert_eq!(successes, 1, "{first:?} {second:?}");
        assert_eq!(refusals, 1, "{first:?} {second:?}");
        let owners = enabled_owners(&db).await.unwrap();
        assert_eq!(owners.len(), 1, "{owners:?}");
    }

    #[tokio::test]
    async fn transfer_owner_refuses_a_target_disabled_while_it_waits_to_write() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let owner = crate::roles::list(&db).await.unwrap()[0].role.id;
        set_roles(&db, "u1", &[owner].into()).await.unwrap();

        let guard = crate::begin_immediate(&db).await.unwrap();
        let transfer_db = db.clone();
        let transfer =
            tokio::spawn(async move { transfer_owner(&transfer_db, "u1", "u2", None).await });
        set_disabled(&guard, "u2", true).await.unwrap();
        guard.commit().await.unwrap();

        let result = transfer.await.unwrap();
        assert!(
            matches!(result, Err(TransferError::TargetDisabled)),
            "{result:?}"
        );
        assert_eq!(enabled_owners(&db).await.unwrap(), ["u1"]);
    }

    #[tokio::test]
    async fn profile_email_must_stay_unique_and_delete_cascades() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let again = update_profile(&db, "u2", None, Some("u1@example.com".into())).await;
        assert!(matches!(again, Err(UserError::EmailTaken)));
        update_profile(
            &db,
            "u2",
            Some("Two".into()),
            Some("two@example.com".into()),
        )
        .await
        .unwrap();
        let found = find(&db, "u2").await.unwrap().unwrap();
        assert_eq!(found.user.name, "Two");
        assert!(matches!(
            update_profile(&db, "nope", None, None).await,
            Err(UserError::NotFound)
        ));

        set_permissions(&db, "u2", &set(&["queue:read"]))
            .await
            .unwrap();
        assert!(delete(&db, "u2").await.unwrap());
        assert!(!delete(&db, "u2").await.unwrap());
        assert!(
            user_permissions::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn reset_two_factor_clears_the_enrolment_and_a_passkey_counts_as_one() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        assert!(!has_second_factor(&db, "u1").await.unwrap());

        user::Entity::update_many()
            .col_expr(user::Column::TwoFactorEnabled, true.into())
            .filter(user::Column::Id.eq("u1"))
            .exec(&db)
            .await
            .unwrap();
        two_factor::ActiveModel {
            id: Set("tf1".into()),
            secret: Set("secret".into()),
            backup_codes: Set("[]".into()),
            user_id: Set("u1".into()),
            verified: Set(Some(true)),
            failed_verification_count: Set(None),
            locked_until: Set(None),
        }
        .insert(&db)
        .await
        .unwrap();
        assert!(has_second_factor(&db, "u1").await.unwrap());
        insert_session(&db, "u1").await;

        reset_two_factor(&db, "u1").await.unwrap();
        assert!(
            session::Entity::find().all(&db).await.unwrap().is_empty(),
            "the reset ends the sessions too"
        );
        assert!(!has_second_factor(&db, "u1").await.unwrap());
        assert!(
            two_factor::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );

        // A passkey alone also counts as a second factor.
        passkey::ActiveModel {
            id: Set("pk1".into()),
            name: Set(None),
            public_key: Set("key".into()),
            user_id: Set("u1".into()),
            credential_id: Set("cred1".into()),
            counter: Set(0),
            device_type: Set("single_device".into()),
            backed_up: Set(false),
            transports: Set(None),
            created_at: Set(None),
            aaguid: Set(None),
        }
        .insert(&db)
        .await
        .unwrap();
        assert!(has_second_factor(&db, "u1").await.unwrap());
    }

    async fn insert_credential_account(db: &DatabaseConnection, id: &str) {
        let now = sea_orm::prelude::ChronoUtc::now();
        account::ActiveModel {
            id: Set(format!("{id}-account")),
            account_id: Set(id.to_owned()),
            provider_id: Set("credential".to_owned()),
            user_id: Set(id.to_owned()),
            // The stored value only marks the credential account; the
            // update under test replaces it, so the id stands in for it.
            password: Set(Some(id.to_owned())),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }

    async fn insert_session(db: &DatabaseConnection, id: &str) {
        let now = sea_orm::prelude::ChronoUtc::now();
        session::ActiveModel {
            id: Set(format!("{id}-session")),
            expires_at: Set(now),
            token: Set(format!("{id}-token")),
            created_at: Set(now),
            updated_at: Set(now),
            user_id: Set(id.to_owned()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn update_applies_every_field_together() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_credential_account(&db, "u1").await;
        insert_session(&db, "u1").await;
        let member = create(&db, "Member", None, &set(&[]))
            .await
            .unwrap()
            .role
            .id;
        let viewer = create(&db, "Viewer", None, &set(&[]))
            .await
            .unwrap()
            .role
            .id;
        set_roles(&db, "u1", &[member].into()).await.unwrap();

        update(
            &db,
            "u1",
            &UserUpdate {
                name: Some("One New".into()),
                email: Some("new@example.com".into()),
                role_assignments: Some(vec![RoleAssignment {
                    role_id: viewer,
                    library_ids: None,
                }]),
                password_hash: Some("new-hash".into()),
                disabled: Some(true),
                delete_sessions: true,
            },
        )
        .await
        .unwrap();

        let found = find(&db, "u1").await.unwrap().unwrap();
        assert_eq!(found.user.name, "One New");
        assert_eq!(found.user.email.as_deref(), Some("new@example.com"));
        assert_eq!(
            found.roles.iter().map(|r| r.id).collect::<Vec<_>>(),
            [viewer]
        );
        assert!(found.disabled);
        assert_eq!(
            password_hash(&db, "u1").await.unwrap().as_deref(),
            Some("new-hash")
        );
        assert!(session::Entity::find().all(&db).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn update_with_a_password_for_a_user_without_one_changes_nothing() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        let member = create(&db, "Member", None, &set(&[]))
            .await
            .unwrap()
            .role
            .id;
        let viewer = create(&db, "Viewer", None, &set(&[]))
            .await
            .unwrap()
            .role
            .id;
        set_roles(&db, "u1", &[member].into()).await.unwrap();

        let result = update(
            &db,
            "u1",
            &UserUpdate {
                name: Some("Changed".into()),
                role_assignments: Some(vec![RoleAssignment {
                    role_id: viewer,
                    library_ids: None,
                }]),
                password_hash: Some("new-hash".into()),
                disabled: Some(true),
                ..Default::default()
            },
        )
        .await;
        assert!(
            matches!(result, Err(UserError::NoPasswordAccount)),
            "{result:?}"
        );

        let found = find(&db, "u1").await.unwrap().unwrap();
        assert_eq!(found.user.name, "u1");
        assert_eq!(
            found.roles.iter().map(|r| r.id).collect::<Vec<_>>(),
            [member]
        );
        assert!(!found.disabled);
    }

    #[tokio::test]
    async fn update_with_a_taken_email_changes_nothing() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_user(&db, "u2").await;
        let member = create(&db, "Member", None, &set(&[]))
            .await
            .unwrap()
            .role
            .id;
        let viewer = create(&db, "Viewer", None, &set(&[]))
            .await
            .unwrap()
            .role
            .id;
        set_roles(&db, "u2", &[member].into()).await.unwrap();

        let result = update(
            &db,
            "u2",
            &UserUpdate {
                name: Some("Two New".into()),
                email: Some("u1@example.com".into()),
                role_assignments: Some(vec![RoleAssignment {
                    role_id: viewer,
                    library_ids: None,
                }]),
                ..Default::default()
            },
        )
        .await;
        assert!(matches!(result, Err(UserError::EmailTaken)), "{result:?}");

        let found = find(&db, "u2").await.unwrap().unwrap();
        assert_eq!(found.user.name, "u2");
        assert_eq!(
            found.roles.iter().map(|r| r.id).collect::<Vec<_>>(),
            [member]
        );
    }

    #[tokio::test]
    async fn finish_created_user_rolls_back_the_session_deletion_on_failure() {
        let (db, _dir) = temp_db().await;
        insert_user(&db, "u1").await;
        insert_session(&db, "u1").await;
        let member = create(&db, "Member", None, &set(&[]))
            .await
            .unwrap()
            .role
            .id;

        let failed = finish_created_user(
            &db,
            "u1",
            &[RoleAssignment {
                role_id: 999_999,
                library_ids: None,
            }],
        )
        .await;
        assert!(failed.is_err(), "{failed:?}");
        assert_eq!(session::Entity::find().all(&db).await.unwrap().len(), 1);
        assert!(find(&db, "u1").await.unwrap().unwrap().roles.is_empty());

        finish_created_user(
            &db,
            "u1",
            &[RoleAssignment {
                role_id: member,
                library_ids: None,
            }],
        )
        .await
        .unwrap();
        assert!(session::Entity::find().all(&db).await.unwrap().is_empty());
        assert_eq!(
            find(&db, "u1")
                .await
                .unwrap()
                .unwrap()
                .roles
                .iter()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            [member]
        );
    }
}
