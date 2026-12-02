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
        icons = sorted((source / "caerus/data/icons/hicolor/scalable").rglob("*.svg"))
        shared = [i for i in icons if i.parent.name != "apps"]
        if not shared:
            self.skipTest("no shared symbolic icons shipped")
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
            rel = shared[0].relative_to(source / "caerus/data/icons")
            theirs = data / "icons" / rel
            theirs.parent.mkdir(parents=True)
            theirs.write_text("someone else's icon")
            env = dict(os.environ, XDG_DATA_HOME=str(data))
            run = lambda *a: subprocess.run(["sh", str(checkout / "install.sh"), *a], env=env, check=True, capture_output=True)
            run("--user")
            self.assertEqual(theirs.read_text(), "someone else's icon")
            if len(shared) > 1:
                ours = data / "icons" / shared[1].relative_to(source / "caerus/data/icons")
                self.assertTrue(ours.is_symlink())
            run("--user", "--uninstall")
            self.assertEqual(theirs.read_text(), "someone else's icon")


if __name__ == "__main__":
    unittest.main()
