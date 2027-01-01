#!/usr/bin/env python3
"""Record a tracker definition fixture from a live tracker (issue #715).

The script sends one request, stores the saved response and writes the
fixture files under ``fixtures/definition_fixtures/<name>``. It removes API
keys, cookies, user names and passkeys from the request and the response
before writing. The fixture is data only; tests never send the request.

Configuration is read from the environment so secrets stay out of shell
history and files:

- ``DEFINITION_API_KEY``: API key used by the tracker.
- ``DEFINITION_COOKIE``: Cookie header sent with the request.
- ``DEFINITION_USERNAME``: tracker user name.
- ``DEFINITION_PASSKEY``: tracker passkey.

Usage:
  python scripts/record_definition_fixture.py --definition def.yml \\
      --out fixtures/definition_fixtures/example --url "https://tracker/search?q=example"
"""

import argparse
import html
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

REDACTED = "<redacted>"
REDACTED_URL = "%3Credacted%3E"
RESPONSE_NAMES = {
    "application/json": "response.json",
    "application/xml": "response.xml",
    "text/xml": "response.xml",
    "text/html": "response.html",
}

SENSITIVE_QUERY_KEYS = {
    "apikey",
    "api_key",
    "api-key",
    "auth",
    "cookie",
    "csrf",
    "_token",
    "dlkey",
    "email",
    "key",
    "pass",
    "passkey",
    "password",
    "passwd",
    "rsskey",
    "secret",
    "session",
    "sid",
    "token",
    "user",
    "user_id",
    "userid",
    "username",
}

SENSITIVE_HEADER_NAME = re.compile(
    r"cookie|authorization|api[-_]?key|token|secret|passkey|session", re.IGNORECASE
)

QUERY_PARAM = re.compile(
    rb"(?i)((?:apikey|api[_-]?key|passkey|password|passwd|token|secret|auth|cookie|"
    rb"session|sid|csrf|_token|rsskey|dlkey|username|user|userid|user_id)=)"
    rb"([^&\"'\s<>]+)"
)
JSON_SECRET = re.compile(
    rb'(?i)("(?:apikey|api[_-]?key|passkey|password|passwd|token|secret|cookie|'
    rb'username|user)"\s*:\s*")([^"]*)(")'
)
HEADER_LINE = re.compile(
    rb"(?i)((?:set-)?cookie|authorization|proxy-authorization|x-api-key)\s*:\s*([^\r\n]+)"
)


def secret_variants(value):
    """Return the forms a secret can take in a request or a response."""
    if not value:
        return []
    variants = {
        value,
        urllib.parse.quote(value, safe=""),
        urllib.parse.quote_plus(value),
        html.escape(value),
    }
    return sorted((variant for variant in variants if variant), key=len, reverse=True)


def sensitive_query_values(url):
    """Collect values of sensitive query parameters from a URL."""
    query = urllib.parse.urlsplit(url).query
    values = []
    for key, value in urllib.parse.parse_qsl(query, keep_blank_values=True):
        if key.lower() in SENSITIVE_QUERY_KEYS and value:
            values.append(value)
    return values


def sensitive_header_values(headers):
    """Collect values of sensitive request headers."""
    values = []
    for name, value in headers.items():
        if SENSITIVE_HEADER_NAME.search(name) and value:
            values.append(value)
            if "cookie" in name.lower():
                for part in value.split(";"):
                    if "=" in part:
                        cookie_value = part.split("=", 1)[1].strip()
                        if cookie_value:
                            values.append(cookie_value)
    return values


def scrub_url(url, secrets=()):
    """Replace secrets and sensitive query values in a URL."""
    parts = urllib.parse.urlsplit(url)
    query = []
    for key, value in urllib.parse.parse_qsl(parts.query, keep_blank_values=True):
        if key.lower() in SENSITIVE_QUERY_KEYS and value:
            query.append((key, REDACTED))
        else:
            query.append((key, value))
    redacted = urllib.parse.urlunsplit(
        (
            parts.scheme,
            parts.netloc,
            parts.path,
            urllib.parse.urlencode(query, doseq=True),
            parts.fragment,
        )
    )
    for secret in secrets:
        for variant in secret_variants(secret):
            redacted = redacted.replace(variant, REDACTED_URL)
    return redacted


def scrub_text(text, secrets=()):
    """Remove secrets, cookies, user names and passkeys from text."""
    return scrub_bytes(text.encode(), secrets).decode(errors="replace")


def scrub_bytes(body, secrets=()):
    """Remove secrets from response bytes without decoding the page encoding."""
    for secret in secrets:
        for variant in secret_variants(secret):
            body = body.replace(variant.encode(), REDACTED.encode())
    body = QUERY_PARAM.sub(lambda match: match.group(1) + REDACTED.encode(), body)
    body = JSON_SECRET.sub(lambda match: match.group(1) + REDACTED.encode() + match.group(3), body)
    body = HEADER_LINE.sub(lambda match: match.group(1) + b": " + REDACTED.encode(), body)
    return body


def scrub_headers(headers, secrets=()):
    """Replace secret header values and scrub other header values."""
    scrubbed = {}
    for name, value in headers.items():
        if SENSITIVE_HEADER_NAME.search(name):
            scrubbed[name] = REDACTED
        else:
            scrubbed[name] = scrub_text(value, secrets)
    return scrubbed


def contains_secret(data, secrets):
    """True when any given secret, in any common encoding, appears in data."""
    if isinstance(data, str):
        data = data.encode()
    for secret in secrets:
        for variant in secret_variants(secret):
            if variant.encode() in data:
                return True
    return False


