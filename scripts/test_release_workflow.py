#!/usr/bin/env python3
"""Pin the release workflow in ``.github/workflows/release.yml``.

The release workflow only runs on a version tag, so without this test
nothing exercises it on a pull request: a typo in the platform list, or
a regression in the checks before publishing, would surface on release
day. The CI ``Workflows`` job runs this script (plus actionlint) on every
pull request.

Two kinds of check:

- Structural: the version check runs before the build, the build pushes
  by digest with no tags and passes ``APT_REFRESH``, the build requests
  ``linux/amd64,linux/arm64``, QEMU is set up for arm64 before buildx, the
  Dockerfile pins the frontend stage to ``$BUILDPLATFORM``, the Trivy
  scans run before the tags are added, and the scans and cosign signing
  address each platform image by its own digest (scanning or signing the
  index digest alone covers only part of the published image).
- Behavioural: the version-check, tag and digest-check ``run:`` blocks
  are extracted from the workflow and run under ``bash -e`` (the
  workflow's default shell) against a stub ``docker`` executable that
  answers ``imagetools inspect`` template calls and records
  ``imagetools create`` arguments. That pins the pass cases and the
  fail-closed cases (wrong tag, missing tags, wrong digest, a missing
  platform, a duplicated platform).

Needs ``bash`` on PATH (the CI runner and Git Bash both provide it).
No network, Docker daemon, or registry access is used.

Usage: ``python3 scripts/test_release_workflow.py``
"""

import os
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
RELEASE_YML = REPO_ROOT / ".github" / "workflows" / "release.yml"
DOCKERFILE = REPO_ROOT / "Dockerfile"

VERSION_STEP = "Check the tag matches the Cargo version"
DATE_STEP = "Set the package refresh date"
BUILD_STEP = "Build and push by digest"
RESOLVE_STEP = "Resolve the platform digests"
SCAN_AMD64_STEP = "Scan amd64 image"
SCAN_ARM64_STEP = "Scan arm64 image"
TAG_STEP = "Tag the scanned image"
DIGEST_STEP = "Check that both registries hold the same multi-arch digest"
SIGN_STEP = "Sign image"

INDEX_DIGEST = "sha256:" + "a" * 64
AMD64_DIGEST = "sha256:" + "b" * 64
ARM64_DIGEST = "sha256:" + "c" * 64


def cargo_version() -> str:
    with (REPO_ROOT / "Cargo.toml").open("rb") as handle:
        return tomllib.load(handle)["workspace"]["package"]["version"]


# Answers every `docker buildx imagetools inspect ... --format <template>`
# call the workflow makes and records every `imagetools create` call. The
# template is always the last argument, and each value it returns is
# controlled by a STUB_* environment variable: STUB_DIGEST for
# `{{.Manifest.Digest}}`, STUB_PLATFORMS for the platform list template,
# and STUB_AMD64 / STUB_ARM64 for the per-platform digest template (which
# carries the architecture it was built for).
STUB_DOCKER = """\
#!/bin/sh
if [ "$1" = "buildx" ] && [ "$2" = "imagetools" ] && [ "$3" = "create" ]; then
  printf '%s\\n' "$@" >> "$STUB_LOG"
  exit 0
fi
for last; do :; done
case "$last" in
  *".Manifest.Digest"*)
    printf '%s\\n' "$STUB_DIGEST"
    ;;
  *'{{.Digest}}'*)
    case "$last" in
      *'"amd64"'*) printf '%s\\n' "$STUB_AMD64" ;;
      *'"arm64"'*) printf '%s\\n' "$STUB_ARM64" ;;
      *) echo "stub docker: unknown architecture template: $last" >&2; exit 9 ;;
    esac
    ;;
  *".Platform.OS"*)
    printf '%s\\n' "$STUB_PLATFORMS"
    ;;
  *)
    echo "stub docker: unexpected template: $last" >&2
    exit 9
    ;;
esac
"""


