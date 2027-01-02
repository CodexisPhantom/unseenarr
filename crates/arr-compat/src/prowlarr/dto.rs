use serde::{Deserialize, Serialize};

use crate::{default_true, null_as_default, null_as_true};

/// The Prowlarr v1 `system/status` resource. The import client reads the
/// app, instance and version, and the compatibility route fills the rest
/// from the process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SystemResource {
    #[serde(deserialize_with = "null_as_default")]
    pub app_name: String,
    #[serde(deserialize_with = "null_as_default")]
    pub instance_name: String,
    #[serde(deserialize_with = "null_as_default")]
    pub version: String,
    #[serde(deserialize_with = "null_as_default")]
    pub build_time: String,
    pub is_debug: bool,
    pub is_production: bool,
    pub is_admin: bool,
    pub is_user_interactive: bool,
    #[serde(deserialize_with = "null_as_default")]
    pub startup_path: String,
    #[serde(deserialize_with = "null_as_default")]
    pub app_data: String,
    #[serde(deserialize_with = "null_as_default")]
    pub os_name: String,
    #[serde(deserialize_with = "null_as_default")]
    pub os_version: String,
    pub is_net_core: bool,
    pub is_linux: bool,
    pub is_osx: bool,
    pub is_windows: bool,
    pub is_docker: bool,
    pub mode: String,
    #[serde(deserialize_with = "null_as_default")]
    pub branch: String,
    pub database_type: String,
    #[serde(deserialize_with = "null_as_default")]
    pub database_version: String,
    pub authentication: String,
    pub migration_version: i32,
    #[serde(deserialize_with = "null_as_default")]
    pub url_base: String,
    #[serde(deserialize_with = "null_as_default")]
    pub runtime_version: String,
    #[serde(deserialize_with = "null_as_default")]
    pub runtime_name: String,
    #[serde(deserialize_with = "null_as_default")]
    pub start_time: String,
    #[serde(deserialize_with = "null_as_default")]
    pub package_version: String,
    #[serde(deserialize_with = "null_as_default")]
    pub package_author: String,
    pub package_update_mechanism: String,
    #[serde(deserialize_with = "null_as_default")]
    pub package_update_mechanism_message: String,
}

impl Default for SystemResource {
    fn default() -> Self {
        Self {
            app_name: "Prowlarr".to_owned(),
            instance_name: "Prowlarr".to_owned(),
            version: super::PROWLARR_VERSION.to_owned(),
            build_time: "0001-01-01T00:00:00Z".to_owned(),
            is_debug: false,
            is_production: true,
            is_admin: false,
            is_user_interactive: false,
            startup_path: String::new(),
            app_data: String::new(),
            os_name: String::new(),
            os_version: String::new(),
            is_net_core: true,
            is_linux: true,
            is_osx: false,
            is_windows: false,
            is_docker: true,
            mode: "console".to_owned(),
            branch: "master".to_owned(),
            database_type: "sqLite".to_owned(),
            database_version: String::new(),
            authentication: "forms".to_owned(),
            migration_version: 0,
            url_base: super::URL_BASE.to_owned(),
            runtime_version: String::new(),
            runtime_name: ".NET".to_owned(),
            start_time: "0001-01-01T00:00:00Z".to_owned(),
            package_version: super::PROWLARR_VERSION.to_owned(),
            package_author: "Unseenarr".to_owned(),
            package_update_mechanism: "docker".to_owned(),
            package_update_mechanism_message: String::new(),
        }
    }
}

