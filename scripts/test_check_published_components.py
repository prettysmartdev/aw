"""Offline regressions for the nightly release selection and registry checks."""

import importlib.util
import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("registry", Path(__file__).with_name("check-published-components.py"))
registry = importlib.util.module_from_spec(spec)
spec.loader.exec_module(registry)
DIGEST = "a" * 64
TABLE = f'pub(crate) const VERSION: &str = "0.2.0";\n    ("released", Some("{DIGEST}"), None,\n'


class RegistryTests(unittest.TestCase):
    def inventory(self, table=TABLE, names="aw-released\n"):
        with patch.object(registry, "git", side_effect=["", "b" * 64, "c" * 64, table, names]) as git:
            result = registry.release_inventory("v0.2.0")
            self.assertEqual(git.call_args_list[0].args, ("fetch", "--quiet", "--depth=1", "origin", "refs/tags/v0.2.0"))
            self.assertIn("b" * 64, git.call_args_list[-1].args[-1])
            return result

    def test_inventory_comes_from_release_not_new_components_on_main(self):
        self.assertEqual(self.inventory(), ("0.2.0", {"released": DIGEST}))

    def test_every_released_component_needs_a_pin(self):
        for table in (TABLE.replace(f'Some("{DIGEST}")', "None"), TABLE.replace(DIGEST, "bad"), "", TABLE + TABLE):
            with self.subTest(table=table), self.assertRaises(ValueError):
                self.inventory(table=table)
        for names in ("", "aw-released\naw-missing\n", "aw-other\n", "aw-released\naw-released\n"):
            with self.subTest(names=names), self.assertRaises(ValueError):
                self.inventory(names=names)

    def test_version_mismatch_and_invalid_tags_fail(self):
        with self.assertRaises(ValueError):
            self.inventory(table=TABLE.replace("0.2.0", "0.3.0"))
        for tag in ("main", "v0.2", "v0.2.0-rc1", "--upload-pack=bad"):
            with self.subTest(tag=tag), patch.object(registry, "git") as git, self.assertRaises(ValueError):
                registry.release_inventory(tag)
            git.assert_not_called()

    def test_missing_release_source_fails(self):
        with patch.object(registry, "git", side_effect=subprocess.CalledProcessError(1, "git")), self.assertRaises(subprocess.CalledProcessError):
            registry.release_inventory("v0.2.0")

    def test_patch_and_series_are_both_inspected_and_verified(self):
        result = subprocess.CompletedProcess([], 0, '{"sha256":"' + DIGEST + '"}')
        with patch.object(registry.subprocess, "run", return_value=result) as run:
            registry.check_components("aw", "0.2.0", {"released": DIGEST})
            self.assertEqual([call.args[0] for call in run.call_args_list], [
                ["aw", "inspect", "aw:released@0.2.0", "--json"],
                ["aw", "inspect", "aw:released@0.2", "--json"],
            ])

    def test_access_errors_and_bad_digests_never_pass(self):
        for error in (subprocess.CalledProcessError(1, "aw"), ValueError("invalid JSON")):
            with self.subTest(error=error), patch.object(registry.subprocess, "run", side_effect=error), self.assertRaises(type(error)):
                registry.check_components("aw", "0.2.0", {"released": DIGEST})
        for text in ('{}', '{"sha256":"' + "b" * 64 + '"}', 'invalid'):
            with self.subTest(text=text), patch.object(registry.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, text)), self.assertRaises((ValueError, KeyError)):
                registry.check_components("aw", "0.2.0", {"released": DIGEST})


if __name__ == "__main__":
    unittest.main()
