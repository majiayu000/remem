#!/usr/bin/env python3
"""Regression coverage for platform entries in published runtime manifests."""

import unittest

from check_plugin_version_sync import RELEASE_PLATFORMS, release_metadata_errors


def validate(assets):
    version = "1.2.3"
    return release_metadata_errors(
        version, {version}, f"https://example.invalid/releases/download/v{version}",
        assets, "published",
    )


class ReleaseAssetShapeTests(unittest.TestCase):
    def setUp(self):
        self.assets = {
            key: {"file": f"remem-{key}.tar.gz", "sha256": "a" * 64}
            for key in RELEASE_PLATFORMS
        }

    def test_valid_assets(self):
        self.assertEqual(validate(self.assets), [])

    def test_present_platform_requires_an_object(self):
        for key in RELEASE_PLATFORMS:
            for value in (None, False, 2, "remem.tar.gz", [], [{}]):
                with self.subTest(key=key, value=value):
                    self.assertEqual(
                        validate({**self.assets, key: value}),
                        [f"asset {key} must be an object"],
                    )

    def test_absent_platform_keeps_missing_diagnostic(self):
        del self.assets["linux-x64"]
        self.assertEqual(
            validate(self.assets),
            ["remem-releases.json is missing assets for: linux-x64"],
        )


if __name__ == "__main__":
    unittest.main()
