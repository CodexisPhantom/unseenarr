//! The Radarr webhook payloads Unseenarr sends to `radarr_webhook` targets.
//!
//! Key sets and JSON types reconstructed field-for-field from the upstream
//! Radarr `develop` payload classes in
//! `src/NzbDrone.Core/Notifications/Webhook/` (`WebhookPayload.cs`,
//! `WebhookGrabPayload.cs`, `WebhookImportPayload.cs`, `WebhookMovie.cs`,
//! `WebhookMovieFile.cs`, `WebhookMovieFileMediaInfo.cs`,
//! `WebhookRelease.cs`, `WebhookGrabbedRelease.cs`,
//! `WebhookCustomFormatInfo.cs`, `WebhookImage.cs`, `WebhookRemoteMovie.cs`;
//! the Test body is `WebhookBase.BuildTestPayload`). Upstream publishes no
//! JSON fixtures for these payloads; the Grab values in the contract test
//! follow the shape of the real capture in Radarr issue #10029, and the Test
//! body uses the `BuildTestPayload` constants. There is no `Upgrade` event
//! type: an upgrade is a `Download` with `isUpgrade: true` and
//! `deletedFiles` set. The Test payload upstream is a Grab payload with only
//! movie, remoteMovie and release set.

use serde::Serialize;

use super::dto::MediaInfoResource;
use super::map::{FileView, MovieView, language, quality};

/// Where TMDB serves the images whose path Unseenarr stores.
const TMDB_IMAGES: &str = "https://image.tmdb.org/t/p/original";

fn join(root: &str, name: &str) -> String {
    if crate::is_absolute_path(name) {
        return name.to_owned();
    }
    let separator = if root.contains('\\') && !root.contains('/') {
        '\\'
    } else {
        '/'
    };
    format!("{}{separator}{name}", root.trim_end_matches(['/', '\\']))
}

/// A language as the webhook sends it: `{id, name}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookLanguage {
    pub id: i32,
    pub name: String,
}

/// The nine media-info keys the webhook file carries. Anything the probe did
/// not store defaults (`0`, `""`, `[]`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookMediaInfo {
    pub audio_channels: f64,
    pub audio_codec: String,
    pub audio_languages: Vec<String>,
    pub height: i32,
    pub width: i32,
    pub subtitles: Vec<String>,
    pub video_codec: String,
    pub video_dynamic_range: String,
    pub video_dynamic_range_type: String,
}

fn split_list(text: &str) -> Vec<String> {
    text.split([',', '/', ';'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn webhook_media_info(media: Option<&MediaInfoResource>) -> WebhookMediaInfo {
    let media = media.cloned().unwrap_or_default();
    WebhookMediaInfo {
        audio_channels: media.audio_channels,
        audio_codec: media.audio_codec,
        audio_languages: split_list(&media.audio_languages),
        height: 0,
        width: 0,
        subtitles: split_list(&media.subtitles),
        video_codec: media.video_codec,
        video_dynamic_range: media.video_dynamic_range,
        video_dynamic_range_type: media.video_dynamic_range_type,
    }
}

/// The release of a `Grab` payload.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReleaseView {
    pub quality_id: i32,
    pub quality_version: i32,
    pub release_group: String,
    pub release_title: String,
    pub indexer: String,
    pub size: i64,
    pub custom_format_score: i32,
    pub custom_formats: Vec<String>,
    pub languages: Vec<WebhookLanguage>,
    pub indexer_flags: Vec<String>,
}

/// The release of a `Download` payload: only what Radarr sends there.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GrabbedReleaseView {
    pub release_title: String,
    pub indexer: String,
    pub size: i64,
    pub indexer_flags: Vec<String>,
}

/// What the download client contributed: all three serialise as `null` when
/// unknown.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DownloadClientInfo {
    pub name: Option<String>,
    pub kind: Option<String>,
    pub client_download_id: Option<String>,
}

/// Maps the stored client kind to the `downloadClientType` the webhook sends.
/// Only the two kinds Unseenarr implements have a special spelling; anything
/// else passes through unchanged.
pub fn client_type(kind: Option<&str>) -> Option<String> {
    kind.map(|kind| match kind {
        "qbittorrent" => "qBittorrent".to_owned(),
        "sabnzbd" => "SABnzbd".to_owned(),
        other => other.to_owned(),
    })
}

