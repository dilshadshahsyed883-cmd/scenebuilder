"""Browser discovery follows the cache layout created by HyperFrames CLI."""
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from cloud_render.scenebuilder.gpu.hyperframes_remote import _find_browser


class HyperFramesBrowserDiscoveryTests(unittest.TestCase):
    def test_resolves_pinned_headless_shell_from_hyperframes_cache(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            browser = (root / "hyperframes" / "chrome" / "chrome-headless-shell"
                       / "linux-158.0.8127.107" / "chrome-headless-shell-linux64"
                       / "chrome-headless-shell")
            browser.parent.mkdir(parents=True)
            browser.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            browser.chmod(0o755)
            env = {
                "HYPERFRAMES_BROWSER_PATH": "",
                "HYPERFRAMES_CHROME_PATH": "",
                "PUPPETEER_EXECUTABLE_PATH": "",
                "HYPERFRAMES_CACHE_DIR": str(root / "hyperframes"),
                "PUPPETEER_CACHE_DIR": str(root / "puppeteer"),
                "PLAYWRIGHT_BROWSERS_PATH": str(root / "playwright"),
            }
            with patch.dict(os.environ, env), patch(
                "cloud_render.scenebuilder.gpu.hyperframes_remote.shutil.which",
                return_value=None,
            ):
                self.assertEqual(_find_browser(), browser.resolve())
