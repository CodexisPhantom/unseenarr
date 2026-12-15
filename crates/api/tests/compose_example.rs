//! The shipped compose example and the deployment doc must not regress to
//! publishing unauthenticated setup or download-client WebUIs on all
//! interfaces, floating sidecar images, or a shutdown grace period shorter
//! than the app's graceful handler needs (issue #380). The Seerr manual
//! verification stack (issue #84) gets the same guards, plus checks that
//! the Seerr guide and checklist keep naming the `?apikey=` log note, the
//! key permissions, the verified behaviours, the Sonarr TV checklist (#98)
//! and the run-record artefact.

fn repo_file(relative: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{relative} is readable: {error}"))
}

/// The block of one compose service: from its `  <name>:` line up to the
/// next service at the same indent (or end of file).
fn service_block<'a>(compose: &'a str, name: &str) -> &'a str {
    let header = format!("  {name}:");
    let start = compose
        .find(&header)
        .unwrap_or_else(|| panic!("service {name} exists"));
    let mut offset = start + header.len();
    for piece in compose[offset..].split_inclusive('\n') {
        let line = piece.trim_end();
        // A following service header: two-space indent, name, colon.
        if line.starts_with("  ")
            && !line.starts_with("    ")
            && line.trim_end().ends_with(':')
            && line.trim().len() > 1
        {
            return &compose[start..offset];
        }
        offset += piece.len();
    }
    &compose[start..]
}

fn compose() -> String {
    repo_file("docker-compose.example.yml")
}

#[test]
fn unseenarr_publishes_on_localhost_only_and_stops_gracefully() {
    let text = compose();
    let block = service_block(&text, "unseenarr");
    // The comments explain how to widen the bind, quoting the old form.
    let published: String = block
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    let block = published.as_str();
    assert!(
        block.contains("\"127.0.0.1:7979:7979\""),
        "unseenarr must bind the host port to localhost until first setup is done:\n{block}"
    );
    assert!(
        !block.contains("\"7979:7979\""),
        "unseenarr must not publish 7979 on all interfaces:\n{block}"
    );
    assert!(
        block.contains("stop_grace_period: 30s"),
        "unseenarr needs a grace period past Docker's default 10s SIGKILL:\n{block}"
    );
}

#[test]
fn sidecar_images_are_pinned_to_exact_tags() {
    let text = compose();
    // Exact pins verified against the registries when introduced; bump
    // deliberately (see docs/13, "docker-compose example").
    for pinned in [
        "qmcgaw/gluetun:v3.41.3",
        "lscr.io/linuxserver/qbittorrent:5.3.1_v2.1.3-ls492",
        "lscr.io/linuxserver/sabnzbd:5.1.3-ls285",
    ] {
        assert!(
            text.contains(pinned),
            "missing pinned sidecar image {pinned}"
        );
    }
    for line in text.lines() {
        let image = line.trim().strip_prefix("image:").map(str::trim);
        let Some(image) = image else { continue };
        if image.contains("unseenarr") {
            continue; // the app's own image may float on `latest`
        }
        let tag = image.rsplit(':').next().expect("image has a tag separator");
        assert!(
            image.contains(':') && !tag.contains('/') && tag != "latest" && !tag.is_empty(),
            "sidecar image must carry an exact tag, got: {image}"
        );
    }
}

#[test]
fn download_client_webui_ports_stay_on_localhost() {
    let text = compose();
    let gluetun = service_block(&text, "gluetun");
    assert!(
        gluetun.contains("\"127.0.0.1:8080:8080\"") && !gluetun.contains("\"8080:8080\""),
        "qBittorrent WebUI port must publish on localhost only:\n{gluetun}"
    );
    let sabnzbd = service_block(&text, "sabnzbd");
    assert!(
        sabnzbd.contains("\"127.0.0.1:8081:8080\"") && !sabnzbd.contains("\"8081:8080\""),
        "SABnzbd WebUI port must publish on localhost only:\n{sabnzbd}"
    );
}

#[test]
fn deployment_doc_matches_example_and_documents_reverse_proxy() {
    let doc = repo_file("docs/13-deployment.md");
    for expected in [
        "\"127.0.0.1:7979:7979\"",
        "stop_grace_period: 30s",
        "qmcgaw/gluetun:v3.41.3",
        "## Reverse proxy",
        "UNSEENARR_BASE_URL=https://unseenarr.example.com",
        "reverse_proxy 127.0.0.1:7979",
        "/api/v1/events",
        "proxy_buffering off",
    ] {
        assert!(doc.contains(expected), "docs/13 is missing: {expected}");
    }
    assert!(
        !doc.contains("\"7979:7979\""),
        "docs/13 must not show the old all-interfaces publish"
    );

    let security = repo_file("docs/11-security.md");
    assert!(
        security.contains("[13-deployment.md](13-deployment.md)"),
        "docs/11 reverse proxy section must point at the worked examples"
    );
    assert!(
        !security.contains("is not supported in V1"),
        "docs/11 must not claim sub-path hosting is unsupported; the app serves under the base URL path"
    );
}

