//! Runs catalog tools through the `/api/v1` router in process (ADR 0015).

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tools::{
    AddMovieInput, AddShowInput, ApplyTrashGuidesInput, CreateCustomFormatInput,
    CreateLanguageProfileInput, CreateQualityProfileInput, CreateTagInput, DeleteFileInput,
    DeleteMovieInput, DeleteShowInput, DenyRequestInput, DownloadEpisodeSubtitleInput,
    DownloadMovieSubtitleInput, EmptyInput, GetCustomFormatInput, GetHealthInput, GetIndexerInput,
    GetMovieInput, GetQualityProfileInput, GetSettingsInput, GetShowInput, GrabReleaseInput,
    IdInput, ListCustomFormatsInput, ListHistoryInput, ListIndexersInput,
    ListLanguageProfilesInput, ListMovieSubtitlesInput, ListMoviesInput, ListMyRequestsInput,
    ListQualityDefinitionsInput, ListQualityProfilesInput, ListQueueInput, ListRequestsInput,
    ListShowSubtitlesInput, ListShowsInput, ListTrashGuidesInput, LookupInput, MatchQueueItemInput,
    MonitoredTarget, RemoveQueueItemInput, RequestMediaInput, RequestTargetKind,
    RetryQueueItemInput, RunTaskInput, SearchEpisodeReleasesInput, SearchEpisodeSubtitlesInput,
    SearchMovieReleasesInput, SearchMovieSubtitlesInput, SearchSeasonReleasesInput,
    SetEpisodeMonitoredInput, SetMonitoredInput, SetSeasonMonitoredInput, SettingsSection,
    SubtitleKind, TestCustomFormatsInput, ToolDef, ToolError, ToolExecutor, UpdateCollectionInput,
    UpdateCustomFormatInput, UpdateDownloadClientInput, UpdateIndexerInput,
    UpdateLanguageProfileInput, UpdateNotificationInput, UpdateQualityDefinitionInput,
    UpdateQualityProfileInput, UpdateSettingsInput, UpdateSubtitleSettingsInput, UpdateTagInput,
    catalog,
};
use tower::ServiceExt;
use unseenarr_core::http::MAX_RESPONSE_BYTES;

use crate::AppState;
use crate::access::Caller;

const SETTINGS_SECTIONS: [SettingsSection; 16] = [
    SettingsSection::Search,
    SettingsSection::Downloads,
    SettingsSection::Import,
    SettingsSection::Naming,
    SettingsSection::Scoring,
    SettingsSection::Tasks,
    SettingsSection::Requests,
    SettingsSection::RecycleBin,
    SettingsSection::Retention,
    SettingsSection::Logs,
    SettingsSection::Backup,
    SettingsSection::NotificationsDelivery,
    SettingsSection::Auth,
    SettingsSection::Ai,
    SettingsSection::Tmdb,
    SettingsSection::Tvdb,
];

