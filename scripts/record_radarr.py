#!/usr/bin/env python3
"""Record Radarr v3 compat fixtures from a real Radarr (issue #80).

Configuration (environment only; the API key is never written to disk,
printed, or included in a fixture):

- ``RADARR_BASE_URL``: base URL of the Radarr instance
  (default ``http://localhost:8989``).
- ``RADARR_API_KEY``: API key with read access (required unless ``--dry-run``).

Each recorded endpoint is a fixed request (method, path, and for
``POST /command`` a body with no movie ids), so the stored fixture is the
response body only, matching the existing files in ``fixtures/radarr``.
Write endpoints (movie/tag/profile adds and updates) return the same
resources these reads record, so they need no separate recording; run
this against a throwaway Radarr whose version matches the pinned
``RADARR_VERSION`` in ``crates/arr-compat/src/radarr/mod.rs``.

Responses are scrubbed before writing: values under keys that look like
secrets (password, api key, token, secret) are replaced, and the script
refuses to write a file that contains the configured API key anywhere.

Usage: ``python scripts/record_radarr.py [--dry-run] [--out fixtures/radarr]``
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
    ("GET", "/api/v3/movie", "movie.json", None),
    ("GET", "/api/v3/qualityprofile", "qualityprofile.json", None),
    ("GET", "/api/v3/qualityprofile/schema", "qualityprofile-schema.json", None),
    ("GET", "/api/v3/rootfolder", "rootfolder.json", None),
    ("GET", "/api/v3/tag", "tag.json", None),
    ("GET", "/api/v3/language", "language.json", None),
    ("GET", "/api/v3/queue", "queue.json", None),
    ("GET", "/api/v3/customformat", "customformat.json", None),
    ("GET", "/api/v3/customformat/schema", "customformat-schema.json", None),
    ("GET", "/api/v3/qualitydefinition", "qualitydefinition.json", None),
    ("POST", "/api/v3/command", "command.json", {"name": "MoviesSearch", "movieIds": []}),
]

SECRET_KEY = re.compile(r"password|passwd|api[_-]?key|token|secret", re.IGNORECASE)
REDACTED = "<redacted>"


def scrub(value):
    """Replace values under secret-looking keys, recursively."""
    if isinstance(value, dict):
        return {
            key: (REDACTED if SECRET_KEY.search(key) else scrub(item))
            for key, item in value.items()
        }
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
    parser.add_argument("--out", default="fixtures/radarr", help="fixture directory")
    parser.add_argument("--dry-run", action="store_true", help="print the plan, call nothing")
    args = parser.parse_args()

    base_url = os.environ.get("RADARR_BASE_URL", "http://localhost:8989")
    api_key = os.environ.get("RADARR_API_KEY", "")

    if args.dry_run:
        for method, path, fixture, _ in ENDPOINTS:
            print(f"{method} {path} -> {fixture}")
        return 0
    if not api_key:
        print("RADARR_API_KEY is not set", file=sys.stderr)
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