def fetch(url, method, headers, body):
    """Send one request and return status, content type and response bytes."""
    if urllib.parse.urlsplit(url).scheme.lower() not in ("http", "https"):
        raise ValueError("only http and https URLs can be recorded")
    data = body.encode() if body is not None else None
    request = urllib.request.Request(url, data=data, headers=headers, method=method.upper())
    try:
        with urllib.request.urlopen(request, timeout=30) as response:  # noqa: S310
            return response.status, response.headers.get("Content-Type", ""), response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.headers.get("Content-Type", ""), error.read()


def response_file_name(content_type):
    """Pick the response file name from the content type."""
    media_type = content_type.split(";", 1)[0].strip().lower()
    return RESPONSE_NAMES.get(media_type, "response.html")


def record_fixture(
    out_dir,
    definition_text,
    url,
    *,
    method="GET",
    headers=None,
    body=None,
    secrets=(),
    context=None,
    path=0,
    schema_version=11,
    description="",
    expected=None,
    fetcher=fetch,
):
    """Record one fixture and write its files. Returns the written paths."""
    headers = dict(headers or {})
    secrets = [secret for secret in secrets if secret]
    secrets = list(dict.fromkeys(secrets))
    secrets.extend(sensitive_query_values(url))
    secrets.extend(sensitive_header_values(headers))
    secrets = list(dict.fromkeys(secret for secret in secrets if secret))

    status, content_type, response_body = fetcher(url, method, headers, body)
    response_name = response_file_name(content_type)
    scrubbed_response = scrub_bytes(response_body, secrets)
    request_record = {
        "method": method.upper(),
        "url": scrub_url(url, secrets),
        "headers": scrub_headers(headers, secrets),
        "body": scrub_text(body, secrets) if body is not None else None,
    }
    fixture = {
        "description": description,
        "schemaVersion": schema_version,
        "request": request_record,
        "context": context or {},
        "response": {
            "file": response_name,
            "status": status,
            "contentType": content_type,
        },
        "path": path,
        "expected": expected
        or {"rows": [], "skippedRows": [], "droppedRows": 0, "totalCount": None},
    }
    fixture_text = json.dumps(fixture, indent=2, ensure_ascii=False) + "\n"
    definition_text = scrub_text(definition_text, secrets)
    files = {
        "definition.yml": definition_text.encode(),
        "fixture.json": fixture_text.encode(),
        response_name: scrubbed_response,
    }
    for name, data in files.items():
        if contains_secret(data, secrets):
            raise ValueError(f"refusing to write {name}: it contains a given secret")
    out_path = Path(out_dir)
    out_path.mkdir(parents=True, exist_ok=True)
    written = []
    for name, data in files.items():
        destination = out_path / name
        destination.write_bytes(data)
        written.append(destination)
    return written


def parse_pairs(values):
    """Parse repeated KEY=VALUE arguments."""
    pairs = {}
    for value in values or []:
        if "=" not in value:
            raise ValueError(f"expected KEY=VALUE, got {value!r}")
        key, item = value.split("=", 1)
        pairs[key] = item
    return pairs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--definition", required=True, help="definition YAML to copy")
    parser.add_argument("--out", required=True, help="fixture directory to write")
    parser.add_argument("--url", required=True, help="request URL")
    parser.add_argument("--method", default="GET", help="HTTP method")
    parser.add_argument("--header", action="append", default=[], help="Name: value header")
    parser.add_argument("--body", help="request body text")
    parser.add_argument("--keywords", default="", help=".Keywords value")
    parser.add_argument("--query", action="append", default=[], help=".Query key=value")
    parser.add_argument("--config", action="append", default=[], help=".Config key=value")
    parser.add_argument("--now", help="fixed RFC 3339 reference time for date filters")
    parser.add_argument("--path", type=int, default=0, help="search path index")
    parser.add_argument("--schema-version", type=int, default=11, help="definition schema version")
    parser.add_argument("--description", default="", help="fixture description")
    parser.add_argument("--expected", help="expected JSON file to embed")
    parser.add_argument("--dry-run", action="store_true", help="print the plan, call nothing")
    args = parser.parse_args()

    if args.dry_run:
        print(f"{args.method.upper()} {scrub_url(args.url)} -> {args.out}")
        return 0
    headers = {}
    for header in args.header:
        if ":" not in header:
            print(f"invalid header {header!r}", file=sys.stderr)
            return 2
        name, value = header.split(":", 1)
        headers[name.strip()] = value.strip()
    secrets = [
        os.environ.get("DEFINITION_API_KEY", ""),
        os.environ.get("DEFINITION_COOKIE", ""),
        os.environ.get("DEFINITION_USERNAME", ""),
        os.environ.get("DEFINITION_PASSKEY", ""),
    ]
    cookie = os.environ.get("DEFINITION_COOKIE", "")
    if cookie:
        headers.setdefault("Cookie", cookie)
    try:
        context = {
            "keywords": args.keywords,
            "query": parse_pairs(args.query),
            "config": parse_pairs(args.config),
        }
        if args.now:
            context["now"] = args.now
        expected = None
        if args.expected:
            expected = json.loads(Path(args.expected).read_text(encoding="utf-8"))
        definition_text = Path(args.definition).read_text(encoding="utf-8")
        written = record_fixture(
            args.out,
            definition_text,
            args.url,
            method=args.method,
            headers=headers,
            body=args.body,
            secrets=secrets,
            context=context,
            path=args.path,
            schema_version=args.schema_version,
            description=args.description,
            expected=expected,
        )
    except (OSError, ValueError, urllib.error.URLError) as error:
        print(f"recording failed: {error}", file=sys.stderr)
        return 1
    for path in written:
        print(path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
