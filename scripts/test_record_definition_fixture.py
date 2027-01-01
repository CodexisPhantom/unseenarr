#!/usr/bin/env python3
"""Tests for the definition fixture recorder (issue #715).

Run with ``python3 scripts/test_record_definition_fixture.py``. The test
serves one local page that echoes every kind of given secret and checks that
none of them reaches the recorded fixture files.
"""

import http.server
import json
import sys
import tempfile
import threading
import unittest
from pathlib import Path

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
                for secret in recorder.ALL_SECRETS if hasattr(recorder, "ALL_SECRETS") else ALL_SECRETS:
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

    def test_scrub_text_removes_json_and_header_secrets(self):
        text = (
            '{"apikey": "json-key", "username": "json-user", '
            '"title": "keep me"}'
            "\nCookie: a=b; c=d\nAuthorization: Bearer xyz"
        )
        scrubbed = recorder.scrub_text(
            text,
            secrets=["json-key", "json-user", "a=b; c=d", "Bearer xyz"],
        )
        self.assertIn("keep me", scrubbed)
        for secret in ["json-key", "json-user", "a=b; c=d", "Bearer xyz"]:
            self.assertNotIn(secret, scrubbed)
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


if __name__ == "__main__":
    unittest.main()
