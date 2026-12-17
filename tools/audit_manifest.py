"""Hash only committed audit inputs from HEAD. No runtime files or local edits."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile

ROOT = Path(__file__).resolve().parents[1]


def manifest():
    commit = subprocess.check_output(
        ["git", "rev-parse", "--verify", "HEAD^{commit}"], cwd=ROOT, text=True
    ).strip()
    files = {}
    with subprocess.Popen(
        ["git", "archive", "--format=tar", commit],
        cwd=ROOT, stdout=subprocess.PIPE
    ) as archive:
        with tarfile.open(fileobj=archive.stdout, mode="r|") as stream:
            for item in stream:
                if item.isdir():
                    continue
                if not item.isfile() or item.name in files:
                    raise ValueError("unexpected archive member")
                digest = hashlib.sha256()
                with stream.extractfile(item) as reader:
                    for block in iter(lambda: reader.read(65536), b""):
                        digest.update(block)
                files[item.name] = digest.hexdigest()
        if archive.wait() or not {"src/node/main.rs", "Cargo.lock"}.issubset(files):
            raise ValueError("incomplete archive")
    return dict(commit=commit, sha256=files)


def unique(pairs):
    data = dict(pairs)
    if len(data) != len(pairs):
        raise ValueError("duplicate manifest key")
    return data


def verify(expected, current):
    if expected != current:
        raise ValueError("revision, file set or digest mismatch")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", type=Path, help="compare an independent manifest to this HEAD")
    args = parser.parse_args()
    actual = manifest()
    if args.verify:
        with args.verify.open("rb") as source:
            raw = source.read((4 << 20) + 1)
        if len(raw) > 4 << 20:
            raise ValueError("manifest too large")
        verify(json.loads(raw, object_pairs_hook=unique), actual)
        print("Matched", actual["commit"], len(actual["sha256"]), "files")
    else:
        print(json.dumps(actual, sort_keys=True, indent=2))
