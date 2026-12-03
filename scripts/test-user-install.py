#!/usr/bin/env python3
"""Check the user launcher with GIO, using only temporary files and a fake app."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest


class UserInstallTest(unittest.TestCase):
    def test_launcher_preserves_executable_path_and_exec_field_codes(self):
        if os.getuid() == 0:
            self.skipTest("the user installer intentionally refuses root")
        if shutil.which("gio") is None:
            self.skipTest("GIO is required to exercise desktop Exec parsing")
        source = Path(__file__).resolve().parents[1]
        for checkout_name in ["checkout with spaces", 'checkout & | " $ ` \\', "checkout % %f"]:
            with self.subTest(checkout=checkout_name), tempfile.TemporaryDirectory(prefix="caerus-install-") as tmp:
                root = Path(tmp)
                checkout = root / checkout_name
                binary = checkout / "target/release/caerus"
                binary.parent.mkdir(parents=True)
                binary.write_text(
                    "#!/usr/bin/env python3\n"
                    "import json, os, sys\n"
                    "from pathlib import Path\n"
                    "Path(os.environ['CAERUS_TEST_RESULT']).write_text(json.dumps(sys.argv))\n"
                )
                binary.chmod(0o755)
                (checkout / "caerus").mkdir()
                (checkout / "caerus/data").symlink_to(source / "caerus/data", target_is_directory=True)
                shutil.copyfile(source / "install.sh", checkout / "install.sh")
                result = root / "argv.json"
                env = dict(os.environ, XDG_DATA_HOME=str(root / "data"), CAERUS_TEST_RESULT=str(result))
                subprocess.run(["sh", str(checkout / "install.sh"), "--user"], env=env, check=True, capture_output=True)
                desktop = root / "data/applications/org.voidlinux.caerus.desktop"
                launch = subprocess.run(["gio", "launch", str(desktop)], env=env, capture_output=True, text=True)
                self.assertEqual(launch.returncode, 0, desktop.read_text() + launch.stderr)
                deadline = time.monotonic() + 5
                while not result.exists() and time.monotonic() < deadline:
                    time.sleep(0.02)
                self.assertTrue(result.exists(), "the registered launcher must run the fake app")
                self.assertEqual(json.loads(result.read_text()), [str(binary)])

    def test_existing_shared_icons_survive_install_and_uninstall(self):
        if os.getuid() == 0:
            self.skipTest("the user installer intentionally refuses root")
        source = Path(__file__).resolve().parents[1]
        icons = source / "caerus/data/icons"
        shared = sorted(
            icon for icon in icons.rglob("*-symbolic.svg") if icon.parent.name != "apps"
        )
        self.assertGreaterEqual(len(shared), 3)
        with tempfile.TemporaryDirectory(prefix="caerus-install-") as tmp:
            root = Path(tmp)
            checkout = root / "checkout"
            binary = checkout / "target/release/caerus"
            binary.parent.mkdir(parents=True)
            binary.write_text("#!/bin/sh\n")
            binary.chmod(0o755)
            (checkout / "caerus").mkdir()
            (checkout / "caerus/data").symlink_to(source / "caerus/data", target_is_directory=True)
            shutil.copyfile(source / "install.sh", checkout / "install.sh")
            data = root / "data"
            identical, replaced, absent = (data / "icons" / i.relative_to(icons) for i in shared[:3])
            identical.parent.mkdir(parents=True)
            shutil.copyfile(shared[0], identical)
            replaced.parent.mkdir(parents=True, exist_ok=True)
            replaced.write_text("someone else's replacement")
            manifest = data / "caerus/installed-icons"
            manifest.parent.mkdir()
            manifest.write_text(str(shared[1].relative_to(icons)) + "\n")
            app_icon = data / "icons/hicolor/scalable/apps/org.voidlinux.caerus.svg"
            env = dict(os.environ, XDG_DATA_HOME=str(data), TZ="UTC0")

            def run(*args):
                subprocess.run(
                    ["sh", str(checkout / "install.sh"), "--user", *args],
                    env=env, check=True, capture_output=True,
                )

            run()
            self.assertTrue(app_icon.is_symlink())
            self.assertEqual(identical.read_bytes(), shared[0].read_bytes())
            self.assertEqual(replaced.read_text(), "someone else's replacement")
            self.assertFalse(absent.exists())
            env["TZ"] = "EST5"
            run("--uninstall")
            self.assertFalse(app_icon.is_symlink())
            self.assertEqual(identical.read_bytes(), shared[0].read_bytes())
            self.assertEqual(replaced.read_text(), "someone else's replacement")

            run()
            app_icon.unlink()
            app_icon.write_text("independent app icon")
            run("--uninstall")
            self.assertEqual(app_icon.read_text(), "independent app icon")


if __name__ == "__main__":
    unittest.main()