/// Every `/api/v1` route that backs `tool`, with `{id}` where the executor
/// fills in an argument. A tool with a target kind has one route per kind;
/// every route needs the same permission the tool declares.
#[must_use]
pub fn backing_routes(tool: &str) -> Vec<(Method, &'static str)> {
    match tool {
        "list_movies" => vec![(Method::GET, "/api/v1/movies")],
        "get_movie" => vec![(Method::GET, "/api/v1/movies/{id}")],
        "list_shows" => vec![(Method::GET, "/api/v1/shows")],
        "get_show" => vec![(Method::GET, "/api/v1/shows/{id}")],
        "list_queue" => vec![(Method::GET, "/api/v1/queue")],
        "list_history" => vec![(Method::GET, "/api/v1/history")],
        "list_indexers" => vec![(Method::GET, "/api/v1/indexers")],
        "get_indexer" => vec![(Method::GET, "/api/v1/indexers/{id}")],
        "list_requests" => vec![(Method::GET, "/api/v1/requests")],
        "list_my_requests" => vec![(Method::GET, "/api/v1/me/requests")],
        "list_language_profiles" => vec![(Method::GET, "/api/v1/language-profiles")],
        "list_movie_subtitles" => vec![(Method::GET, "/api/v1/movies/{id}/subtitles")],
        "list_show_subtitles" => vec![(Method::GET, "/api/v1/shows/{id}/subtitles")],
        "list_quality_profiles" => vec![(Method::GET, "/api/v1/quality-profiles")],
        "get_quality_profile" => vec![(Method::GET, "/api/v1/quality-profiles/{id}")],
        "list_custom_formats" => vec![(Method::GET, "/api/v1/custom-formats")],
        "get_custom_format" => vec![(Method::GET, "/api/v1/custom-formats/{id}")],
        "list_quality_definitions" => vec![(Method::GET, "/api/v1/quality-definitions")],
        "get_health" => vec![(Method::GET, "/api/v1/health")],
        "add_movie" => vec![(Method::POST, "/api/v1/movies")],
        "set_monitored" => vec![
            (Method::PATCH, "/api/v1/movies/{id}"),
            (Method::PATCH, "/api/v1/shows/{id}"),
        ],
        "request_media" => vec![(Method::POST, "/api/v1/requests")],
        "grab_release" => vec![(Method::POST, "/api/v1/releases/grab")],
        "remove_queue_item" => vec![(Method::DELETE, "/api/v1/queue/{id}")],
        "retry_queue_item" => vec![(Method::POST, "/api/v1/queue/{id}/retry")],
        "match_queue_item" => vec![(Method::POST, "/api/v1/queue/{id}/match")],
        "delete_movie" => vec![(Method::DELETE, "/api/v1/movies/{id}")],
        "delete_show" => vec![(Method::DELETE, "/api/v1/shows/{id}")],
        "delete_file" => vec![(Method::DELETE, "/api/v1/movies/{id}/files/{fid}")],
        "get_settings" => SETTINGS_SECTIONS
            .iter()
            .map(|section| (Method::GET, section.path()))
            .collect(),
        "update_settings" => SETTINGS_SECTIONS
            .iter()
            .map(|section| (Method::PUT, section.path()))
            .collect(),
        "get_subtitle_settings" => vec![(Method::GET, "/api/v1/settings/subtitles")],
        "update_subtitle_settings" => vec![(Method::PUT, "/api/v1/settings/subtitles")],
        "create_quality_profile" => vec![(Method::POST, "/api/v1/quality-profiles")],
        "update_quality_profile" => vec![(Method::PATCH, "/api/v1/quality-profiles/{id}")],
        "delete_quality_profile" => vec![(Method::DELETE, "/api/v1/quality-profiles/{id}")],
        "create_custom_format" => vec![(Method::POST, "/api/v1/custom-formats")],
        "update_custom_format" => vec![(Method::PATCH, "/api/v1/custom-formats/{id}")],
        "delete_custom_format" => vec![(Method::DELETE, "/api/v1/custom-formats/{id}")],
        "test_custom_formats" => vec![(Method::POST, "/api/v1/custom-formats/test")],
        "update_quality_definition" => vec![(
            Method::PATCH,
            "/api/v1/quality-definitions/{mediaKind}/{qualityId}",
        )],
        "create_language_profile" => vec![(Method::POST, "/api/v1/language-profiles")],
        "update_language_profile" => vec![(Method::PUT, "/api/v1/language-profiles/{id}")],
        "delete_language_profile" => vec![(Method::DELETE, "/api/v1/language-profiles/{id}")],
        "list_tags" => vec![(Method::GET, "/api/v1/tags")],
        "create_tag" => vec![(Method::POST, "/api/v1/tags")],
        "update_tag" => vec![(Method::PATCH, "/api/v1/tags/{id}")],
        "delete_tag" => vec![(Method::DELETE, "/api/v1/tags/{id}")],
        "list_trash_guides" => vec![(Method::GET, "/api/v1/trash-guides")],
        "preview_trash_guides" | "apply_trash_guides" => {
            vec![(Method::POST, "/api/v1/trash-guides/apply")]
        }
        "sync_trash_guides" => vec![(Method::POST, "/api/v1/trash-guides/sync")],
        "update_indexer" => vec![(Method::PATCH, "/api/v1/indexers/{id}")],
        "delete_indexer" => vec![(Method::DELETE, "/api/v1/indexers/{id}")],
        "list_download_clients" => vec![(Method::GET, "/api/v1/download-clients")],
        "update_download_client" => vec![(Method::PATCH, "/api/v1/download-clients/{id}")],
        "delete_download_client" => vec![(Method::DELETE, "/api/v1/download-clients/{id}")],
        "list_notifications" => vec![(Method::GET, "/api/v1/settings/notifications")],
        "update_notification" => vec![(Method::PATCH, "/api/v1/settings/notifications/{id}")],
        "delete_notification" => vec![(Method::DELETE, "/api/v1/settings/notifications/{id}")],
        "list_root_folders" => vec![(Method::GET, "/api/v1/root-folders")],
        "list_tasks" => vec![(Method::GET, "/api/v1/tasks")],
        "run_task" => vec![(Method::POST, "/api/v1/tasks/{name}/run")],
        "lookup_movies" => vec![(Method::GET, "/api/v1/movies/lookup")],
        "lookup_shows" => vec![(Method::GET, "/api/v1/shows/lookup")],
        "add_show" => vec![(Method::POST, "/api/v1/shows")],
        "search_movie_releases" => vec![(Method::GET, "/api/v1/movies/{id}/releases")],
        "search_episode_releases" => vec![(Method::GET, "/api/v1/episodes/{episode_id}/releases")],
        "search_season_releases" => vec![(
            Method::GET,
            "/api/v1/shows/{id}/seasons/{season_number}/releases",
        )],
        "search_movie_now" => vec![(Method::POST, "/api/v1/movies/{id}/search")],
        "search_show_now" => vec![(Method::POST, "/api/v1/shows/{id}/search")],
        "set_season_monitored" => {
            vec![(Method::PATCH, "/api/v1/shows/{id}/seasons/{season_number}")]
        }
        "set_episode_monitored" => {
            vec![(Method::PATCH, "/api/v1/shows/{id}/episodes/{episode_id}")]
        }
        "approve_request" => vec![(Method::POST, "/api/v1/requests/{id}/approve")],
        "deny_request" => vec![(Method::POST, "/api/v1/requests/{id}/deny")],
        "cancel_request" => vec![(Method::POST, "/api/v1/requests/{id}/cancel")],
        "list_blocklist" => vec![(Method::GET, "/api/v1/blocklist")],
        "remove_blocklist_item" => vec![(Method::DELETE, "/api/v1/blocklist/{id}")],
        "scan_movie_subtitles" => vec![(Method::POST, "/api/v1/movies/{id}/subtitles/scan")],
        "scan_show_subtitles" => vec![(Method::POST, "/api/v1/shows/{id}/subtitles/scan")],
        "search_movie_subtitles" => vec![(
            Method::GET,
            "/api/v1/movies/{id}/files/{fid}/subtitles/search",
        )],
        "search_episode_subtitles" => vec![(
            Method::GET,
            "/api/v1/shows/{id}/files/{fid}/subtitles/search",
        )],
        "download_movie_subtitle" => vec![(
            Method::POST,
            "/api/v1/movies/{id}/files/{fid}/subtitles/download",
        )],
        "download_episode_subtitle" => vec![(
            Method::POST,
            "/api/v1/shows/{id}/files/{fid}/subtitles/download",
        )],
        "list_collections" => vec![(Method::GET, "/api/v1/collections")],
        "update_collection" => vec![(Method::PATCH, "/api/v1/collections/{id}")],
        "list_libraries" => vec![(Method::GET, "/api/v1/libraries")],
        _ => Vec::new(),
    }
}

/// The first `/api/v1` route that backs `tool`, with `{id}` where the
/// executor fills in an argument.
#[must_use]
pub fn backing_route(tool: &str) -> Option<(Method, &'static str)> {
    backing_routes(tool).into_iter().next()
}

/// Runs tools on the API router with the caller attached.
#[derive(Clone)]
pub struct ApiToolExecutor {
    router: Router,
}

impl ApiToolExecutor {
    #[must_use]
    pub fn new(state: AppState) -> Self {
        let router = crate::routes().into_router(&state).with_state(state);
        Self { router }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        caller: &Caller,
        accept_degraded: bool,
        body: Option<Value>,
    ) -> Result<Value, ToolError> {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "unseenarr.internal");
        let body = match body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(
                    serde_json::to_vec(&value)
                        .map_err(|error| ToolError::Failed(error.to_string()))?,
                )
            }
            None => Body::empty(),
        };
        let mut request = builder
            .body(body)
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        request.extensions_mut().insert(caller.clone());
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .unwrap_or_else(|never| match never {});
        let status = response.status();
        let bytes = read_body(response.into_body(), MAX_RESPONSE_BYTES).await?;
        interpret_response(status, &bytes, accept_degraded)
    }
}

