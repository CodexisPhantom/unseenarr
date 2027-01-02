//! Versioned migrations. Never change the schema a released migration creates;
//! add a new one.

use std::collections::{HashMap, HashSet};

use sea_orm::{DatabaseBackend, Statement};
use sea_orm_migration::prelude::*;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(M0001Init),
            Box::new(M0002AccessControl),
            Box::new(M0003ApiKeys),
            Box::new(M0004Movies),
            Box::new(M0005AuditLog),
            Box::new(M0006Indexers),
            Box::new(M0007DownloadClients),
            Box::new(M0008DownloadClientApiKey),
            Box::new(M0009QualityDefinitions),
            Box::new(M0010Subtitles),
            Box::new(M0011Collections),
            Box::new(M0012CustomFormats),
            Box::new(M0013AuthTwoFactorPasskeys),
            Box::new(M0014DownloadsAndBlocklist),
            Box::new(M0015Libraries),
            Box::new(M0016TvShows),
            Box::new(M0017History),
            Box::new(M0018ImportSources),
            Box::new(M0019ImportSourceOrderAndOptions),
            Box::new(M0020ProwlarrImportSources),
            Box::new(M0021DownloadContentPath),
            Box::new(M0022ScheduledTasks),
            Box::new(M0023IndexerRssLastSeen),
            Box::new(M0024Notifications),
            Box::new(M0025TrashGuideItems),
            Box::new(M0026BlocklistUniqueRelease),
            Box::new(M0027BlocklistNormalizedKey),
            Box::new(M0028RateLimitCounters),
            Box::new(M0029TrashGuideUrl),
            Box::new(M0030ImportExclusions),
            Box::new(M0031Requests),
            Box::new(M0032ShowProfilesAndMediaKind),
            Box::new(M0033ProfileProtocolPreference),
            Box::new(M0034MovieGenres),
            Box::new(M0035ShowTargets),
            Box::new(M0036DownloadClientPriority),
            Box::new(M0037MovieOriginalLanguage),
            Box::new(M0038SonarrImportSources),
            Box::new(M0039IndexerBackoff),
            Box::new(M0040DownloadPollTracking),
            Box::new(M0041AiProviders),
            Box::new(M0042DomainEvents),
            Box::new(M0043AiChatThreads),
            Box::new(M0044HistoryMediaKind),
            Box::new(M0045DownloadImportPlan),
            Box::new(M0046DownloadActiveHashUnique),
            Box::new(M0047DownloadClientItemAdded),
            Box::new(M0048MissingSearchOrder),
            Box::new(M0050ShowProfileSearchOrder),
            Box::new(M0051IndexerFlags),
            Box::new(M0052RootFolderKind),
            Box::new(M0053EpisodeFileShowProfiles),
            Box::new(M0054AiApprovals),
            Box::new(M0055AiRules),
            Box::new(M0056AiBudgets),
            Box::new(M0057AiRuleSchedules),
            Box::new(M0058IndexerSearchSwitches),
            Box::new(M0059ShowOriginalLanguage),
            Box::new(M0060ProfileQualitySizes),
            Box::new(M0061ShowAliasSource),
            Box::new(M0062CompatAddresses),
            Box::new(M0063RetentionIndexes),
            Box::new(M0064Proxies),
            Box::new(M0065IndexerHistory),
            Box::new(M0066IndexerDefinitions),
            Box::new(M0067IndexerLimits),
            Box::new(M0068IndexerSeedGoals),
            Box::new(M0069DefinitionRollbackHash),
            Box::new(M0070SeedObligations),
            Box::new(M0071IndexerRanking),
            Box::new(M0072IndexerHistoryAppSources),
            Box::new(M0074IndexerSync),
            Box::new(M0075SeedingAlerts),
            Box::new(M0076CrossSeeding),
            Box::new(M0077IndexerSettings),
            Box::new(M0078IndexerSyncBookKeys),
        ]
    }
}

async fn execute_sql(manager: &SchemaManager<'_>, sql: &str) -> Result<(), DbErr> {
    manager.get_connection().execute_unprepared(sql).await?;
    Ok(())
}

async fn add_column_if_missing(
    manager: &SchemaManager<'_>,
    table: &str,
    column: &str,
    alter_sql: &str,
) -> Result<(), DbErr> {
    if !manager.has_column(table, column).await? {
        execute_sql(manager, alter_sql).await?;
    }
    Ok(())
}

async fn drop_column_if_exists(
    manager: &SchemaManager<'_>,
    table: &str,
    column: &str,
) -> Result<(), DbErr> {
    if manager.has_column(table, column).await? {
        let sql = format!(r#"ALTER TABLE "{table}" DROP COLUMN "{column}""#);
        execute_sql(manager, &sql).await?;
    }
    Ok(())
}

/// Runs a rebuild script with foreign keys disabled and checks the result
/// before committing. A failure rolls back and restores foreign-key checks.
async fn run_rebuild(manager: &SchemaManager<'_>, sql: &str, migration: &str) -> Result<(), DbErr> {
    let db = manager.get_connection();
    db.execute_unprepared("PRAGMA foreign_keys = OFF").await?;
    let result: Result<(), DbErr> = async {
        db.execute_unprepared("BEGIN").await?;
        let body = sql
            .lines()
            .filter(|line| {
                !matches!(
                    line.trim(),
                    "PRAGMA foreign_keys = OFF;"
                        | "BEGIN;"
                        | "COMMIT;"
                        | "PRAGMA foreign_keys = ON;"
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        db.execute_unprepared(&body).await?;
        let violations = db
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                "PRAGMA foreign_key_check",
            ))
            .await?;
        if !violations.is_empty() {
            return Err(DbErr::Migration(format!(
                "{migration} left {} foreign key violations",
                violations.len()
            )));
        }
        db.execute_unprepared("COMMIT").await?;
        Ok(())
    }
    .await;
    if let Err(error) = result {
        let _ = db.execute_unprepared("ROLLBACK").await;
        let _ = db.execute_unprepared("PRAGMA foreign_keys = ON").await;
        return Err(error);
    }
    db.execute_unprepared("PRAGMA foreign_keys = ON").await?;
    Ok(())
}

struct M0001Init;

impl MigrationName for M0001Init {
    fn name(&self) -> &str {
        "m0001_init"
    }
}

const M0001_DOWN: &str = r#"
DROP TABLE IF EXISTS "settings";
DROP TABLE IF EXISTS "passkey";
DROP TABLE IF EXISTS "twoFactor";
DROP TABLE IF EXISTS "verification";
DROP TABLE IF EXISTS "account";
DROP TABLE IF EXISTS "session";
DROP TABLE IF EXISTS "user";
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0001Init {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_table("user").await? {
            crate::auth_schema::create_auth_tables(manager.get_connection()).await?;
        }
        manager
            .create_table(
                Table::create()
                    .if_not_exists()
                    .table(Alias::new("settings"))
                    .col(
                        ColumnDef::new(Alias::new("key"))
                            .text()
                            .not_null()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(Alias::new("value")).json().not_null())
                    .col(ColumnDef::new(Alias::new("updated_at")).text().not_null())
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0001_DOWN).await
    }
}

struct M0002AccessControl;

impl MigrationName for M0002AccessControl {
    fn name(&self) -> &str {
        "m0002_access_control"
    }
}

/// Roles, grants and the `disabled` flag (docs/04-database.md, "Access
/// control tables"). Plain SQL: the partial unique index has no builder.
///
/// `user.disabled` is our column on a table of the auth library. It has a
/// default, so the library's own inserts, which do not name it, still work.
const M0002_UP: &str = r#"
CREATE TABLE IF NOT EXISTS roles (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    description text,
    is_owner boolean NOT NULL DEFAULT FALSE,
    created_at text NOT NULL,
    updated_at text NOT NULL
);
-- At most one row can be the Owner role.
CREATE UNIQUE INDEX IF NOT EXISTS roles_single_owner ON roles (is_owner) WHERE is_owner = 1;

CREATE TABLE IF NOT EXISTS role_permissions (
    role_id integer NOT NULL REFERENCES roles (id) ON DELETE CASCADE,
    permission text NOT NULL,
    PRIMARY KEY (role_id, permission)
);

CREATE TABLE IF NOT EXISTS user_roles (
    user_id text NOT NULL REFERENCES "user" (id) ON DELETE CASCADE,
    role_id integer NOT NULL REFERENCES roles (id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, role_id)
);
CREATE INDEX IF NOT EXISTS user_roles_role_id_idx ON user_roles (role_id);

CREATE TABLE IF NOT EXISTS user_permissions (
    user_id text NOT NULL REFERENCES "user" (id) ON DELETE CASCADE,
    permission text NOT NULL,
    PRIMARY KEY (user_id, permission)
);

INSERT OR IGNORE INTO roles (name, description, is_owner, created_at, updated_at)
VALUES ('Owner', 'Every permission. Built in.', TRUE,
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
"#;

const M0002_DOWN: &str = r#"
DROP TABLE IF EXISTS role_permissions;
DROP TABLE IF EXISTS user_roles;
DROP TABLE IF EXISTS user_permissions;
DROP TABLE IF EXISTS roles;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0002AccessControl {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "user",
            "disabled",
            r#"ALTER TABLE "user" ADD COLUMN disabled boolean NOT NULL DEFAULT FALSE"#,
        )
        .await?;
        execute_sql(manager, M0002_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0002_DOWN).await?;
        drop_column_if_exists(manager, "user", "disabled").await
    }
}

struct M0003ApiKeys;

impl MigrationName for M0003ApiKeys {
    fn name(&self) -> &str {
        "m0003_api_keys"
    }
}

/// API keys (docs/04-database.md). Only the SHA-256 of a key is stored. A
/// revoked key keeps its row, so the audit log can still name it.
const M0003_UP: &str = r#"
CREATE TABLE IF NOT EXISTS api_keys (
    id integer PRIMARY KEY AUTOINCREMENT,
    user_id text NOT NULL REFERENCES "user" (id) ON DELETE CASCADE,
    name text NOT NULL,
    key_hash text NOT NULL UNIQUE,
    key_prefix text NOT NULL,
    last_used_at text,
    created_at text NOT NULL,
    revoked_at text
);
CREATE INDEX IF NOT EXISTS api_keys_user_id_idx ON api_keys (user_id);

CREATE TABLE IF NOT EXISTS api_key_permissions (
    api_key_id integer NOT NULL REFERENCES api_keys (id) ON DELETE CASCADE,
    permission text NOT NULL,
    PRIMARY KEY (api_key_id, permission)
);
"#;

const M0003_DOWN: &str = r#"
DROP TABLE IF EXISTS api_key_permissions;
DROP TABLE IF EXISTS api_keys;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0003ApiKeys {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0003_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0003_DOWN).await
    }
}

struct M0004Movies;

impl MigrationName for M0004Movies {
    fn name(&self) -> &str {
        "m0004_movies"
    }
}

/// Library tables (docs/04-database.md, "Library tables"), without
/// `collections`: the issue that adds that table also adds
/// `movies.collection_id`.
///
/// A movie has one `movie_profiles` row per attached quality profile and at
/// most one primary (ADR 0010). A file with `movie_profile_id` set is the
/// managed file of that profile; a file without is unmanaged.
const M0004_UP: &str = r#"
CREATE TABLE IF NOT EXISTS root_folders (
    id integer PRIMARY KEY AUTOINCREMENT,
    path text NOT NULL UNIQUE,
    created_at text NOT NULL
);

CREATE TABLE IF NOT EXISTS quality_profiles (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    upgrade_allowed boolean NOT NULL,
    cutoff_quality_id integer NOT NULL,
    items json NOT NULL,
    language text NOT NULL DEFAULT 'any',
    min_format_score integer NOT NULL DEFAULT 0,
    cutoff_format_score integer NOT NULL DEFAULT 0,
    min_upgrade_format_score integer NOT NULL DEFAULT 1,
    trash_id text,
    created_at text NOT NULL,
    updated_at text NOT NULL
);

CREATE TABLE IF NOT EXISTS tags (
    id integer PRIMARY KEY AUTOINCREMENT,
    label text NOT NULL UNIQUE
);

CREATE TABLE IF NOT EXISTS movies (
    id integer PRIMARY KEY AUTOINCREMENT,
    tmdb_id integer NOT NULL UNIQUE,
    imdb_id text,
    title text NOT NULL,
    original_title text,
    sort_title text NOT NULL,
    year integer NOT NULL,
    overview text,
    runtime integer,
    status text NOT NULL,
    in_cinemas text,
    digital_release text,
    physical_release text,
    poster_path text,
    root_folder_id integer NOT NULL REFERENCES root_folders (id),
    folder_name text NOT NULL,
    monitored boolean NOT NULL,
    minimum_availability text NOT NULL,
    added_at text NOT NULL,
    updated_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS movies_root_folder_id_idx ON movies (root_folder_id);

CREATE TABLE IF NOT EXISTS movie_profiles (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer NOT NULL REFERENCES movies (id) ON DELETE CASCADE,
    quality_profile_id integer NOT NULL REFERENCES quality_profiles (id),
    is_primary boolean NOT NULL,
    created_at text NOT NULL,
    UNIQUE (movie_id, quality_profile_id)
);
-- At most one primary profile per movie.
CREATE UNIQUE INDEX IF NOT EXISTS movie_profiles_single_primary ON movie_profiles (movie_id) WHERE is_primary = 1;
CREATE INDEX IF NOT EXISTS movie_profiles_quality_profile_id_idx ON movie_profiles (quality_profile_id);

CREATE TABLE IF NOT EXISTS movie_tags (
    movie_id integer NOT NULL REFERENCES movies (id) ON DELETE CASCADE,
    tag_id integer NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
    PRIMARY KEY (movie_id, tag_id)
);
CREATE INDEX IF NOT EXISTS movie_tags_tag_id_idx ON movie_tags (tag_id);

CREATE TABLE IF NOT EXISTS movie_files (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer NOT NULL REFERENCES movies (id) ON DELETE CASCADE,
    relative_path text NOT NULL,
    size integer NOT NULL,
    quality_id integer NOT NULL,
    release_group text,
    edition text,
    scene_name text,
    media_info json,
    languages json,
    movie_profile_id integer UNIQUE REFERENCES movie_profiles (id) ON DELETE SET NULL,
    added_at text NOT NULL,
    UNIQUE (movie_id, relative_path)
);
"#;

const M0004_DOWN: &str = r#"
DROP TABLE IF EXISTS movie_files;
DROP TABLE IF EXISTS movie_tags;
DROP TABLE IF EXISTS movie_profiles;
DROP TABLE IF EXISTS movies;
DROP TABLE IF EXISTS tags;
DROP TABLE IF EXISTS quality_profiles;
DROP TABLE IF EXISTS root_folders;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0004Movies {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0004_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0004_DOWN).await
    }
}

struct M0005AuditLog;

impl MigrationName for M0005AuditLog {
    fn name(&self) -> &str {
        "m0005_audit_log"
    }
}

/// The audit log (docs/04-database.md). Append-only: nothing in the app
/// updates or deletes a row. The actor columns are set to null when the user
/// or key is deleted; `actor_name` was copied at write time, so the row still
/// says who acted.
const M0005_UP: &str = r#"
CREATE TABLE IF NOT EXISTS audit_log (
    id integer PRIMARY KEY AUTOINCREMENT,
    created_at text NOT NULL,
    actor_user_id text REFERENCES "user" (id) ON DELETE SET NULL,
    actor_name text NOT NULL,
    api_key_id integer REFERENCES api_keys (id) ON DELETE SET NULL,
    action text NOT NULL,
    target_kind text,
    target_id text,
    data json,
    ip_address text
);
CREATE INDEX IF NOT EXISTS audit_log_created_at_idx ON audit_log (created_at);
CREATE INDEX IF NOT EXISTS audit_log_actor_user_id_idx ON audit_log (actor_user_id);
CREATE INDEX IF NOT EXISTS audit_log_target_idx ON audit_log (target_kind, target_id);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0005AuditLog {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0005_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS audit_log").await
    }
}

struct M0006Indexers;

impl MigrationName for M0006Indexers {
    fn name(&self) -> &str {
        "m0006_indexers"
    }
}

/// Indexers and their tags (docs/04-database.md, "Integration tables").
/// `api_key` holds the encrypted form (ADR 0011).
const M0006_UP: &str = r#"
CREATE TABLE IF NOT EXISTS indexers (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    kind text NOT NULL,
    url text NOT NULL,
    api_key text NOT NULL,
    categories json NOT NULL,
    priority integer NOT NULL DEFAULT 25,
    use_proxy boolean NOT NULL DEFAULT TRUE,
    enabled boolean NOT NULL,
    created_at text NOT NULL
);

CREATE TABLE IF NOT EXISTS indexer_tags (
    indexer_id integer NOT NULL REFERENCES indexers (id) ON DELETE CASCADE,
    tag_id integer NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
    PRIMARY KEY (indexer_id, tag_id)
);
CREATE INDEX IF NOT EXISTS indexer_tags_tag_id_idx ON indexer_tags (tag_id);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0006Indexers {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0006_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS indexer_tags; DROP TABLE IF EXISTS indexers",
        )
        .await
    }
}

struct M0007DownloadClients;

impl MigrationName for M0007DownloadClients {
    fn name(&self) -> &str {
        "m0007_download_clients"
    }
}

/// Download clients and their tags (docs/04-database.md, "Integration
/// tables"). `password` holds the encrypted form (ADR 0011). `remote_path`
/// and `local_path` are the client's remote path mapping: both set or both
/// null.
const M0007_UP: &str = r#"
CREATE TABLE IF NOT EXISTS download_clients (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    kind text NOT NULL,
    url text NOT NULL,
    username text,
    password text,
    category text NOT NULL,
    remote_path text,
    local_path text,
    remove_completed boolean NOT NULL DEFAULT FALSE,
    enabled boolean NOT NULL,
    created_at text NOT NULL,
    CHECK ((remote_path IS NULL) = (local_path IS NULL))
);

CREATE TABLE IF NOT EXISTS download_client_tags (
    download_client_id integer NOT NULL REFERENCES download_clients (id) ON DELETE CASCADE,
    tag_id integer NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
    PRIMARY KEY (download_client_id, tag_id)
);
CREATE INDEX IF NOT EXISTS download_client_tags_tag_id_idx ON download_client_tags (tag_id);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0007DownloadClients {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0007_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS download_client_tags; DROP TABLE IF EXISTS download_clients",
        )
        .await
    }
}

struct M0008DownloadClientApiKey;

impl MigrationName for M0008DownloadClientApiKey {
    fn name(&self) -> &str {
        "m0008_download_client_api_key"
    }
}

/// The API key of qBittorrent 5.2 or later, as an alternative to the user
/// name and password. Encrypted like the password (ADR 0011).
#[async_trait::async_trait]
impl MigrationTrait for M0008DownloadClientApiKey {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "download_clients",
            "api_key",
            "ALTER TABLE download_clients ADD COLUMN api_key text",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "download_clients", "api_key").await
    }
}

struct M0009QualityDefinitions;

impl MigrationName for M0009QualityDefinitions {
    fn name(&self) -> &str {
        "m0009_quality_definitions"
    }
}

/// Size limits per quality, in megabytes per minute of runtime, seeded with
/// Radarr's defaults (`GET /api/v3/qualitydefinition` of a new Radarr 7.0.3;
/// the same values as `Quality.DefaultQualityDefinitions` in its source). A
/// null `max_size` is no limit; a null `preferred_size` is no preference.
const M0009_UP: &str = r#"
CREATE TABLE IF NOT EXISTS quality_definitions (
    quality_id integer PRIMARY KEY,
    title text NOT NULL,
    min_size real NOT NULL,
    preferred_size real,
    max_size real
);

