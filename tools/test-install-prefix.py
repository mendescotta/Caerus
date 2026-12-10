#!/usr/bin/env python3
"""Check prefix validation before any installation or removal is attempted."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class InstallPrefixTest(unittest.TestCase):
    def run_installer(self, prefix, args=()):
        source = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory(prefix="caerus-prefix-") as tmp:
            tools = Path(tmp)
            script = tools / "install.sh"
            script.write_bytes((source / "install.sh").read_bytes())
            identity = tools / "id"
            identity.write_text("#!/bin/sh\nprintf '1000\\n'\n")
            identity.chmod(0o755)
            sentinel = tools / "sentinel"
            sentinel.write_text("#!/bin/sh\necho 'unexpected file operation' >&2\nexit 96\n")
            sentinel.chmod(0o755)
            for name in ["install", "rm", "mkdir", "find", "ln", "gtk-update-icon-cache", "update-desktop-database"]:
                (tools / name).symlink_to(sentinel)
            env = dict(os.environ, PATH=str(tools) + ":/usr/bin:/bin")
            env.pop("PREFIX", None)
            if prefix is not None:
                env["PREFIX"] = prefix
            return subprocess.run(["sh", str(script), *args], env=env,
                                  capture_output=True, text=True)

    def test_custom_prefix_is_rejected_before_install(self):
        for prefix in ["/usr/local", "/opt/caerus", "relative", "/usr/../opt"]:
            with self.subTest(prefix=prefix):
                result = self.run_installer(prefix)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Unsupported system PREFIX", result.stderr)
                self.assertNotIn("unexpected file operation", result.stderr)

    def test_unsafe_prefix_is_rejected_before_uninstall(self):
        for prefix in ["relative", "/usr/../opt", "/usr/./local", "/opt/.."]:
            with self.subTest(prefix=prefix):
                result = self.run_installer(prefix, ("--uninstall",))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("Unsupported system PREFIX", result.stderr)
                self.assertNotIn("unexpected file operation", result.stderr)

    def test_older_absolute_prefix_can_still_be_uninstalled(self):
        # An older non-/usr install must stay removable; it reaches the
        # normal root check instead of being refused outright.
        for prefix in ["/usr/local", "/opt/caerus"]:
            with self.subTest(prefix=prefix):
                result = self.run_installer(prefix, ("--uninstall",))
                self.assertIn("System-wide mode needs root", result.stderr)
                self.assertNotIn("Unsupported system PREFIX", result.stderr)
                self.assertNotIn("unexpected file operation", result.stderr)

    def test_default_layout_reaches_normal_root_check(self):
        for prefix in [None, "", "/usr"]:
            with self.subTest(prefix=prefix):
                result = self.run_installer(prefix)
                self.assertIn("System-wide mode needs root", result.stderr)
                self.assertNotIn("Unsupported system PREFIX", result.stderr)

    def test_system_uninstall_preserves_legacy_shared_icons_and_replaced_app_icon(self):
        source = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory(prefix="caerus-system-uninstall-") as tmp:
            root = Path(tmp)
            prefix = root / "prefix"
            data = prefix / "share"
            icons = source / "caerus/data/icons"
            shared = sorted(icons.rglob("*-symbolic.svg"))
            identical = data / "icons" / shared[0].relative_to(icons)
            identical.parent.mkdir(parents=True)
            identical.write_bytes(shared[0].read_bytes())
            replaced = data / "icons" / shared[1].relative_to(icons)
            replaced.parent.mkdir(parents=True, exist_ok=True)
            replaced.write_text("someone else's replacement")
            manifest = data / "caerus/installed-icons"
            manifest.parent.mkdir()
            manifest.write_text(str(shared[1].relative_to(icons)) + "\n")
            app_icon = data / "icons/hicolor/scalable/apps/org.voidlinux.caerus.svg"
            app_icon.parent.mkdir(parents=True)
            app_icon.write_text("original")
            receipt = manifest.with_name("installed-app-icon")
            def normalized_identity():
                return subprocess.check_output(
                    ["stat", "-c", "%d:%i:%z", "--", str(app_icon)],
                    env=dict(os.environ, LC_ALL="C", TZ="UTC0"),
                )

            receipt.write_bytes(normalized_identity())
            self.assertEqual(normalized_identity(), receipt.read_bytes())
            replacement = app_icon.with_suffix(".new")
            replacement.write_text("independent app icon")
            replacement.replace(app_icon)
            self.assertNotEqual(normalized_identity(), receipt.read_bytes())
            identity = root / "id"
            identity.write_text("#!/bin/sh\nprintf '0\\n'\n")
            identity.chmod(0o755)
            env = dict(os.environ, PREFIX=str(prefix), PATH=f"{root}:/usr/bin:/bin")
            subprocess.run(
                ["sh", str(source / "install.sh"), "--uninstall"],
                env=env, check=True, capture_output=True,
            )
            self.assertEqual(identical.read_bytes(), shared[0].read_bytes())
            self.assertEqual(replaced.read_text(), "someone else's replacement")
            self.assertEqual(app_icon.read_text(), "independent app icon")

    def test_user_scope_does_not_validate_system_prefix(self):
        result = self.run_installer("/usr/local", ("--user",))
        self.assertIn("Build first", result.stderr)
        self.assertNotIn("Unsupported system PREFIX", result.stderr)
        self.assertNotIn("unexpected file operation", result.stderr)


if __name__ == "__main__":
    unittest.main()