#[async_trait::async_trait]
impl ToolExecutor for ApiToolExecutor {
    type Caller = Caller;

    async fn execute(
        &self,
        name: &str,
        args: Value,
        caller: &Self::Caller,
    ) -> Result<Value, ToolError> {
        let tool = catalog()
            .get(name)
            .ok_or_else(|| ToolError::UnknownTool(name.to_owned()))?;
        if let Some(permission) = tool.permission
            && !caller.has(permission)
        {
            return Err(ToolError::Forbidden);
        }
        if tool.risk.requires_approval() {
            validate_arguments(name, &args)?;
        }
        let (method, template) =
            backing_route(name).ok_or_else(|| ToolError::UnknownTool(name.to_owned()))?;
        let original_args = args.clone();
        let (path, accept_degraded, body) = match name {
            "list_movies" => {
                let _: ListMoviesInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_movie" => {
                let input: GetMovieInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_shows" => {
                let _: ListShowsInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_show" => {
                let input: GetShowInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_queue" => {
                let _: ListQueueInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "list_history" => {
                let input: ListHistoryInput = parse_args(args)?;
                let mut params = Vec::new();
                if let Some(movie_id) = input.movie_id {
                    params.push(("movieId", movie_id.to_string()));
                }
                if let Some(show_id) = input.show_id {
                    params.push(("showId", show_id.to_string()));
                }
                if let Some(episode_id) = input.episode_id {
                    params.push(("episodeId", episode_id.to_string()));
                }
                if let Some(event) = input.event {
                    params.push(("event", event));
                }
                if let Some(page) = input.page {
                    params.push(("page", page.to_string()));
                }
                if let Some(page_size) = input.page_size {
                    params.push(("pageSize", page_size.to_string()));
                }
                (format!("{template}{}", query(params)), false, None)
            }
            "list_indexers" => {
                let _: ListIndexersInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_indexer" => {
                let input: GetIndexerInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_requests" => {
                let _: ListRequestsInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "list_my_requests" => {
                let _: ListMyRequestsInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "list_language_profiles" => {
                let _: ListLanguageProfilesInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "list_movie_subtitles" => {
                let input: ListMovieSubtitlesInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_show_subtitles" => {
                let input: ListShowSubtitlesInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_quality_profiles" => {
                let _: ListQualityProfilesInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_quality_profile" => {
                let input: GetQualityProfileInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_custom_formats" => {
                let _: ListCustomFormatsInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "get_custom_format" => {
                let input: GetCustomFormatInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_quality_definitions" => {
                let input: ListQualityDefinitionsInput = parse_args(args)?;
                let params = input
                    .media_kind
                    .map(|media_kind| vec![("mediaKind", media_kind)])
                    .unwrap_or_default();
                (format!("{template}{}", query(params)), false, None)
            }
            "get_health" => {
                let _: GetHealthInput = parse_args(args)?;
                (template.to_owned(), true, None)
            }
            "add_movie" => {
                let input: AddMovieInput = parse_args(args)?;
                let body = serde_json::json!({
                    "tmdbId": input.tmdb_id,
                    "rootFolderId": input.root_folder_id,
                    "qualityProfileIds": input.quality_profile_ids,
                    "monitored": input.monitored,
                    "minimumAvailability": input.minimum_availability.as_str(),
                    "tags": input.tags,
                    "searchOnAdd": input.search_on_add,
                });
                (template.to_owned(), false, Some(body))
            }
            "set_monitored" => {
                let input: SetMonitoredInput = parse_args(args)?;
                let template = match input.target {
                    MonitoredTarget::Movie => "/api/v1/movies/{id}",
                    MonitoredTarget::Show => "/api/v1/shows/{id}",
                };
                let path = template.replace("{id}", &input.id.to_string());
                let body = serde_json::json!({ "monitored": input.monitored });
                (path, false, Some(body))
            }
            "request_media" => {
                let input: RequestMediaInput = parse_args(args)?;
                let target_kind = match input.target_kind {
                    RequestTargetKind::Movie => "movie",
                    RequestTargetKind::Show => "show",
                };
                let mut body = serde_json::json!({
                    "targetKind": target_kind,
                    "rootFolderId": input.root_folder_id,
                });
                if let Some(tmdb_id) = input.tmdb_id {
                    body["tmdbId"] = serde_json::json!(tmdb_id);
                }
                if let Some(tvdb_id) = input.tvdb_id {
                    body["tvdbId"] = serde_json::json!(tvdb_id);
                }
                if let Some(quality_profile_id) = input.quality_profile_id {
                    body["qualityProfileId"] = serde_json::json!(quality_profile_id);
                }
                if let Some(message) = input.message {
                    body["message"] = serde_json::json!(message);
                }
                (template.to_owned(), false, Some(body))
            }
            "grab_release" => {
                let input: GrabReleaseInput = parse_args(args)?;
                let body = serde_json::json!({ "id": input.id });
                (template.to_owned(), false, Some(body))
            }
            "remove_queue_item" => {
                let input: RemoveQueueItemInput = parse_args(args)?;
                let params = vec![
                    ("removeFromClient", input.remove_from_client.to_string()),
                    ("blocklist", input.blocklist.to_string()),
                ];
                let path = format!(
                    "{}{}",
                    template.replace("{id}", &input.id.to_string()),
                    query(params)
                );
                (path, false, None)
            }
            "retry_queue_item" => {
                let input: RetryQueueItemInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "match_queue_item" => {
                let input: MatchQueueItemInput = parse_args(args)?;
                let body = serde_json::json!({ "movieId": input.movie_id });
                (
                    template.replace("{id}", &input.id.to_string()),
                    false,
                    Some(body),
                )
            }
            "delete_movie" => {
                let input: DeleteMovieInput = parse_args(args)?;
                let params = vec![
                    ("deleteFiles", input.delete_files.to_string()),
                    ("addImportExclusion", input.add_import_exclusion.to_string()),
                ];
                (
                    format!(
                        "{}{}",
                        template.replace("{id}", &input.id.to_string()),
                        query(params)
                    ),
                    false,
                    None,
                )
            }
            "delete_show" => {
                let input: DeleteShowInput = parse_args(args)?;
                let params = vec![
                    ("deleteFiles", input.delete_files.to_string()),
                    ("addImportExclusion", input.add_import_exclusion.to_string()),
                ];
                (
                    format!(
                        "{}{}",
                        template.replace("{id}", &input.id.to_string()),
                        query(params)
                    ),
                    false,
                    None,
                )
            }
            "delete_file" => {
                let input: DeleteFileInput = parse_args(args)?;
                let path = template
                    .replace("{id}", &input.movie_id.to_string())
                    .replace("{fid}", &input.file_id.to_string());
                (path, false, None)
            }
            "get_settings" => {
                let input: GetSettingsInput = parse_args(args)?;
                (input.section.path().to_owned(), false, None)
            }
            "update_settings" => {
                let input: UpdateSettingsInput = parse_args(args)?;
                let (section, body) = input.selected()?;
                (section.path().to_owned(), false, Some(body))
            }
            "get_subtitle_settings" => {
                let _: EmptyInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "update_subtitle_settings" => {
                let input: UpdateSubtitleSettingsInput = parse_args(args)?;
                (template.to_owned(), false, Some(to_json(&input)?))
            }
            "create_quality_profile" => {
                let input: CreateQualityProfileInput = parse_args(args)?;
                (template.to_owned(), false, Some(to_json(&input)?))
            }
            "update_quality_profile" => {
                let input: UpdateQualityProfileInput = parse_args(args)?;
                let path = template.replace("{id}", &input.id.to_string());
                (path, false, Some(input.body()?))
            }
            "delete_quality_profile" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "create_custom_format" => {
                let input: CreateCustomFormatInput = parse_args(args)?;
                (template.to_owned(), false, Some(to_json(&input)?))
            }
            "update_custom_format" => {
                let input: UpdateCustomFormatInput = parse_args(args)?;
                let path = template.replace("{id}", &input.id.to_string());
                (path, false, Some(input.body()?))
            }
            "delete_custom_format" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "test_custom_formats" => {
                let input: TestCustomFormatsInput = parse_args(args)?;
                (template.to_owned(), false, Some(to_json(&input)?))
            }
            "update_quality_definition" => {
                let input: UpdateQualityDefinitionInput = parse_args(args)?;
                let media_kind = checked_media_kind(input.media_kind.as_deref())?;
                let path = template
                    .replace("{mediaKind}", media_kind)
                    .replace("{qualityId}", &input.quality_id.to_string());
                (path, false, Some(input.body()?))
            }
            "create_language_profile" => {
                let input: CreateLanguageProfileInput = parse_args(args)?;
                (template.to_owned(), false, Some(to_json(&input)?))
            }
            "update_language_profile" => {
                let input: UpdateLanguageProfileInput = parse_args(args)?;
                let path = template.replace("{id}", &input.id.to_string());
                (path, false, Some(input.body()?))
            }
            "delete_language_profile" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_tags" => {
                let _: EmptyInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "create_tag" => {
                let input: CreateTagInput = parse_args(args)?;
                (template.to_owned(), false, Some(to_json(&input)?))
            }
            "update_tag" => {
                let input: UpdateTagInput = parse_args(args)?;
                let path = template.replace("{id}", &input.id.to_string());
                (path, false, Some(input.body()?))
            }
            "delete_tag" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_trash_guides" => {
                let input: ListTrashGuidesInput = parse_args(args)?;
                let _ = trash_limit(&input)?;
                (template.to_owned(), false, None)
            }
            "preview_trash_guides" => {
                let input: ApplyTrashGuidesInput = parse_args(args)?;
                (
                    template.to_owned(),
                    false,
                    Some(trash_apply_body(&input, true)?),
                )
            }
            "apply_trash_guides" => {
                let input: ApplyTrashGuidesInput = parse_args(args)?;
                (
                    template.to_owned(),
                    false,
                    Some(trash_apply_body(&input, false)?),
                )
            }
            "sync_trash_guides" => {
                let _: EmptyInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "update_indexer" => {
                let input: UpdateIndexerInput = parse_args(args)?;
                let path = template.replace("{id}", &input.id.to_string());
                (path, false, Some(input.body()?))
            }
            "delete_indexer" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_download_clients" => {
                let _: EmptyInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "update_download_client" => {
                let input: UpdateDownloadClientInput = parse_args(args)?;
                let path = template.replace("{id}", &input.id.to_string());
                (path, false, Some(input.body()?))
            }
            "delete_download_client" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_notifications" => {
                let _: EmptyInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "update_notification" => {
                let input: UpdateNotificationInput = parse_args(args)?;
                let path = template.replace("{id}", &input.id.to_string());
                (path, false, Some(input.body()?))
            }
            "delete_notification" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "list_root_folders" => {
                let _: EmptyInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "list_tasks" => {
                let _: EmptyInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "run_task" => {
                let input: RunTaskInput = parse_args(args)?;
                validate_task_name(&input.name)?;
                let path = template.replace("{name}", &encode_path_segment(&input.name));
                (path, false, None)
            }
            "lookup_movies" => {
                let input: LookupInput = parse_args(args)?;
                (
                    format!("{template}{}", query(vec![("term", input.term)])),
                    false,
                    None,
                )
            }
            "lookup_shows" => {
                let input: LookupInput = parse_args(args)?;
                (
                    format!("{template}{}", query(vec![("term", input.term)])),
                    false,
                    None,
                )
            }
            "add_show" => {
                let input: AddShowInput = parse_args(args)?;
                (template.to_owned(), false, Some(to_json(&input)?))
            }
            "search_movie_releases" => {
                let input: SearchMovieReleasesInput = parse_args(args)?;
                let params = input
                    .profile_id
                    .map(|profile_id| vec![("profileId", profile_id.to_string())])
                    .unwrap_or_default();
                (
                    format!(
                        "{}{}",
                        template.replace("{id}", &input.id.to_string()),
                        query(params)
                    ),
                    false,
                    None,
                )
            }
            "search_episode_releases" => {
                let input: SearchEpisodeReleasesInput = parse_args(args)?;
                let params = input
                    .profile_id
                    .map(|profile_id| vec![("profileId", profile_id.to_string())])
                    .unwrap_or_default();
                (
                    format!(
                        "{}{}",
                        template.replace("{episode_id}", &input.episode_id.to_string()),
                        query(params)
                    ),
                    false,
                    None,
                )
            }
            "search_season_releases" => {
                let input: SearchSeasonReleasesInput = parse_args(args)?;
                let params = input
                    .profile_id
                    .map(|profile_id| vec![("profileId", profile_id.to_string())])
                    .unwrap_or_default();
                let path = template
                    .replace("{id}", &input.show_id.to_string())
                    .replace("{season_number}", &input.season_number.to_string());
                (format!("{path}{}", query(params)), false, None)
            }
            "search_movie_now" | "search_show_now" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "set_season_monitored" => {
                let input: SetSeasonMonitoredInput = parse_args(args)?;
                let path = template
                    .replace("{id}", &input.show_id.to_string())
                    .replace("{season_number}", &input.season_number.to_string());
                (path, false, Some(json!({ "monitored": input.monitored })))
            }
            "set_episode_monitored" => {
                let input: SetEpisodeMonitoredInput = parse_args(args)?;
                let path = template
                    .replace("{id}", &input.show_id.to_string())
                    .replace("{episode_id}", &input.episode_id.to_string());
                (path, false, Some(json!({ "monitored": input.monitored })))
            }
            "approve_request" | "cancel_request" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "deny_request" => {
                let input: DenyRequestInput = parse_args(args)?;
                let mut body = serde_json::Map::new();
                if let Some(reason) = input.reason {
                    body.insert("reason".to_owned(), Value::String(reason));
                }
                (
                    template.replace("{id}", &input.id.to_string()),
                    false,
                    Some(Value::Object(body)),
                )
            }
            "list_blocklist" | "list_collections" | "list_libraries" => {
                let _: EmptyInput = parse_args(args)?;
                (template.to_owned(), false, None)
            }
            "remove_blocklist_item" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "scan_movie_subtitles" | "scan_show_subtitles" => {
                let input: IdInput = parse_args(args)?;
                (template.replace("{id}", &input.id.to_string()), false, None)
            }
            "search_movie_subtitles" => {
                let input: SearchMovieSubtitlesInput = parse_args(args)?;
                let params = subtitle_search_query(&input.language, input.kind);
                let path = template
                    .replace("{id}", &input.movie_id.to_string())
                    .replace("{fid}", &input.file_id.to_string());
                (format!("{path}{}", query(params)), false, None)
            }
            "search_episode_subtitles" => {
                let input: SearchEpisodeSubtitlesInput = parse_args(args)?;
                let params = subtitle_search_query(&input.language, input.kind);
                let path = template
                    .replace("{id}", &input.show_id.to_string())
                    .replace("{fid}", &input.file_id.to_string());
                (format!("{path}{}", query(params)), false, None)
            }
            "download_movie_subtitle" => {
                let input: DownloadMovieSubtitleInput = parse_args(args)?;
                let path = template
                    .replace("{id}", &input.movie_id.to_string())
                    .replace("{fid}", &input.file_id.to_string());
                (
                    path,
                    false,
                    Some(json!({
                        "providerId": input.provider_id,
                        "language": input.language,
                        "kind": subtitle_kind_name(input.kind),
                    })),
                )
            }
            "download_episode_subtitle" => {
                let input: DownloadEpisodeSubtitleInput = parse_args(args)?;
                let path = template
                    .replace("{id}", &input.show_id.to_string())
                    .replace("{fid}", &input.file_id.to_string());
                (
                    path,
                    false,
                    Some(json!({
                        "providerId": input.provider_id,
                        "language": input.language,
                        "kind": subtitle_kind_name(input.kind),
                    })),
                )
            }
            "update_collection" => {
                let input: UpdateCollectionInput = parse_args(args)?;
                let path = template.replace("{id}", &input.id.to_string());
                (path, false, Some(input.body()?))
            }
            _ => return Err(ToolError::UnknownTool(name.to_owned())),
        };
        let value = self
            .request(method, &path, caller, accept_degraded, body)
            .await?;
        shape_result(name, value, &original_args)
    }
}

/// The tools `caller` may use.
#[must_use]
pub fn catalog_for(caller: &Caller) -> Vec<ToolDef> {
    catalog().visible_to(caller.permissions())
}

/// Checks the typed arguments of a mutating or destructive tool before an
/// approval is stored, so a malformed call fails at once instead of waiting
/// for a person.
pub fn validate_arguments(name: &str, args: &Value) -> Result<(), ToolError> {
    match name {
        "add_movie" => {
            let input = parse_stored::<AddMovieInput>(args)?;
            if input.quality_profile_ids.is_empty() {
                return Err(ToolError::InvalidArguments(
                    "qualityProfileIds must hold at least one quality profile".to_owned(),
                ));
            }
            Ok(())
        }
        "set_monitored" => parse_stored::<SetMonitoredInput>(args).map(|_| ()),
        "request_media" => {
            let input = parse_stored::<RequestMediaInput>(args)?;
            match input.target_kind {
                RequestTargetKind::Movie => {
                    if input.tmdb_id.is_none() {
                        return Err(ToolError::InvalidArguments(
                            "tmdbId is required for a movie request".to_owned(),
                        ));
                    }
                    if input.tvdb_id.is_some() {
                        return Err(ToolError::InvalidArguments(
                            "tvdbId must be absent for a movie request".to_owned(),
                        ));
                    }
                }
                RequestTargetKind::Show => {
                    if input.tmdb_id.is_none() && input.tvdb_id.is_none() {
                        return Err(ToolError::InvalidArguments(
                            "one of tmdbId or tvdbId is required for a show request".to_owned(),
                        ));
                    }
                }
            }
            Ok(())
        }
        "grab_release" => parse_stored::<GrabReleaseInput>(args).map(|_| ()),
        "remove_queue_item" => parse_stored::<RemoveQueueItemInput>(args).map(|_| ()),
        "retry_queue_item" => parse_stored::<RetryQueueItemInput>(args).map(|_| ()),
        "match_queue_item" => parse_stored::<MatchQueueItemInput>(args).map(|_| ()),
        "delete_movie" => parse_stored::<DeleteMovieInput>(args).map(|_| ()),
        "delete_show" => parse_stored::<DeleteShowInput>(args).map(|_| ()),
        "delete_file" => parse_stored::<DeleteFileInput>(args).map(|_| ()),
        "update_settings" => {
            let input = parse_stored::<UpdateSettingsInput>(args)?;
            input.selected().map(|_| ())
        }
        "update_subtitle_settings" => {
            let input = parse_stored::<UpdateSubtitleSettingsInput>(args)?;
            require_update_change(&input, &[])
        }
        "create_quality_profile" => parse_stored::<CreateQualityProfileInput>(args).map(|_| ()),
        "update_quality_profile" => {
            let input = parse_stored::<UpdateQualityProfileInput>(args)?;
            require_update_change(&input, &["id"])
        }
        "delete_quality_profile" => parse_stored::<IdInput>(args).map(|_| ()),
        "create_custom_format" => parse_stored::<CreateCustomFormatInput>(args).map(|_| ()),
        "update_custom_format" => {
            let input = parse_stored::<UpdateCustomFormatInput>(args)?;
            require_update_change(&input, &["id"])
        }
        "delete_custom_format" => parse_stored::<IdInput>(args).map(|_| ()),
        "update_quality_definition" => {
            let input = parse_stored::<UpdateQualityDefinitionInput>(args)?;
            checked_media_kind(input.media_kind.as_deref())?;
            require_update_change(&input, &["qualityId", "mediaKind"])
        }
        "create_language_profile" => parse_stored::<CreateLanguageProfileInput>(args).map(|_| ()),
        "update_language_profile" => {
            let input = parse_stored::<UpdateLanguageProfileInput>(args)?;
            require_update_change(&input, &["id"])
        }
        "delete_language_profile" => parse_stored::<IdInput>(args).map(|_| ()),
        "create_tag" => parse_stored::<CreateTagInput>(args).map(|_| ()),
        "update_tag" => {
            let input = parse_stored::<UpdateTagInput>(args)?;
            require_update_change(&input, &["id"])
        }
        "delete_tag" => parse_stored::<IdInput>(args).map(|_| ()),
        "apply_trash_guides" => {
            let input = parse_stored::<ApplyTrashGuidesInput>(args)?;
            if input.items.is_empty() {
                return Err(ToolError::InvalidArguments(
                    "items must hold at least one guide item".to_owned(),
                ));
            }
            Ok(())
        }
        "sync_trash_guides" => parse_stored::<EmptyInput>(args).map(|_| ()),
        "update_indexer" => {
            let input = parse_stored::<UpdateIndexerInput>(args)?;
            require_update_change(&input, &["id"])
        }
        "delete_indexer" => parse_stored::<IdInput>(args).map(|_| ()),
        "update_download_client" => {
            let input = parse_stored::<UpdateDownloadClientInput>(args)?;
            require_update_change(&input, &["id"])
        }
        "delete_download_client" => parse_stored::<IdInput>(args).map(|_| ()),
        "update_notification" => {
            let input = parse_stored::<UpdateNotificationInput>(args)?;
            require_update_change(&input, &["id"])
        }
        "delete_notification" => parse_stored::<IdInput>(args).map(|_| ()),
        "run_task" => {
            let input = parse_stored::<RunTaskInput>(args)?;
            validate_task_name(&input.name)
        }
        "add_show" => {
            let input = parse_stored::<AddShowInput>(args)?;
            if input.tmdb_id.is_none() && input.tvdb_id.is_none() {
                return Err(ToolError::InvalidArguments(
                    "one of tmdbId or tvdbId is required".to_owned(),
                ));
            }
            if let Some(series_type) = &input.series_type
                && !matches!(series_type.as_str(), "standard" | "daily" | "anime")
            {
                return Err(ToolError::InvalidArguments(
                    "seriesType must be `standard`, `daily` or `anime`".to_owned(),
                ));
            }
            if !matches!(input.monitor_new_items.as_str(), "all" | "none") {
                return Err(ToolError::InvalidArguments(
                    "monitorNewItems must be `all` or `none`".to_owned(),
                ));
            }
            if !matches!(
                input.monitor_option.as_str(),
                "all" | "future" | "missing" | "none"
            ) {
                return Err(ToolError::InvalidArguments(
                    "monitorOption must be `all`, `future`, `missing` or `none`".to_owned(),
                ));
            }
            Ok(())
        }
        "search_movie_now"
        | "search_show_now"
        | "approve_request"
        | "cancel_request"
        | "remove_blocklist_item"
        | "scan_movie_subtitles"
        | "scan_show_subtitles" => parse_stored::<IdInput>(args).map(|_| ()),
        "set_season_monitored" => parse_stored::<SetSeasonMonitoredInput>(args).map(|_| ()),
        "set_episode_monitored" => parse_stored::<SetEpisodeMonitoredInput>(args).map(|_| ()),
        "deny_request" => parse_stored::<DenyRequestInput>(args).map(|_| ()),
        "download_movie_subtitle" => {
            let input = parse_stored::<DownloadMovieSubtitleInput>(args)?;
            validate_subtitle_download(input.provider_id.trim(), input.language.trim())
        }
        "download_episode_subtitle" => {
            let input = parse_stored::<DownloadEpisodeSubtitleInput>(args)?;
            validate_subtitle_download(input.provider_id.trim(), input.language.trim())
        }
        "update_collection" => {
            let input = parse_stored::<UpdateCollectionInput>(args)?;
            require_update_change(&input, &["id"])
        }
        _ => Err(ToolError::UnknownTool(name.to_owned())),
    }
}

fn validate_subtitle_download(provider_id: &str, language: &str) -> Result<(), ToolError> {
    if provider_id.is_empty() {
        return Err(ToolError::InvalidArguments(
            "providerId must not be empty".to_owned(),
        ));
    }
    if language.is_empty() {
        return Err(ToolError::InvalidArguments(
            "language must not be empty".to_owned(),
        ));
    }
    Ok(())
}

fn to_json<T: serde::Serialize>(value: &T) -> Result<Value, ToolError> {
    serde_json::to_value(value).map_err(|error| ToolError::Failed(error.to_string()))
}

/// The media kind goes into the route path, so only the two known values pass.
fn checked_media_kind(media_kind: Option<&str>) -> Result<&str, ToolError> {
    match media_kind.unwrap_or("movie") {
        kind @ ("movie" | "show") => Ok(kind),
        _ => Err(ToolError::InvalidArguments(
            "mediaKind must be `movie` or `show`".to_owned(),
        )),
    }
}

fn validate_task_name(name: &str) -> Result<(), ToolError> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('?')
        || name.contains('#')
        || name.contains('%')
        || name.contains("..")
    {
        return Err(ToolError::InvalidArguments(
            "task name must not be empty or contain `/`, `?`, `#`, `%` or `..`".to_owned(),
        ));
    }
    Ok(())
}

fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn trash_limit(input: &ListTrashGuidesInput) -> Result<u64, ToolError> {
    let limit = input.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(ToolError::InvalidArguments(
            "limit must be between 1 and 100".to_owned(),
        ));
    }
    Ok(limit)
}

fn trash_apply_body(input: &ApplyTrashGuidesInput, dry_run: bool) -> Result<Value, ToolError> {
    let mut body = to_json(input)?;
    let Some(map) = body.as_object_mut() else {
        return Err(ToolError::Failed(
            "the trash apply body is not an object".to_owned(),
        ));
    };
    map.insert("dryRun".to_owned(), Value::Bool(dry_run));
    Ok(body)
}

fn shape_result(name: &str, mut value: Value, args: &Value) -> Result<Value, ToolError> {
    match name {
        "list_trash_guides" => {
            let input: ListTrashGuidesInput = parse_args(args.clone())?;
            trash_list(&value, &input).ok_or_else(|| {
                ToolError::Failed("the trash guide response has no items".to_owned())
            })
        }
        "get_settings"
        | "update_settings"
        | "get_subtitle_settings"
        | "update_subtitle_settings" => {
            strip_keys(
                &mut value,
                &[
                    "path",
                    "filesystemWarning",
                    "apiKey",
                    "username",
                    "password",
                    "url",
                ],
            );
            Ok(value)
        }
        "list_indexers" | "get_indexer" | "update_indexer" => {
            strip_keys(&mut value, &["url", "apiKey"]);
            Ok(value)
        }
        "list_download_clients" | "update_download_client" => {
            strip_keys(
                &mut value,
                &[
                    "url",
                    "username",
                    "password",
                    "apiKey",
                    "remotePath",
                    "localPath",
                ],
            );
            Ok(value)
        }
        "list_notifications" | "update_notification" => {
            strip_keys(&mut value, &["url"]);
            Ok(value)
        }
        "list_root_folders" => Ok(compact_root_folders(value)),
        "list_tasks" | "run_task" => {
            strip_keys(&mut value, &["lastError"]);
            Ok(value)
        }
        _ => Ok(value),
    }
}

fn strip_keys(value: &mut Value, keys: &[&str]) {
    match value {
        Value::Object(map) => {
            for key in keys {
                map.remove(*key);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_keys(item, keys);
            }
        }
        _ => {}
    }
}

fn compact_root_folders(value: Value) -> Value {
    let Value::Array(folders) = value else {
        return value;
    };
    Value::Array(
        folders
            .into_iter()
            .map(|folder| {
                let name = folder
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(|path| std::path::Path::new(path).file_name())
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                json!({
                    "id": folder.get("id").cloned().unwrap_or(Value::Null),
                    "mediaKind": folder.get("mediaKind").cloned().unwrap_or(Value::Null),
                    "libraryId": folder.get("libraryId").cloned().unwrap_or(Value::Null),
                    "name": name,
                })
            })
            .collect(),
    )
}

fn trash_field_matches(item: &Value, field: &str, wanted: Option<&str>) -> bool {
    match wanted {
        None => true,
        Some(wanted) => item
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|value| value == wanted),
    }
}

fn trash_list(value: &Value, input: &ListTrashGuidesInput) -> Option<Value> {
    let limit = trash_limit(input).ok()?;
    let items = value.get("items").and_then(Value::as_array)?;
    let query = input.query.as_ref().map(|query| query.to_lowercase());
    let mut total = 0usize;
    let mut kept = Vec::new();
    for item in items {
        if !trash_field_matches(item, "kind", input.kind.map(|kind| kind.as_str()))
            || !trash_field_matches(
                item,
                "mediaKind",
                input.media_kind.map(|kind| kind.as_str()),
            )
            || !trash_field_matches(item, "state", input.state.map(|state| state.as_str()))
        {
            continue;
        }
        if let Some(query) = &query {
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            if !name.contains(query) {
                continue;
            }
        }
        total += 1;
        if kept.len() >= usize::try_from(limit).unwrap_or(usize::MAX) {
            continue;
        }
        kept.push(json!({
            "trashId": item.get("trashId").cloned().unwrap_or(Value::Null),
            "name": item.get("name").cloned().unwrap_or(Value::Null),
            "kind": item.get("kind").cloned().unwrap_or(Value::Null),
            "mediaKind": item.get("mediaKind").cloned().unwrap_or(Value::Null),
            "state": item.get("state").cloned().unwrap_or(Value::Null),
            "keepInSync": item.get("keepInSync").cloned().unwrap_or(Value::Null),
        }));
    }
    Some(json!({ "items": kept, "total": total }))
}

fn parse_stored<T: DeserializeOwned>(args: &Value) -> Result<T, ToolError> {
    serde_json::from_value::<T>(args.clone())
        .map_err(|error| ToolError::InvalidArguments(error.to_string()))
}

fn require_update_change<T: serde::Serialize>(
    input: &T,
    identifiers: &[&str],
) -> Result<(), ToolError> {
    let mut value =
        serde_json::to_value(input).map_err(|error| ToolError::Failed(error.to_string()))?;
    if let Some(fields) = value.as_object_mut() {
        for identifier in identifiers {
            fields.remove(*identifier);
        }
    }
    if value.as_object().is_none_or(|fields| fields.is_empty()) {
        return Err(ToolError::InvalidArguments(
            "must set at least one field to change".to_owned(),
        ));
    }
    Ok(())
}

fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|error| ToolError::InvalidArguments(error.to_string()))
}

fn query(params: Vec<(&str, String)>) -> String {
    if params.is_empty() {
        return String::new();
    }
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        serializer.append_pair(key, &value);
    }
    format!("?{}", serializer.finish())
}

fn subtitle_kind_name(kind: SubtitleKind) -> &'static str {
    match kind {
        SubtitleKind::Normal => "normal",
        SubtitleKind::Hi => "hi",
        SubtitleKind::Forced => "forced",
    }
}

fn subtitle_search_query(
    language: &Option<String>,
    kind: Option<SubtitleKind>,
) -> Vec<(&'static str, String)> {
    let mut params = Vec::new();
    if let Some(language) = language {
        params.push(("language", language.clone()));
    }
    if let Some(kind) = kind {
        params.push(("kind", subtitle_kind_name(kind).to_owned()));
    }
    params
}

async fn read_body(body: Body, limit: usize) -> Result<Bytes, ToolError> {
    to_bytes(body, limit)
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))
}