INSERT OR IGNORE INTO quality_definitions (quality_id, title, min_size, preferred_size, max_size) VALUES
    (0, 'Unknown', 0, 95, 100),
    (24, 'WORKPRINT', 0, 95, 100),
    (25, 'CAM', 0, 95, 100),
    (26, 'TELESYNC', 0, 95, 100),
    (27, 'TELECINE', 0, 95, 100),
    (29, 'REGIONAL', 0, 95, 100),
    (28, 'DVDSCR', 0, 95, 100),
    (1, 'SDTV', 0, 95, 100),
    (2, 'DVD', 0, 95, 100),
    (23, 'DVD-R', 0, 95, 100),
    (8, 'WEBDL-480p', 0, 95, 100),
    (12, 'WEBRip-480p', 0, 95, 100),
    (20, 'Bluray-480p', 0, 95, 100),
    (21, 'Bluray-576p', 0, 95, 100),
    (4, 'HDTV-720p', 0, 95, 100),
    (5, 'WEBDL-720p', 0, 95, 100),
    (14, 'WEBRip-720p', 0, 95, 100),
    (6, 'Bluray-720p', 0, 95, 100),
    (9, 'HDTV-1080p', 0, 95, 100),
    (3, 'WEBDL-1080p', 0, 95, 100),
    (15, 'WEBRip-1080p', 0, 95, 100),
    (7, 'Bluray-1080p', 0, NULL, NULL),
    (30, 'Remux-1080p', 0, NULL, NULL),
    (16, 'HDTV-2160p', 0, NULL, NULL),
    (18, 'WEBDL-2160p', 0, NULL, NULL),
    (17, 'WEBRip-2160p', 0, NULL, NULL),
    (19, 'Bluray-2160p', 0, NULL, NULL),
    (31, 'Remux-2160p', 0, NULL, NULL),
    (22, 'BR-DISK', 0, NULL, NULL),
    (10, 'Raw-HD', 0, NULL, NULL);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0009QualityDefinitions {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0009_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS quality_definitions").await
    }
}

struct M0010Subtitles;

impl MigrationName for M0010Subtitles {
    fn name(&self) -> &str {
        "m0010_subtitles"
    }
}

/// Subtitle tables (docs/04-database.md, "Subtitle tables (M10)"). A movie
/// has at most one language profile; a profile that a movie uses cannot be
/// deleted. A file has at most one subtitle per language and kind.
const M0010_UP: &str = r#"
CREATE TABLE IF NOT EXISTS language_profiles (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    items json NOT NULL,
    cutoff integer,
    created_at text NOT NULL,
    updated_at text NOT NULL
);

CREATE TABLE IF NOT EXISTS subtitles (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_file_id integer NOT NULL REFERENCES movie_files (id) ON DELETE CASCADE,
    language text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('normal', 'hi', 'forced')),
    relative_path text NOT NULL,
    provider text,
    provider_id text,
    score integer,
    added_at text NOT NULL,
    UNIQUE (movie_file_id, language, kind)
);
CREATE INDEX IF NOT EXISTS subtitles_movie_file_id_idx ON subtitles (movie_file_id);
"#;

const M0010_DOWN: &str = r#"
DROP TABLE IF EXISTS subtitles;
DROP INDEX IF EXISTS movies_language_profile_id_idx;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0010Subtitles {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0010_UP).await?;
        add_column_if_missing(
            manager,
            "movies",
            "language_profile_id",
            "ALTER TABLE movies ADD COLUMN language_profile_id integer REFERENCES language_profiles (id) ON DELETE RESTRICT",
        )
        .await?;
        execute_sql(
            manager,
            "CREATE INDEX IF NOT EXISTS movies_language_profile_id_idx ON movies (language_profile_id)",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0010_DOWN).await?;
        drop_column_if_exists(manager, "movies", "language_profile_id").await?;
        execute_sql(manager, "DROP TABLE IF EXISTS language_profiles").await
    }
}

struct M0011Collections;

impl MigrationName for M0011Collections {
    fn name(&self) -> &str {
        "m0011_collections"
    }
}

/// Collections and the link from a movie to its collection (docs/04-database.md,
/// "Library tables"). A collection outlives its movies: deleting a movie
/// leaves the row, and deleting a root folder or quality profile clears the
/// defaults of the collection.
const M0011_UP: &str = r#"
CREATE TABLE IF NOT EXISTS collections (
    id integer PRIMARY KEY AUTOINCREMENT,
    tmdb_id integer NOT NULL UNIQUE,
    title text NOT NULL,
    sort_title text NOT NULL,
    overview text,
    poster_path text,
    monitored boolean NOT NULL DEFAULT FALSE,
    root_folder_id integer REFERENCES root_folders (id) ON DELETE SET NULL,
    quality_profile_id integer REFERENCES quality_profiles (id) ON DELETE SET NULL,
    minimum_availability text NOT NULL,
    added_at text NOT NULL,
    updated_at text NOT NULL
);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0011Collections {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0011_UP).await?;
        add_column_if_missing(
            manager,
            "movies",
            "collection_id",
            "ALTER TABLE movies ADD COLUMN collection_id integer REFERENCES collections (id) ON DELETE SET NULL",
        )
        .await?;
        execute_sql(
            manager,
            "CREATE INDEX IF NOT EXISTS movies_collection_id_idx ON movies (collection_id)",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP INDEX IF EXISTS movies_collection_id_idx").await?;
        drop_column_if_exists(manager, "movies", "collection_id").await?;
        execute_sql(manager, "DROP TABLE IF EXISTS collections").await
    }
}

/// Custom formats and their scores per quality profile
/// (docs/04-database.md). A format has at most one Trash Guide id; two rows
/// with no id are allowed. Deleting a format or a profile deletes its link
/// rows.
const M0012_UP: &str = r#"
CREATE TABLE IF NOT EXISTS custom_formats (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    include_when_renaming boolean NOT NULL DEFAULT FALSE,
    specifications json NOT NULL,
    trash_id text UNIQUE,
    trash_synced boolean NOT NULL DEFAULT FALSE,
    created_at text NOT NULL,
    updated_at text NOT NULL
);
CREATE TABLE IF NOT EXISTS quality_profile_custom_formats (
    quality_profile_id integer NOT NULL REFERENCES quality_profiles (id) ON DELETE CASCADE,
    custom_format_id integer NOT NULL REFERENCES custom_formats (id) ON DELETE CASCADE,
    score integer NOT NULL,
    PRIMARY KEY (quality_profile_id, custom_format_id)
);
"#;

struct M0012CustomFormats;

impl MigrationName for M0012CustomFormats {
    fn name(&self) -> &str {
        "m0012_custom_formats"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for M0012CustomFormats {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0012_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS quality_profile_custom_formats; DROP TABLE IF EXISTS custom_formats",
        )
        .await
    }
}

struct M0013AuthTwoFactorPasskeys;

impl MigrationName for M0013AuthTwoFactorPasskeys {
    fn name(&self) -> &str {
        "m0013_auth_two_factor_passkeys"
    }
}

/// Two-factor and passkey storage (#112). Both tables are plugin-owned and
/// come from the regenerated `auth_schema.rs`; this migration adds them to a
/// database that `m0001_init` created before the plugins were enabled.
///
/// The guards let one migration serve both cases: a fresh database already
/// gets the column and tables from `create_auth_tables`, while an existing one
/// gets them here. Nothing collides when both run in the same startup.
const M0013_UP: &str = r#"
CREATE TABLE IF NOT EXISTS "twoFactor" (
    id text NOT NULL PRIMARY KEY,
    secret text NOT NULL,
    "backupCodes" text NOT NULL,
    "userId" text NOT NULL REFERENCES "user" (id) ON DELETE CASCADE,
    verified integer,
    "failedVerificationCount" integer,
    "lockedUntil" date
);
CREATE INDEX IF NOT EXISTS twoFactor_secret_idx ON "twoFactor" (secret);
CREATE INDEX IF NOT EXISTS twoFactor_userId_idx ON "twoFactor" ("userId");

CREATE TABLE IF NOT EXISTS passkey (
    id text NOT NULL PRIMARY KEY,
    name text,
    "publicKey" text NOT NULL,
    "userId" text NOT NULL REFERENCES "user" (id) ON DELETE CASCADE,
    "credentialID" text NOT NULL,
    counter integer NOT NULL,
    "deviceType" text NOT NULL,
    "backedUp" integer NOT NULL,
    transports text,
    "createdAt" date,
    aaguid text
);
CREATE INDEX IF NOT EXISTS passkey_userId_idx ON passkey ("userId");
CREATE INDEX IF NOT EXISTS passkey_credentialID_idx ON passkey ("credentialID");
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0013AuthTwoFactorPasskeys {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "user",
            "twoFactorEnabled",
            r#"ALTER TABLE "user" ADD COLUMN "twoFactorEnabled" integer;"#,
        )
        .await?;
        execute_sql(manager, M0013_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "user", "twoFactorEnabled").await?;
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS passkey; DROP TABLE IF EXISTS \"twoFactor\"",
        )
        .await
    }
}

struct M0014DownloadsAndBlocklist;

impl MigrationName for M0014DownloadsAndBlocklist {
    fn name(&self) -> &str {
        "m0014_downloads_and_blocklist"
    }
}

/// Active and historical download tracking plus release blocklist
/// (docs/04-database.md, "Search and download tables").
const M0014_UP: &str = r#"
CREATE TABLE IF NOT EXISTS downloads (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer NOT NULL REFERENCES movies (id) ON DELETE CASCADE,
    movie_profile_id integer REFERENCES movie_profiles (id) ON DELETE SET NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    download_client_id integer REFERENCES download_clients (id) ON DELETE SET NULL,
    client_download_id text NOT NULL,
    release_title text NOT NULL,
    quality_id integer NOT NULL,
    custom_format_score integer NOT NULL DEFAULT 0,
    size integer NOT NULL,
    state text NOT NULL,
    error text,
    attempts integer NOT NULL DEFAULT 0,
    grabbed_at text NOT NULL,
    completed_at text,
    imported_at text,
    UNIQUE (download_client_id, client_download_id)
);
CREATE INDEX IF NOT EXISTS downloads_state_idx ON downloads (state);
CREATE INDEX IF NOT EXISTS downloads_movie_id_idx ON downloads (movie_id);

CREATE TABLE IF NOT EXISTS blocklist (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer NOT NULL REFERENCES movies (id) ON DELETE CASCADE,
    release_title text NOT NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    reason text NOT NULL,
    created_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS blocklist_movie_id_idx ON blocklist (movie_id);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0014DownloadsAndBlocklist {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0014_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS blocklist; DROP TABLE IF EXISTS downloads",
        )
        .await
    }
}

struct M0015Libraries;

impl MigrationName for M0015Libraries {
    fn name(&self) -> &str {
        "m0015_libraries"
    }
}

/// Libraries as named groups of root folders and per-library access scoping
/// (docs/04-database.md, docs/15-permissions.md, ADR 0012).
///
/// Seeds one `Default` library and puts every existing root folder into it.
/// Existing role assignments and direct grants keep `all_libraries = TRUE`, so
/// upgraded installs behave identically.
const M0015_UP: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

CREATE TABLE IF NOT EXISTS libraries (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    created_at text NOT NULL,
    updated_at text NOT NULL
);

INSERT OR IGNORE INTO libraries (name, created_at, updated_at)
VALUES ('Default',
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
        strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));

DROP TABLE IF EXISTS root_folders_new;
CREATE TABLE root_folders_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    path text NOT NULL UNIQUE,
    library_id integer NOT NULL DEFAULT 1 REFERENCES libraries (id) ON DELETE RESTRICT,
    created_at text NOT NULL
);
INSERT INTO root_folders_new (id, path, library_id, created_at)
SELECT id, path, 1, created_at FROM root_folders;
DROP TABLE root_folders;
ALTER TABLE root_folders_new RENAME TO root_folders;
CREATE INDEX IF NOT EXISTS root_folders_library_id_idx ON root_folders (library_id);

ALTER TABLE user_roles ADD COLUMN all_libraries boolean NOT NULL DEFAULT TRUE;

CREATE TABLE IF NOT EXISTS user_role_libraries (
    user_id text NOT NULL,
    role_id integer NOT NULL,
    library_id integer NOT NULL REFERENCES libraries (id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, role_id, library_id),
    FOREIGN KEY (user_id, role_id) REFERENCES user_roles (user_id, role_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS user_role_libraries_library_id_idx ON user_role_libraries (library_id);

ALTER TABLE user_permissions ADD COLUMN all_libraries boolean NOT NULL DEFAULT TRUE;

CREATE TABLE IF NOT EXISTS user_permission_libraries (
    user_id text NOT NULL,
    permission text NOT NULL,
    library_id integer NOT NULL REFERENCES libraries (id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, permission, library_id),
    FOREIGN KEY (user_id, permission) REFERENCES user_permissions (user_id, permission) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS user_permission_libraries_library_id_idx ON user_permission_libraries (library_id);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

const M0015_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS user_role_libraries;
DROP TABLE IF EXISTS user_permission_libraries;

DROP TABLE IF EXISTS root_folders_new;
CREATE TABLE root_folders_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    path text NOT NULL UNIQUE,
    created_at text NOT NULL
);
INSERT INTO root_folders_new (id, path, created_at)
SELECT id, path, created_at FROM root_folders;
DROP TABLE root_folders;
ALTER TABLE root_folders_new RENAME TO root_folders;

ALTER TABLE user_roles DROP COLUMN all_libraries;
ALTER TABLE user_permissions DROP COLUMN all_libraries;

DROP TABLE libraries;

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0015Libraries {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0015_UP, "m0015_libraries").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0015_DOWN, "m0015_libraries").await
    }
}

struct M0016TvShows;

impl MigrationName for M0016TvShows {
    fn name(&self) -> &str {
        "m0016_tv_shows"
    }
}

/// TV tables and the episode side of `downloads` (docs/04-database.md,
/// "TV tables (M7)"). The `downloads` rebuild makes `movie_id` nullable, so
/// the table must be recreated to add the check that exactly one target is set.
const M0016_UP: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

CREATE TABLE IF NOT EXISTS shows (
    id integer PRIMARY KEY AUTOINCREMENT,
    tvdb_id integer UNIQUE,
    tmdb_id integer UNIQUE,
    imdb_id text,
    metadata_provider text NOT NULL CHECK (metadata_provider IN ('tvdb', 'tmdb')),
    title text NOT NULL,
    original_title text,
    sort_title text NOT NULL,
    year integer NOT NULL,
    overview text,
    runtime integer,
    status text NOT NULL CHECK (status IN ('continuing', 'ended', 'upcoming')),
    series_type text NOT NULL CHECK (series_type IN ('standard', 'daily', 'anime')),
    network text,
    poster_path text,
    season_folder boolean NOT NULL DEFAULT TRUE,
    root_folder_id integer NOT NULL REFERENCES root_folders (id),
    folder_name text NOT NULL,
    monitored boolean NOT NULL,
    monitor_new_items text NOT NULL DEFAULT 'all' CHECK (monitor_new_items IN ('all', 'none')),
    refreshed_at text,
    added_at text NOT NULL,
    updated_at text NOT NULL,
    CHECK (tvdb_id IS NOT NULL OR tmdb_id IS NOT NULL)
);
CREATE INDEX IF NOT EXISTS shows_root_folder_id_idx ON shows (root_folder_id);

CREATE TABLE IF NOT EXISTS seasons (
    show_id integer NOT NULL REFERENCES shows (id) ON DELETE CASCADE,
    season_number integer NOT NULL,
    monitored boolean NOT NULL,
    PRIMARY KEY (show_id, season_number)
);

CREATE TABLE IF NOT EXISTS episodes (
    id integer PRIMARY KEY AUTOINCREMENT,
    show_id integer NOT NULL,
    season_number integer NOT NULL,
    episode_number integer NOT NULL,
    absolute_number integer,
    title text NOT NULL,
    overview text,
    air_date text,
    air_date_utc text,
    runtime integer,
    tvdb_id integer UNIQUE,
    tmdb_id integer UNIQUE,
    monitored boolean NOT NULL,
    added_at text NOT NULL,
    updated_at text NOT NULL,
    UNIQUE (show_id, season_number, episode_number),
    FOREIGN KEY (show_id, season_number) REFERENCES seasons (show_id, season_number) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS episodes_air_date_idx ON episodes (air_date);
CREATE INDEX IF NOT EXISTS episodes_show_id_absolute_number_idx ON episodes (show_id, absolute_number);

CREATE TABLE IF NOT EXISTS episode_files (
    id integer PRIMARY KEY AUTOINCREMENT,
    show_id integer NOT NULL REFERENCES shows (id) ON DELETE CASCADE,
    relative_path text NOT NULL,
    size integer NOT NULL,
    quality_id integer NOT NULL,
    release_group text,
    scene_name text,
    media_info json,
    languages json,
    added_at text NOT NULL,
    UNIQUE (show_id, relative_path)
);

CREATE TABLE IF NOT EXISTS episode_file_episodes (
    episode_file_id integer NOT NULL REFERENCES episode_files (id) ON DELETE CASCADE,
    episode_id integer NOT NULL REFERENCES episodes (id) ON DELETE CASCADE,
    PRIMARY KEY (episode_file_id, episode_id)
);
CREATE INDEX IF NOT EXISTS episode_file_episodes_episode_id_idx ON episode_file_episodes (episode_id);

DROP TABLE IF EXISTS downloads_new;
CREATE TABLE downloads_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer REFERENCES movies (id) ON DELETE CASCADE,
    show_id integer REFERENCES shows (id) ON DELETE CASCADE,
    movie_profile_id integer REFERENCES movie_profiles (id) ON DELETE SET NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    download_client_id integer REFERENCES download_clients (id) ON DELETE SET NULL,
    client_download_id text NOT NULL,
    release_title text NOT NULL,
    quality_id integer NOT NULL,
    custom_format_score integer NOT NULL DEFAULT 0,
    size integer NOT NULL,
    state text NOT NULL,
    error text,
    attempts integer NOT NULL DEFAULT 0,
    grabbed_at text NOT NULL,
    completed_at text,
    imported_at text,
    UNIQUE (download_client_id, client_download_id),
    CHECK ((movie_id IS NOT NULL AND show_id IS NULL)
        OR (movie_id IS NULL AND show_id IS NOT NULL))
);
INSERT INTO downloads_new (id, movie_id, movie_profile_id, indexer_id, download_client_id,
    client_download_id, release_title, quality_id, custom_format_score, size, state, error,
    attempts, grabbed_at, completed_at, imported_at)
SELECT id, movie_id, movie_profile_id, indexer_id, download_client_id,
    client_download_id, release_title, quality_id, custom_format_score, size, state, error,
    attempts, grabbed_at, completed_at, imported_at
FROM downloads;
DROP TABLE downloads;
ALTER TABLE downloads_new RENAME TO downloads;
CREATE INDEX IF NOT EXISTS downloads_state_idx ON downloads (state);
CREATE INDEX IF NOT EXISTS downloads_movie_id_idx ON downloads (movie_id);
CREATE INDEX IF NOT EXISTS downloads_show_id_idx ON downloads (show_id);

CREATE TABLE IF NOT EXISTS download_episodes (
    download_id integer NOT NULL REFERENCES downloads (id) ON DELETE CASCADE,
    episode_id integer NOT NULL REFERENCES episodes (id) ON DELETE CASCADE,
    PRIMARY KEY (download_id, episode_id)
);
CREATE INDEX IF NOT EXISTS download_episodes_episode_id_idx ON download_episodes (episode_id);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

const M0016_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS downloads_old;
CREATE TABLE downloads_old (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer NOT NULL REFERENCES movies (id) ON DELETE CASCADE,
    movie_profile_id integer REFERENCES movie_profiles (id) ON DELETE SET NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    download_client_id integer REFERENCES download_clients (id) ON DELETE SET NULL,
    client_download_id text NOT NULL,
    release_title text NOT NULL,
    quality_id integer NOT NULL,
    custom_format_score integer NOT NULL DEFAULT 0,
    size integer NOT NULL,
    state text NOT NULL,
    error text,
    attempts integer NOT NULL DEFAULT 0,
    grabbed_at text NOT NULL,
    completed_at text,
    imported_at text,
    UNIQUE (download_client_id, client_download_id)
);
INSERT INTO downloads_old (id, movie_id, movie_profile_id, indexer_id, download_client_id,
    client_download_id, release_title, quality_id, custom_format_score, size, state, error,
    attempts, grabbed_at, completed_at, imported_at)
SELECT id, movie_id, movie_profile_id, indexer_id, download_client_id,
    client_download_id, release_title, quality_id, custom_format_score, size, state, error,
    attempts, grabbed_at, completed_at, imported_at
FROM downloads WHERE movie_id IS NOT NULL;
DROP TABLE downloads;
ALTER TABLE downloads_old RENAME TO downloads;
CREATE INDEX IF NOT EXISTS downloads_state_idx ON downloads (state);
CREATE INDEX IF NOT EXISTS downloads_movie_id_idx ON downloads (movie_id);