fn seerr_compose() -> String {
    repo_file("docker-compose.seerr.yml")
}

#[test]
fn seerr_compose_pins_exact_images_and_binds_localhost_only() {
    let text = seerr_compose();
    assert!(
        text.contains("ghcr.io/seerr-team/seerr:v3.5.2"),
        "seerr must be pinned to the exact release the run record names"
    );
    for line in text.lines() {
        let image = line.trim().strip_prefix("image:").map(str::trim);
        let Some(image) = image else { continue };
        let tag = image.rsplit(':').next().expect("image has a tag separator");
        assert!(
            image.contains(':') && !tag.contains('/') && tag != "latest" && !tag.is_empty(),
            "every image in the manual test stack must carry an exact tag, got: {image}"
        );
    }

    let unseenarr = service_block(&text, "unseenarr");
    assert!(
        unseenarr.contains("\"127.0.0.1:${UNSEENARR_PORT:-7979}:7979\""),
        "unseenarr must bind the host port to localhost:\n{unseenarr}"
    );
    assert!(
        !unseenarr.contains("\"7979:7979\""),
        "unseenarr must not publish 7979 on all interfaces:\n{unseenarr}"
    );
    assert!(
        unseenarr.contains("stop_grace_period: 30s"),
        "unseenarr needs a grace period past Docker's default 10s SIGKILL:\n{unseenarr}"
    );
    assert!(
        unseenarr.contains("UNSEENARR_SETTING_TMDB_API_KEY=${TMDB_API_KEY:-}"),
        "the TMDB key must enter as an env input, empty meaning no override:\n{unseenarr}"
    );

    let seerr = service_block(&text, "seerr");
    assert!(
        seerr.contains("\"127.0.0.1:${SEERR_PORT:-5055}:5055\""),
        "seerr must bind the host port to localhost:\n{seerr}"
    );
    assert!(
        !seerr.contains("\"5055:5055\""),
        "seerr must not publish 5055 on all interfaces:\n{seerr}"
    );

    let qbittorrent = service_block(&text, "qbittorrent");
    assert!(
        qbittorrent.contains("lscr.io/linuxserver/qbittorrent:5.3.1_v2.1.3-ls492"),
        "qbittorrent must stay on the example stack's pinned image:\n{qbittorrent}"
    );
    assert!(
        qbittorrent.contains("\"127.0.0.1:${QBITTORRENT_PORT:-8080}:8080\""),
        "qbittorrent WebUI must publish on localhost only:\n{qbittorrent}"
    );
}

#[test]
fn seerr_guide_documents_key_permissions_and_apikey_log_note() {
    let doc = repo_file("docs/13-deployment.md");
    for expected in [
        "### Seerr (Radarr server)",
        "### Seerr (Sonarr server)",
        "`settings:read`",
        "`profiles:read`",
        "`library:read`",
        "`library:edit`",
        "`library:add`",
        "`library:delete`",
        "`search:run`",
        "`queue:read`",
        "`MissingEpisodeSearch`",
        "URL base",
        "`/radarr`",
        "`/sonarr`",
        "`GET /languageprofile`",
    ] {
        assert!(doc.contains(expected), "docs/13 is missing: {expected}");
    }
    assert!(
        doc.contains("`?apikey=` log note") && doc.contains("access log"),
        "docs/13 must keep the ?apikey= log note: Seerr's key reaches proxy logs"
    );
    assert!(
        doc.contains("[seerr-manual-test.md](seerr-manual-test.md)"),
        "docs/13 must point at the manual verification checklist"
    );
}

#[test]
fn seerr_checklist_covers_verified_behaviours_and_records_runs() {
    let checklist = repo_file("docs/seerr-manual-test.md");
    for expected in [
        "Tag per requester",
        "`PUT /movie`",
        "Second-server profile attach",
        "`deleteFiles=true`",
        "`searchForMovie` without `search:run`",
        "## Sonarr TV checklist",
        "`GET /languageprofile`",
        "`searchForMissingEpisodes` without `search:run`",
        "`MissingEpisodeSearch`",
        "`RefreshMonitoredDownloads`",
        "## 501 decisions",
        "## Run record",
        "ghcr.io/seerr-team/seerr:v3.5.2",
    ] {
        assert!(
            checklist.contains(expected),
            "docs/seerr-manual-test.md is missing: {expected}"
        );
    }

    let testing = repo_file("docs/12-testing.md");
    assert!(
        testing.contains("[seerr-manual-test.md](seerr-manual-test.md)"),
        "docs/12 must point at the manual checklist and run record"
    );
    let compat = repo_file("docs/14-compatibility.md");
    assert!(
        compat.contains("v3.5.2"),
        "docs/14 must record the Seerr release the live run used"
    );
    assert!(
        compat.contains("empty JSON list"),
        "docs/14 must state the expected GET /languageprofile response"
    );
    assert!(
        !compat.contains("Draft answer"),
        "docs/14 must not leave the languageprofile response as a draft"
    );
    assert!(
        compat.contains("[seerr-manual-test.md](seerr-manual-test.md)"),
        "docs/14 must point at the run record artefact"
    );
}