#[derive(Deserialize)]
struct ProblemBody {
    code: String,
    #[serde(default)]
    title: String,
    detail: Option<String>,
}

fn interpret_response(
    status: StatusCode,
    bytes: &[u8],
    accept_degraded: bool,
) -> Result<Value, ToolError> {
    if status.is_success() {
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        return serde_json::from_slice(bytes).map_err(|error| ToolError::Failed(error.to_string()));
    }
    if accept_degraded && status == StatusCode::SERVICE_UNAVAILABLE {
        return serde_json::from_slice(bytes).map_err(|error| ToolError::Failed(error.to_string()));
    }
    match status {
        StatusCode::FORBIDDEN => Err(forbidden_error(bytes)),
        StatusCode::NOT_FOUND => Err(ToolError::NotFound),
        other => Err(ToolError::Failed(format!(
            "{} {}: {}",
            other.as_u16(),
            other.canonical_reason().unwrap_or("request failed"),
            String::from_utf8_lossy(bytes)
        ))),
    }
}

fn forbidden_error(bytes: &[u8]) -> ToolError {
    let Ok(problem) = serde_json::from_slice::<ProblemBody>(bytes) else {
        return ToolError::Forbidden;
    };
    if problem.code == "forbidden" {
        return ToolError::Forbidden;
    }
    let detail = problem.detail.unwrap_or(problem.title);
    ToolError::Failed(format!("{}: {detail}", problem.code))
}