DROP TABLE IF EXISTS download_episodes;
DROP TABLE IF EXISTS episode_file_episodes;
DROP TABLE IF EXISTS episode_files;
DROP TABLE IF EXISTS episodes;
DROP TABLE IF EXISTS seasons;
DROP TABLE IF EXISTS shows;

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0016TvShows {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0016_UP, "m0016_tv_shows").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0016_DOWN, "m0016_tv_shows").await
    }
}

struct M0017History;

impl MigrationName for M0017History {
    fn name(&self) -> &str {
        "m0017_history"
    }
}

/// The activity trail (docs/04-database.md, "Core tables"): one row per event,
/// with the event specific payload as JSON.
const M0017_UP: &str = r#"
CREATE TABLE IF NOT EXISTS history (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer REFERENCES movies (id) ON DELETE SET NULL,
    event text NOT NULL,
    data text NOT NULL,
    created_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS history_movie_id_created_at_idx ON history (movie_id, created_at);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0017History {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0017_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS history").await
    }
}

struct M0018ImportSources;

impl MigrationName for M0018ImportSources {
    fn name(&self) -> &str {
        "m0018_import_sources"
    }
}

/// Import sources and the map that makes a run safe to repeat
/// (docs/04-database.md, "System tables"). A path mapping translates the
/// source's paths, like a download client's remote path mapping.
const M0018_UP: &str = r#"
CREATE TABLE IF NOT EXISTS import_sources (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL CHECK (kind IN ('radarr')),
    name text NOT NULL,
    url text NOT NULL UNIQUE,
    api_key text NOT NULL,
    target_quality_profile_id integer REFERENCES quality_profiles (id) ON DELETE SET NULL,
    remote_path text,
    local_path text,
    last_import_at text,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    CHECK ((remote_path IS NULL) = (local_path IS NULL))
);

CREATE TABLE IF NOT EXISTS import_map (
    source_id integer NOT NULL REFERENCES import_sources (id) ON DELETE CASCADE,
    resource text NOT NULL,
    source_resource_id integer NOT NULL,
    local_id integer NOT NULL,
    PRIMARY KEY (source_id, resource, source_resource_id)
);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0018ImportSources {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0018_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS import_map; DROP TABLE IF EXISTS import_sources",
        )
        .await
    }
}

struct M0019ImportSourceOrderAndOptions;

impl MigrationName for M0019ImportSourceOrderAndOptions {
    fn name(&self) -> &str {
        "m0019_import_source_order_and_options"
    }
}

/// The position orders the sources, `resources` is a JSON array of the
/// groups to import (NULL means all), and `import_quality_definitions`
/// applies the source's global size limits.
#[async_trait::async_trait]
impl MigrationTrait for M0019ImportSourceOrderAndOptions {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "import_sources",
            "position",
            "ALTER TABLE import_sources ADD COLUMN position integer NOT NULL DEFAULT 0",
        )
        .await?;
        add_column_if_missing(
            manager,
            "import_sources",
            "resources",
            "ALTER TABLE import_sources ADD COLUMN resources text",
        )
        .await?;
        add_column_if_missing(
            manager,
            "import_sources",
            "import_quality_definitions",
            "ALTER TABLE import_sources ADD COLUMN import_quality_definitions integer NOT NULL DEFAULT 0",
        )
        .await?;
        execute_sql(manager, "UPDATE import_sources SET position = id").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "import_sources", "resources").await?;
        drop_column_if_exists(manager, "import_sources", "import_quality_definitions").await?;
        drop_column_if_exists(manager, "import_sources", "position").await
    }
}

struct M0020ProwlarrImportSources;

impl MigrationName for M0020ProwlarrImportSources {
    fn name(&self) -> &str {
        "m0020_prowlarr_import_sources"
    }
}

/// Prowlarr is the second import source kind (docs/14-compatibility.md,
/// section C). SQLite cannot widen a CHECK in place, so the table is rebuilt
/// and its rows are copied, including the columns m0019 added; `import_map`
/// keeps its foreign key by table name.
const M0020_UP: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS import_sources_new;
CREATE TABLE import_sources_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL CHECK (kind IN ('radarr', 'prowlarr')),
    name text NOT NULL,
    url text NOT NULL UNIQUE,
    api_key text NOT NULL,
    target_quality_profile_id integer REFERENCES quality_profiles (id) ON DELETE SET NULL,
    remote_path text,
    local_path text,
    last_import_at text,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    position integer NOT NULL DEFAULT 0,
    resources text,
    import_quality_definitions integer NOT NULL DEFAULT 0,
    CHECK ((remote_path IS NULL) = (local_path IS NULL))
);
INSERT INTO import_sources_new (id, kind, name, url, api_key, target_quality_profile_id,
                                remote_path, local_path, last_import_at, created_at, updated_at,
                                position, resources, import_quality_definitions)
SELECT id, kind, name, url, api_key, target_quality_profile_id,
       remote_path, local_path, last_import_at, created_at, updated_at,
       position, resources, import_quality_definitions
FROM import_sources;
DROP TABLE import_sources;
ALTER TABLE import_sources_new RENAME TO import_sources;

COMMIT;
PRAGMA foreign_keys = ON;
"#;

const M0020_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS import_sources_new;
CREATE TABLE import_sources_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL CHECK (kind IN ('radarr')),
    name text NOT NULL,
    url text NOT NULL UNIQUE,
    api_key text NOT NULL,
    target_quality_profile_id integer REFERENCES quality_profiles (id) ON DELETE SET NULL,
    remote_path text,
    local_path text,
    last_import_at text,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    position integer NOT NULL DEFAULT 0,
    resources text,
    import_quality_definitions integer NOT NULL DEFAULT 0,
    CHECK ((remote_path IS NULL) = (local_path IS NULL))
);
DELETE FROM import_map
WHERE source_id IN (SELECT id FROM import_sources WHERE kind <> 'radarr');
DELETE FROM import_sources WHERE kind <> 'radarr';
INSERT INTO import_sources_new (id, kind, name, url, api_key, target_quality_profile_id,
                                remote_path, local_path, last_import_at, created_at, updated_at,
                                position, resources, import_quality_definitions)
SELECT id, kind, name, url, api_key, target_quality_profile_id,
       remote_path, local_path, last_import_at, created_at, updated_at,
       position, resources, import_quality_definitions
FROM import_sources;
DROP TABLE import_sources;
ALTER TABLE import_sources_new RENAME TO import_sources;

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0020ProwlarrImportSources {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0020_UP, "m0020_prowlarr_import_sources").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0020_DOWN, "m0020_prowlarr_import_sources").await
    }
}

struct M0021DownloadContentPath;

impl MigrationName for M0021DownloadContentPath {
    fn name(&self) -> &str {
        "m0021_download_content_path"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for M0021DownloadContentPath {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "downloads",
            "content_path",
            "ALTER TABLE downloads ADD COLUMN content_path text",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "downloads", "content_path").await
    }
}

struct M0022ScheduledTasks;

impl MigrationName for M0022ScheduledTasks {
    fn name(&self) -> &str {
        "m0022_scheduled_tasks"
    }
}

/// The scheduler's last result per task (docs/04-database.md).
const M0022_UP: &str = r#"
CREATE TABLE IF NOT EXISTS scheduled_tasks (
    name text PRIMARY KEY,
    interval_seconds integer NOT NULL,
    last_run_at text,
    last_status text,
    last_error text
);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0022ScheduledTasks {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0022_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS scheduled_tasks").await
    }
}

struct M0023IndexerRssLastSeen;

impl MigrationName for M0023IndexerRssLastSeen {
    fn name(&self) -> &str {
        "m0023_indexer_rss_last_seen"
    }
}

/// The newest item of an indexer's RSS feed, so the next sync sees only newer
/// items (issue #68).
#[async_trait::async_trait]
impl MigrationTrait for M0023IndexerRssLastSeen {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "indexers",
            "rss_last_seen_guid",
            "ALTER TABLE indexers ADD COLUMN rss_last_seen_guid text",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "rss_last_seen_at",
            "ALTER TABLE indexers ADD COLUMN rss_last_seen_at text",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "indexers", "rss_last_seen_at").await?;
        drop_column_if_exists(manager, "indexers", "rss_last_seen_guid").await
    }
}

struct M0024Notifications;

impl MigrationName for M0024Notifications {
    fn name(&self) -> &str {
        "m0024_notifications"
    }
}

/// Notification targets and their delivery queue (docs/04-database.md).
const M0024_UP: &str = r#"
CREATE TABLE IF NOT EXISTS notification_targets (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL,
    kind text NOT NULL,
    url text NOT NULL,
    events json NOT NULL,
    enabled integer NOT NULL DEFAULT 1,
    created_at text NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS notification_targets_name_idx ON notification_targets (name);

CREATE TABLE IF NOT EXISTS notification_deliveries (
    id integer PRIMARY KEY AUTOINCREMENT,
    target_id integer NOT NULL REFERENCES notification_targets (id) ON DELETE CASCADE,
    event text NOT NULL,
    payload json NOT NULL,
    attempts integer NOT NULL DEFAULT 0,
    next_attempt_at text NOT NULL,
    last_error text,
    created_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS notification_deliveries_due_idx ON notification_deliveries (next_attempt_at);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0024Notifications {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0024_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS notification_deliveries; DROP TABLE IF EXISTS notification_targets",
        )
        .await
    }
}

struct M0025TrashGuideItems;

impl MigrationName for M0025TrashGuideItems {
    fn name(&self) -> &str {
        "m0025_trash_guide_items"
    }
}

/// The local copy of the TRaSH guide data (docs/04-database.md).
const M0025_UP: &str = r#"
CREATE TABLE IF NOT EXISTS trash_guide_items (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL,
    trash_id text NOT NULL,
    name text NOT NULL,
    description text,
    data json NOT NULL,
    guide_commit text NOT NULL,
    keep_in_sync boolean NOT NULL DEFAULT FALSE,
    applied_at text,
    applied_data_hash text,
    applied_local json,
    updated_at text NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS trash_guide_items_kind_trash_id ON trash_guide_items (kind, trash_id);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0025TrashGuideItems {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0025_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS trash_guide_items").await
    }
}

struct M0026BlocklistUniqueRelease;

impl MigrationName for M0026BlocklistUniqueRelease {
    fn name(&self) -> &str {
        "m0026_blocklist_unique_release"
    }
}

/// One row per movie and release title. Existing duplicates are collapsed onto
/// the lowest id before the unique index is created.
const M0026_UP: &str = r#"
DELETE FROM blocklist
WHERE id NOT IN (
    SELECT MIN(id) FROM blocklist GROUP BY movie_id, release_title
);
CREATE UNIQUE INDEX IF NOT EXISTS blocklist_movie_id_release_title_uniq
    ON blocklist (movie_id, release_title);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0026BlocklistUniqueRelease {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0026_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP INDEX IF EXISTS blocklist_movie_id_release_title_uniq",
        )
        .await
    }
}

struct M0027BlocklistNormalizedKey;

impl MigrationName for M0027BlocklistNormalizedKey {
    fn name(&self) -> &str {
        "m0027_blocklist_normalized_key"
    }
}

/// The blocklist key becomes (`movie_id`, `release_title_normalized`) so the
/// same release under a case or separator variant is one entry
/// (docs/06-state-machines.md, "Blocklist"). `release_title` keeps the first
/// seen original title for display. Existing rows are backfilled with the
/// same normalisation the code applies, duplicates collapse onto the lowest
/// id, and the table is rebuilt so the new column is `NOT NULL` and the
/// unique index moves to the normalized title.
const M0027_REBUILD_UP: &str = r#"
DROP TABLE IF EXISTS blocklist_new;
CREATE TABLE blocklist_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer NOT NULL REFERENCES movies (id) ON DELETE CASCADE,
    release_title text NOT NULL,
    release_title_normalized text NOT NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    reason text NOT NULL,
    created_at text NOT NULL
);
INSERT INTO blocklist_new (id, movie_id, release_title, release_title_normalized, indexer_id, reason, created_at)
SELECT id, movie_id, release_title, release_title_normalized, indexer_id, reason, created_at
FROM blocklist;
DROP TABLE blocklist;
ALTER TABLE blocklist_new RENAME TO blocklist;
CREATE INDEX blocklist_movie_id_idx ON blocklist (movie_id);
CREATE UNIQUE INDEX blocklist_movie_id_release_title_normalized_uniq
    ON blocklist (movie_id, release_title_normalized);
"#;

const M0027_REBUILD_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS blocklist_new;
CREATE TABLE blocklist_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer NOT NULL REFERENCES movies (id) ON DELETE CASCADE,
    release_title text NOT NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    reason text NOT NULL,
    created_at text NOT NULL
);
INSERT INTO blocklist_new (id, movie_id, release_title, indexer_id, reason, created_at)
SELECT id, movie_id, release_title, indexer_id, reason, created_at FROM blocklist;
DROP TABLE blocklist;
ALTER TABLE blocklist_new RENAME TO blocklist;
CREATE INDEX blocklist_movie_id_idx ON blocklist (movie_id);
CREATE UNIQUE INDEX blocklist_movie_id_release_title_uniq
    ON blocklist (movie_id, release_title);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0027BlocklistNormalizedKey {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared("PRAGMA foreign_keys = OFF").await?;
        let result: Result<(), DbErr> = async {
            db.execute_unprepared("BEGIN").await?;
            add_column_if_missing(
                manager,
                "blocklist",
                "release_title_normalized",
                "ALTER TABLE blocklist ADD COLUMN release_title_normalized text",
            )
            .await?;
            let rows = db
                .query_all_raw(Statement::from_string(
                    DatabaseBackend::Sqlite,
                    "SELECT id, movie_id, release_title FROM blocklist ORDER BY id",
                ))
                .await?;
            let mut seen: std::collections::HashSet<(i32, String)> =
                std::collections::HashSet::new();
            for row in &rows {
                let id: i32 = row.try_get_by_index(0)?;
                let movie_id: i32 = row.try_get_by_index(1)?;
                let release_title: String = row.try_get_by_index(2)?;
                let normalized = unseenarr_core::scoring::normalize_release_title(&release_title);
                if seen.insert((movie_id, normalized.clone())) {
                    db.execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Sqlite,
                        "UPDATE blocklist SET release_title_normalized = ? WHERE id = ?",
                        [normalized.into(), id.into()],
                    ))
                    .await?;
                } else {
                    db.execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Sqlite,
                        "DELETE FROM blocklist WHERE id = ?",
                        [id.into()],
                    ))
                    .await?;
                }
            }
            db.execute_unprepared(M0027_REBUILD_UP).await?;
            let violations = db
                .query_all_raw(Statement::from_string(
                    DatabaseBackend::Sqlite,
                    "PRAGMA foreign_key_check",
                ))
                .await?;
            if !violations.is_empty() {
                return Err(DbErr::Migration(format!(
                    "m0027_blocklist_normalized_key left {} foreign key violations",
                    violations.len()
                )));
            }
            db.execute_unprepared("COMMIT").await?;
            Ok(())
        }
        .await;
        if let Err(error) = result {
            let _ = db.execute_unprepared("ROLLBACK").await;
            let _ = db.execute_unprepared("PRAGMA foreign_keys = ON").await;
            return Err(error);
        }
        db.execute_unprepared("PRAGMA foreign_keys = ON").await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(
            manager,
            M0027_REBUILD_DOWN,
            "m0027_blocklist_normalized_key",
        )
        .await
    }
}

struct M0028RateLimitCounters;

impl MigrationName for M0028RateLimitCounters {
    fn name(&self) -> &str {
        "m0028_rate_limit_counters"
    }
}

/// Counters for the auth library rate limiter (#316), in the shape of the
/// library's own `rate_limit` entity. Database storage keeps the counts
/// across restarts and scoped to this database.
const M0028_UP: &str = r#"
CREATE TABLE IF NOT EXISTS rate_limit (
    id text NOT NULL PRIMARY KEY,
    key text NOT NULL UNIQUE,
    count integer NOT NULL,
    last_request integer NOT NULL
);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0028RateLimitCounters {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0028_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS rate_limit").await
    }
}

struct M0029TrashGuideUrl;

impl MigrationName for M0029TrashGuideUrl {
    fn name(&self) -> &str {
        "m0029_trash_guide_url"
    }
}

/// The guide page URL of a TRaSH guide item (#131). Existing rows are
/// backfilled from the stored guide JSON, keeping only URLs on the guides
/// site over HTTPS, matching the parser contract in `core::trash`.
const M0029_BACKFILL: &str = r#"
UPDATE trash_guide_items
SET trash_url = json_extract(data, '$.trash_url')
WHERE json_extract(data, '$.trash_url') LIKE 'https://trash-guides.info/%';
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0029TrashGuideUrl {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "trash_guide_items",
            "trash_url",
            "ALTER TABLE trash_guide_items ADD COLUMN trash_url text",
        )
        .await?;
        execute_sql(manager, M0029_BACKFILL).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "trash_guide_items", "trash_url").await
    }
}

struct M0030ImportExclusions;

impl MigrationName for M0030ImportExclusions {
    fn name(&self) -> &str {
        "m0030_import_exclusions"
    }
}

/// The import exclusion list (docs/04-database.md, issue #355). One row per
/// excluded movie or show, matched by provider ids. A movie has only a TMDB
/// id; a show has a TMDB id, a TVDB id, or both, and exclusion matches on
/// either. The partial unique indexes keep one row per id per kind.
const M0030_UP: &str = r#"
CREATE TABLE IF NOT EXISTS import_exclusions (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL CHECK (kind IN ('movie', 'show')),
    tmdb_id integer,
    tvdb_id integer,
    title text NOT NULL,
    created_at text NOT NULL,
    CHECK (tmdb_id IS NOT NULL OR tvdb_id IS NOT NULL),
    CHECK (kind = 'show' OR tvdb_id IS NULL)
);
CREATE UNIQUE INDEX IF NOT EXISTS import_exclusions_movie_tmdb
    ON import_exclusions (tmdb_id) WHERE kind = 'movie';
CREATE UNIQUE INDEX IF NOT EXISTS import_exclusions_show_tmdb
    ON import_exclusions (tmdb_id) WHERE kind = 'show' AND tmdb_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS import_exclusions_show_tvdb
    ON import_exclusions (tvdb_id) WHERE kind = 'show' AND tvdb_id IS NOT NULL;
"#;

struct M0031Requests;

impl MigrationName for M0031Requests {
    fn name(&self) -> &str {
        "m0031_requests"
    }
}

/// Native requests and their per-library limits (docs/04-database.md,
/// "Request tables", ADR 0013, issue #395). A movie request sets a TMDB id
/// only. A show request sets a TVDB id, a TMDB id, or both, as the lookup
/// knew them. The partial unique indexes keep one open request per title
/// and library across all requesters; open is `pending`, `approved` or
/// `failed`. Deleting a user sets `requester_id` and `decided_by` null and
/// keeps the copied names, like `audit_log.actor_name`.
const M0031_UP: &str = r#"
CREATE TABLE IF NOT EXISTS media_requests (
    id integer PRIMARY KEY AUTOINCREMENT,
    target_kind text NOT NULL CHECK (target_kind IN ('movie', 'show')),
    tmdb_id integer,
    tvdb_id integer,
    title text NOT NULL,
    year integer,
    library_id integer NOT NULL REFERENCES libraries (id) ON DELETE RESTRICT,
    root_folder_id integer REFERENCES root_folders (id) ON DELETE SET NULL,
    quality_profile_id integer REFERENCES quality_profiles (id) ON DELETE SET NULL,
    quality_profile_name text,
    message text,
    requester_id text REFERENCES "user" (id) ON DELETE SET NULL,
    requester_name text NOT NULL,
    state text NOT NULL CHECK (state IN ('pending', 'approved', 'denied', 'cancelled', 'expired', 'fulfilled', 'failed')),
    deny_reason text,
    failure_reason text,
    movie_id integer REFERENCES movies (id) ON DELETE SET NULL,
    show_id integer REFERENCES shows (id) ON DELETE SET NULL,
    decided_by text REFERENCES "user" (id) ON DELETE SET NULL,
    decided_by_name text,
    decided_at text,
    expires_at text,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    CHECK (target_kind = 'show' OR (tmdb_id IS NOT NULL AND tvdb_id IS NULL)),
    CHECK (target_kind = 'movie' OR tmdb_id IS NOT NULL OR tvdb_id IS NOT NULL),
    CHECK (movie_id IS NULL OR show_id IS NULL)
);
CREATE INDEX IF NOT EXISTS media_requests_state_idx ON media_requests (state);
CREATE INDEX IF NOT EXISTS media_requests_requester_state_idx ON media_requests (requester_id, state);
CREATE INDEX IF NOT EXISTS media_requests_library_state_idx ON media_requests (library_id, state);
CREATE UNIQUE INDEX IF NOT EXISTS media_requests_open_movie_idx
    ON media_requests (tmdb_id, library_id)
    WHERE target_kind = 'movie' AND state IN ('pending', 'approved', 'failed');
