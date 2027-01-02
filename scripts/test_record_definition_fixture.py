#!/usr/bin/env python3
"""Tests for the definition fixture recorder (issue #715).

Run with ``python3 scripts/test_record_definition_fixture.py``. The test
serves one local page that echoes every kind of given secret and checks that
none of them reaches the recorded fixture files.
"""

import contextlib
import html
import http.server
import io
import json
import os
import sys
import tempfile
import threading
import unittest
import urllib.parse
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import record_definition_fixture as recorder  # noqa: E402, I001


API_KEY = "api-key-s3cr3t-991"
COOKIE = "session-cookie-value-882"
USERNAME = "tracker-user-773"
PASSKEY = "tracker-passkey-664"
ALL_SECRETS = [API_KEY, COOKIE, USERNAME, PASSKEY]


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):  # noqa: N802
        body = (
            "<!DOCTYPE html><html><body>"
            f'<a href="download.php?passkey={PASSKEY}&apikey={API_KEY}">Download</a>'
            f'<p class="user">{USERNAME}</p>'
            f'<p class="cookie">{COOKIE}</p>'
            "</body></html>"
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=UTF-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format, *args):  # noqa: A002
        pass


class RecordDefinitionFixtureTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()
        cls.port = cls.server.server_address[1]

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()
        cls.thread.join(timeout=5)

    def test_recorded_fixture_contains_none_of_the_given_secrets(self):
        url = (
            f"http://127.0.0.1:{self.port}/search?q=example"
            f"&apikey={API_KEY}&username={USERNAME}&passkey={PASSKEY}"
        )
        headers = {
            "Accept": "text/html",
            "Cookie": f"session={COOKIE}",
            "X-Api-Key": API_KEY,
            "User-Agent": "Unseenarr/0.1.0",
        }
        definition = (
            "id: recorded\nname: Recorded\ndescription: Recorded fixture\n"
            "language: en-US\ntype: private\nencoding: UTF-8\nlinks:\n"
            "  - https://tracker.test/\ncaps:\n  categories:\n    '1': Movies\n"
            "  modes:\n    search: [q]\n"
        )
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "recorded"
            written = recorder.record_fixture(
                out,
                definition,
                url,
                headers=headers,
                secrets=ALL_SECRETS,
                context={"keywords": "example"},
                description="Recorded from a local page.",
            )
            self.assertTrue(written)
            for path in out.iterdir():
                data = path.read_bytes()
                for secret in ALL_SECRETS:
                    self.assertNotIn(secret.encode(), data, f"{path.name} leaked {secret}")
            fixture = json.loads((out / "fixture.json").read_text(encoding="utf-8"))
            self.assertIn("%3Credacted%3E", fixture["request"]["url"])
            self.assertEqual(fixture["request"]["headers"]["Cookie"], recorder.REDACTED)
            self.assertEqual(fixture["request"]["headers"]["X-Api-Key"], recorder.REDACTED)
            response = (out / "response.html").read_text(encoding="utf-8")
            self.assertIn(recorder.REDACTED, response)
            self.assertNotIn("passkey=" + PASSKEY, response)
            self.assertNotIn(USERNAME, response)
            self.assertNotIn(COOKIE, response)

    def test_scrub_text_removes_json_and_header_secrets_without_secrets(self):
        text = (
            '{"apikey": "json-key", "username": "json-user", '
            '"title": "keep me"}'
            "\nCookie: a=b; c=d\nAuthorization: Bearer xyz"
        )
        scrubbed = recorder.scrub_text(text)
        self.assertIn("keep me", scrubbed)
        for secret in ["json-key", "json-user", "a=b; c=d", "Bearer xyz"]:
            self.assertNotIn(secret, scrubbed)
        self.assertIn(recorder.REDACTED, scrubbed)

    def test_json_secret_handles_an_escaped_quote(self):
        text = '{"apikey": "line\\"tail", "title": "keep me"}'
        scrubbed = recorder.scrub_text(text)
        self.assertNotIn('line\\"tail', scrubbed)
        self.assertIn("keep me", scrubbed)
        self.assertIn(recorder.REDACTED, scrubbed)

    def test_sensitive_values_are_collected_from_url_and_headers(self):
        url = "https://tracker.test/search?apikey=url-key&username=url-user&q=keep"
        headers = {"Cookie": "session=cookie-value; other=ignored", "Accept": "text/html"}
        values = recorder.sensitive_query_values(url) + recorder.sensitive_header_values(headers)
        self.assertIn("url-key", values)
        self.assertIn("url-user", values)
        self.assertIn("session=cookie-value; other=ignored", values)
        self.assertIn("cookie-value", values)
        self.assertIn("keep", recorder.scrub_url(url))
        self.assertNotIn("url-key", recorder.scrub_url(url))



    def test_short_cookie_values_only_scrub_the_pair_form(self):
        headers = {"Cookie": "a=x; theme=darkness"}
        values = recorder.sensitive_header_values(headers)
        self.assertIn("a=x", values)
        self.assertNotIn("x", values)
        self.assertIn("darkness", values)
        scrubbed = recorder.scrub_text("<p>x marks the spot</p><p>a=x</p>", values)
        self.assertIn("<p>x marks the spot</p>", scrubbed)
        self.assertNotIn("a=x", scrubbed)

    def test_add_default_cookie_compares_header_names_without_case(self):
        headers = {"cookie": "existing=1"}
        recorder.add_default_cookie(headers, "env=cookie")
        self.assertEqual(headers, {"cookie": "existing=1"})
        headers = {"Accept": "text/html"}
        recorder.add_default_cookie(headers, "env=cookie")
        self.assertEqual(headers["Cookie"], "env=cookie")

    def test_record_fixture_refuses_when_a_secret_survives(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "refused"
            with self.assertRaises(ValueError) as caught:
                recorder.record_fixture(
                    out,
                    "id: refused\n",
                    "https://tracker.test/search",
                    description=API_KEY,
                    secrets=[API_KEY],
                    fetcher=lambda url, method, headers, body: (
                        200,
                        "text/html",
                        b"<html>ok</html>",
                    ),
                )
            self.assertIn("fixture.json", str(caught.exception))
            self.assertFalse(out.exists())

    def test_request_body_secrets_are_scrubbed(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "body"
            recorder.record_fixture(
                out,
                "id: body\n",
                "https://tracker.test/search",
                method="POST",
                body=f"username={USERNAME}&password={PASSKEY}",
                secrets=[USERNAME, PASSKEY],
                fetcher=lambda url, method, headers, body: (
                    200,
                    "application/json",
                    b'{"ok": true}',
                ),
            )
            fixture = json.loads((out / "fixture.json").read_text(encoding="utf-8"))
            body = fixture["request"]["body"]
            self.assertNotIn(USERNAME, body)
            self.assertNotIn(PASSKEY, body)
            self.assertIn(recorder.REDACTED, body)

    def test_url_encoded_and_html_escaped_secrets_are_scrubbed(self):
        secret = "a b<c>&d"  # noqa: S105
        text = (
            f"encoded={urllib.parse.quote(secret, safe='')} "
            f"plus={urllib.parse.quote_plus(secret)} "
            f"html={html.escape(secret)}"
        )
        scrubbed = recorder.scrub_text(text, secrets=[secret])
        self.assertNotIn(urllib.parse.quote(secret, safe=""), scrubbed)
        self.assertNotIn(urllib.parse.quote_plus(secret), scrubbed)
        self.assertNotIn(html.escape(secret), scrubbed)
        self.assertIn(recorder.REDACTED, scrubbed)

    def test_windows_1251_response_body_secrets_are_scrubbed(self):
        secret = "секрет-123"  # noqa: S105
        body = f"<html><body><p>{secret}</p></body></html>".encode("windows-1251")
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "cp1251"
            recorder.record_fixture(
                out,
                "id: cp1251\n",
                "https://tracker.test/search",
                secrets=[secret],
                fetcher=lambda url, method, headers, input_body: (
                    200,
                    "text/html; charset=windows-1251",
                    body,
                ),
            )
            response = (out / "response.html").read_bytes()
            self.assertNotIn(secret.encode("windows-1251"), response)
            self.assertIn(recorder.REDACTED.encode(), response)
            fixture = (out / "fixture.json").read_text(encoding="utf-8")
            self.assertNotIn(secret, fixture)
            self.assertTrue(
                recorder.contains_secret(
                    secret.encode("windows-1251"), [secret], "windows-1251"
                )
            )

    def test_url_credentials_are_removed_and_treated_as_secrets(self):
        url = f"http://{USERNAME}:{PASSKEY}@tracker.test/search?q=example"
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / "credentials"
            recorder.record_fixture(
                out,
                "id: credentials\n",
                url,
                fetcher=lambda fetched_url, method, headers, body: (
                    200,
                    "text/html",
                    f"<p>{USERNAME} {PASSKEY}</p>".encode(),
                ),
            )
            fixture = json.loads((out / "fixture.json").read_text(encoding="utf-8"))
            written_url = fixture["request"]["url"]
            self.assertNotIn(USERNAME, written_url)
            self.assertNotIn(PASSKEY, written_url)
            self.assertNotIn("@", written_url)
            self.assertIn("tracker.test", written_url)
            response = (out / "response.html").read_text(encoding="utf-8")
            self.assertNotIn(USERNAME, response)
            self.assertNotIn(PASSKEY, response)

    def test_dry_run_scrubs_environment_secrets(self):
        url = f"https://tracker.test/search?q={API_KEY}"
        argv = [
            "record_definition_fixture.py",
            "--definition",
            "unused.yml",
            "--out",
            "out",
            "--url",
            url,
            "--dry-run",
        ]
        buffer = io.StringIO()
        with (
            mock.patch.dict(os.environ, {"DEFINITION_API_KEY": API_KEY}),
            mock.patch.object(sys, "argv", argv),
            contextlib.redirect_stdout(buffer),
        ):
            code = recorder.main()
        self.assertEqual(code, 0)
        output = buffer.getvalue()
        self.assertNotIn(API_KEY, output)
        self.assertIn(recorder.REDACTED_URL, output)

if __name__ == "__main__":
    unittest.main()