#[cfg(test)]
mod tests {
    use super::*;
    use unseenarr_core::permission::EffectivePermissions;

    #[tokio::test]
    async fn execute_checks_the_caller_permission_before_the_router() {
        let executor = ApiToolExecutor {
            router: Router::new(),
        };
        let caller = Caller::new(
            "user-1",
            EffectivePermissions::new(false, ["queue:read"]),
            None,
            None,
        );
        assert_eq!(
            executor
                .execute("list_movies", serde_json::json!({}), &caller)
                .await,
            Err(ToolError::Forbidden)
        );
        assert_eq!(
            executor
                .execute("get_movie", serde_json::json!({ "id": 1 }), &caller)
                .await,
            Err(ToolError::Forbidden)
        );
    }

    #[tokio::test]
    async fn a_body_over_the_limit_fails() {
        let result = read_body(Body::from(vec![b'x'; 32]), 16).await;
        assert!(matches!(result, Err(ToolError::Failed(_))));
    }

    #[test]
    fn a_quality_definition_media_kind_cannot_change_the_route_path() {
        for kind in ["show/5?x=", "movie/7#", "../custom-formats", ""] {
            assert!(
                matches!(
                    validate_arguments(
                        "update_quality_definition",
                        &json!({ "qualityId": 7, "mediaKind": kind, "minSize": 1.0 }),
                    ),
                    Err(ToolError::InvalidArguments(_))
                ),
                "{kind}"
            );
        }
        assert_eq!(checked_media_kind(None), Ok("movie"));
        assert_eq!(checked_media_kind(Some("show")), Ok("show"));
    }