CREATE UNIQUE INDEX IF NOT EXISTS media_requests_open_show_tvdb_idx
    ON media_requests (tvdb_id, library_id)
    WHERE target_kind = 'show' AND tvdb_id IS NOT NULL AND state IN ('pending', 'approved', 'failed');
CREATE UNIQUE INDEX IF NOT EXISTS media_requests_open_show_tmdb_idx
    ON media_requests (tmdb_id, library_id)
    WHERE target_kind = 'show' AND tmdb_id IS NOT NULL AND state IN ('pending', 'approved', 'failed');

CREATE TABLE IF NOT EXISTS request_limits (
    library_id integer PRIMARY KEY REFERENCES libraries (id) ON DELETE CASCADE,
    max_open_per_user integer CHECK (max_open_per_user IS NULL OR max_open_per_user >= 0),
    expiry_days integer CHECK (expiry_days IS NULL OR expiry_days >= 0)
);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0031Requests {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0031_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS request_limits; DROP TABLE IF EXISTS media_requests",
        )
        .await
    }
}

#[async_trait::async_trait]
impl MigrationTrait for M0030ImportExclusions {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0030_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS import_exclusions").await
    }
}

struct M0032ShowProfilesAndMediaKind;

impl MigrationName for M0032ShowProfilesAndMediaKind {
    fn name(&self) -> &str {
        "m0032_show_profiles_and_media_kind"
    }
}

/// Show profiles, tags and aliases (docs/04-database.md, "TV tables (M7)")
/// and the `media_kind` separation of the shared tables (docs/04-database.md,
/// "Changes to existing tables"). Existing rows keep their meaning: each new
/// `media_kind` defaults to `movie`. A Sonarr and a Radarr quality profile
/// may then share a name, and `quality_definitions` gains a `show` row per TV
/// quality, seeded with Sonarr's defaults (`Quality.DefaultQualityDefinitions`
/// in Sonarr's source, with Radarr ids for the four qualities whose Sonarr
/// ids differ). Indexers gain the TV categories that `categories` lacks.
///
/// Every existing show gets the seeded default show profile (`Any`, every TV
/// quality allowed in Sonarr's order, cutoff `Bluray-1080p`) as its primary
/// profile, so a show upgraded from before this migration holds one or more
/// show profiles as docs/03 requires. Deleting a show profile sets
/// `episode_files.show_profile_id` and `downloads.show_profile_id` to null:
/// the files become unmanaged, as with movies.
///
/// SQLite cannot change a uniqueness rule or a primary key in place, so
/// `quality_profiles`, `custom_formats`, `quality_definitions` and
/// `trash_guide_items` are rebuilt around the new columns. The rebuild runs
/// with foreign keys off and ends with a foreign key check.
/// `media_requests` (migration `m0031_requests`) references
/// `quality_profiles`, so the rebuild keeps each profile id. With foreign
/// keys off the drop does not null or delete the request links, and the
/// renamed table takes the name those foreign keys point at.
const M0032_UP: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

CREATE TABLE IF NOT EXISTS show_profiles (
    id integer PRIMARY KEY AUTOINCREMENT,
    show_id integer NOT NULL REFERENCES shows (id) ON DELETE CASCADE,
    quality_profile_id integer NOT NULL REFERENCES quality_profiles (id),
    is_primary boolean NOT NULL,
    created_at text NOT NULL,
    UNIQUE (show_id, quality_profile_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS show_profiles_single_primary ON show_profiles (show_id) WHERE is_primary = 1;
CREATE INDEX IF NOT EXISTS show_profiles_quality_profile_id_idx ON show_profiles (quality_profile_id);

CREATE TABLE IF NOT EXISTS show_aliases (
    id integer PRIMARY KEY AUTOINCREMENT,
    show_id integer NOT NULL REFERENCES shows (id) ON DELETE CASCADE,
    title text NOT NULL,
    UNIQUE (show_id, title)
);

CREATE TABLE IF NOT EXISTS show_tags (
    show_id integer NOT NULL REFERENCES shows (id) ON DELETE CASCADE,
    tag_id integer NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
    PRIMARY KEY (show_id, tag_id)
);
CREATE INDEX IF NOT EXISTS show_tags_tag_id_idx ON show_tags (tag_id);

ALTER TABLE episode_files ADD COLUMN show_profile_id integer
    REFERENCES show_profiles (id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS episode_files_show_profile_id_idx ON episode_files (show_profile_id);

ALTER TABLE downloads ADD COLUMN show_profile_id integer
    REFERENCES show_profiles (id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS downloads_show_profile_id_idx ON downloads (show_profile_id);

ALTER TABLE root_folders ADD COLUMN media_kind text NOT NULL DEFAULT 'movie'
    CHECK (media_kind IN ('movie', 'show'));

ALTER TABLE indexers ADD COLUMN tv_categories json NOT NULL DEFAULT '[]';

DROP TABLE IF EXISTS quality_profiles_new;
CREATE TABLE quality_profiles_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL,
    media_kind text NOT NULL DEFAULT 'movie' CHECK (media_kind IN ('movie', 'show')),
    upgrade_allowed boolean NOT NULL,
    cutoff_quality_id integer NOT NULL,
    items json NOT NULL,
    language text NOT NULL DEFAULT 'any',
    min_format_score integer NOT NULL DEFAULT 0,
    cutoff_format_score integer NOT NULL DEFAULT 0,
    min_upgrade_format_score integer NOT NULL DEFAULT 1,
    trash_id text,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    UNIQUE (media_kind, name)
);
INSERT INTO quality_profiles_new (id, name, media_kind, upgrade_allowed, cutoff_quality_id, items, language, min_format_score, cutoff_format_score, min_upgrade_format_score, trash_id, created_at, updated_at)
SELECT id, name, 'movie', upgrade_allowed, cutoff_quality_id, items, language, min_format_score, cutoff_format_score, min_upgrade_format_score, trash_id, created_at, updated_at FROM quality_profiles;
DROP TABLE quality_profiles;
ALTER TABLE quality_profiles_new RENAME TO quality_profiles;

-- Sonarr's default show profile: every TV quality allowed, in TV order.
INSERT INTO quality_profiles (name, media_kind, upgrade_allowed, cutoff_quality_id, items, language, min_format_score, cutoff_format_score, min_upgrade_format_score, trash_id, created_at, updated_at)
VALUES ('Any', 'show', TRUE, 7,
    '[{"type":"quality","qualityId":0,"allowed":true},{"type":"quality","qualityId":1,"allowed":true},{"type":"quality","qualityId":12,"allowed":true},{"type":"quality","qualityId":8,"allowed":true},{"type":"quality","qualityId":2,"allowed":true},{"type":"quality","qualityId":20,"allowed":true},{"type":"quality","qualityId":21,"allowed":true},{"type":"quality","qualityId":4,"allowed":true},{"type":"quality","qualityId":9,"allowed":true},{"type":"quality","qualityId":10,"allowed":true},{"type":"quality","qualityId":14,"allowed":true},{"type":"quality","qualityId":5,"allowed":true},{"type":"quality","qualityId":6,"allowed":true},{"type":"quality","qualityId":15,"allowed":true},{"type":"quality","qualityId":3,"allowed":true},{"type":"quality","qualityId":7,"allowed":true},{"type":"quality","qualityId":30,"allowed":true},{"type":"quality","qualityId":16,"allowed":true},{"type":"quality","qualityId":17,"allowed":true},{"type":"quality","qualityId":18,"allowed":true},{"type":"quality","qualityId":19,"allowed":true},{"type":"quality","qualityId":31,"allowed":true}]',
    'any', 0, 0, 1, NULL,
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));

INSERT INTO show_profiles (show_id, quality_profile_id, is_primary, created_at)
SELECT s.id, p.id, TRUE, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM shows s
CROSS JOIN quality_profiles p
WHERE p.media_kind = 'show' AND p.name = 'Any';

-- A Trash Guide id is unique within one media kind, so the movie and
-- show guides may carry the same id. Rows with no trash id still repeat:
-- SQLite treats nulls as distinct in a unique constraint.
DROP TABLE IF EXISTS custom_formats_new;
CREATE TABLE custom_formats_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL,
    media_kind text NOT NULL DEFAULT 'movie' CHECK (media_kind IN ('movie', 'show')),
    include_when_renaming boolean NOT NULL DEFAULT FALSE,
    specifications json NOT NULL,
    trash_id text,
    trash_synced boolean NOT NULL DEFAULT FALSE,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    UNIQUE (media_kind, name),
    UNIQUE (media_kind, trash_id)
);
INSERT INTO custom_formats_new (id, name, media_kind, include_when_renaming, specifications, trash_id, trash_synced, created_at, updated_at)
SELECT id, name, 'movie', include_when_renaming, specifications, trash_id, trash_synced, created_at, updated_at FROM custom_formats;
DROP TABLE custom_formats;
ALTER TABLE custom_formats_new RENAME TO custom_formats;

DROP TABLE IF EXISTS quality_definitions_new;
CREATE TABLE quality_definitions_new (
    media_kind text NOT NULL DEFAULT 'movie' CHECK (media_kind IN ('movie', 'show')),
    quality_id integer NOT NULL,
    title text NOT NULL,
    min_size real NOT NULL,
    preferred_size real,
    max_size real,
    PRIMARY KEY (media_kind, quality_id)
);
INSERT INTO quality_definitions_new (media_kind, quality_id, title, min_size, preferred_size, max_size)
SELECT 'movie', quality_id, title, min_size, preferred_size, max_size FROM quality_definitions;
DROP TABLE quality_definitions;
ALTER TABLE quality_definitions_new RENAME TO quality_definitions;

-- Sonarr's default size limits (megabytes per minute), with Radarr ids.
INSERT INTO quality_definitions (media_kind, quality_id, title, min_size, preferred_size, max_size) VALUES
    ('show', 0, 'Unknown', 1, 95, 199.9),
    ('show', 1, 'SDTV', 2, 95, 100),
    ('show', 12, 'WEBRip-480p', 2, 95, 100),
    ('show', 8, 'WEBDL-480p', 2, 95, 100),
    ('show', 2, 'DVD', 2, 95, 100),
    ('show', 20, 'Bluray-480p', 2, 95, 100),
    ('show', 21, 'Bluray-576p', 2, 95, 100),
    ('show', 4, 'HDTV-720p', 3, 95, 125),
    ('show', 9, 'HDTV-1080p', 4, 95, 125),
    ('show', 10, 'Raw-HD', 4, 95, NULL),
    ('show', 14, 'WEBRip-720p', 3, 95, 130),
    ('show', 5, 'WEBDL-720p', 3, 95, 130),
    ('show', 6, 'Bluray-720p', 4, 95, 130),
    ('show', 15, 'WEBRip-1080p', 4, 95, 130),
    ('show', 3, 'WEBDL-1080p', 4, 95, 130),
    ('show', 7, 'Bluray-1080p', 4, 95, 155),
    ('show', 30, 'Remux-1080p', 35, 95, NULL),
    ('show', 16, 'HDTV-2160p', 35, 95, 199.9),
    ('show', 17, 'WEBRip-2160p', 35, 95, NULL),
    ('show', 18, 'WEBDL-2160p', 35, 95, NULL),
    ('show', 19, 'Bluray-2160p', 35, 95, NULL),
    ('show', 31, 'Remux-2160p', 35, 95, NULL);

DROP TABLE IF EXISTS trash_guide_items_new;
CREATE TABLE trash_guide_items_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL,
    media_kind text NOT NULL DEFAULT 'movie' CHECK (media_kind IN ('movie', 'show')),
    trash_id text NOT NULL,
    name text NOT NULL,
    description text,
    trash_url text,
    data json NOT NULL,
    guide_commit text NOT NULL,
    keep_in_sync boolean NOT NULL DEFAULT FALSE,
    applied_at text,
    applied_data_hash text,
    applied_local json,
    updated_at text NOT NULL
);
INSERT INTO trash_guide_items_new (id, kind, media_kind, trash_id, name, description, trash_url, data, guide_commit, keep_in_sync, applied_at, applied_data_hash, applied_local, updated_at)
SELECT id, kind, 'movie', trash_id, name, description, trash_url, data, guide_commit, keep_in_sync, applied_at, applied_data_hash, applied_local, updated_at FROM trash_guide_items;
DROP TABLE trash_guide_items;
ALTER TABLE trash_guide_items_new RENAME TO trash_guide_items;
CREATE UNIQUE INDEX IF NOT EXISTS trash_guide_items_kind_trash_id ON trash_guide_items (media_kind, kind, trash_id);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

const M0032_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP INDEX IF EXISTS episode_files_show_profile_id_idx;
ALTER TABLE episode_files DROP COLUMN show_profile_id;
DROP INDEX IF EXISTS downloads_show_profile_id_idx;
ALTER TABLE downloads DROP COLUMN show_profile_id;

DROP TABLE IF EXISTS show_profiles;
DROP TABLE IF EXISTS show_aliases;
DROP TABLE IF EXISTS show_tags;

ALTER TABLE root_folders DROP COLUMN media_kind;
ALTER TABLE indexers DROP COLUMN tv_categories;

DROP TABLE IF EXISTS quality_profiles_new;
CREATE TABLE quality_profiles_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    upgrade_allowed boolean NOT NULL,
    cutoff_quality_id integer NOT NULL,
    items json NOT NULL,
    language text NOT NULL DEFAULT 'any',
    min_format_score integer NOT NULL DEFAULT 0,
    cutoff_format_score integer NOT NULL DEFAULT 0,
    min_upgrade_format_score integer NOT NULL DEFAULT 1,
    trash_id text,
    created_at text NOT NULL,
    updated_at text NOT NULL
);
INSERT INTO quality_profiles_new (id, name, upgrade_allowed, cutoff_quality_id, items, language, min_format_score, cutoff_format_score, min_upgrade_format_score, trash_id, created_at, updated_at)
SELECT id, name, upgrade_allowed, cutoff_quality_id, items, language, min_format_score, cutoff_format_score, min_upgrade_format_score, trash_id, created_at, updated_at FROM quality_profiles WHERE media_kind = 'movie';
DROP TABLE quality_profiles;
ALTER TABLE quality_profiles_new RENAME TO quality_profiles;
UPDATE collections SET quality_profile_id = NULL
WHERE quality_profile_id IS NOT NULL
  AND quality_profile_id NOT IN (SELECT id FROM quality_profiles);
UPDATE import_sources SET target_quality_profile_id = NULL
WHERE target_quality_profile_id IS NOT NULL
  AND target_quality_profile_id NOT IN (SELECT id FROM quality_profiles);
UPDATE media_requests SET quality_profile_id = NULL
WHERE quality_profile_id IS NOT NULL
  AND quality_profile_id NOT IN (SELECT id FROM quality_profiles);

DROP TABLE IF EXISTS custom_formats_new;
CREATE TABLE custom_formats_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    include_when_renaming boolean NOT NULL DEFAULT FALSE,
    specifications json NOT NULL,
    trash_id text UNIQUE,
    trash_synced boolean NOT NULL DEFAULT FALSE,
    created_at text NOT NULL,
    updated_at text NOT NULL
);
INSERT INTO custom_formats_new (id, name, include_when_renaming, specifications, trash_id, trash_synced, created_at, updated_at)
SELECT id, name, include_when_renaming, specifications, trash_id, trash_synced, created_at, updated_at FROM custom_formats WHERE media_kind = 'movie';
DROP TABLE custom_formats;
ALTER TABLE custom_formats_new RENAME TO custom_formats;

DELETE FROM quality_profile_custom_formats
WHERE quality_profile_id NOT IN (SELECT id FROM quality_profiles)
   OR custom_format_id NOT IN (SELECT id FROM custom_formats);

DROP TABLE IF EXISTS quality_definitions_new;
CREATE TABLE quality_definitions_new (
    quality_id integer PRIMARY KEY,
    title text NOT NULL,
    min_size real NOT NULL,
    preferred_size real,
    max_size real
);
INSERT INTO quality_definitions_new (quality_id, title, min_size, preferred_size, max_size)
SELECT quality_id, title, min_size, preferred_size, max_size FROM quality_definitions WHERE media_kind = 'movie';
DROP TABLE quality_definitions;
ALTER TABLE quality_definitions_new RENAME TO quality_definitions;

DROP TABLE IF EXISTS trash_guide_items_new;
CREATE TABLE trash_guide_items_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL,
    trash_id text NOT NULL,
    name text NOT NULL,
    description text,
    data json NOT NULL,
    guide_commit text NOT NULL,
    keep_in_sync boolean NOT NULL DEFAULT FALSE,
    applied_at text,
    applied_data_hash text,
    applied_local json,
    updated_at text NOT NULL,
    trash_url text
);
INSERT INTO trash_guide_items_new (id, kind, trash_id, name, description, data, guide_commit, keep_in_sync, applied_at, applied_data_hash, applied_local, updated_at, trash_url)
SELECT id, kind, trash_id, name, description, data, guide_commit, keep_in_sync, applied_at, applied_data_hash, applied_local, updated_at, trash_url FROM trash_guide_items WHERE media_kind = 'movie';
DROP TABLE trash_guide_items;
ALTER TABLE trash_guide_items_new RENAME TO trash_guide_items;
CREATE UNIQUE INDEX IF NOT EXISTS trash_guide_items_kind_trash_id ON trash_guide_items (kind, trash_id);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0032ShowProfilesAndMediaKind {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0032_UP, "m0032_show_profiles_and_media_kind").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0032_DOWN, "m0032_show_profiles_and_media_kind").await
    }
}

struct M0033ProfileProtocolPreference;

impl MigrationName for M0033ProfileProtocolPreference {
    fn name(&self) -> &str {
        "m0033_profile_protocol_preference"
    }
}

/// Per-profile protocol preference (issue #333). Null inherits the global
/// `scoring.protocol_preference` setting; the stored strings are the ones
/// `ProtocolPreference::as_str` gives in core scoring.
const M0033_UP: &str = r#"
ALTER TABLE quality_profiles ADD COLUMN protocol_preference text
    CHECK (protocol_preference IS NULL OR protocol_preference IN (
        'none', 'prefer_usenet', 'prefer_torrent', 'only_usenet', 'only_torrent'));
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0033ProfileProtocolPreference {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(manager, "quality_profiles", "protocol_preference", M0033_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "quality_profiles", "protocol_preference").await
    }
}

struct M0034MovieGenres;

impl MigrationName for M0034MovieGenres {
    fn name(&self) -> &str {
        "m0034_movie_genres"
    }
}

/// Genre labels for a movie (issue #365), stored as a JSON array of
/// strings. Movies added before this migration read back with no genres
/// until a metadata refresh fills the column; the compat API already
/// reported `genres: []` for every library movie, so nothing regresses.
const M0034_UP: &str = r#"
ALTER TABLE movies ADD COLUMN genres json NOT NULL DEFAULT '[]';
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0034MovieGenres {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(manager, "movies", "genres", M0034_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "movies", "genres").await
    }
}

struct M0035ShowTargets;

impl MigrationName for M0035ShowTargets {
    fn name(&self) -> &str {
        "m0035_show_targets"
    }
}

