#!/usr/bin/env python3
"""Exercise the bootstrap installer with fixture commands and no network access."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class ReleaseLookupTest(unittest.TestCase):
    release_page = "https://github.com/mendescotta/Caerus/releases"

    def run_installer(self, release_url="", lookup_status=0, ref=None, existing=None):
        source = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory(prefix="caerus-release-lookup-") as tmp:
            root = Path(tmp)
            tools = root / "tools"
            tools.mkdir()
            fixture = tools / "fixture"
            fixture.write_text(
                "#!/usr/bin/python3\n"
                "import json, os, sys\n"
                "from pathlib import Path\n"
                "name = Path(sys.argv[0]).name\n"
                "args = sys.argv[1:]\n"
                "with open(os.environ['CAERUS_TEST_CALLS'], 'a') as log:\n"
                "    log.write(json.dumps([name, *args]) + '\\n')\n"
                "if name == 'id': print('0')\n"
                "elif name == 'curl':\n"
                "    print(os.environ['CAERUS_TEST_RELEASE_URL'], end='')\n"
                "    sys.exit(int(os.environ['CAERUS_TEST_STATUS']))\n"
                "elif name == 'git' and args[0] == 'clone': assert not any(Path(args[-1]).iterdir())\n"
                "elif name in ('cargo', 'rustc', 'xbps-query'): pass\n"
                "elif name == 'apk' and args[0] in ('info', 'query'): pass\n"
                "else: sys.exit(97)\n"
            )
            fixture.chmod(0o755)
            for name in ["git", "cargo", "rustc", "id", "xbps-query", "xbps-install", "apk", "curl"]:
                (tools / name).symlink_to(fixture)
            checkout = root / "checkout"
            if existing is not None:
                checkout.mkdir()
                (checkout / existing).write_text("unchanged")
            calls = root / "calls.jsonl"
            env = dict(os.environ, PATH=str(tools) + ":/usr/bin:/bin",
                       CAERUS_SRC_DIR=str(checkout), CAERUS_TEST_CALLS=str(calls),
                       CAERUS_TEST_RELEASE_URL=release_url, CAERUS_TEST_STATUS=str(lookup_status))
            env.pop("CAERUS_REF", None)
            if ref is not None:
                env["CAERUS_REF"] = ref
            result = subprocess.run(["sh", str(source / "get-caerus.sh")], env=env,
                                    capture_output=True, text=True, start_new_session=True)
            if existing is not None:
                self.assertEqual((checkout / existing).read_text(), "unchanged")
            commands = [json.loads(line) for line in calls.read_text().splitlines()]
            return result, commands

    def assert_stopped_before_checkout_or_build(self, result, commands):
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(any(cmd[:2] == ["git", "clone"] or cmd[0] == "cargo" for cmd in commands))

    def test_lookup_failure_is_not_hidden_by_output_parsing(self):
        result, commands = self.run_installer(self.release_page + "/tag/v0.8.0", lookup_status=28)
        self.assert_stopped_before_checkout_or_build(result, commands)
        self.assertIn("Could not look up", result.stderr)

    def test_zero_stable_releases_does_not_fall_back_to_main(self):
        result, commands = self.run_installer(self.release_page)
        self.assert_stopped_before_checkout_or_build(result, commands)
        self.assertIn("No published stable Caerus release", result.stderr)

    def test_published_stable_lookup_ignores_newer_rc_and_unpublished_tags(self):
        # The fixture stands in for GitHub's /latest route, which excludes
        # prereleases such as v0.9.0-rc.1 and tags without a release such as v0.8.1.
        result, commands = self.run_installer(self.release_page + "/tag/v0.8.0")
        self.assertIn(self.release_page + "/latest", next(cmd for cmd in commands if cmd[0] == "curl"))
        self.assertFalse(any(cmd[:2] == ["git", "ls-remote"] for cmd in commands))
        self.assertEqual(result.returncode, 0, result.stderr)
        clone = next(cmd for cmd in commands if cmd[:2] == ["git", "clone"])
        self.assertEqual(clone[clone.index("--branch") + 1], "v0.8.0")
        self.assertTrue(any(cmd[:2] == ["cargo", "build"] and "--locked" in cmd for cmd in commands))

    def test_explicit_refs_skip_release_discovery(self):
        for ref in ["main", "v0.7.3"]:
            with self.subTest(ref=ref):
                result, commands = self.run_installer(lookup_status=128, ref=ref)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertFalse(any(cmd[0] == "curl" for cmd in commands))
                clone = next(cmd for cmd in commands if cmd[:2] == ["git", "clone"])
                self.assertEqual(clone[clone.index("--branch") + 1], ref)


    def test_existing_tree_is_preserved(self):
        for existing in ["dirty-source", ".cargo", ".git"]:
            with self.subTest(existing=existing):
                result, commands = self.run_installer(ref="v0.8.0", existing=existing)
                self.assert_stopped_before_checkout_or_build(result, commands)
                self.assertIn("Choose a new checkout path", result.stderr)


class DraftPublicationTest(unittest.TestCase):
    def test_failed_upload_keeps_draft_until_successful_retry(self):
        source = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory(prefix="caerus-publication-") as tmp:
            root = Path(tmp)
            (root / "notes.md").write_text("A release note\n")
            fixture = root / "gh"
            fixture.write_text(
                """#!/bin/sh
set -eu
[ "$1" = release ]
printf '%s\n' "$*" >> calls
case "$2" in
    view) cat state ;;
    create) printf 'true\n' > state ;;
    upload)
        [ "$(cat state)" = true ]
        [ -f allow-upload ] ;;
    edit)
        if [ "$4" = --draft=false ]; then
            [ -f allow-upload ]
            printf 'false\n' > state
        else
            [ "$4" = --notes-file ]
        fi ;;
    *) exit 98 ;;
esac
"""
            )
            fixture.chmod(0o755)
            command = ["sh", str(source / "scripts/publish-release.sh"), "v0.9.0", "notes.md", "dist"]
            env = dict(os.environ, PATH=f"{root}:/usr/bin:/bin")
            first = subprocess.run(command, cwd=root, env=env, capture_output=True)
            self.assertNotEqual(first.returncode, 0)
            self.assertEqual((root / "state").read_text(), "true\n")
            (root / "allow-upload").touch()
            retry = subprocess.run(command, cwd=root, env=env, capture_output=True)
            self.assertEqual(retry.returncode, 0, retry.stderr)
            self.assertEqual((root / "state").read_text(), "false\n")
            calls_path = root / "calls"
            calls = calls_path.read_text().splitlines()
            self.assertEqual(sum(call.startswith("release create") for call in calls), 1)
            self.assertIn("release create v0.9.0 --draft", calls[1])
            self.assertEqual(calls[-2:],
                             ["release upload v0.9.0 dist/caerus-void-linux-x86_64-glibc.tar.gz dist/SHA256SUMS --clobber",
                              "release edit v0.9.0 --draft=false"])
            result = subprocess.run(command, cwd=root, env=env, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(calls_path.read_text().splitlines()[len(calls):],
                             ["release view v0.9.0 --json isDraft --jq .isDraft"])


if __name__ == "__main__":
    unittest.main()