    #[test]
    fn a_plain_permission_403_is_forbidden() {
        let body = serde_json::json!({
            "type": "https://unseenarr.invalid/problems/forbidden",
            "title": "Permission denied",
            "status": 403,
            "code": "forbidden",
            "detail": "missing permission `library:read`"
        });
        assert_eq!(
            interpret_response(StatusCode::FORBIDDEN, body.to_string().as_bytes(), false),
            Err(ToolError::Forbidden)
        );
    }

    #[test]
    fn another_403_carries_the_problem_code_and_detail() {
        let body = serde_json::json!({
            "type": "https://unseenarr.invalid/problems/two_factor_required",
            "title": "Two-factor authentication is required",
            "status": 403,
            "code": "two_factor_required",
            "detail": "set up an authenticator app or a passkey, then try again"
        });
        let error = interpret_response(StatusCode::FORBIDDEN, body.to_string().as_bytes(), false)
            .unwrap_err();
        match error {
            ToolError::Failed(message) => {
                assert!(message.contains("two_factor_required"), "{message}");
                assert!(message.contains("set up an authenticator app"), "{message}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_success_body_is_null() {
        assert_eq!(
            interpret_response(StatusCode::NO_CONTENT, b"", false),
            Ok(Value::Null)
        );
    }

    #[test]
    fn validate_arguments_rejects_bad_add_movie_input_and_unknown_tools() {
        let empty_profiles = serde_json::json!({
            "tmdbId": 603,
            "rootFolderId": 1,
            "qualityProfileIds": [],
        });
        assert!(matches!(
            validate_arguments("add_movie", &empty_profiles),
            Err(ToolError::InvalidArguments(message))
                if message.contains("qualityProfileIds")
        ));
        let bad_availability = serde_json::json!({
            "tmdbId": 603,
            "rootFolderId": 1,
            "qualityProfileIds": [2],
            "minimumAvailability": "never",
        });
        assert!(matches!(
            validate_arguments("add_movie", &bad_availability),
            Err(ToolError::InvalidArguments(_))
        ));
        assert!(
            validate_arguments(
                "add_movie",
                &serde_json::json!({
                    "tmdbId": 603,
                    "rootFolderId": 1,
                    "qualityProfileIds": [2],
                    "minimumAvailability": "inCinemas",
                })
            )
            .is_ok()
        );
        assert_eq!(
            validate_arguments("no_such_tool", &serde_json::json!({})),
            Err(ToolError::UnknownTool("no_such_tool".to_owned()))
        );
        assert!(validate_arguments("remove_queue_item", &serde_json::json!({ "id": 1 })).is_ok());
        assert!(validate_arguments("delete_movie", &serde_json::json!({ "id": 1 })).is_ok());
        assert!(validate_arguments("delete_show", &serde_json::json!({ "id": 1 })).is_ok());
        assert!(
            validate_arguments(
                "delete_file",
                &serde_json::json!({ "movieId": 1, "fileId": 2 })
            )
            .is_ok()
        );
        assert!(
            validate_arguments(
                "delete_movie",
                &serde_json::json!({ "id": 1, "confirm": true })
            )
            .is_err()
        );
        assert!(
            validate_arguments(
                "request_media",
                &serde_json::json!({
                    "targetKind": "movie",
                    "rootFolderId": 1
                })
            )
            .is_err()
        );
        assert!(
            validate_arguments(
                "request_media",
                &serde_json::json!({
                    "targetKind": "movie",
                    "tmdbId": 603,
                    "rootFolderId": 1
                })
            )
            .is_ok()
        );
    }

    #[test]
    fn a_degraded_health_report_is_only_accepted_for_health() {
        let body = serde_json::json!({ "status": "error", "database": "error" });
        let bytes = body.to_string();
        let bytes = bytes.as_bytes();
        assert_eq!(
            interpret_response(StatusCode::SERVICE_UNAVAILABLE, bytes, true),
            Ok(body.clone())
        );
        assert!(matches!(
            interpret_response(StatusCode::SERVICE_UNAVAILABLE, bytes, false),
            Err(ToolError::Failed(_))
        ));
    }
}
