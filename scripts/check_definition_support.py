#!/usr/bin/env python3
"""Check definition support against the pinned Prowlarr/Indexers set (#715).

The pinned commit and archive SHA-256 live in fixtures/definition_support.json.
The script downloads that archive (not a live tracker), verifies its hash,
extracts it to a temporary directory and runs ``definition-support check``.
When support changes on purpose, pass ``--update`` to rewrite the baseline.

Usage:
  cargo build --locked -p definitions --bin definition-support
  python3 scripts/check_definition_support.py --binary target/debug/definition-support
"""

import argparse
import hashlib
import json
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path, PurePosixPath

REPO = Path(__file__).resolve().parent.parent
DEFAULT_BASELINE = REPO / "fixtures/definition_support.json"
ARCHIVE_BASE = "https://codeload.github.com/Prowlarr/Indexers/zip"
USER_AGENT = "Unseenarr-definition-support/0.1"
MAX_ARCHIVE_BYTES = 16 * 1024 * 1024
DOWNLOAD_CHUNK_BYTES = 64 * 1024


def load_baseline(path):
    """Read the baseline and return its source details."""
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    commit = data.get("commit", "")
    sha256 = data.get("archiveSha256", "")
    if len(commit) != 40 or any(char not in "0123456789abcdef" for char in commit):
        raise ValueError("baseline commit must be 40 lowercase hex characters")
    if len(sha256) != 64 or any(char not in "0123456789abcdef" for char in sha256):
        raise ValueError("baseline archiveSha256 must be 64 lowercase hex characters")
    return commit, sha256


def digest(path):
    """Return the SHA-256 of a file, lowercase hex."""
    hasher = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            hasher.update(block)
    return hasher.hexdigest()


def extract_archive(archive, destination):
    """Extract the pinned archive, refusing unsafe entries."""
    with zipfile.ZipFile(archive) as bundle:
        for info in bundle.infolist():
            name = PurePosixPath(info.filename)
            if name.is_absolute() or ".." in name.parts:
                raise ValueError(f"archive entry leaves the target directory: {info.filename}")
            mode = (info.external_attr >> 16) & 0o170000
            if mode == 0o120000:
                raise ValueError(f"archive entry is a symlink: {info.filename}")
        bundle.extractall(destination)


def definitions_directory(root, commit):
    """Locate the definitions folder inside the extracted archive."""
    expected = Path(root) / f"Indexers-{commit}" / "definitions"
    if expected.is_dir():
        return expected
    for candidates in Path(root).glob("*/definitions"):
        if candidates.is_dir():
            return candidates
    raise FileNotFoundError("the pinned archive has no definitions folder")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", default=str(DEFAULT_BASELINE), help="baseline JSON file")
    parser.add_argument("--binary", default=str(REPO / "target/debug/definition-support"))
    parser.add_argument("--archive", help="use an already downloaded archive instead of the network")
    parser.add_argument("--update", action="store_true", help="rewrite the baseline from the report")
    args = parser.parse_args()

    try:
        commit, sha256 = load_baseline(args.baseline)
    except (OSError, ValueError, json.JSONDecodeError) as error:
        print(f"cannot read baseline: {error}", file=sys.stderr)
        return 2
    binary = Path(args.binary)
    if not binary.is_file() and Path(f"{binary}.exe").is_file():
        binary = Path(f"{binary}.exe")
    if not binary.is_file():
        print(f"definition-support binary not found at {binary}", file=sys.stderr)
        return 2

    with tempfile.TemporaryDirectory(prefix="definition-support-") as temp:
        temp_path = Path(temp)
        archive = Path(args.archive) if args.archive else temp_path / "indexers.zip"
        if not args.archive:
            url = f"{ARCHIVE_BASE}/{commit}"
            if urllib.parse.urlsplit(url).scheme != "https":
                print("the pinned archive URL must use https", file=sys.stderr)
                return 2
            try:
                request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
                with urllib.request.urlopen(request, timeout=120) as response:  # noqa: S310
                    size = 0
                    with archive.open("wb") as handle:
                        while True:
                            chunk = response.read(DOWNLOAD_CHUNK_BYTES)
                            if not chunk:
                                break
                            size += len(chunk)
                            if size > MAX_ARCHIVE_BYTES:
                                print(
                                    f"the pinned archive exceeds the {MAX_ARCHIVE_BYTES} byte limit",
                                    file=sys.stderr,
                                )
                                return 1
                            handle.write(chunk)
            except OSError as error:
                print(f"cannot download the pinned archive: {error}", file=sys.stderr)
                return 1
        try:
            actual = digest(archive)
        except OSError as error:
            print(f"cannot read archive: {error}", file=sys.stderr)
            return 2
        if actual != sha256:
            print(
                f"archive SHA-256 mismatch: expected {sha256}, got {actual}",
                file=sys.stderr,
            )
            return 1
        try:
            extract_archive(archive, temp_path / "extracted")
            definitions = definitions_directory(temp_path / "extracted", commit)
        except (OSError, ValueError, zipfile.BadZipFile) as error:
            print(f"cannot unpack archive: {error}", file=sys.stderr)
            return 1
        if args.update:
            command = [
                str(binary),
                "baseline",
                str(definitions),
                args.baseline,
                "--commit",
                commit,
                "--archive-sha256",
                sha256,
            ]
        else:
            command = [str(binary), "check", str(definitions), args.baseline]
        completed = subprocess.run(command, check=False)
        return completed.returncode


if __name__ == "__main__":
    sys.exit(main())