/// Blocklist, history and subtitles target shows and episodes as well as
/// movies (issue #360, docs/04-database.md). `blocklist` and `subtitles` are
/// rebuilt so exactly one target column is set: SQLite cannot drop a
/// `NOT NULL` or add a `CHECK` to an existing table. Existing movie rows
/// keep their meaning (the new columns are null). The uniqueness rules sit
/// on partial unique indexes, because a plain unique index over a nullable
/// target column would let every null-target row pass. `history` gains its
/// show and episode columns, and `shows` its language profile.
const M0035_UP: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS blocklist_new;
CREATE TABLE blocklist_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer REFERENCES movies (id) ON DELETE CASCADE,
    show_id integer REFERENCES shows (id) ON DELETE CASCADE,
    release_title text NOT NULL,
    release_title_normalized text NOT NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    reason text NOT NULL,
    created_at text NOT NULL,
    CHECK ((movie_id IS NOT NULL AND show_id IS NULL)
        OR (movie_id IS NULL AND show_id IS NOT NULL))
);
INSERT INTO blocklist_new (id, movie_id, show_id, release_title, release_title_normalized, indexer_id, reason, created_at)
SELECT id, movie_id, NULL, release_title, release_title_normalized, indexer_id, reason, created_at
FROM blocklist;
DROP TABLE blocklist;
ALTER TABLE blocklist_new RENAME TO blocklist;
CREATE INDEX IF NOT EXISTS blocklist_movie_id_idx ON blocklist (movie_id);
CREATE INDEX IF NOT EXISTS blocklist_show_id_idx ON blocklist (show_id);
CREATE UNIQUE INDEX IF NOT EXISTS blocklist_movie_id_release_title_normalized_uniq
    ON blocklist (movie_id, release_title_normalized) WHERE movie_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS blocklist_show_id_release_title_normalized_uniq
    ON blocklist (show_id, release_title_normalized) WHERE show_id IS NOT NULL;

DROP TABLE IF EXISTS subtitles_new;
CREATE TABLE subtitles_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_file_id integer REFERENCES movie_files (id) ON DELETE CASCADE,
    episode_file_id integer REFERENCES episode_files (id) ON DELETE CASCADE,
    language text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('normal', 'hi', 'forced')),
    relative_path text NOT NULL,
    provider text,
    provider_id text,
    score integer,
    added_at text NOT NULL,
    CHECK ((movie_file_id IS NOT NULL AND episode_file_id IS NULL)
        OR (movie_file_id IS NULL AND episode_file_id IS NOT NULL))
);
INSERT INTO subtitles_new (id, movie_file_id, episode_file_id, language, kind, relative_path, provider, provider_id, score, added_at)
SELECT id, movie_file_id, NULL, language, kind, relative_path, provider, provider_id, score, added_at
FROM subtitles;
DROP TABLE subtitles;
ALTER TABLE subtitles_new RENAME TO subtitles;
CREATE INDEX IF NOT EXISTS subtitles_movie_file_id_idx ON subtitles (movie_file_id);
CREATE INDEX IF NOT EXISTS subtitles_episode_file_id_idx ON subtitles (episode_file_id);
CREATE UNIQUE INDEX IF NOT EXISTS subtitles_movie_file_language_kind_uniq
    ON subtitles (movie_file_id, language, kind) WHERE movie_file_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS subtitles_episode_file_language_kind_uniq
    ON subtitles (episode_file_id, language, kind) WHERE episode_file_id IS NOT NULL;

ALTER TABLE history ADD COLUMN show_id integer REFERENCES shows (id) ON DELETE SET NULL;
ALTER TABLE history ADD COLUMN episode_id integer REFERENCES episodes (id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS history_show_id_created_at_idx ON history (show_id, created_at);
CREATE INDEX IF NOT EXISTS history_episode_id_idx ON history (episode_id);

ALTER TABLE shows ADD COLUMN language_profile_id integer
    REFERENCES language_profiles (id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS shows_language_profile_id_idx ON shows (language_profile_id);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

const M0035_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS blocklist_new;
CREATE TABLE blocklist_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer NOT NULL REFERENCES movies (id) ON DELETE CASCADE,
    release_title text NOT NULL,
    release_title_normalized text NOT NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    reason text NOT NULL,
    created_at text NOT NULL
);
INSERT INTO blocklist_new (id, movie_id, release_title, release_title_normalized, indexer_id, reason, created_at)
SELECT id, movie_id, release_title, release_title_normalized, indexer_id, reason, created_at
FROM blocklist WHERE movie_id IS NOT NULL;
DROP TABLE blocklist;
ALTER TABLE blocklist_new RENAME TO blocklist;
CREATE INDEX blocklist_movie_id_idx ON blocklist (movie_id);
CREATE UNIQUE INDEX blocklist_movie_id_release_title_normalized_uniq
    ON blocklist (movie_id, release_title_normalized);

DROP TABLE IF EXISTS subtitles_new;
CREATE TABLE subtitles_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_file_id integer NOT NULL REFERENCES movie_files (id) ON DELETE CASCADE,
    language text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('normal', 'hi', 'forced')),
    relative_path text NOT NULL,
    provider text,
    provider_id text,
    score integer,
    added_at text NOT NULL,
    UNIQUE (movie_file_id, language, kind)
);
INSERT INTO subtitles_new (id, movie_file_id, language, kind, relative_path, provider, provider_id, score, added_at)
SELECT id, movie_file_id, language, kind, relative_path, provider, provider_id, score, added_at
FROM subtitles WHERE movie_file_id IS NOT NULL;
DROP TABLE subtitles;
ALTER TABLE subtitles_new RENAME TO subtitles;
CREATE INDEX subtitles_movie_file_id_idx ON subtitles (movie_file_id);

DROP INDEX IF EXISTS history_show_id_created_at_idx;
DROP INDEX IF EXISTS history_episode_id_idx;
ALTER TABLE history DROP COLUMN show_id;
ALTER TABLE history DROP COLUMN episode_id;

DROP INDEX IF EXISTS shows_language_profile_id_idx;
ALTER TABLE shows DROP COLUMN language_profile_id;

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0035ShowTargets {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0035_UP, "m0035_show_targets").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0035_DOWN, "m0035_show_targets").await
    }
}

struct M0037MovieOriginalLanguage;

impl MigrationName for M0037MovieOriginalLanguage {
    fn name(&self) -> &str {
        "m0037_movie_original_language"
    }
}

/// The original language of a movie (issue #334), as an ISO 639-1 code such
/// as `en` or `fr`. Scoring needs it for a profile language of `original`,
/// for counting an untagged release as the original language, and for
/// language conditions in custom formats. Existing rows stay null until a
/// metadata refresh fills the column.
const M0037_UP: &str = r#"
ALTER TABLE movies ADD COLUMN original_language text;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0037MovieOriginalLanguage {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(manager, "movies", "original_language", M0037_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "movies", "original_language").await
    }
}

struct M0036DownloadClientPriority;

impl MigrationName for M0036DownloadClientPriority {
    fn name(&self) -> &str {
        "m0036_download_client_priority"
    }
}

/// Download client priority (issue #341), as indexers already have: 1 to 50,
/// the lower number wins when several clients serve one movie or show.
/// Existing clients keep the old first-by-name choice at the default 25.
const M0036_UP: &str = r#"
ALTER TABLE download_clients ADD COLUMN priority integer NOT NULL DEFAULT 25;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0036DownloadClientPriority {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(manager, "download_clients", "priority", M0036_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "download_clients", "priority").await
    }
}

struct M0038SonarrImportSources;

impl MigrationName for M0038SonarrImportSources {
    fn name(&self) -> &str {
        "m0038_sonarr_import_sources"
    }
}

/// Sonarr is the third import source kind (issue #97, docs/14-compatibility.md,
/// section C). SQLite cannot widen a CHECK in place, so the table is rebuilt
/// as in m0020 and its rows are copied.
const M0038_UP: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS import_sources_new;
CREATE TABLE import_sources_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL CHECK (kind IN ('radarr', 'prowlarr', 'sonarr')),
    name text NOT NULL,
    url text NOT NULL UNIQUE,
    api_key text NOT NULL,
    target_quality_profile_id integer REFERENCES quality_profiles (id) ON DELETE SET NULL,
    remote_path text,
    local_path text,
    last_import_at text,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    position integer NOT NULL DEFAULT 0,
    resources text,
    import_quality_definitions integer NOT NULL DEFAULT 0,
    CHECK ((remote_path IS NULL) = (local_path IS NULL))
);
INSERT INTO import_sources_new (id, kind, name, url, api_key, target_quality_profile_id,
                                remote_path, local_path, last_import_at, created_at, updated_at,
                                position, resources, import_quality_definitions)
SELECT id, kind, name, url, api_key, target_quality_profile_id,
       remote_path, local_path, last_import_at, created_at, updated_at,
       position, resources, import_quality_definitions
FROM import_sources;
DROP TABLE import_sources;
ALTER TABLE import_sources_new RENAME TO import_sources;

COMMIT;
PRAGMA foreign_keys = ON;
"#;

const M0038_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS import_sources_new;
CREATE TABLE import_sources_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL CHECK (kind IN ('radarr', 'prowlarr')),
    name text NOT NULL,
    url text NOT NULL UNIQUE,
    api_key text NOT NULL,
    target_quality_profile_id integer REFERENCES quality_profiles (id) ON DELETE SET NULL,
    remote_path text,
    local_path text,
    last_import_at text,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    position integer NOT NULL DEFAULT 0,
    resources text,
    import_quality_definitions integer NOT NULL DEFAULT 0,
    CHECK ((remote_path IS NULL) = (local_path IS NULL))
);
DELETE FROM import_map
WHERE source_id IN (SELECT id FROM import_sources WHERE kind NOT IN ('radarr', 'prowlarr'));
DELETE FROM import_sources WHERE kind NOT IN ('radarr', 'prowlarr');
INSERT INTO import_sources_new (id, kind, name, url, api_key, target_quality_profile_id,
                                remote_path, local_path, last_import_at, created_at, updated_at,
                                position, resources, import_quality_definitions)
SELECT id, kind, name, url, api_key, target_quality_profile_id,
       remote_path, local_path, last_import_at, created_at, updated_at,
       position, resources, import_quality_definitions
FROM import_sources;
DROP TABLE import_sources;
ALTER TABLE import_sources_new RENAME TO import_sources;

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0038SonarrImportSources {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0038_UP, "m0038_sonarr_import_sources").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0038_DOWN, "m0038_sonarr_import_sources").await
    }
}

struct M0039IndexerBackoff;

impl MigrationName for M0039IndexerBackoff {
    fn name(&self) -> &str {
        "m0039_indexer_backoff"
    }
}

/// Per-indexer back-off after retryable failures (issue #336,
/// docs/08-integrations.md): the consecutive failure count, the instant
/// until which search and RSS skip the indexer, and a configurable
/// minimum delay between requests (which also floors every back-off
/// wait). Existing indexers start usable at once, with no delay.
#[async_trait::async_trait]
impl MigrationTrait for M0039IndexerBackoff {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "indexers",
            "consecutive_failures",
            "ALTER TABLE indexers ADD COLUMN consecutive_failures integer NOT NULL DEFAULT 0",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "backoff_until",
            "ALTER TABLE indexers ADD COLUMN backoff_until text",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "minimum_delay_seconds",
            "ALTER TABLE indexers ADD COLUMN minimum_delay_seconds integer NOT NULL DEFAULT 0",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "indexers", "minimum_delay_seconds").await?;
        drop_column_if_exists(manager, "indexers", "backoff_until").await?;
        drop_column_if_exists(manager, "indexers", "consecutive_failures").await
    }
}

struct M0040DownloadPollTracking;

impl MigrationName for M0040DownloadPollTracking {
    fn name(&self) -> &str {
        "m0040_download_poll_tracking"
    }
}

/// Persisted poll tracking for downloads and download clients (issue #332,
/// docs/06-state-machines.md, "Retries"). Existing download rows start
/// untracked (`last_progress_at` null), so their first poll starts a fresh
/// stall clock; existing clients start healthy with no missed polls.
#[async_trait::async_trait]
impl MigrationTrait for M0040DownloadPollTracking {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "downloads",
            "tracked_progress",
            "ALTER TABLE downloads ADD COLUMN tracked_progress real NOT NULL DEFAULT 0",
        )
        .await?;
        add_column_if_missing(
            manager,
            "downloads",
            "last_progress_at",
            "ALTER TABLE downloads ADD COLUMN last_progress_at integer",
        )
        .await?;
        add_column_if_missing(
            manager,
            "downloads",
            "missing_polls",
            "ALTER TABLE downloads ADD COLUMN missing_polls integer NOT NULL DEFAULT 0",
        )
        .await?;
        add_column_if_missing(
            manager,
            "download_clients",
            "unreachable_polls",
            "ALTER TABLE download_clients ADD COLUMN unreachable_polls integer NOT NULL DEFAULT 0",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "download_clients", "unreachable_polls").await?;
        drop_column_if_exists(manager, "downloads", "missing_polls").await?;
        drop_column_if_exists(manager, "downloads", "last_progress_at").await?;
        drop_column_if_exists(manager, "downloads", "tracked_progress").await
    }
}

struct M0041AiProviders;

impl MigrationName for M0041AiProviders {
    fn name(&self) -> &str {
        "m0041_ai_providers"
    }
}

/// AI provider configurations (#521, docs/04-database.md). The API key holds
/// the encrypted form (ADR 0011).
#[async_trait::async_trait]
impl MigrationTrait for M0041AiProviders {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS ai_providers (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    kind text NOT NULL,
    url text NOT NULL,
    api_key text,
    model text NOT NULL,
    enabled boolean NOT NULL DEFAULT TRUE,
    created_at text NOT NULL
);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS ai_providers").await
    }
}

struct M0042DomainEvents;

impl MigrationName for M0042DomainEvents {
    fn name(&self) -> &str {
        "m0042_domain_events"
    }
}

/// Persisted domain events for rules and notifications (ADR 0015,
/// docs/04-database.md, "Events"). A dedupe key is unique within one kind;
/// repeated emits return the stored row. `dedupe_key` is null for events
/// that have no natural identity.
const M0042_UP: &str = r#"
CREATE TABLE IF NOT EXISTS events (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL,
    payload json NOT NULL,
    actor text NOT NULL,
    dedupe_key text,
    created_at text NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS events_kind_dedupe_key
    ON events (kind, dedupe_key) WHERE dedupe_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS events_kind_created_at ON events (kind, created_at);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0042DomainEvents {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0042_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS events").await
    }
}

struct M0043AiChatThreads;

impl MigrationName for M0043AiChatThreads {
    fn name(&self) -> &str {
        "m0043_ai_chat_threads"
    }
}

/// AI chat threads and their streamed message parts (#522,
/// docs/04-database.md, "AI chat tables"). A thread belongs to one user;
/// deleting the user or thread removes its messages.
#[async_trait::async_trait]
impl MigrationTrait for M0043AiChatThreads {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS ai_threads (
    id integer PRIMARY KEY AUTOINCREMENT,
    user_id text NOT NULL REFERENCES "user" (id) ON DELETE CASCADE,
    title text NOT NULL,
    provider_id integer REFERENCES ai_providers (id) ON DELETE SET NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS ai_threads_user_updated_idx
    ON ai_threads (user_id, updated_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS ai_messages (
    id integer PRIMARY KEY AUTOINCREMENT,
    thread_id integer NOT NULL REFERENCES ai_threads (id) ON DELETE CASCADE,
    seq integer NOT NULL,
    role text NOT NULL,
    kind text NOT NULL,
    content text NOT NULL,
    created_at text NOT NULL,
    UNIQUE (thread_id, seq)
);
CREATE INDEX IF NOT EXISTS ai_messages_thread_seq_idx ON ai_messages (thread_id, seq);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS ai_messages; DROP TABLE IF EXISTS ai_threads",
        )
        .await
    }
}

struct M0044HistoryMediaKind;

impl MigrationName for M0044HistoryMediaKind {
    fn name(&self) -> &str {
        "m0044_history_media_kind"
    }
}

/// Store the media kind of each history row (issue #582). Deleting a movie
/// or show nulls its foreign key columns, so the old `movie_id IS NULL`
/// rule counted deleted movies as show history and showed them in the
/// Sonarr API. Existing rows are classified as show when they carry a show
/// or episode id, when the payload names a show, or when the payload
/// download belongs to a show; every other row is a movie row, including
/// rows with no id whose payload cannot resolve a show.
const M0044_UP: &str = r#"
ALTER TABLE history ADD COLUMN media_kind text NOT NULL DEFAULT 'movie'
    CHECK (media_kind IN ('movie', 'show'));

UPDATE history
SET media_kind = 'show'
WHERE movie_id IS NULL
  AND (
    show_id IS NOT NULL
    OR episode_id IS NOT NULL
    OR (
        CASE WHEN json_valid(data) THEN
            json_extract(data, '$.showId') IS NOT NULL
            OR NULLIF(json_extract(data, '$.showTitle'), '') IS NOT NULL
            OR COALESCE(json_array_length(data, '$.episodeIds'), 0) > 0
        ELSE 0 END
    )
    OR EXISTS (
        SELECT 1 FROM downloads d
        WHERE d.id = CASE WHEN json_valid(data) THEN json_extract(data, '$.downloadId') END
          AND d.show_id IS NOT NULL
    )  );
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0044HistoryMediaKind {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("history", "media_kind").await? {
            execute_sql(manager, M0044_UP).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "history", "media_kind").await
    }
}

struct M0045DownloadImportPlan;

impl MigrationName for M0045DownloadImportPlan {
    fn name(&self) -> &str {
        "m0045_download_import_plan"
    }
}

/// Planned file placements of an import (issue #556). Stored before a move
/// starts; a retry reads it to finish a record whose source is already gone.
#[async_trait::async_trait]
impl MigrationTrait for M0045DownloadImportPlan {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "downloads",
            "import_plan",
            "ALTER TABLE downloads ADD COLUMN import_plan json",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "downloads", "import_plan").await
    }
}

struct M0046DownloadActiveHashUnique;

impl MigrationName for M0046DownloadActiveHashUnique {
    fn name(&self) -> &str {
        "m0046_download_active_hash_unique"
    }
}

/// A final download row keeps its client item id as history, so the unique
/// constraint over every state blocked a new grab of the same hash and made
/// the failed insert delete a seeding torrent (issue #537,
/// docs/04-database.md). The rebuilt table keeps one active row per client
/// item; `imported`, `failed` and `removed` rows may repeat the id. Existing
/// qBittorrent hashes are lower-cased and a duplicate active row left by
/// case variants becomes `removed` history, so the unique index holds.
const M0046_UP: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS downloads_new;
CREATE TABLE downloads_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer REFERENCES movies (id) ON DELETE CASCADE,
    show_id integer REFERENCES shows (id) ON DELETE CASCADE,
    movie_profile_id integer REFERENCES movie_profiles (id) ON DELETE SET NULL,
    show_profile_id integer REFERENCES show_profiles (id) ON DELETE SET NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    download_client_id integer REFERENCES download_clients (id) ON DELETE SET NULL,
    client_download_id text NOT NULL,
    release_title text NOT NULL,
    quality_id integer NOT NULL,
    custom_format_score integer NOT NULL DEFAULT 0,
    size integer NOT NULL,
    state text NOT NULL,
    error text,
    attempts integer NOT NULL DEFAULT 0,
    grabbed_at text NOT NULL,
    completed_at text,
    imported_at text,
    content_path text,
    tracked_progress real NOT NULL DEFAULT 0,
    last_progress_at integer,
    missing_polls integer NOT NULL DEFAULT 0,
    import_plan json,
    CHECK ((movie_id IS NOT NULL AND show_id IS NULL)
        OR (movie_id IS NULL AND show_id IS NOT NULL))
);
INSERT INTO downloads_new (id, movie_id, show_id, movie_profile_id, show_profile_id, indexer_id, download_client_id,
    client_download_id, release_title, quality_id, custom_format_score, size, state, error,
    attempts, grabbed_at, completed_at, imported_at, content_path, tracked_progress, last_progress_at, missing_polls, import_plan)
SELECT d.id, d.movie_id, d.show_id, d.movie_profile_id, d.show_profile_id, d.indexer_id, d.download_client_id,
    CASE WHEN c.kind = 'qbittorrent' THEN lower(d.client_download_id) ELSE d.client_download_id END,
    d.release_title, d.quality_id, d.custom_format_score, d.size, d.state, d.error,
    d.attempts, d.grabbed_at, d.completed_at, d.imported_at, d.content_path, d.tracked_progress, d.last_progress_at, d.missing_polls, d.import_plan
FROM downloads d
LEFT JOIN download_clients c ON c.id = d.download_client_id;
UPDATE downloads_new
SET state = 'removed',
    error = COALESCE(error, 'Duplicate client item after hash lower-casing')