/// One named setting of a Prowlarr indexer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Field {
    pub order: i32,
    #[serde(deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(deserialize_with = "null_as_default")]
    pub label: String,
    #[serde(deserialize_with = "null_as_default")]
    pub unit: String,
    #[serde(deserialize_with = "null_as_default")]
    pub help_text: String,
    #[serde(deserialize_with = "null_as_default")]
    pub help_text_warning: String,
    #[serde(deserialize_with = "null_as_default")]
    pub help_link: String,
    pub value: Option<serde_json::Value>,
    #[serde(rename = "type", deserialize_with = "null_as_default")]
    pub kind: String,
    pub advanced: bool,
    pub select_options: Option<Vec<serde_json::Value>>,
    #[serde(deserialize_with = "null_as_default")]
    pub select_options_provider_action: String,
    #[serde(deserialize_with = "null_as_default")]
    pub section: String,
    #[serde(deserialize_with = "null_as_default")]
    pub hidden: String,
    pub privacy: String,
    #[serde(deserialize_with = "null_as_default")]
    pub placeholder: String,
    pub is_float: bool,
}

impl Default for Field {
    fn default() -> Self {
        Self {
            order: 0,
            name: String::new(),
            label: String::new(),
            unit: String::new(),
            help_text: String::new(),
            help_text_warning: String::new(),
            help_link: String::new(),
            value: None,
            kind: String::new(),
            advanced: false,
            select_options: None,
            select_options_provider_action: String::new(),
            section: String::new(),
            hidden: String::new(),
            privacy: "normal".to_owned(),
            placeholder: String::new(),
            is_float: false,
        }
    }
}

/// One category node of Prowlarr's `IndexerCategory`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IndexerCategory {
    pub id: i32,
    #[serde(deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(deserialize_with = "null_as_default")]
    pub description: String,
    pub sub_categories: Option<Vec<IndexerCategory>>,
}

/// A message attached to a provider resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderMessage {
    #[serde(deserialize_with = "null_as_default")]
    pub message: String,
    #[serde(rename = "type")]
    pub kind: String,
}

impl Default for ProviderMessage {
    fn default() -> Self {
        Self {
            message: String::new(),
            kind: "info".to_owned(),
        }
    }
}

/// The capabilities Prowlarr reports on an indexer resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IndexerCapabilityResource {
    pub id: i32,
    pub limits_max: Option<i32>,
    pub limits_default: Option<i32>,
    pub categories: Vec<IndexerCategory>,
    pub supports_raw_search: bool,
    pub search_params: Vec<String>,
    pub tv_search_params: Vec<String>,
    pub movie_search_params: Vec<String>,
    pub music_search_params: Vec<String>,
    pub book_search_params: Vec<String>,
}

impl Default for IndexerCapabilityResource {
    fn default() -> Self {
        Self {
            id: 0,
            limits_max: None,
            limits_default: None,
            categories: Vec::new(),
            supports_raw_search: true,
            search_params: vec!["q".to_owned()],
            tv_search_params: vec![
                "q".to_owned(),
                "season".to_owned(),
                "ep".to_owned(),
                "imdbId".to_owned(),
                "tvdbId".to_owned(),
                "tmdbId".to_owned(),
            ],
            movie_search_params: vec![
                "q".to_owned(),
                "imdbId".to_owned(),
                "tmdbId".to_owned(),
                "year".to_owned(),
            ],
            music_search_params: vec![
                "q".to_owned(),
                "artist".to_owned(),
                "album".to_owned(),
                "track".to_owned(),
            ],
            book_search_params: vec![
                "q".to_owned(),
                "title".to_owned(),
                "author".to_owned(),
                "year".to_owned(),
            ],
        }
    }
}

