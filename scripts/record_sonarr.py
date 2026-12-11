#!/usr/bin/env python3
"""Record Sonarr v3 compat fixtures from a real Sonarr (issue #96).

Configuration (environment only; the API key is never written to disk,
printed, or included in a fixture):

- ``SONARR_BASE_URL``: base URL of the Sonarr instance
  (default ``http://localhost:8989``).
- ``SONARR_API_KEY``: API key with read access (required unless ``--dry-run``).

Each recorded endpoint is a fixed request (method and path), so the stored
fixture is the response body only, matching the existing files in
``fixtures/sonarr``. Write endpoints (series/tag adds and updates) return
the same resources these reads record, so they need no separate recording;
run this against a throwaway Sonarr whose version matches the pinned
``SONARR_VERSION`` in ``crates/arr-compat/src/sonarr/mod.rs``. The
unimplemented endpoint (`POST /command`, docs/14) is not recorded: it
answers the logged ``501`` fallback here, not a Sonarr body. The ICS feed
is likewise skipped (it is not JSON).

Responses are scrubbed before writing: values under keys that look like
secrets (password, api key, token, secret) are replaced, values under
path-like keys (``*Path``, ``appData``) are replaced with a generic
``/redacted`` so no operator filesystem layout reaches the repository, and
the script refuses to write a file that contains the configured API key
anywhere.

Usage: ``python scripts/record_sonarr.py [--dry-run] [--out fixtures/sonarr]``
"""

import argparse
import json
import os
import re
import sys
import urllib.error
import urllib.request
from pathlib import Path

# (method, path, fixture file, request body or None)
ENDPOINTS = [
    ("GET", "/api/v3/system/status", "system_status.json", None),
    ("GET", "/api/v3/series", "series.json", None),
    ("GET", "/api/v3/episode", "episode.json", None),
    ("GET", "/api/v3/qualityprofile", "qualityprofile.json", None),
    ("GET", "/api/v3/rootfolder", "rootfolder.json", None),
    ("GET", "/api/v3/languageprofile", "languageprofile.json", None),
    ("GET", "/api/v3/tag", "tag.json", None),
    ("GET", "/api/v3/health", "health.json", None),
    ("GET", "/api/v3/diskspace", "diskspace.json", None),
    ("GET", "/api/v3/calendar", "calendar.json", None),
    ("GET", "/api/v3/wanted/missing", "wanted-missing.json", None),
    ("GET", "/api/v3/history", "history.json", None),
    ("GET", "/api/v3/queue", "queue.json", None),
    ("GET", "/api/v3/queue/status", "queue-status.json", None),
    ("GET", "/api/v3/queue/details", "queue-details.json", None),
]

SECRET_KEY = re.compile(r"password|passwd|api[_-]?key|token|secret", re.IGNORECASE)
PATH_KEY = re.compile(r"path$|^appData$", re.IGNORECASE)
REDACTED = "<redacted>"
REDACTED_PATH = "/redacted"


def scrub(value):
    """Replace secret values and absolute paths, recursively."""
    if isinstance(value, dict):
        scrubbed = {}
        for key, item in value.items():
            if SECRET_KEY.search(key):
                scrubbed[key] = REDACTED
            elif PATH_KEY.search(key) and isinstance(item, str) and ("/" in item or "\\" in item):
                scrubbed[key] = REDACTED_PATH
            else:
                scrubbed[key] = scrub(item)
        return scrubbed
    if isinstance(value, list):
        return [scrub(item) for item in value]
    return value


def fetch(base_url, api_key, method, path, body):
    data = None
    headers = {"X-Api-Key": api_key, "Accept": "application/json"}
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(
        base_url.rstrip("/") + path, data=data, headers=headers, method=method
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.loads(response.read().decode())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", default="fixtures/sonarr", help="fixture directory")
    parser.add_argument("--dry-run", action="store_true", help="print the plan, call nothing")
    args = parser.parse_args()

    base_url = os.environ.get("SONARR_BASE_URL", "http://localhost:8989")
    api_key = os.environ.get("SONARR_API_KEY", "")

    if args.dry_run:
        for method, path, fixture, _ in ENDPOINTS:
            print(f"{method} {path} -> {fixture}")
        return 0
    if not api_key:
        print("SONARR_API_KEY is not set", file=sys.stderr)
        return 2

    out_dir = Path(args.out)
    failures = 0
    for method, path, fixture, body in ENDPOINTS:
        try:
            recorded = scrub(fetch(base_url, api_key, method, path, body))
        except (urllib.error.URLError, ValueError) as error:
            # Never echo the request headers; the error text has no key.
            print(f"{method} {path}: recording failed: {error}", file=sys.stderr)
            failures += 1
            continue
        text = json.dumps(recorded, indent=2, ensure_ascii=False) + "\n"
        if api_key in text:
            print(f"{method} {path}: refusing to write {fixture}: contains the API key", file=sys.stderr)
            failures += 1
            continue
        (out_dir / fixture).write_text(text, encoding="utf-8")
        print(f"{method} {path} -> {fixture}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
