//! Root folders (docs/04-database.md, "Library tables").

use std::path::{Path, PathBuf};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set, SqlErr,
};
use unseenarr_core::root_folder::{self, Overlap};

use crate::entities::{movies, root_folders, shows};

#[derive(Debug)]
pub enum RootFolderError {
    NotFound,
    PathTaken,
    /// A movie or show lives in the root folder.
    InUse,
    /// A media kind other than `movie` or `show`.
    InvalidKind,
    /// No library has the given id.
    LibraryNotFound,
    Db(DbErr),
}

impl From<DbErr> for RootFolderError {
    fn from(error: DbErr) -> Self {
        match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => Self::PathTaken,
            Some(SqlErr::ForeignKeyConstraintViolation(_)) => Self::InUse,
            _ => Self::Db(error),
        }
    }
}

/// Every root folder, by path.
pub async fn list(db: &impl ConnectionTrait) -> Result<Vec<root_folders::Model>, DbErr> {
    root_folders::Entity::find()
        .order_by_asc(root_folders::Column::Path)
        .all(db)
        .await
}

pub async fn find(db: &DatabaseConnection, id: i32) -> Result<Option<root_folders::Model>, DbErr> {
    root_folders::Entity::find_by_id(id).one(db).await
}

pub async fn create(
    db: &DatabaseConnection,
    path: String,
) -> Result<root_folders::Model, RootFolderError> {
    create_for_kind(db, path, "movie").await
}