/// A Prowlarr v1 indexer resource.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IndexerResource {
    pub id: i32,
    pub name: String,
    pub fields: Vec<Field>,
    pub implementation: String,
    pub implementation_name: String,
    pub config_contract: String,
    pub info_link: String,
    pub message: Option<ProviderMessage>,
    pub tags: Vec<i32>,
    pub presets: Vec<IndexerResource>,
    pub indexer_urls: Vec<String>,
    pub legacy_urls: Vec<String>,
    pub definition_name: String,
    pub description: String,
    pub language: String,
    pub encoding: String,
    pub enable: bool,
    pub redirect: bool,
    pub supports_rss: bool,
    pub supports_search: bool,
    pub supports_redirect: bool,
    pub supports_pagination: bool,
    pub app_profile_id: i32,
    pub protocol: String,
    pub privacy: String,
    pub capabilities: IndexerCapabilityResource,
    pub priority: i32,
    pub download_client_id: i32,
    pub added: String,
    pub status: Option<IndexerStatusResource>,
    pub sort_name: String,
    /// Read from older Prowlarr versions by the import client. Prowlarr v3
    /// removed the per-indexer switches from the resource and the pinned
    /// schema does not list them, so responses do not send them.
    #[serde(
        skip_serializing,
        default = "default_true",
        deserialize_with = "null_as_true"
    )]
    pub enable_rss: bool,
    #[serde(
        skip_serializing,
        default = "default_true",
        deserialize_with = "null_as_true"
    )]
    pub enable_automatic_search: bool,
    #[serde(
        skip_serializing,
        default = "default_true",
        deserialize_with = "null_as_true"
    )]
    pub enable_interactive_search: bool,
}

impl Default for IndexerResource {
    fn default() -> Self {
        Self {
            id: 0,
            name: String::new(),
            fields: Vec::new(),
            implementation: String::new(),
            implementation_name: String::new(),
            config_contract: String::new(),
            info_link: String::new(),
            message: None,
            tags: Vec::new(),
            presets: Vec::new(),
            indexer_urls: Vec::new(),
            legacy_urls: Vec::new(),
            definition_name: String::new(),
            description: String::new(),
            language: String::new(),
            encoding: String::new(),
            enable: false,
            redirect: false,
            supports_rss: true,
            supports_search: true,
            supports_redirect: false,
            supports_pagination: false,
            app_profile_id: 1,
            protocol: "torrent".to_owned(),
            privacy: "private".to_owned(),
            capabilities: IndexerCapabilityResource::default(),
            priority: 25,
            download_client_id: 0,
            added: "0001-01-01T00:00:00Z".to_owned(),
            status: None,
            sort_name: String::new(),
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
        }
    }
}

impl IndexerResource {
    /// The field called `name`, if the indexer has one.
    pub fn field(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|field| field.name == name)
    }

    /// The `categories` field as a list of category ids. Prowlarr sends an
    /// array of integers; a comma-separated string is read too, so a hand-made
    /// fixture stays readable.
    pub fn categories(&self) -> Vec<i32> {
        let Some(value) = self
            .field("categories")
            .and_then(|field| field.value.as_ref())
        else {
            return Vec::new();
        };
        match value {
            serde_json::Value::Array(items) => items
                .iter()
                .filter_map(serde_json::Value::as_i64)
                .filter_map(|id| i32::try_from(id).ok())
                .collect(),
            serde_json::Value::String(text) => text
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .filter_map(|part| part.parse::<i32>().ok())
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// One indexer's blocked state, from `GET /api/v1/indexerstatus`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IndexerStatusResource {
    pub id: i32,
    pub indexer_id: i32,
    pub disabled_till: Option<String>,
    pub most_recent_failure: Option<String>,
    pub initial_failure: Option<String>,
}

/// One release from `GET /api/v1/search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReleaseResource {
    pub id: i32,
    pub guid: String,
    pub age: i32,
    pub age_hours: f64,
    pub age_minutes: f64,
    pub size: i64,
    pub files: Option<i32>,
    pub grabs: Option<i32>,
    pub indexer_id: i32,
    pub indexer: String,
    pub sub_group: Option<String>,
    pub release_hash: Option<String>,
    pub title: String,
    pub sort_title: String,
    pub imdb_id: i32,
    pub tmdb_id: i32,
    pub tvdb_id: i32,
    pub tv_maze_id: i32,
    pub publish_date: String,
    pub comment_url: Option<String>,
    pub download_url: Option<String>,
    pub info_url: Option<String>,
    pub poster_url: Option<String>,
    pub indexer_flags: Vec<String>,
    pub categories: Vec<IndexerCategory>,
    pub magnet_url: Option<String>,
    pub info_hash: Option<String>,
    pub seeders: Option<i32>,
    pub leechers: Option<i32>,
    pub protocol: String,
    pub file_name: String,
    pub download_client_id: Option<i32>,
}