WHERE state NOT IN ('imported', 'failed', 'removed')
  AND download_client_id IN (SELECT id FROM download_clients WHERE kind = 'qbittorrent')
  AND id <> (
      SELECT MAX(other.id)
      FROM downloads_new AS other
      WHERE other.download_client_id = downloads_new.download_client_id
        AND other.client_download_id = downloads_new.client_download_id
        AND other.state NOT IN ('imported', 'failed', 'removed')
  );
DROP TABLE downloads;
ALTER TABLE downloads_new RENAME TO downloads;
CREATE INDEX IF NOT EXISTS downloads_state_idx ON downloads (state);
CREATE INDEX IF NOT EXISTS downloads_movie_id_idx ON downloads (movie_id);
CREATE INDEX IF NOT EXISTS downloads_show_id_idx ON downloads (show_id);
CREATE INDEX IF NOT EXISTS downloads_show_profile_id_idx ON downloads (show_profile_id);
CREATE UNIQUE INDEX IF NOT EXISTS downloads_active_client_item_uniq
    ON downloads (download_client_id, client_download_id)
    WHERE state NOT IN ('imported', 'failed', 'removed');

COMMIT;
PRAGMA foreign_keys = ON;
"#;

const M0046_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS downloads_old;
CREATE TABLE downloads_old (
    id integer PRIMARY KEY AUTOINCREMENT,
    movie_id integer REFERENCES movies (id) ON DELETE CASCADE,
    show_id integer REFERENCES shows (id) ON DELETE CASCADE,
    movie_profile_id integer REFERENCES movie_profiles (id) ON DELETE SET NULL,
    show_profile_id integer REFERENCES show_profiles (id) ON DELETE SET NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    download_client_id integer REFERENCES download_clients (id) ON DELETE SET NULL,
    client_download_id text NOT NULL,
    release_title text NOT NULL,
    quality_id integer NOT NULL,
    custom_format_score integer NOT NULL DEFAULT 0,
    size integer NOT NULL,
    state text NOT NULL,
    error text,
    attempts integer NOT NULL DEFAULT 0,
    grabbed_at text NOT NULL,
    completed_at text,
    imported_at text,
    content_path text,
    tracked_progress real NOT NULL DEFAULT 0,
    last_progress_at integer,
    missing_polls integer NOT NULL DEFAULT 0,
    import_plan json,
    UNIQUE (download_client_id, client_download_id),
    CHECK ((movie_id IS NOT NULL AND show_id IS NULL)
        OR (movie_id IS NULL AND show_id IS NOT NULL))
);
INSERT OR IGNORE INTO downloads_old (id, movie_id, show_id, movie_profile_id, show_profile_id, indexer_id, download_client_id,
    client_download_id, release_title, quality_id, custom_format_score, size, state, error,
    attempts, grabbed_at, completed_at, imported_at, content_path, tracked_progress, last_progress_at, missing_polls, import_plan)
SELECT id, movie_id, show_id, movie_profile_id, show_profile_id, indexer_id, download_client_id,
    client_download_id, release_title, quality_id, custom_format_score, size, state, error,
    attempts, grabbed_at, completed_at, imported_at, content_path, tracked_progress, last_progress_at, missing_polls, import_plan
FROM downloads
ORDER BY id DESC;
DROP TABLE downloads;
ALTER TABLE downloads_old RENAME TO downloads;
DELETE FROM download_episodes WHERE download_id NOT IN (SELECT id FROM downloads);
CREATE INDEX IF NOT EXISTS downloads_state_idx ON downloads (state);
CREATE INDEX IF NOT EXISTS downloads_movie_id_idx ON downloads (movie_id);
CREATE INDEX IF NOT EXISTS downloads_show_id_idx ON downloads (show_id);
CREATE INDEX IF NOT EXISTS downloads_show_profile_id_idx ON downloads (show_profile_id);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0046DownloadActiveHashUnique {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0046_UP, "m0046_download_active_hash_unique").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0046_DOWN, "m0046_download_active_hash_unique").await
    }
}

struct M0047DownloadClientItemAdded;

impl MigrationName for M0047DownloadClientItemAdded {
    fn name(&self) -> &str {
        "m0047_download_client_item_added"
    }
}

/// Records that a grab added the client item after the category listing
/// proved it absent (issue #537, docs/06-state-machines.md). Existing rows
/// keep the conservative false value, so an imported row still keeps a
/// client item when ownership cannot be told apart.
#[async_trait::async_trait]
impl MigrationTrait for M0047DownloadClientItemAdded {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "downloads",
            "client_item_added",
            "ALTER TABLE downloads ADD COLUMN client_item_added boolean NOT NULL DEFAULT FALSE",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "downloads", "client_item_added").await
    }
}

struct M0048MissingSearchOrder;

impl MigrationName for M0048MissingSearchOrder {
    fn name(&self) -> &str {
        "m0048_missing_search_order"
    }
}

/// Records when the missing search last tried each wanted item (issue #544,
/// docs/07-release-scoring.md, "Missing search order"). A null timestamp is
/// an item that has never been searched, so it comes first. Existing items
/// stay null and are searched before any item is repeated.
#[async_trait::async_trait]
impl MigrationTrait for M0048MissingSearchOrder {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "movie_profiles",
            "last_search_at",
            "ALTER TABLE movie_profiles ADD COLUMN last_search_at text",
        )
        .await?;
        add_column_if_missing(
            manager,
            "episodes",
            "last_search_at",
            "ALTER TABLE episodes ADD COLUMN last_search_at text",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "episodes", "last_search_at").await?;
        drop_column_if_exists(manager, "movie_profiles", "last_search_at").await
    }
}

struct M0050ShowProfileSearchOrder;

impl MigrationName for M0050ShowProfileSearchOrder {
    fn name(&self) -> &str {
        "m0050_show_profile_search_order"
    }
}

/// Records when the missing search last tried one episode for one show
/// profile (issue #545, docs/07-release-scoring.md, "Missing search order").
/// A null timestamp is an episode and profile pair that has never been
/// searched, so it comes first.
#[async_trait::async_trait]
impl MigrationTrait for M0050ShowProfileSearchOrder {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "CREATE TABLE IF NOT EXISTS episode_profile_searches (\n\
             show_profile_id integer NOT NULL REFERENCES show_profiles (id) ON DELETE CASCADE,\n\
             episode_id integer NOT NULL REFERENCES episodes (id) ON DELETE CASCADE,\n\
             last_search_at text,\n\
             PRIMARY KEY (show_profile_id, episode_id)\n\
             )",
        )
        .await?;
        execute_sql(
            manager,
            "CREATE INDEX IF NOT EXISTS episode_profile_searches_episode_id_idx \
             ON episode_profile_searches (episode_id)",
        )
        .await?;
        execute_sql(
            manager,
            "INSERT OR IGNORE INTO episode_profile_searches \
             (show_profile_id, episode_id, last_search_at) \
             SELECT show_profiles.id, episodes.id, episodes.last_search_at \
             FROM show_profiles \
             JOIN episodes ON episodes.show_id = show_profiles.show_id \
             WHERE show_profiles.is_primary = 1 AND episodes.last_search_at IS NOT NULL",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS episode_profile_searches").await
    }
}

struct M0051IndexerFlags;

impl MigrationName for M0051IndexerFlags {
    fn name(&self) -> &str {
        "m0051_indexer_flags"
    }
}

/// Stores the indexer flags of a release with its download and with each
/// imported file (issue #553, docs/07-release-scoring.md, "Indexer flags").
/// Existing rows stay null, which means their flags are unknown.
#[async_trait::async_trait]
impl MigrationTrait for M0051IndexerFlags {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "downloads",
            "indexer_flags",
            "ALTER TABLE downloads ADD COLUMN indexer_flags json",
        )
        .await?;
        add_column_if_missing(
            manager,
            "movie_files",
            "indexer_flags",
            "ALTER TABLE movie_files ADD COLUMN indexer_flags json",
        )
        .await?;
        add_column_if_missing(
            manager,
            "episode_files",
            "indexer_flags",
            "ALTER TABLE episode_files ADD COLUMN indexer_flags json",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "episode_files", "indexer_flags").await?;
        drop_column_if_exists(manager, "movie_files", "indexer_flags").await?;
        drop_column_if_exists(manager, "downloads", "indexer_flags").await
    }
}

struct M0052RootFolderKind;

impl MigrationName for M0052RootFolderKind {
    fn name(&self) -> &str {
        "m0052_root_folder_kind"
    }
}

/// Repairs root folders whose stored kind disagrees with the only kind of
/// item they hold (issue #565). The Sonarr import created its root folders
/// with the default kind `movie`; a movie added to a show root folder left
/// the reverse. A folder holding both kinds is left as stored.
const M0052_UP: &str = r#"
UPDATE root_folders
SET media_kind = 'show'
WHERE media_kind = 'movie'
  AND EXISTS (SELECT 1 FROM shows WHERE shows.root_folder_id = root_folders.id)
  AND NOT EXISTS (SELECT 1 FROM movies WHERE movies.root_folder_id = root_folders.id);

UPDATE root_folders
SET media_kind = 'movie'
WHERE media_kind = 'show'
  AND EXISTS (SELECT 1 FROM movies WHERE movies.root_folder_id = root_folders.id)
  AND NOT EXISTS (SELECT 1 FROM shows WHERE shows.root_folder_id = root_folders.id);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0052RootFolderKind {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0052_UP).await
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

struct M0053EpisodeFileShowProfiles;

impl MigrationName for M0053EpisodeFileShowProfiles {
    fn name(&self) -> &str {
        "m0053_episode_file_show_profiles"
    }
}

async fn m0053_set_profile(
    db: &impl sea_orm::ConnectionTrait,
    profile_id: Option<i32>,
    mut ids: Vec<i32>,
) -> Result<(), DbErr> {
    ids.sort_unstable();
    ids.dedup();
    for chunk in ids.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let (sql, values): (String, Vec<sea_orm::Value>) = match profile_id {
            Some(profile_id) => {
                let sql = format!(
                    "UPDATE episode_files SET show_profile_id = ? WHERE id IN ({placeholders})"
                );
                let mut values: Vec<sea_orm::Value> = Vec::with_capacity(chunk.len() + 1);
                values.push(profile_id.into());
                values.extend(chunk.iter().map(|id| sea_orm::Value::from(*id)));
                (sql, values)
            }
            None => {
                let sql = format!(
                    "UPDATE episode_files SET show_profile_id = NULL WHERE id IN ({placeholders})"
                );
                let values: Vec<sea_orm::Value> =
                    chunk.iter().map(|id| sea_orm::Value::from(*id)).collect();
                (sql, values)
            }
        };
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            sql,
            values,
        ))
        .await?;
    }
    Ok(())
}

/// Repairs files stored before imports and adoption assigned a show profile
/// (issue #547, docs/09-filesystem.md, "Adopting a Sonarr library"). An
/// unmanaged file mapped by a Sonarr import source gets that source's show
/// profile through `import_map`; an adopted or unmapped file gets the primary
/// profile. Each show profile then keeps the selection that covers the most
/// episodes, preferring the larger files. Files of another show profile are
/// not candidates.
#[async_trait::async_trait]
impl MigrationTrait for M0053EpisodeFileShowProfiles {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = DatabaseBackend::Sqlite;
        let mut profile_by_qp: HashMap<(i32, i32), i32> = HashMap::new();
        let mut primary_by_show: HashMap<i32, i32> = HashMap::new();
        for row in db
            .query_all_raw(Statement::from_string(
                backend,
                "SELECT id, show_id, quality_profile_id, is_primary \
                 FROM show_profiles ORDER BY show_id, is_primary DESC, id"
                    .to_owned(),
            ))
            .await?
        {
            let id: i32 = row.try_get_by_index(0)?;
            let show_id: i32 = row.try_get_by_index(1)?;
            let quality_profile_id: i32 = row.try_get_by_index(2)?;
            let is_primary: bool = row.try_get_by_index(3)?;
            profile_by_qp.insert((show_id, quality_profile_id), id);
            if is_primary {
                primary_by_show.entry(show_id).or_insert(id);
            }
        }
        if profile_by_qp.is_empty() {
            return Ok(());
        }
        let mut sources: HashMap<i32, (i32, Option<i32>)> = HashMap::new();
        for row in db
            .query_all_raw(Statement::from_string(
                backend,
                "SELECT id, position, target_quality_profile_id FROM import_sources \
                 ORDER BY position, id"
                    .to_owned(),
            ))
            .await?
        {
            let id: i32 = row.try_get_by_index(0)?;
            let position: i32 = row.try_get_by_index(1)?;
            let target: Option<i32> = row.try_get_by_index(2)?;
            sources.insert(id, (position, target));
        }
        let mut file_sources: HashMap<i32, Vec<i32>> = HashMap::new();
        let mut source_profiles: HashMap<i32, HashSet<i32>> = HashMap::new();
        for row in db
            .query_all_raw(Statement::from_string(
                backend,
                "SELECT source_id, resource, local_id FROM import_map \
                 WHERE resource IN ('episode_file', 'quality_profile') \
                 ORDER BY source_id, resource, source_resource_id"
                    .to_owned(),
            ))
            .await?
        {
            let source_id: i32 = row.try_get_by_index(0)?;
            let resource: String = row.try_get_by_index(1)?;
            let local_id: i32 = row.try_get_by_index(2)?;
            if resource == "episode_file" {
                file_sources.entry(local_id).or_default().push(source_id);
            } else {
                source_profiles
                    .entry(source_id)
                    .or_default()
                    .insert(local_id);
            }
        }
        for mapped in file_sources.values_mut() {
            mapped.sort_unstable();
            mapped.dedup();
        }
        let mut episodes_by_show: HashMap<i32, HashMap<i32, usize>> = HashMap::new();
        for row in db
            .query_all_raw(Statement::from_string(
                backend,
                "SELECT id, show_id FROM episodes \
                 ORDER BY show_id, season_number, episode_number, id"
                    .to_owned(),
            ))
            .await?
        {
            let id: i32 = row.try_get_by_index(0)?;
            let show_id: i32 = row.try_get_by_index(1)?;
            let order = episodes_by_show.entry(show_id).or_default();
            let next = order.len();
            order.insert(id, next);
        }
        let mut links: HashMap<i32, Vec<i32>> = HashMap::new();
        for row in db
            .query_all_raw(Statement::from_string(
                backend,
                "SELECT episode_file_id, episode_id FROM episode_file_episodes \
                 ORDER BY episode_file_id, episode_id"
                    .to_owned(),
            ))
            .await?
        {
            let file_id: i32 = row.try_get_by_index(0)?;
            let episode_id: i32 = row.try_get_by_index(1)?;
            links.entry(file_id).or_default().push(episode_id);
        }
        let mut files = Vec::new();
        for row in db
            .query_all_raw(Statement::from_string(
                backend,
                "SELECT id, show_id, size, show_profile_id FROM episode_files \
                 ORDER BY show_id, id"
                    .to_owned(),
            ))
            .await?
        {
            let id: i32 = row.try_get_by_index(0)?;
            let show_id: i32 = row.try_get_by_index(1)?;
            let size: i64 = row.try_get_by_index(2)?;
            let show_profile_id: Option<i32> = row.try_get_by_index(3)?;
            files.push((id, show_id, size, show_profile_id));
        }
        let mut groups: HashMap<(i32, i32), Vec<(i32, i64, Vec<i32>)>> = HashMap::new();
        let mut current: HashMap<i32, Option<i32>> = HashMap::new();
        for (file_id, show_id, size, current_profile) in &files {
            current.insert(*file_id, *current_profile);
            let target = match current_profile {
                Some(profile_id) => Some(*profile_id),
                None => {
                    if let Some(source_ids) = file_sources.get(file_id) {
                        let mut ordered = source_ids.clone();
                        ordered.sort_by_key(|source_id| {
                            sources
                                .get(source_id)
                                .map_or((i32::MAX, *source_id), |source| (source.0, *source_id))
                        });
                        let mut resolved: Vec<i32> = Vec::new();
                        for source_id in ordered {
                            let Some(&(_, target_profile)) = sources.get(&source_id) else {
                                continue;
                            };
                            if let Some(quality_profile_id) = target_profile {
                                if let Some(&profile_id) =
                                    profile_by_qp.get(&(*show_id, quality_profile_id))
                                    && !resolved.contains(&profile_id)
                                {
                                    resolved.push(profile_id);
                                }
                                continue;
                            }
                            let Some(mapped) = source_profiles.get(&source_id) else {
                                continue;
                            };
                            let mut matches = Vec::new();
                            for quality_profile_id in mapped {
                                if let Some(&profile_id) =
                                    profile_by_qp.get(&(*show_id, *quality_profile_id))
                                    && !matches.contains(&profile_id)
                                {
                                    matches.push(profile_id);
                                }
                            }
                            if matches.len() == 1 && !resolved.contains(&matches[0]) {
                                resolved.push(matches[0]);
                            }
                        }
                        match resolved.as_slice() {
                            [] => None,
                            [only] => Some(*only),
                            _ => Some(
                                primary_by_show
                                    .get(show_id)
                                    .copied()
                                    .filter(|primary| resolved.contains(primary))
                                    .unwrap_or(resolved[0]),
                            ),
                        }
                    } else {
                        primary_by_show.get(show_id).copied()
                    }
                }
            };
            let Some(profile_id) = target else {
                continue;
            };
            let episode_ids = links.remove(file_id).unwrap_or_default();
            if episode_ids.is_empty() && current_profile.is_none() {
                continue;
            }
            groups
                .entry((*show_id, profile_id))
                .or_default()
                .push((*file_id, *size, episode_ids));
        }
        let mut desired: HashMap<i32, Option<i32>> = HashMap::new();
        for ((show_id, profile_id), candidates) in groups {
            let selected: HashSet<i32> = match episodes_by_show.get(&show_id) {
                Some(order) => crate::shows::select_profile_files(order, &candidates)
                    .into_iter()
                    .collect(),
                None => HashSet::new(),
            };
            for (file_id, _, _) in candidates {
                desired.insert(file_id, selected.contains(&file_id).then_some(profile_id));
            }
        }
        let mut to_profile: HashMap<i32, Vec<i32>> = HashMap::new();
        let mut to_none = Vec::new();
        for (file_id, target) in desired {
            let before = current.get(&file_id).copied().flatten();
            if before == target {
                continue;
            }
            match target {
                Some(profile_id) => to_profile.entry(profile_id).or_default().push(file_id),
                None => to_none.push(file_id),
            }
        }
        for (profile_id, ids) in to_profile {
            m0053_set_profile(db, Some(profile_id), ids).await?;
        }
        m0053_set_profile(db, None, to_none).await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

struct M0054AiApprovals;

impl MigrationName for M0054AiApprovals {
    fn name(&self) -> &str {
        "m0054_ai_approvals"
    }
}

/// Pending and decided approval requests for mutating AI tool calls (issue
/// #524, ADR 0015, docs/04-database.md, "AI approvals"). Arguments are the
/// exact JSON the model sent. A pending row expires after 24 hours.
#[async_trait::async_trait]
impl MigrationTrait for M0054AiApprovals {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS ai_approvals (
    id integer PRIMARY KEY AUTOINCREMENT,
    thread_id integer NOT NULL REFERENCES ai_threads (id) ON DELETE CASCADE,
    tool text NOT NULL,
    arguments json NOT NULL,
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'approved', 'denied', 'expired')),
    created_at text NOT NULL,
    expires_at text NOT NULL,
    decided_at text,
    decided_by text REFERENCES "user" (id) ON DELETE SET NULL,
    error text
);
CREATE INDEX IF NOT EXISTS ai_approvals_thread_status_idx
    ON ai_approvals (thread_id, status, id);
CREATE INDEX IF NOT EXISTS ai_approvals_status_expires_idx
    ON ai_approvals (status, expires_at);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS ai_approvals").await
    }
}

struct M0055AiRules;

impl MigrationName for M0055AiRules {
    fn name(&self) -> &str {
        "m0055_ai_rules"
    }
}

