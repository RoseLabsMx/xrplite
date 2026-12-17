"""A manifest must cover the same commit and exactly the same input files."""
import json
import unittest

from audit_manifest import unique, verify


class Audit(unittest.TestCase):
    def test_strict_match(self):
        files = {"src/node/main.rs": "a"*64}
        current = dict(commit="b"*40, sha256=files)
        verify(json.loads(json.dumps(current), object_pairs_hook=unique), current)
        for change in [dict(commit="0"*40), dict(sha256={}),
                       dict(sha256={"src/node/main.rs": "c"*64}),
                       dict(sha256={**files, "extra": "d"*64})]:
            with self.assertRaises(ValueError):
                verify({**current, **change}, current)

    def test_duplicate(self):
        with self.assertRaises(ValueError):
            json.loads('{"sha256":{"file":"x","file":"y"}}', object_pairs_hook=unique)


if __name__ == "__main__":
    unittest.main()