impl Default for ReleaseResource {
    fn default() -> Self {
        Self {
            id: 0,
            guid: String::new(),
            age: 0,
            age_hours: 0.0,
            age_minutes: 0.0,
            size: 0,
            files: None,
            grabs: None,
            indexer_id: 0,
            indexer: String::new(),
            sub_group: None,
            release_hash: None,
            title: String::new(),
            sort_title: String::new(),
            imdb_id: 0,
            tmdb_id: 0,
            tvdb_id: 0,
            tv_maze_id: 0,
            publish_date: "0001-01-01T00:00:00Z".to_owned(),
            comment_url: None,
            download_url: None,
            info_url: None,
            poster_url: None,
            indexer_flags: Vec::new(),
            categories: Vec::new(),
            magnet_url: None,
            info_hash: None,
            seeders: None,
            leechers: None,
            protocol: "torrent".to_owned(),
            file_name: String::new(),
            download_client_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn resource(value: Option<serde_json::Value>) -> IndexerResource {
        IndexerResource {
            fields: vec![Field {
                name: "categories".to_owned(),
                value,
                privacy: "normal".to_owned(),
                ..Field::default()
            }],
            ..IndexerResource::default()
        }
    }

    #[test]
    fn categories_read_an_array_or_a_list() {
        assert_eq!(
            resource(Some(json!([2000, 5000]))).categories(),
            vec![2000, 5000]
        );
        assert_eq!(
            resource(Some(json!("2000, 5000 , 5040"))).categories(),
            vec![2000, 5000, 5040]
        );
        assert_eq!(resource(None).categories(), Vec::<i32>::new());
    }

    #[test]
    fn indexer_switches_default_true_when_missing_or_null() {
        let missing: IndexerResource = serde_json::from_value(json!({})).unwrap();
        assert!(
            missing.enable_rss
                && missing.enable_automatic_search
                && missing.enable_interactive_search
        );
        let null: IndexerResource = serde_json::from_value(json!({
            "enableRss": null,
            "enableAutomaticSearch": null,
            "enableInteractiveSearch": null,
        }))
        .unwrap();
        assert!(null.enable_rss && null.enable_automatic_search && null.enable_interactive_search);
        let off: IndexerResource = serde_json::from_value(json!({
            "enableRss": false,
            "enableAutomaticSearch": false,
            "enableInteractiveSearch": false,
        }))
        .unwrap();
        assert!(!off.enable_rss && !off.enable_automatic_search && !off.enable_interactive_search);
    }

    #[test]
    fn the_v3_switches_are_not_serialized() {
        let json = serde_json::to_value(IndexerResource::default()).unwrap();
        assert!(json.get("enableRss").is_none());
        assert!(json.get("enableAutomaticSearch").is_none());
        assert!(json.get("enableInteractiveSearch").is_none());
    }

    #[test]
    fn system_status_defaults_null_and_missing_fields() {
        let null: SystemResource = serde_json::from_value(json!({
            "appName": null,
            "instanceName": null,
            "version": null,
        }))
        .unwrap();
        assert!(null.app_name.is_empty());
        assert!(null.instance_name.is_empty());
        assert!(null.version.is_empty());
        let missing: SystemResource = serde_json::from_value(json!({})).unwrap();
        assert_eq!(missing, SystemResource::default());
        let present: SystemResource = serde_json::from_value(json!({
            "appName": "Prowlarr",
            "instanceName": "Docker",
            "version": "2.3.0.5236",
        }))
        .unwrap();
        assert_eq!(present.app_name, "Prowlarr");
        assert_eq!(present.instance_name, "Docker");
        assert_eq!(present.version, "2.3.0.5236");
    }
}