/// Event-triggered AI rules and their persisted runs (issue #526, ADR 0015,
/// docs/04-database.md, "AI rules"). A run is deduplicated per rule and
/// event key; deleting a rule or its creator removes its runs.
#[async_trait::async_trait]
impl MigrationTrait for M0055AiRules {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS ai_rules (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    enabled boolean NOT NULL DEFAULT TRUE,
    event_kind text NOT NULL,
    filters json NOT NULL DEFAULT '{}',
    prompt_template text NOT NULL,
    provider_id integer REFERENCES ai_providers (id) ON DELETE SET NULL,
    tools json NOT NULL DEFAULT '[]',
    auto_approve json NOT NULL DEFAULT '[]',
    debounce_seconds integer NOT NULL DEFAULT 0 CHECK (debounce_seconds >= 0),
    cooldown_seconds integer NOT NULL DEFAULT 0 CHECK (cooldown_seconds >= 0),
    max_runs_per_hour integer NOT NULL DEFAULT 60 CHECK (max_runs_per_hour >= 1),
    created_by text NOT NULL REFERENCES "user" (id) ON DELETE CASCADE,
    created_at text NOT NULL,
    updated_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS ai_rules_event_kind_idx ON ai_rules (event_kind, enabled);

CREATE TABLE IF NOT EXISTS ai_rule_runs (
    id integer PRIMARY KEY AUTOINCREMENT,
    rule_id integer NOT NULL REFERENCES ai_rules (id) ON DELETE CASCADE,
    event_id integer REFERENCES events (id) ON DELETE SET NULL,
    dedupe_key text NOT NULL,
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'running', 'ok', 'failed', 'skipped')),
    due_at text NOT NULL,
    started_at text,
    finished_at text,
    output text,
    error text,
    reason text,
    created_at text NOT NULL,
    UNIQUE (rule_id, dedupe_key)
);
CREATE INDEX IF NOT EXISTS ai_rule_runs_pending_idx
    ON ai_rule_runs (status, due_at, id);
CREATE INDEX IF NOT EXISTS ai_rule_runs_rule_started_idx
    ON ai_rule_runs (rule_id, started_at);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS ai_rule_runs; DROP TABLE IF EXISTS ai_rules",
        )
        .await
    }
}

struct M0056AiBudgets;

impl MigrationName for M0056AiBudgets {
    fn name(&self) -> &str {
        "m0056_ai_budgets"
    }
}

/// Daily token budgets (issue #529, ADR 0015, docs/04-database.md,
/// "AI token usage"). Each rule gets a daily cap and usage rows record the
/// tokens of every provider call for the rule scope and the global cap.
#[async_trait::async_trait]
impl MigrationTrait for M0056AiBudgets {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "ai_rules",
            "max_tokens_per_day",
            r#"ALTER TABLE ai_rules ADD COLUMN max_tokens_per_day integer NOT NULL DEFAULT 100000 CHECK (max_tokens_per_day >= 0)"#,
        )
        .await?;
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS ai_token_usage (
    id integer PRIMARY KEY AUTOINCREMENT,
    day text NOT NULL,
    rule_id integer REFERENCES ai_rules (id) ON DELETE SET NULL,
    thread_id integer REFERENCES ai_threads (id) ON DELETE SET NULL,
    tokens integer NOT NULL CHECK (tokens >= 0),
    created_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS ai_token_usage_day_idx ON ai_token_usage (day);
CREATE INDEX IF NOT EXISTS ai_token_usage_day_rule_idx ON ai_token_usage (day, rule_id);
CREATE INDEX IF NOT EXISTS ai_token_usage_thread_idx ON ai_token_usage (thread_id);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS ai_token_usage").await?;
        drop_column_if_exists(manager, "ai_rules", "max_tokens_per_day").await
    }
}

struct M0057AiRuleSchedules;

impl MigrationName for M0057AiRuleSchedules {
    fn name(&self) -> &str {
        "m0057_ai_rule_schedules"
    }
}

/// Scheduled AI rules, their computed next slot and the Assistant thread a
/// run opens for approvals (issue #663, ADR 0015, docs/04-database.md,
/// "AI rules").
#[async_trait::async_trait]
impl MigrationTrait for M0057AiRuleSchedules {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "ai_rules",
            "schedule",
            r#"ALTER TABLE ai_rules ADD COLUMN schedule text"#,
        )
        .await?;
        add_column_if_missing(
            manager,
            "ai_rules",
            "next_run_at",
            r#"ALTER TABLE ai_rules ADD COLUMN next_run_at text"#,
        )
        .await?;
        add_column_if_missing(
            manager,
            "ai_rule_runs",
            "thread_id",
            r#"ALTER TABLE ai_rule_runs ADD COLUMN thread_id integer REFERENCES ai_threads (id) ON DELETE SET NULL"#,
        )
        .await?;
        execute_sql(
            manager,
            r#"CREATE INDEX IF NOT EXISTS ai_rules_next_run_idx
    ON ai_rules (next_run_at) WHERE event_kind = 'schedule' AND enabled = 1"#,
        )
        .await?;
        execute_sql(
            manager,
            "CREATE INDEX IF NOT EXISTS ai_rule_runs_thread_idx ON ai_rule_runs (thread_id)",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP INDEX IF EXISTS ai_rule_runs_thread_idx").await?;
        execute_sql(manager, "DROP INDEX IF EXISTS ai_rules_next_run_idx").await?;
        drop_column_if_exists(manager, "ai_rule_runs", "thread_id").await?;
        drop_column_if_exists(manager, "ai_rules", "next_run_at").await?;
        drop_column_if_exists(manager, "ai_rules", "schedule").await
    }
}

struct M0058IndexerSearchSwitches;

impl MigrationName for M0058IndexerSearchSwitches {
    fn name(&self) -> &str {
        "m0058_indexer_search_switches"
    }
}

/// Per-indexer switches for RSS sync, automatic search and interactive
/// search (issue #722, docs/04-database.md, "Search and download tables").
/// Existing indexers keep all three uses on.
#[async_trait::async_trait]
impl MigrationTrait for M0058IndexerSearchSwitches {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "indexers",
            "enable_rss",
            "ALTER TABLE indexers ADD COLUMN enable_rss boolean NOT NULL DEFAULT TRUE",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "enable_automatic_search",
            "ALTER TABLE indexers ADD COLUMN enable_automatic_search boolean NOT NULL DEFAULT TRUE",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "enable_interactive_search",
            "ALTER TABLE indexers ADD COLUMN enable_interactive_search boolean NOT NULL DEFAULT TRUE",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "indexers", "enable_interactive_search").await?;
        drop_column_if_exists(manager, "indexers", "enable_automatic_search").await?;
        drop_column_if_exists(manager, "indexers", "enable_rss").await
    }
}

struct M0059ShowOriginalLanguage;

impl MigrationName for M0059ShowOriginalLanguage {
    fn name(&self) -> &str {
        "m0059_show_original_language"
    }
}

/// The original language of a show (issue #695), as an ISO 639-1 code such
/// as `en` or `ja`. Scoring needs it for a profile language of `original`,
/// for counting an untagged release as the original language, and for
/// language conditions in custom formats. Existing rows stay null until a
/// metadata refresh fills the column.
const M0059_UP: &str = r#"
ALTER TABLE shows ADD COLUMN original_language text;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0059ShowOriginalLanguage {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(manager, "shows", "original_language", M0059_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "shows", "original_language").await
    }
}

struct M0060ProfileQualitySizes;

impl MigrationName for M0060ProfileQualitySizes {
    fn name(&self) -> &str {
        "m0060_profile_quality_sizes"
    }
}

/// Optional per-profile quality sizes (issue #698, docs/04-database.md,
/// "Library tables"). A null column uses the shared quality definitions.
#[async_trait::async_trait]
impl MigrationTrait for M0060ProfileQualitySizes {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "quality_profiles",
            "quality_sizes",
            "ALTER TABLE quality_profiles ADD COLUMN quality_sizes json",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "quality_profiles", "quality_sizes").await
    }
}

struct M0061ShowAliasSource;

impl MigrationName for M0061ShowAliasSource {
    fn name(&self) -> &str {
        "m0061_show_alias_source"
    }
}

/// Tells an alias the metadata provider supplied from one a user added, so a
/// refresh replaces only provider aliases and keeps the user's (issue #693).
/// Rows stored before this migration default to `user`, so no existing alias
/// is lost on the first refresh.
#[async_trait::async_trait]
impl MigrationTrait for M0061ShowAliasSource {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "show_aliases",
            "source",
            "ALTER TABLE show_aliases ADD COLUMN source text NOT NULL DEFAULT 'user' CHECK (source IN ('user', 'metadata'))",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "show_aliases", "source").await
    }
}

struct M0062CompatAddresses;

impl MigrationName for M0062CompatAddresses {
    fn name(&self) -> &str {
        "m0062_compat_addresses"
    }
}

/// Named Radarr and Sonarr compatibility addresses and their ordered quality
/// profiles (issue #691, docs/04-database.md, "Compatibility addresses").
/// A profile belongs to at most one address, and an address of one media
/// kind only holds profiles of that kind. Removing an address profile link
/// changes no title and no file; title profile links stay independent.
#[async_trait::async_trait]
impl MigrationTrait for M0062CompatAddresses {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS compat_addresses (
    id integer PRIMARY KEY AUTOINCREMENT,
    media_kind text NOT NULL CHECK (media_kind IN ('movie', 'show')),
    slug text NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    UNIQUE (media_kind, slug)
);
CREATE TABLE IF NOT EXISTS compat_address_profiles (
    id integer PRIMARY KEY AUTOINCREMENT,
    address_id integer NOT NULL REFERENCES compat_addresses (id) ON DELETE CASCADE,
    quality_profile_id integer NOT NULL UNIQUE REFERENCES quality_profiles (id) ON DELETE CASCADE,
    position integer NOT NULL CHECK (position >= 0),
    UNIQUE (address_id, quality_profile_id)
);
CREATE INDEX IF NOT EXISTS compat_address_profiles_address_idx
    ON compat_address_profiles (address_id, position);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS compat_address_profiles; DROP TABLE IF EXISTS compat_addresses",
        )
        .await
    }
}

struct M0063RetentionIndexes;

impl MigrationName for M0063RetentionIndexes {
    fn name(&self) -> &str {
        "m0063_retention_indexes"
    }
}

/// Indexes for event and AI rule run retention pruning (issue #674,
/// docs/04-database.md, "Events" and "AI rules").
#[async_trait::async_trait]
impl MigrationTrait for M0063RetentionIndexes {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE INDEX IF NOT EXISTS events_created_at_idx ON events (created_at);
CREATE INDEX IF NOT EXISTS ai_rule_runs_event_id_idx ON ai_rule_runs (event_id);
CREATE INDEX IF NOT EXISTS ai_rule_runs_status_created_at_idx ON ai_rule_runs (status, created_at);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP INDEX IF EXISTS ai_rule_runs_status_created_at_idx; \
             DROP INDEX IF EXISTS ai_rule_runs_event_id_idx; \
             DROP INDEX IF EXISTS events_created_at_idx",
        )
        .await
    }
}

struct M0064Proxies;

impl MigrationName for M0064Proxies {
    fn name(&self) -> &str {
        "m0064_proxies"
    }
}

/// Named indexer proxies (issue #719, docs/04-database.md, docs/08-integrations.md).
/// The existing global proxy and its local bypass switch become one proxy named
/// `Default`; indexers with their use switch on are assigned to it and those
/// with it off keep connecting directly. When no global proxy URL is stored
/// but an indexer has its use switch on or a bypass setting exists, a
/// `Default` placeholder with an empty URL is created so startup can fill it
/// from `UNSEENARR_SETTING_PROXY_URL` or remove it when no proxy is set. The
/// old settings keys are removed.
#[async_trait::async_trait]
impl MigrationTrait for M0064Proxies {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS proxies (
    id integer PRIMARY KEY AUTOINCREMENT,
    name text NOT NULL UNIQUE,
    url text NOT NULL,
    bypass_local boolean NOT NULL DEFAULT TRUE,
    created_at text NOT NULL
);

INSERT INTO proxies (name, url, bypass_local, created_at)
SELECT
    'Default',
    COALESCE(
        (
            SELECT json_extract(value, '$')
            FROM settings
            WHERE key = 'proxy.url'
              AND json_type(value) = 'text'
              AND json_extract(value, '$') IS NOT NULL
        ),
        ''
    ),
    COALESCE(
        (SELECT json_extract(value, '$') FROM settings WHERE key = 'proxy.bypass_local'),
        1
    ) != 0,
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE (
    EXISTS (
        SELECT 1 FROM settings
        WHERE key = 'proxy.url'
          AND json_type(value) = 'text'
          AND json_extract(value, '$') IS NOT NULL
    )
    OR EXISTS (SELECT 1 FROM settings WHERE key = 'proxy.bypass_local')
    OR EXISTS (SELECT 1 FROM indexers WHERE use_proxy = 1)
)
  AND NOT EXISTS (SELECT 1 FROM proxies WHERE name = 'Default');
"#,
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "proxy_id",
            "ALTER TABLE indexers ADD COLUMN proxy_id integer REFERENCES proxies (id) ON DELETE RESTRICT",
        )
        .await?;
        execute_sql(
            manager,
            r#"
UPDATE indexers
SET proxy_id = (SELECT id FROM proxies WHERE name = 'Default')
WHERE use_proxy = 1
  AND proxy_id IS NULL
  AND EXISTS (SELECT 1 FROM proxies WHERE name = 'Default');
"#,
        )
        .await?;
        drop_column_if_exists(manager, "indexers", "use_proxy").await?;
        execute_sql(
            manager,
            "DELETE FROM settings WHERE key IN ('proxy.url', 'proxy.bypass_local')",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "indexers",
            "use_proxy",
            "ALTER TABLE indexers ADD COLUMN use_proxy boolean NOT NULL DEFAULT TRUE",
        )
        .await?;
        execute_sql(
            manager,
            "UPDATE indexers SET use_proxy = CASE WHEN proxy_id IS NULL THEN 0 ELSE 1 END",
        )
        .await?;
        execute_sql(
            manager,
            r#"
INSERT INTO settings (key, value, updated_at)
SELECT
    'proxy.url',
    json_quote(url),
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM proxies
WHERE url != ''
ORDER BY CASE WHEN name = 'Default' THEN 0 ELSE 1 END, id
LIMIT 1
ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at;

INSERT INTO settings (key, value, updated_at)
SELECT
    'proxy.bypass_local',
    json(CASE WHEN bypass_local THEN 'true' ELSE 'false' END),
    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM proxies
WHERE url != ''
ORDER BY CASE WHEN name = 'Default' THEN 0 ELSE 1 END, id
LIMIT 1
ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at;
"#,
        )
        .await?;
        drop_column_if_exists(manager, "indexers", "proxy_id").await?;
        execute_sql(manager, "DROP TABLE IF EXISTS proxies").await
    }
}

struct M0065IndexerHistory;

impl MigrationName for M0065IndexerHistory {
    fn name(&self) -> &str {
        "m0065_indexer_history"
    }
}

/// Indexer request history for limits, statistics and ranking (issue #723,
/// docs/04-database.md, "Indexer history"). Deleting an indexer keeps its
/// rows with `indexer_id` null and the stored name.
#[async_trait::async_trait]
impl MigrationTrait for M0065IndexerHistory {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS indexer_history (
    id integer PRIMARY KEY AUTOINCREMENT,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    indexer_name text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('search', 'rss', 'grab', 'login', 'caps')),
    source text NOT NULL CHECK (source IN ('interactive', 'automatic', 'rss', 'test')),
    result_count integer CHECK (result_count IS NULL OR result_count >= 0),
    duration_ms integer NOT NULL CHECK (duration_ms >= 0),
    outcome text NOT NULL CHECK (outcome IN ('ok', 'failed')),
    created_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS indexer_history_created_at_idx
    ON indexer_history (created_at);
CREATE INDEX IF NOT EXISTS indexer_history_indexer_id_created_at_idx
    ON indexer_history (indexer_id, created_at);
CREATE INDEX IF NOT EXISTS indexer_history_kind_created_at_idx
    ON indexer_history (kind, created_at);
CREATE INDEX IF NOT EXISTS indexer_history_outcome_created_at_idx
    ON indexer_history (outcome, created_at);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP INDEX IF EXISTS indexer_history_outcome_created_at_idx; \
             DROP INDEX IF EXISTS indexer_history_kind_created_at_idx; \
             DROP INDEX IF EXISTS indexer_history_indexer_id_created_at_idx; \
             DROP INDEX IF EXISTS indexer_history_created_at_idx; \
             DROP TABLE IF EXISTS indexer_history",
        )
        .await
    }
}

struct M0066IndexerDefinitions;

impl MigrationName for M0066IndexerDefinitions {
    fn name(&self) -> &str {
        "m0066_indexer_definitions"
    }
}

/// Stored Cardigann definitions, their source errors and the definition each
/// indexer uses (issue #712, docs/04-database.md). `definitions` holds the
/// active copy per definition id plus the last working version for rollback.
#[async_trait::async_trait]
impl MigrationTrait for M0066IndexerDefinitions {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS definitions (
    definition_id text PRIMARY KEY,
    name text NOT NULL,
    description text NOT NULL,
    schema_version integer NOT NULL,
    source text NOT NULL CHECK (source IN ('custom', 'downloaded', 'imported')),
    content text NOT NULL,
    content_hash text NOT NULL,
    source_commit text,
    replaces json NOT NULL DEFAULT '[]',
    updated_at text NOT NULL,
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'removed', 'replaced')),
    replaced_by text,
    previous_name text,
    previous_description text,
    previous_schema_version integer,
    previous_source text CHECK (previous_source IS NULL OR previous_source IN ('custom', 'downloaded', 'imported')),
    previous_content text,
    previous_content_hash text,
    previous_source_commit text,
    previous_replaces json,
    previous_updated_at text
);
CREATE TABLE IF NOT EXISTS definition_errors (
    id integer PRIMARY KEY AUTOINCREMENT,
    source text NOT NULL CHECK (source IN ('custom', 'downloaded')),
    file text NOT NULL,
    definition_id text,
    message text NOT NULL,
    created_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS definition_errors_source_idx
    ON definition_errors (source);
"#,
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "definition_id",
            "ALTER TABLE indexers ADD COLUMN definition_id text",
        )
        .await?;
        execute_sql(
            manager,
            "CREATE INDEX IF NOT EXISTS indexers_definition_id_idx ON indexers (definition_id)",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP INDEX IF EXISTS indexers_definition_id_idx; \
             DROP INDEX IF EXISTS definition_errors_source_idx; \
             DROP TABLE IF EXISTS definition_errors; \
             DROP TABLE IF EXISTS definitions",
        )
        .await?;
        drop_column_if_exists(manager, "indexers", "definition_id").await
    }
}

struct M0067IndexerLimits;

impl MigrationName for M0067IndexerLimits {
    fn name(&self) -> &str {
        "m0067_indexer_limits"
    }
}

/// Per-indexer query and grab limits, the window period of each limit and a
/// request timeout (issue #724, docs/04-database.md, docs/08-integrations.md).
/// Limits of 0 mean no limit, periods are `hour` or `day`, and a timeout of
/// 30 seconds matches the default HTTP client bound. Existing indexers get
/// no limits and the default timeout. `indexer_usage` holds the persisted
/// counters of the current window so a restart keeps the count; deleting an
/// indexer deletes its counters.
#[async_trait::async_trait]
impl MigrationTrait for M0067IndexerLimits {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "indexers",
            "query_limit",
            "ALTER TABLE indexers ADD COLUMN query_limit integer NOT NULL DEFAULT 0",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "query_limit_period",
            "ALTER TABLE indexers ADD COLUMN query_limit_period text NOT NULL DEFAULT 'day'",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "grab_limit",
            "ALTER TABLE indexers ADD COLUMN grab_limit integer NOT NULL DEFAULT 0",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "grab_limit_period",
            "ALTER TABLE indexers ADD COLUMN grab_limit_period text NOT NULL DEFAULT 'day'",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "request_timeout_seconds",
            "ALTER TABLE indexers ADD COLUMN request_timeout_seconds integer NOT NULL DEFAULT 30",
        )
        .await?;
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS indexer_usage (
    indexer_id integer NOT NULL REFERENCES indexers (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('query', 'grab')),
    window_start text NOT NULL,
    used integer NOT NULL DEFAULT 0 CHECK (used >= 0),
    PRIMARY KEY (indexer_id, kind)
);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, "DROP TABLE IF EXISTS indexer_usage").await?;
        drop_column_if_exists(manager, "indexers", "request_timeout_seconds").await?;
        drop_column_if_exists(manager, "indexers", "grab_limit_period").await?;
        drop_column_if_exists(manager, "indexers", "grab_limit").await?;
        drop_column_if_exists(manager, "indexers", "query_limit_period").await?;
        drop_column_if_exists(manager, "indexers", "query_limit").await
    }
}