def _indent(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def step_start(lines: list[str], step_name: str) -> int:
    """Index of the workflow step named ``step_name``."""
    for index, line in enumerate(lines):
        if line.strip() == f"- name: {step_name}":
            return index
    raise AssertionError(f"release.yml has no step named {step_name!r}")


def step_section(lines: list[str], step_name: str) -> list[str]:
    """Lines of the workflow step named ``step_name``, header included."""
    start = step_start(lines, step_name)
    step_indent = _indent(lines[start])
    section = [lines[start]]
    for line in lines[start + 1 :]:
        # The next step at the same indent ends this section.
        if line.strip() and _indent(line) == step_indent and line.lstrip().startswith("- "):
            break
        section.append(line)
    return section


def step_run_block(lines: list[str], step_name: str) -> str:
    """The dedented ``run: |`` script of the named step."""
    section = step_section(lines, step_name)
    for index, line in enumerate(section):
        if line.strip() == "run: |":
            run_indent = _indent(line)
            block = []
            for block_line in section[index + 1 :]:
                if block_line.strip() and _indent(block_line) <= run_indent:
                    break
                block.append(block_line)
            indents = [_indent(b) for b in block if b.strip()]
            dedent = min(indents)
            return "\n".join(b[dedent:] if b.strip() else "" for b in block) + "\n"
    raise AssertionError(f"step {step_name!r} has no 'run: |' block")


class StructuralTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.release_lines = RELEASE_YML.read_text(encoding="utf-8").splitlines()
        cls.release = "\n".join(cls.release_lines)
        cls.dockerfile = DOCKERFILE.read_text(encoding="utf-8")

    def test_version_check_runs_before_the_build(self) -> None:
        section = "\n".join(step_section(self.release_lines, VERSION_STEP))
        self.assertIn("TAG: ${{ github.ref_name }}", section)
        script = step_run_block(self.release_lines, VERSION_STEP)
        self.assertIn("Cargo.toml", script)
        self.assertLess(
            step_start(self.release_lines, VERSION_STEP),
            step_start(self.release_lines, BUILD_STEP),
        )

    def test_build_pushes_by_digest_without_tags(self) -> None:
        section = "\n".join(step_section(self.release_lines, BUILD_STEP))
        self.assertIn(
            "outputs: type=image,name=${{ env.GHCR_IMAGE }},push-by-digest=true,name-canonical=true,push=true",
            section,
        )
        self.assertNotRegex(section, r"(?m)^\s*tags:")
        self.assertNotIn("steps.meta.outputs.tags", section)

    def test_build_passes_the_package_refresh_date(self) -> None:
        date_section = "\n".join(step_section(self.release_lines, DATE_STEP))
        self.assertIn("id: today", date_section)
        self.assertIn("date -u +%F", date_section)
        build_section = "\n".join(step_section(self.release_lines, BUILD_STEP))
        self.assertIn(
            "build-args: APT_REFRESH=${{ steps.today.outputs.date }}",
            build_section,
        )
        self.assertLess(
            step_start(self.release_lines, DATE_STEP),
            step_start(self.release_lines, BUILD_STEP),
        )

    def test_scans_run_before_tags_are_added(self) -> None:
        resolve = step_start(self.release_lines, RESOLVE_STEP)
        amd64 = step_start(self.release_lines, SCAN_AMD64_STEP)
        arm64 = step_start(self.release_lines, SCAN_ARM64_STEP)
        tag = step_start(self.release_lines, TAG_STEP)
        self.assertLess(resolve, amd64)
        self.assertLess(amd64, arm64)
        self.assertLess(arm64, tag)
        self.assertLess(tag, step_start(self.release_lines, DIGEST_STEP))
        self.assertLess(tag, step_start(self.release_lines, SIGN_STEP))

    def test_tag_step_creates_registry_tags_from_the_digest(self) -> None:
        section = "\n".join(step_section(self.release_lines, TAG_STEP))
        self.assertIn("DIGEST: ${{ steps.build.outputs.digest }}", section)
        self.assertIn("TAGS: ${{ steps.meta.outputs.tags }}", section)
        script = step_run_block(self.release_lines, TAG_STEP)
        self.assertIn("docker buildx imagetools create", script)
        self.assertIn('"$GHCR_IMAGE@$DIGEST"', script)

    def test_build_requests_both_platforms(self) -> None:
        self.assertRegex(
            self.release,
            r"(?m)^\s*platforms: linux/amd64,linux/arm64\s*$",
        )

    def test_qemu_for_arm64_comes_before_buildx(self) -> None:
        qemu = self.release.index("docker/setup-qemu-action@")
        buildx = self.release.index("docker/setup-buildx-action@")
        self.assertLess(qemu, buildx)
        qemu_section = self.release[qemu : qemu + 400]
        self.assertRegex(qemu_section, r"(?m)^\s*platforms: arm64\s*$")

    def test_frontend_stage_pinned_to_buildplatform(self) -> None:
        self.assertRegex(
            self.dockerfile,
            r"(?m)^FROM --platform=\$BUILDPLATFORM oven/bun:\S+ AS web$",
        )

    def test_scans_use_the_platform_digests_not_the_index(self) -> None:
        image_refs = [
            line.strip()
            for line in self.release_lines
            if line.strip().startswith("image-ref:")
        ]
        self.assertEqual(
            image_refs,
            [
                "image-ref: ${{ env.GHCR_IMAGE }}@${{ steps.platform-digests.outputs.amd64_digest }}",
                "image-ref: ${{ env.GHCR_IMAGE }}@${{ steps.platform-digests.outputs.arm64_digest }}",
            ],
        )

    def test_signing_covers_index_and_both_platforms_in_both_registries(self) -> None:
        section = "\n".join(step_section(self.release_lines, SIGN_STEP))
        self.assertIn("DIGEST: ${{ steps.build.outputs.digest }}", section)
        self.assertIn(
            "AMD64_DIGEST: ${{ steps.platform-digests.outputs.amd64_digest }}",
            section,
        )
        self.assertIn(
            "ARM64_DIGEST: ${{ steps.platform-digests.outputs.arm64_digest }}",
            section,
        )
        script = step_run_block(self.release_lines, SIGN_STEP)
        self.assertIn("cosign sign --yes", script)
        for image in ("$GHCR_IMAGE", "$DOCKERHUB_IMAGE"):
            for digest in ("$DIGEST", "$AMD64_DIGEST", "$ARM64_DIGEST"):
                self.assertIn(f"{image}@{digest}", script)

    def test_resolve_step_publishes_both_digest_outputs(self) -> None:
        section = "\n".join(step_section(self.release_lines, RESOLVE_STEP))
        self.assertIn("id: platform-digests", section)
        self.assertIn("DIGEST: ${{ steps.build.outputs.digest }}", section)
        script = step_run_block(self.release_lines, RESOLVE_STEP)
        self.assertIn('_digest=$child', script)
        self.assertIn('>> "$GITHUB_OUTPUT"', script)


class BehaviouralTests(unittest.TestCase):
    """Run the extracted shell blocks against a stubbed docker."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.release_lines = RELEASE_YML.read_text(encoding="utf-8").splitlines()

    def setUp(self) -> None:
        # Tolerant cleanup: under the WSL bash launcher on Windows the
        # just-finished bash can still hold the directory open, and a
        # cleanup error must not mask the test result.
        self.tmp_name = tempfile.mkdtemp()
        self.addCleanup(lambda: shutil.rmtree(self.tmp_name, ignore_errors=True))
        stub = Path(self.tmp_name) / "docker"
        # Bytes, not text: on Windows a text write would translate the
        # line endings to CRLF and break the shell scripts.
        stub.write_bytes(STUB_DOCKER.encode("utf-8"))
        stub.chmod(0o755)
        self.output_file = Path(self.tmp_name) / "github_output.txt"
        self.output_file.write_text("", encoding="utf-8")
        self.log_file = Path(self.tmp_name) / "docker.log"
        self.log_file.write_text("", encoding="utf-8")
        shutil.copyfile(
            REPO_ROOT / "Cargo.toml", Path(self.tmp_name) / "Cargo.toml"
        )
        # POSIX-style paths and a relative script path keep the harness
        # working under Git Bash on Windows as well as on Linux runners:
        # bash there mangles backslash paths passed as arguments. The
        # WSLENV entry forwards the variables below when `bash` on
        # Windows is the WSL launcher, which otherwise passes only
        # WSLENV-listed variables into the Linux environment; Linux
        # runners ignore it.
        forwarded = [
            "GHCR_IMAGE",
            "DOCKERHUB_IMAGE",
            "VERSION",
            "DIGEST",
            "TAGS",
            "TAG",
            "GITHUB_OUTPUT",
            "STUB_LOG",
            "STUB_DIGEST",
            "STUB_PLATFORMS",
            "STUB_AMD64",
            "STUB_ARM64",
        ]
        self.base_env = {
            **os.environ,
            "PATH": Path(self.tmp_name).as_posix()
            + os.pathsep
            + os.environ["PATH"],
            "GHCR_IMAGE": "ghcr.example/unseenarr",
            "DOCKERHUB_IMAGE": "dockerhub.example/unseenarr",
            "VERSION": "1.2.3",
            "DIGEST": INDEX_DIGEST,
            "GITHUB_OUTPUT": self.output_file.name,
            "STUB_LOG": self.log_file.name,
            "STUB_DIGEST": INDEX_DIGEST,
            "STUB_PLATFORMS": "linux/amd64 linux/arm64 unknown/unknown ",
            "STUB_AMD64": AMD64_DIGEST,
            "STUB_ARM64": ARM64_DIGEST,
            "WSLENV": (
                os.environ.get("WSLENV", "").strip(":") + ":" + ":".join(forwarded) + ":PATH/p"
            ).strip(":"),
        }

    def run_step(self, step_name: str, **env: str) -> subprocess.CompletedProcess[str]:
        script = Path(self.tmp_name) / "step.sh"
        script.write_bytes(
            step_run_block(self.release_lines, step_name).encode("utf-8")
        )
        return subprocess.run(
            ["bash", "-e", script.name],
            cwd=self.tmp_name,
            env={**self.base_env, **env},
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )

    def output(self) -> str:
        return self.output_file.read_text(encoding="utf-8")

    # Version check step

    def test_version_check_passes_for_the_cargo_version(self) -> None:
        tag = f"v{cargo_version()}"
        result = self.run_step(VERSION_STEP, TAG=tag)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(tag, result.stdout)

    def test_version_check_fails_for_a_tag_that_differs_from_cargo(self) -> None:
        result = self.run_step(VERSION_STEP, TAG="v0.0.1-test")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match", result.stdout)

    def test_version_check_fails_for_a_prerelease_suffix_missing_from_cargo(
        self,
    ) -> None:
        result = self.run_step(VERSION_STEP, TAG=f"v{cargo_version()}-rc.1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match", result.stdout)

    # Digest check step

    def test_digest_check_passes_for_a_multi_arch_index(self) -> None:
        result = self.run_step(DIGEST_STEP)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_digest_check_fails_on_a_digest_mismatch(self) -> None:
        result = self.run_step(DIGEST_STEP, STUB_DIGEST="sha256:" + "d" * 64)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("expected " + INDEX_DIGEST, result.stdout)

    def test_digest_check_fails_without_arm64(self) -> None:
        result = self.run_step(
            DIGEST_STEP, STUB_PLATFORMS="linux/amd64 unknown/unknown "
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not list linux/arm64", result.stdout)

    def test_digest_check_fails_without_amd64(self) -> None:
        result = self.run_step(DIGEST_STEP, STUB_PLATFORMS="linux/arm64 ")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not list linux/amd64", result.stdout)

    def test_digest_check_does_not_count_linux_arm_as_arm64(self) -> None:
        result = self.run_step(
            DIGEST_STEP, STUB_PLATFORMS="linux/arm linux/amd64 "
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not list linux/arm64", result.stdout)

    # Resolve step

    def test_resolve_publishes_both_platform_digests(self) -> None:
        result = self.run_step(RESOLVE_STEP)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(
            self.output().splitlines(),
            [f"amd64_digest={AMD64_DIGEST}", f"arm64_digest={ARM64_DIGEST}"],
        )

    def test_resolve_fails_when_arm64_is_missing(self) -> None:
        result = self.run_step(RESOLVE_STEP, STUB_ARM64="")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            "Expected exactly one linux/arm64 digest", result.stdout
        )

    def test_resolve_fails_when_a_platform_matches_twice(self) -> None:
        result = self.run_step(RESOLVE_STEP, STUB_AMD64=AMD64_DIGEST + ARM64_DIGEST)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            "Expected exactly one linux/amd64 digest", result.stdout
        )

    # Tag step

    def test_tag_step_adds_every_tag_in_both_registries(self) -> None:
        tags = [
            "ghcr.example/unseenarr:1.2.3",
            "ghcr.example/unseenarr:1.2",
            "ghcr.example/unseenarr:latest",
            "dockerhub.example/unseenarr:1.2.3",
            "dockerhub.example/unseenarr:1.2",
            "dockerhub.example/unseenarr:latest",
        ]
        result = self.run_step(TAG_STEP, TAGS="\n".join(tags))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        args = self.log_file.read_text(encoding="utf-8").splitlines()
        expected = ["buildx", "imagetools", "create"]
        for tag in tags:
            expected.extend(["-t", tag])
        expected.append(f"ghcr.example/unseenarr@{INDEX_DIGEST}")
        self.assertEqual(args, expected)

    def test_tag_step_fails_without_tags(self) -> None:
        result = self.run_step(TAG_STEP, TAGS="")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("No tags were generated", result.stdout)
        self.assertEqual(self.log_file.read_text(encoding="utf-8"), "")


if __name__ == "__main__":
    unittest.main()