/// One custom format with its score.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CustomFormatInfo {
    pub custom_formats: Vec<CustomFormatEntry>,
    pub custom_format_score: i32,
}

/// One custom format of a `customFormatInfo` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomFormatEntry {
    pub id: i32,
    pub name: String,
}

/// A deleted file of an upgrade `Download`: the file shape plus where the
/// recycle bin put it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DeletedFileView {
    pub id: i32,
    pub relative_path: String,
    pub path: String,
    pub size: i64,
    pub quality_id: i32,
    pub release_group: Option<String>,
    pub scene_name: Option<String>,
    pub date_added: String,
    pub languages: Vec<String>,
    pub media_info: Option<MediaInfoResource>,
    pub source_path: String,
    pub recycle_bin_path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ImagePayload {
    cover_type: String,
    url: String,
    remote_url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct MoviePayload {
    id: i32,
    title: String,
    year: i32,
    file_path: Option<String>,
    release_date: String,
    folder_path: String,
    tmdb_id: i32,
    imdb_id: String,
    overview: String,
    genres: Vec<String>,
    images: Vec<ImagePayload>,
    tags: Vec<String>,
    original_language: WebhookLanguage,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteMoviePayload {
    tmdb_id: i32,
    imdb_id: String,
    title: String,
    year: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GrabReleasePayload {
    quality: String,
    quality_version: i32,
    release_group: String,
    release_title: String,
    indexer: String,
    size: i64,
    custom_format_score: i32,
    custom_formats: Vec<String>,
    languages: Vec<WebhookLanguage>,
    indexer_flags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadReleasePayload {
    release_title: String,
    indexer: String,
    size: i64,
    indexer_flags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct FilePayload {
    id: i32,
    relative_path: String,
    path: String,
    quality: String,
    quality_version: i32,
    release_group: String,
    scene_name: String,
    size: i64,
    date_added: String,
    indexer_flags: String,
    languages: Vec<WebhookLanguage>,
    media_info: WebhookMediaInfo,
    source_path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeletedFilePayload {
    id: i32,
    relative_path: String,
    path: String,
    quality: String,
    quality_version: i32,
    release_group: String,
    scene_name: String,
    size: i64,
    date_added: String,
    indexer_flags: String,
    languages: Vec<WebhookLanguage>,
    media_info: WebhookMediaInfo,
    source_path: String,
    recycle_bin_path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct CustomFormatPayload {
    id: i32,
    name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct CustomFormatInfoPayload {
    custom_formats: Vec<CustomFormatPayload>,
    custom_format_score: i32,
}

fn poster_images(poster_path: Option<&str>) -> Vec<ImagePayload> {
    poster_path
        .filter(|path| !path.is_empty())
        .map(|path| {
            let url = format!("{TMDB_IMAGES}{path}");
            ImagePayload {
                cover_type: "poster".to_owned(),
                url: url.clone(),
                remote_url: url,
            }
        })
        .into_iter()
        .collect()
}

fn release_date(movie: &MovieView) -> String {
    [
        &movie.digital_release,
        &movie.physical_release,
        &movie.in_cinemas,
    ]
    .into_iter()
    .flatten()
    .find(|date| !date.trim().is_empty())
    .map(|date| date.get(..10).unwrap_or(date).to_owned())
    .unwrap_or_default()
}

fn folder_path(movie: &MovieView) -> String {
    if movie.root_folder_path.is_empty() || movie.folder_name.is_empty() {
        String::new()
    } else {
        join(&movie.root_folder_path, &movie.folder_name)
    }
}

fn movie_payload(movie: &MovieView, tag_names: &[String]) -> MoviePayload {
    let folder = folder_path(movie);
    let file_path = movie
        .file
        .as_ref()
        .map(|file| join(&folder, &file.relative_path));
    MoviePayload {
        id: movie.id,
        title: movie.title.clone(),
        year: movie.year,
        file_path,
        release_date: release_date(movie),
        folder_path: folder,
        tmdb_id: movie.tmdb_id,
        imdb_id: movie.imdb_id.clone().unwrap_or_default(),
        overview: movie.overview.clone().unwrap_or_default(),
        genres: movie.genres.clone(),
        images: poster_images(movie.poster_path.as_deref()),
        tags: tag_names.to_vec(),
        original_language: WebhookLanguage {
            id: 0,
            name: "Unknown".to_owned(),
        },
    }
}

fn remote_movie_payload(movie: &MovieView) -> RemoteMoviePayload {
    RemoteMoviePayload {
        tmdb_id: movie.tmdb_id,
        imdb_id: movie.imdb_id.clone().unwrap_or_default(),
        title: movie.title.clone(),
        year: movie.year,
    }
}

fn file_payload(folder: &str, file: &FileView) -> FilePayload {
    FilePayload {
        id: file.id,
        relative_path: file.relative_path.clone(),
        path: join(folder, &file.relative_path),
        quality: quality(file.quality_id).name,
        quality_version: 1,
        release_group: file.release_group.clone().unwrap_or_default(),
        scene_name: file.scene_name.clone().unwrap_or_default(),
        size: file.size,
        date_added: file.added_at.clone(),
        indexer_flags: String::new(),
        languages: file
            .languages
            .iter()
            .map(|code| {
                let lang = language(code);
                WebhookLanguage {
                    id: lang.id,
                    name: lang.name,
                }
            })
            .collect(),
        media_info: webhook_media_info(file.media_info.as_ref()),
        source_path: String::new(),
    }
}

fn deleted_file_payload(file: &DeletedFileView) -> DeletedFilePayload {
    DeletedFilePayload {
        id: file.id,
        relative_path: file.relative_path.clone(),
        path: file.path.clone(),
        quality: quality(file.quality_id).name,
        quality_version: 1,
        release_group: file.release_group.clone().unwrap_or_default(),
        scene_name: file.scene_name.clone().unwrap_or_default(),
        size: file.size,
        date_added: file.date_added.clone(),
        indexer_flags: String::new(),
        languages: file
            .languages
            .iter()
            .map(|code| {
                let lang = language(code);
                WebhookLanguage {
                    id: lang.id,
                    name: lang.name,
                }
            })
            .collect(),
        media_info: webhook_media_info(file.media_info.as_ref()),
        source_path: file.source_path.clone(),
        recycle_bin_path: file.recycle_bin_path.clone(),
    }
}

fn custom_format_info_payload(info: &CustomFormatInfo) -> CustomFormatInfoPayload {
    CustomFormatInfoPayload {
        custom_formats: info
            .custom_formats
            .iter()
            .map(|format| CustomFormatPayload {
                id: format.id,
                name: format.name.clone(),
            })
            .collect(),
        custom_format_score: info.custom_format_score,
    }
}

/// What every payload needs beyond the media itself.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestContext<'a> {
    pub client: &'a DownloadClientInfo,
    pub tag_names: &'a [String],
    pub custom_format_info: &'a CustomFormatInfo,
    pub instance_name: &'a str,
    pub application_url: &'a str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GrabPayload {
    event_type: String,
    instance_name: String,
    application_url: String,
    movie: MoviePayload,
    remote_movie: RemoteMoviePayload,
    release: GrabReleasePayload,
    download_client: Option<String>,
    download_client_type: Option<String>,
    download_id: Option<String>,
    custom_format_info: CustomFormatInfoPayload,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadPayload {
    event_type: String,
    instance_name: String,
    application_url: String,
    movie: MoviePayload,
    remote_movie: RemoteMoviePayload,
    movie_file: FilePayload,
    is_upgrade: bool,
    download_client: Option<String>,
    download_client_type: Option<String>,
    download_id: Option<String>,
    deleted_files: Option<Vec<DeletedFilePayload>>,
    custom_format_info: CustomFormatInfoPayload,
    release: DownloadReleasePayload,
}

/// The `Grab` payload for a movie and the release that was sent.
pub fn grab_payload(
    movie: &MovieView,
    release: &ReleaseView,
    context: &RequestContext<'_>,
) -> serde_json::Value {
    let payload = GrabPayload {
        event_type: "Grab".to_owned(),
        instance_name: context.instance_name.to_owned(),
        application_url: context.application_url.to_owned(),
        movie: movie_payload(movie, context.tag_names),
        remote_movie: remote_movie_payload(movie),
        release: GrabReleasePayload {
            quality: quality(release.quality_id).name,
            quality_version: release.quality_version,
            release_group: release.release_group.clone(),
            release_title: release.release_title.clone(),
            indexer: release.indexer.clone(),
            size: release.size,
            custom_format_score: release.custom_format_score,
            custom_formats: release.custom_formats.clone(),
            languages: release.languages.clone(),
            indexer_flags: release.indexer_flags.clone(),
        },
        download_client: context.client.name.clone(),
        download_client_type: client_type(context.client.kind.as_deref()),
        download_id: context.client.client_download_id.clone(),
        custom_format_info: custom_format_info_payload(context.custom_format_info),
    };
    serde_json::to_value(payload).expect("a webhook payload serialises")
}

/// The `Download` payload for an import. An upgrade sends `is_upgrade: true`
/// with the replaced files; anything else sends `deleted_files: None`.
pub fn download_payload(
    movie: &MovieView,
    file: &FileView,
    release: &GrabbedReleaseView,
    is_upgrade: bool,
    deleted_files: Option<Vec<DeletedFileView>>,
    context: &RequestContext<'_>,
) -> serde_json::Value {
    let folder = folder_path(movie);
    let payload = DownloadPayload {
        event_type: "Download".to_owned(),
        instance_name: context.instance_name.to_owned(),
        application_url: context.application_url.to_owned(),
        movie: movie_payload(movie, context.tag_names),
        remote_movie: remote_movie_payload(movie),
        movie_file: file_payload(&folder, file),
        is_upgrade,
        download_client: context.client.name.clone(),
        download_client_type: client_type(context.client.kind.as_deref()),
        download_id: context.client.client_download_id.clone(),
        deleted_files: deleted_files.map(|files| files.iter().map(deleted_file_payload).collect()),
        custom_format_info: custom_format_info_payload(context.custom_format_info),
        release: DownloadReleasePayload {
            release_title: release.release_title.clone(),
            indexer: release.indexer.clone(),
            size: release.size,
            indexer_flags: release.indexer_flags.clone(),
        },
    };
    serde_json::to_value(payload).expect("a webhook payload serialises")
}

/// The `Test` payload: the `Grab` shape without the download-client and
/// custom-format keys, from the upstream `BuildTestPayload` constants.
pub fn test_payload(instance_name: &str, application_url: &str) -> serde_json::Value {
    #[derive(Debug, Clone, PartialEq, Serialize)]
    #[serde(rename_all = "camelCase")]
    struct TestPayload {
        event_type: String,
        instance_name: String,
        application_url: String,
        movie: MoviePayload,
        remote_movie: RemoteMoviePayload,
        release: GrabReleasePayload,
    }
    let movie = MoviePayload {
        id: 1,
        title: "Test Title".to_owned(),
        year: 1970,
        file_path: None,
        release_date: "1970-01-01".to_owned(),
        folder_path: String::new(),
        tmdb_id: 0,
        imdb_id: String::new(),
        overview: String::new(),
        genres: Vec::new(),
        images: Vec::new(),
        tags: vec!["test-tag".to_owned()],
        original_language: WebhookLanguage {
            id: 0,
            name: String::new(),
        },
    };
    let payload = TestPayload {
        event_type: "Test".to_owned(),
        instance_name: instance_name.to_owned(),
        application_url: application_url.to_owned(),
        movie,
        remote_movie: RemoteMoviePayload {
            tmdb_id: 1234,
            imdb_id: "5678".to_owned(),
            title: "Test Title".to_owned(),
            year: 1970,
        },
        release: GrabReleasePayload {
            quality: "Test Quality".to_owned(),
            quality_version: 1,
            release_group: "Test Group".to_owned(),
            release_title: "Test Title".to_owned(),
            indexer: "Test Indexer".to_owned(),
            size: 9_999_999,
            custom_format_score: 0,
            custom_formats: Vec::new(),
            languages: Vec::new(),
            indexer_flags: Vec::new(),
        },
    };
    serde_json::to_value(payload).expect("a webhook payload serialises")
}