struct M0068IndexerSeedGoals;

impl MigrationName for M0068IndexerSeedGoals {
    fn name(&self) -> &str {
        "m0068_indexer_seed_goals"
    }
}

/// Per-indexer seed goals and minimum seeders (issue #725,
/// docs/04-database.md, "Search and download tables"). A null goal keeps the
/// download client's global rule, and a null minimum seeder count keeps the
/// `search.minimum_seeders` setting.
#[async_trait::async_trait]
impl MigrationTrait for M0068IndexerSeedGoals {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "indexers",
            "minimum_seeders",
            "ALTER TABLE indexers ADD COLUMN minimum_seeders integer CHECK (minimum_seeders IS NULL OR minimum_seeders >= 0)",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "seed_ratio",
            "ALTER TABLE indexers ADD COLUMN seed_ratio real CHECK (seed_ratio IS NULL OR seed_ratio >= 0)",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "seed_time_minutes",
            "ALTER TABLE indexers ADD COLUMN seed_time_minutes integer CHECK (seed_time_minutes IS NULL OR seed_time_minutes >= 0)",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "season_pack_seed_time_minutes",
            "ALTER TABLE indexers ADD COLUMN season_pack_seed_time_minutes integer CHECK (season_pack_seed_time_minutes IS NULL OR season_pack_seed_time_minutes >= 0)",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "prefer_magnet",
            "ALTER TABLE indexers ADD COLUMN prefer_magnet boolean NOT NULL DEFAULT TRUE",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "indexers", "prefer_magnet").await?;
        drop_column_if_exists(manager, "indexers", "season_pack_seed_time_minutes").await?;
        drop_column_if_exists(manager, "indexers", "seed_time_minutes").await?;
        drop_column_if_exists(manager, "indexers", "seed_ratio").await?;
        drop_column_if_exists(manager, "indexers", "minimum_seeders").await
    }
}

struct M0069DefinitionRollbackHash;

impl MigrationName for M0069DefinitionRollbackHash {
    fn name(&self) -> &str {
        "m0069_definition_rollback_hash"
    }
}

/// The content hash a custom definition rollback left behind. A sync ignores
/// a custom file with that content hash until the file changes
/// (docs/04-database.md, issue #712).
#[async_trait::async_trait]
impl MigrationTrait for M0069DefinitionRollbackHash {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "definitions",
            "rolled_back_hash",
            "ALTER TABLE definitions ADD COLUMN rolled_back_hash text",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "definitions", "rolled_back_hash").await
    }
}

struct M0070SeedObligations;

impl MigrationName for M0070SeedObligations {
    fn name(&self) -> &str {
        "m0070_seed_obligations"
    }
}

/// Per-indexer seed obligation rules and the seeding obligation stored with
/// each torrent download (issue #738, docs/04-database.md). An indexer
/// without a rule keeps both minima required, and existing download rows
/// have no obligation.
#[async_trait::async_trait]
impl MigrationTrait for M0070SeedObligations {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "indexers",
            "seed_rule",
            "ALTER TABLE indexers ADD COLUMN seed_rule text NOT NULL DEFAULT 'both' CHECK (seed_rule IN ('either', 'both'))",
        )
        .await?;
        add_column_if_missing(
            manager,
            "downloads",
            "seed_obligation",
            "ALTER TABLE downloads ADD COLUMN seed_obligation json",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "downloads", "seed_obligation").await?;
        drop_column_if_exists(manager, "indexers", "seed_rule").await
    }
}

struct M0071IndexerRanking;

impl MigrationName for M0071IndexerRanking {
    fn name(&self) -> &str {
        "m0071_indexer_ranking"
    }
}

/// Automatic search results per indexer, media kind and accepted quality
/// (issue #740, docs/04-database.md, "Indexer ranking"). One row holds the
/// running counts for one indexer and quality so ranking reads a bounded
/// table instead of scanning the request history.
#[async_trait::async_trait]
impl MigrationTrait for M0071IndexerRanking {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS indexer_ranking (
    indexer_id integer NOT NULL REFERENCES indexers (id) ON DELETE CASCADE,
    media_kind text NOT NULL CHECK (media_kind IN ('movie', 'show')),
    quality_id integer NOT NULL DEFAULT 0 CHECK (quality_id >= 0),
    searches integer NOT NULL DEFAULT 0 CHECK (searches >= 0),
    result_searches integer NOT NULL DEFAULT 0 CHECK (result_searches >= 0),
    accepted_searches integer NOT NULL DEFAULT 0 CHECK (accepted_searches >= 0),
    cutoff_searches integer NOT NULL DEFAULT 0 CHECK (cutoff_searches >= 0),
    last_searched_at text NOT NULL,
    last_result_at text,
    PRIMARY KEY (indexer_id, media_kind, quality_id)
);
CREATE INDEX IF NOT EXISTS indexer_ranking_media_idx
    ON indexer_ranking (media_kind, indexer_id);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP INDEX IF EXISTS indexer_ranking_media_idx; \
             DROP TABLE IF EXISTS indexer_ranking",
        )
        .await
    }
}

struct M0072IndexerHistoryAppSources;

impl MigrationName for M0072IndexerHistoryAppSources {
    fn name(&self) -> &str {
        "m0072_indexer_history_app_sources"
    }
}

/// The source of a feed request is the companion app that asked for it
/// (issue #731, docs/04-database.md, "Indexer history"). SQLite cannot widen
/// a CHECK in place, so the table is rebuilt and its rows are copied.
const M0072_UP: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS indexer_history_new;
CREATE TABLE indexer_history_new (
    id integer PRIMARY KEY AUTOINCREMENT,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    indexer_name text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('search', 'rss', 'grab', 'login', 'caps')),
    source text NOT NULL CHECK (source IN ('interactive', 'automatic', 'rss', 'test', 'sonarr', 'radarr', 'lidarr', 'readarr', 'whisparr', 'prowlarr', 'other')),
    result_count integer CHECK (result_count IS NULL OR result_count >= 0),
    duration_ms integer NOT NULL CHECK (duration_ms >= 0),
    outcome text NOT NULL CHECK (outcome IN ('ok', 'failed')),
    created_at text NOT NULL
);
INSERT INTO indexer_history_new (id, indexer_id, indexer_name, kind, source, result_count, duration_ms, outcome, created_at)
SELECT id, indexer_id, indexer_name, kind, source, result_count, duration_ms, outcome, created_at
FROM indexer_history;
DROP TABLE indexer_history;
ALTER TABLE indexer_history_new RENAME TO indexer_history;
CREATE INDEX IF NOT EXISTS indexer_history_created_at_idx
    ON indexer_history (created_at);
CREATE INDEX IF NOT EXISTS indexer_history_indexer_id_created_at_idx
    ON indexer_history (indexer_id, created_at);
CREATE INDEX IF NOT EXISTS indexer_history_kind_created_at_idx
    ON indexer_history (kind, created_at);
CREATE INDEX IF NOT EXISTS indexer_history_outcome_created_at_idx
    ON indexer_history (outcome, created_at);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

const M0072_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS indexer_history_old;
CREATE TABLE indexer_history_old (
    id integer PRIMARY KEY AUTOINCREMENT,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    indexer_name text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('search', 'rss', 'grab', 'login', 'caps')),
    source text NOT NULL CHECK (source IN ('interactive', 'automatic', 'rss', 'test')),
    result_count integer CHECK (result_count IS NULL OR result_count >= 0),
    duration_ms integer NOT NULL CHECK (duration_ms >= 0),
    outcome text NOT NULL CHECK (outcome IN ('ok', 'failed')),
    created_at text NOT NULL
);
INSERT INTO indexer_history_old (id, indexer_id, indexer_name, kind, source, result_count, duration_ms, outcome, created_at)
SELECT id, indexer_id, indexer_name, kind,
    CASE WHEN source IN ('interactive', 'automatic', 'rss', 'test') THEN source ELSE 'interactive' END,
    result_count, duration_ms, outcome, created_at
FROM indexer_history;
DROP TABLE indexer_history;
ALTER TABLE indexer_history_old RENAME TO indexer_history;
CREATE INDEX IF NOT EXISTS indexer_history_created_at_idx
    ON indexer_history (created_at);
CREATE INDEX IF NOT EXISTS indexer_history_indexer_id_created_at_idx
    ON indexer_history (indexer_id, created_at);
CREATE INDEX IF NOT EXISTS indexer_history_kind_created_at_idx
    ON indexer_history (kind, created_at);
CREATE INDEX IF NOT EXISTS indexer_history_outcome_created_at_idx
    ON indexer_history (outcome, created_at);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0072IndexerHistoryAppSources {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0072_UP, "m0072_indexer_history_app_sources").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0072_DOWN, "m0072_indexer_history_app_sources").await
    }
}
struct M0074IndexerSync;

impl MigrationName for M0074IndexerSync {
    fn name(&self) -> &str {
        "m0074_indexer_sync"
    }
}

const M0074_UP: &str = r#"
CREATE TABLE IF NOT EXISTS indexer_apps (
    id integer PRIMARY KEY AUTOINCREMENT,
    kind text NOT NULL,
    name text NOT NULL UNIQUE,
    url text NOT NULL,
    api_key text NOT NULL,
    categories json NOT NULL DEFAULT '[]',
    sync_level text NOT NULL DEFAULT 'off' CHECK (sync_level IN ('off', 'add_remove', 'full')),
    feed_api_key text NOT NULL,
    feed_api_key_id integer REFERENCES api_keys (id) ON DELETE SET NULL,
    last_sync_at text,
    last_sync_status text,
    last_sync_error text,
    created_at text NOT NULL,
    updated_at text NOT NULL
);

CREATE TABLE IF NOT EXISTS indexer_app_tags (
    app_id integer NOT NULL REFERENCES indexer_apps (id) ON DELETE CASCADE,
    tag_id integer NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
    PRIMARY KEY (app_id, tag_id)
);
CREATE INDEX IF NOT EXISTS indexer_app_tags_tag_id_idx ON indexer_app_tags (tag_id);

CREATE TABLE IF NOT EXISTS indexer_app_links (
    app_id integer NOT NULL REFERENCES indexer_apps (id) ON DELETE CASCADE,
    app_indexer_id integer NOT NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    local_indexer_id integer NOT NULL,
    local_name text NOT NULL,
    source text NOT NULL CHECK (source IN ('created', 'taken_over')),
    created_at text NOT NULL,
    updated_at text NOT NULL,
    PRIMARY KEY (app_id, app_indexer_id),
    UNIQUE (app_id, local_indexer_id)
);
CREATE INDEX IF NOT EXISTS indexer_app_links_indexer_id_idx
    ON indexer_app_links (indexer_id);
CREATE INDEX IF NOT EXISTS indexer_app_links_local_indexer_id_idx
    ON indexer_app_links (local_indexer_id);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0074IndexerSync {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(manager, M0074_UP).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP TABLE IF EXISTS indexer_app_links; \
             DROP TABLE IF EXISTS indexer_app_tags; \
             DROP TABLE IF EXISTS indexer_apps",
        )
        .await
    }
}

struct M0075SeedingAlerts;

impl MigrationName for M0075SeedingAlerts {
    fn name(&self) -> &str {
        "m0075_seeding_alerts"
    }
}

/// Seeding alert state for a download row (issue #739): the last alert sent,
/// whether a sweep has seen the torrent in the client, and whether all
/// obligations were met (or Unseenarr removed the torrent itself).
#[async_trait::async_trait]
impl MigrationTrait for M0075SeedingAlerts {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "downloads",
            "seeding_alert",
            "ALTER TABLE downloads ADD COLUMN seeding_alert text",
        )
        .await?;
        add_column_if_missing(
            manager,
            "downloads",
            "seeding_seen",
            "ALTER TABLE downloads ADD COLUMN seeding_seen boolean NOT NULL DEFAULT FALSE",
        )
        .await?;
        add_column_if_missing(
            manager,
            "downloads",
            "seeding_met",
            "ALTER TABLE downloads ADD COLUMN seeding_met boolean NOT NULL DEFAULT FALSE",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "downloads", "seeding_met").await?;
        drop_column_if_exists(manager, "downloads", "seeding_seen").await?;
        drop_column_if_exists(manager, "downloads", "seeding_alert").await
    }
}

struct M0076CrossSeeding;

impl MigrationName for M0076CrossSeeding {
    fn name(&self) -> &str {
        "m0076_cross_seeding"
    }
}

/// Cross-seed settings, checked releases and source tracking (issue #746,
/// docs/04-database.md, "Cross-seed tables"). The per-indexer switch defaults
/// off. `cross_seed_sources` remembers when a source torrent was searched or
/// scanned. `cross_seeds` remembers every checked target release, its result
/// and the seeding obligation of a torrent added to the client. The unique
/// index makes a checked release one row per source and target indexer.
#[async_trait::async_trait]
impl MigrationTrait for M0076CrossSeeding {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "indexers",
            "enable_cross_seed",
            "ALTER TABLE indexers ADD COLUMN enable_cross_seed boolean NOT NULL DEFAULT FALSE",
        )
        .await?;
        add_column_if_missing(
            manager,
            "indexers",
            "cross_seed_enabled_at",
            "ALTER TABLE indexers ADD COLUMN cross_seed_enabled_at text",
        )
        .await?;
        execute_sql(
            manager,
            r#"
CREATE TABLE IF NOT EXISTS cross_seed_sources (
    download_id integer PRIMARY KEY REFERENCES downloads (id) ON DELETE CASCADE,
    searched_at text,
    scanned_at text,
    created_at text NOT NULL
);
CREATE INDEX IF NOT EXISTS cross_seed_sources_scanned_at_idx
    ON cross_seed_sources (scanned_at);

CREATE TABLE IF NOT EXISTS cross_seeds (
    id integer PRIMARY KEY AUTOINCREMENT,
    download_client_id integer REFERENCES download_clients (id) ON DELETE SET NULL,
    source_download_id integer REFERENCES downloads (id) ON DELETE SET NULL,
    source_indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    target_indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    source_hash text NOT NULL,
    source_release_title text NOT NULL,
    target_indexer_name text NOT NULL,
    target_guid text NOT NULL,
    target_release_title text NOT NULL,
    target_info_hash text,
    target_save_path text,
    match_kind text CHECK (match_kind IS NULL OR match_kind IN ('exact', 'renamed', 'partial', 'no match')),
    state text NOT NULL CHECK (state IN ('adding', 'seeding', 'incomplete', 'rejected', 'failed')),
    reason text,
    seed_obligation json,
    seeding_alert text,
    seeding_seen boolean NOT NULL DEFAULT FALSE,
    seeding_met boolean NOT NULL DEFAULT FALSE,
    created_at text NOT NULL,
    updated_at text NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS cross_seeds_checked_idx
    ON cross_seeds (download_client_id, source_hash, target_indexer_id, target_guid);
CREATE INDEX IF NOT EXISTS cross_seeds_state_idx
    ON cross_seeds (state);
CREATE INDEX IF NOT EXISTS cross_seeds_source_idx
    ON cross_seeds (download_client_id, source_hash);
"#,
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        execute_sql(
            manager,
            "DROP INDEX IF EXISTS cross_seeds_source_idx; \
             DROP INDEX IF EXISTS cross_seeds_state_idx; \
             DROP INDEX IF EXISTS cross_seeds_checked_idx; \
             DROP TABLE IF EXISTS cross_seeds; \
             DROP INDEX IF EXISTS cross_seed_sources_scanned_at_idx; \
             DROP TABLE IF EXISTS cross_seed_sources",
        )
        .await?;
        drop_column_if_exists(manager, "indexers", "cross_seed_enabled_at").await?;
        drop_column_if_exists(manager, "indexers", "enable_cross_seed").await
    }
}

struct M0077IndexerSettings;

impl MigrationName for M0077IndexerSettings {
    fn name(&self) -> &str {
        "m0077_indexer_settings"
    }
}

/// Settings of a definition indexer as JSON (issue #713, docs/04-database.md).
/// Secret setting values hold ciphertext. Existing indexers keep an empty
/// object and every other column unchanged.
#[async_trait::async_trait]
impl MigrationTrait for M0077IndexerSettings {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_column_if_missing(
            manager,
            "indexers",
            "settings",
            "ALTER TABLE indexers ADD COLUMN settings json NOT NULL DEFAULT '{}'",
        )
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_column_if_exists(manager, "indexers", "settings").await
    }
}

struct M0078IndexerSyncBookKeys;

impl MigrationName for M0078IndexerSyncBookKeys {
    fn name(&self) -> &str {
        "m0078_indexer_sync_book_keys"
    }
}

/// Mylar3 and LazyLibrarian identify a provider by its type and display name,
/// not by a numeric id (issue #734, docs/04-database.md, "Indexer sync apps").
/// The link table therefore carries the provider type and name in its key too.
/// The down migration drops the book-app links because the old key cannot
/// represent them.
const M0078_UP: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS indexer_app_links_new;
CREATE TABLE indexer_app_links_new (
    app_id integer NOT NULL REFERENCES indexer_apps (id) ON DELETE CASCADE,
    app_indexer_id integer NOT NULL DEFAULT 0,
    app_provider_type text NOT NULL DEFAULT '',
    app_indexer_name text NOT NULL DEFAULT '',
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    local_indexer_id integer NOT NULL,
    local_name text NOT NULL,
    source text NOT NULL CHECK (source IN ('created', 'taken_over')),
    created_at text NOT NULL,
    updated_at text NOT NULL,
    PRIMARY KEY (app_id, app_indexer_id, app_provider_type, app_indexer_name),
    UNIQUE (app_id, local_indexer_id)
);
INSERT INTO indexer_app_links_new (
    app_id, app_indexer_id, app_provider_type, app_indexer_name,
    indexer_id, local_indexer_id, local_name, source, created_at, updated_at
)
SELECT app_id, app_indexer_id, '', '',
    indexer_id, local_indexer_id, local_name, source, created_at, updated_at
FROM indexer_app_links;
DROP TABLE indexer_app_links;
ALTER TABLE indexer_app_links_new RENAME TO indexer_app_links;
CREATE INDEX IF NOT EXISTS indexer_app_links_indexer_id_idx
    ON indexer_app_links (indexer_id);
CREATE INDEX IF NOT EXISTS indexer_app_links_local_indexer_id_idx
    ON indexer_app_links (local_indexer_id);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

const M0078_DOWN: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN;

DROP TABLE IF EXISTS indexer_app_links_old;
CREATE TABLE indexer_app_links_old (
    app_id integer NOT NULL REFERENCES indexer_apps (id) ON DELETE CASCADE,
    app_indexer_id integer NOT NULL,
    indexer_id integer REFERENCES indexers (id) ON DELETE SET NULL,
    local_indexer_id integer NOT NULL,
    local_name text NOT NULL,
    source text NOT NULL CHECK (source IN ('created', 'taken_over')),
    created_at text NOT NULL,
    updated_at text NOT NULL,
    PRIMARY KEY (app_id, app_indexer_id),
    UNIQUE (app_id, local_indexer_id)
);
INSERT INTO indexer_app_links_old (
    app_id, app_indexer_id, indexer_id, local_indexer_id, local_name, source,
    created_at, updated_at
)
SELECT app_id, app_indexer_id, indexer_id, local_indexer_id, local_name, source,
    created_at, updated_at
FROM indexer_app_links
WHERE app_provider_type = '' AND app_indexer_name = '';
DROP TABLE indexer_app_links;
ALTER TABLE indexer_app_links_old RENAME TO indexer_app_links;
CREATE INDEX IF NOT EXISTS indexer_app_links_indexer_id_idx
    ON indexer_app_links (indexer_id);
CREATE INDEX IF NOT EXISTS indexer_app_links_local_indexer_id_idx
    ON indexer_app_links (local_indexer_id);

COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0078IndexerSyncBookKeys {
    fn use_transaction(&self) -> Option<bool> {
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0078_UP, "m0078_indexer_sync_book_keys").await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        run_rebuild(manager, M0078_DOWN, "m0078_indexer_sync_book_keys").await
    }
}