/// Creates a root folder for `media_kind` (`movie` or `show`) in the default
/// library.
pub async fn create_for_kind(
    db: &DatabaseConnection,
    path: String,
    media_kind: &str,
) -> Result<root_folders::Model, RootFolderError> {
    let txn = crate::begin_immediate(db).await?;
    let library_id = crate::libraries::default_id(&txn)
        .await?
        .ok_or_else(|| RootFolderError::Db(DbErr::Custom("no library exists".into())))?;
    let folder = root_folders::ActiveModel {
        path: Set(path),
        media_kind: Set(media_kind.to_owned()),
        library_id: Set(library_id),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(folder)
}

pub async fn create_in_library(
    db: &DatabaseConnection,
    path: String,
    library_id: i32,
) -> Result<root_folders::Model, RootFolderError> {
    create_with_kind(db, path, library_id, "movie").await
}

/// Creates a root folder for `media_kind` (`movie` or `show`) in a library.
pub async fn create_with_kind(
    db: &impl ConnectionTrait,
    path: String,
    library_id: i32,
    media_kind: &str,
) -> Result<root_folders::Model, RootFolderError> {
    Ok(root_folders::ActiveModel {
        path: Set(path),
        media_kind: Set(media_kind.to_owned()),
        library_id: Set(library_id),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// The folders of one `media_kind`, by path.
pub async fn list_for_kind(
    db: &DatabaseConnection,
    media_kind: &str,
) -> Result<Vec<root_folders::Model>, DbErr> {
    root_folders::Entity::find()
        .filter(root_folders::Column::MediaKind.eq(media_kind))
        .order_by_asc(root_folders::Column::Path)
        .all(db)
        .await
}

fn validate_kind(media_kind: &str) -> Result<(), RootFolderError> {
    if matches!(media_kind, "movie" | "show") {
        Ok(())
    } else {
        Err(RootFolderError::InvalidKind)
    }
}

async fn holds_only_kind(
    db: &impl ConnectionTrait,
    id: i32,
    media_kind: &str,
) -> Result<bool, DbErr> {
    let movies = movies::Entity::find()
        .filter(movies::Column::RootFolderId.eq(id))
        .count(db)
        .await?;
    let shows = shows::Entity::find()
        .filter(shows::Column::RootFolderId.eq(id))
        .count(db)
        .await?;
    Ok(match media_kind {
        "movie" => movies > 0 && shows == 0,
        "show" => shows > 0 && movies == 0,
        _ => false,
    })
}

/// Changes the media kind of a root folder. Used to repair folders imported
/// before the kind was enforced. The folder must hold at least one item of
/// the target kind and none of the other, so an empty or mixed folder is
/// refused as `InUse`. The check and the update run in one write transaction.
pub async fn set_kind(
    db: &DatabaseConnection,
    id: i32,
    media_kind: &str,
) -> Result<root_folders::Model, RootFolderError> {
    validate_kind(media_kind)?;
    let txn = crate::begin_immediate(db).await?;
    let current = root_folders::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or(RootFolderError::NotFound)?;
    if current.media_kind == media_kind {
        txn.commit().await?;
        return Ok(current);
    }
    if !holds_only_kind(&txn, id, media_kind).await? {
        return Err(RootFolderError::InUse);
    }
    let mut active: root_folders::ActiveModel = current.into();
    active.media_kind = Set(media_kind.to_owned());
    let folder = active.update(&txn).await?;
    txn.commit().await?;
    Ok(folder)
}

/// Whether [`set_kind`] would change the root folder to `media_kind`.
pub async fn can_set_kind(
    db: &DatabaseConnection,
    id: i32,
    media_kind: &str,
) -> Result<bool, RootFolderError> {
    validate_kind(media_kind)?;
    let current = root_folders::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(RootFolderError::NotFound)?;
    if current.media_kind == media_kind {
        return Ok(true);
    }
    Ok(holds_only_kind(db, id, media_kind).await?)
}

/// Moves a root folder to another library.
pub async fn set_library(
    db: &DatabaseConnection,
    id: i32,
    library_id: i32,
) -> Result<root_folders::Model, RootFolderError> {
    let txn = crate::begin_immediate(db).await?;
    let current = root_folders::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or(RootFolderError::NotFound)?;
    if !crate::libraries::exists(&txn, library_id).await? {
        return Err(RootFolderError::LibraryNotFound);
    }
    let mut active: root_folders::ActiveModel = current.into();
    active.library_id = Set(library_id);
    let folder = active.update(&txn).await?;
    txn.commit().await?;
    Ok(folder)
}

fn resolve(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path).unwrap_or(path)
}

struct KnownRoot {
    id: i32,
    canonical: PathBuf,
}

/// Resolved paths for the overlap check of [`create_checked`]. Build it off the
/// async runtime and before [`create_checked`] starts its write transaction.
pub struct RootFolderCheck {
    canonical: PathBuf,
    known: Vec<KnownRoot>,
}

impl RootFolderCheck {
    /// Canonicalizes `path` and every stored root folder path. A missing path
    /// is compared as written.
    pub fn prepare(path: &Path, existing: &[root_folders::Model]) -> Self {
        Self::from_canonical(resolve(path.to_path_buf()), existing)
    }

    /// Like [`Self::prepare`] for a new path that is already canonical.
    pub fn from_canonical(canonical: PathBuf, existing: &[root_folders::Model]) -> Self {
        Self {
            canonical,
            known: existing
                .iter()
                .map(|row| KnownRoot {
                    id: row.id,
                    canonical: resolve(PathBuf::from(&row.path)),
                })
                .collect(),
        }
    }
}

/// What [`create_checked`] did.
#[derive(Debug)]
pub enum CheckedRoot {
    Created(root_folders::Model),
    /// A root folder at the same canonical path already exists.
    Existing(root_folders::Model),
}

/// Why [`create_checked`] refused a root folder.
#[derive(Debug)]
pub enum CreateRootError {
    InvalidKind,
    /// The given library id does not exist.
    LibraryNotFound,
    /// No library exists for a default library id.
    NoLibrary,
    /// The new path lies inside this stored root folder.
    Inside(root_folders::Model),
    /// The new path contains this stored root folder.
    Contains(root_folders::Model),
    Db(DbErr),
}

/// Creates a root folder after checking its canonical path against the root
/// folders in the same write transaction. Rows added since `check` was built
/// are canonicalized here; rows in its snapshot keep their resolved path.
/// `library_id` of `None` uses the default library.
pub async fn create_checked(
    db: &DatabaseConnection,
    path: String,
    media_kind: &str,
    library_id: Option<i32>,
    check: RootFolderCheck,
) -> Result<CheckedRoot, CreateRootError> {
    validate_kind(media_kind).map_err(|_| CreateRootError::InvalidKind)?;
    let txn = crate::begin_immediate(db)
        .await
        .map_err(CreateRootError::Db)?;
    let library_id = match library_id {
        Some(id) => {
            if !crate::libraries::exists(&txn, id)
                .await
                .map_err(CreateRootError::Db)?
            {
                return Err(CreateRootError::LibraryNotFound);
            }
            id
        }
        None => crate::libraries::default_id(&txn)
            .await
            .map_err(CreateRootError::Db)?
            .ok_or(CreateRootError::NoLibrary)?,
    };
    let rows = list(&txn).await.map_err(CreateRootError::Db)?;
    let mut entries: Vec<(root_folders::Model, PathBuf)> = rows
        .into_iter()
        .map(|row| {
            let canonical = check
                .known
                .iter()
                .find(|known| known.id == row.id)
                .map_or_else(
                    || resolve(PathBuf::from(&row.path)),
                    |known| known.canonical.clone(),
                );
            (row, canonical)
        })
        .collect();
    let clash = root_folder::overlap(
        &check.canonical,
        entries.iter().map(|(_, canonical)| canonical.as_path()),
    )
    .map(|overlap| {
        let (kind, found) = match overlap {
            Overlap::Same(found) => (0u8, found),
            Overlap::Inside(found) => (1, found),
            Overlap::Contains(found) => (2, found),
        };
        let index = entries
            .iter()
            .position(|(_, canonical)| canonical.as_path() == found)
            .expect("an overlap points to an existing root folder");
        (kind, index)
    });
    if let Some((kind, index)) = clash {
        let (row, _) = entries.swap_remove(index);
        return match kind {
            0 => Ok(CheckedRoot::Existing(row)),
            1 => Err(CreateRootError::Inside(row)),
            _ => Err(CreateRootError::Contains(row)),
        };
    }
    let inserted = root_folders::ActiveModel {
        path: Set(path.clone()),
        media_kind: Set(media_kind.to_owned()),
        library_id: Set(library_id),
        created_at: Set(crate::now()),
        ..Default::default()
    }
    .insert(&txn)
    .await;
    match inserted {
        Ok(folder) => {
            txn.commit().await.map_err(CreateRootError::Db)?;
            Ok(CheckedRoot::Created(folder))
        }
        Err(error) => match error.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => {
                let existing = root_folders::Entity::find()
                    .filter(root_folders::Column::Path.eq(&path))
                    .one(&txn)
                    .await
                    .map_err(CreateRootError::Db)?;
                existing
                    .map(CheckedRoot::Existing)
                    .ok_or(CreateRootError::Db(error))
            }
            Some(SqlErr::ForeignKeyConstraintViolation(_)) => Err(CreateRootError::LibraryNotFound),
            _ => Err(CreateRootError::Db(error)),
        },
    }
}

/// Deletes a root folder that no movie or show uses.
pub async fn delete(db: &DatabaseConnection, id: i32) -> Result<(), RootFolderError> {
    let txn = crate::begin_immediate(db).await?;
    let used = movies::Entity::find()
        .filter(movies::Column::RootFolderId.eq(id))
        .count(&txn)
        .await?;
    let shows_used = shows::Entity::find()
        .filter(shows::Column::RootFolderId.eq(id))
        .count(&txn)
        .await?;
    if used > 0 || shows_used > 0 {
        return Err(RootFolderError::InUse);
    }
    if root_folders::Entity::delete_by_id(id)
        .exec(&txn)
        .await?
        .rows_affected
        == 0
    {
        return Err(RootFolderError::NotFound);
    }
    txn.commit().await?;
    Ok(())
}

/// The folder names of the shows in a root folder.
pub async fn show_folder_names(db: &DatabaseConnection, id: i32) -> Result<Vec<String>, DbErr> {
    shows::Entity::find()
        .select_only()
        .column(shows::Column::FolderName)
        .filter(shows::Column::RootFolderId.eq(id))
        .into_tuple()
        .all(db)
        .await
}

/// The folder names of the movies in a root folder.
pub async fn movie_folder_names(db: &DatabaseConnection, id: i32) -> Result<Vec<String>, DbErr> {
    movies::Entity::find()
        .select_only()
        .column(movies::Column::FolderName)
        .filter(movies::Column::RootFolderId.eq(id))
        .into_tuple()
        .all(db)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp_db;

    #[tokio::test]
    async fn create_list_and_delete() {
        let (db, _dir) = temp_db().await;
        let b = create(&db, "/b".into()).await.unwrap();
        create(&db, "/a".into()).await.unwrap();
        assert!(matches!(
            create(&db, "/a".into()).await,
            Err(RootFolderError::PathTaken)
        ));
        let paths: Vec<_> = list(&db)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.path)
            .collect();
        assert_eq!(paths, ["/a", "/b"]);
        assert_eq!(find(&db, b.id).await.unwrap().unwrap().path, "/b");
        assert!(movie_folder_names(&db, b.id).await.unwrap().is_empty());

        let movie = movies::ActiveModel {
            tmdb_id: Set(603),
            title: Set("The Matrix".into()),
            sort_title: Set("matrix".into()),
            year: Set(1999),
            status: Set("released".into()),
            root_folder_id: Set(b.id),
            folder_name: Set("The Matrix (1999)".into()),
            monitored: Set(true),
            minimum_availability: Set("released".into()),
            added_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        assert_eq!(
            movie_folder_names(&db, b.id).await.unwrap(),
            ["The Matrix (1999)"]
        );
        assert!(matches!(
            delete(&db, b.id).await,
            Err(RootFolderError::InUse)
        ));
        movies::Entity::delete_by_id(movie.id)
            .exec(&db)
            .await
            .unwrap();

        delete(&db, b.id).await.unwrap();
        assert!(matches!(
            delete(&db, b.id).await,
            Err(RootFolderError::NotFound)
        ));
        assert!(find(&db, b.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn set_kind_requires_the_only_media_kind_in_the_folder() {
        let (db, _dir) = temp_db().await;
        let folder = create(&db, "/tv".into()).await.unwrap();
        assert!(matches!(
            set_kind(&db, folder.id, "show").await,
            Err(RootFolderError::InUse)
        ));
        assert!(matches!(
            set_kind(&db, folder.id, "other").await,
            Err(RootFolderError::InvalidKind)
        ));

        shows::ActiveModel {
            tvdb_id: Set(Some(1)),
            metadata_provider: Set("tvdb".into()),
            title: Set("Show".into()),
            sort_title: Set("show".into()),
            year: Set(2020),
            status: Set("continuing".into()),
            series_type: Set("standard".into()),
            root_folder_id: Set(folder.id),
            folder_name: Set("Show".into()),
            monitored: Set(true),
            monitor_new_items: Set("all".into()),
            added_at: Set(crate::now()),
            updated_at: Set(crate::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        assert!(can_set_kind(&db, folder.id, "show").await.unwrap());
        let changed = set_kind(&db, folder.id, "show").await.unwrap();
        assert_eq!(changed.media_kind, "show");
        assert_eq!(
            find(&db, folder.id).await.unwrap().unwrap().media_kind,
            "show"
        );
        assert!(matches!(
            set_kind(&db, folder.id, "movie").await,
            Err(RootFolderError::InUse)
        ));
    }
}
