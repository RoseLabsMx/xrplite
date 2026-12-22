"""Native release rehearsal. Uses ephemeral signing material and never publishes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib

from audit_manifest import manifest

ROOT = Path(__file__).resolve().parents[1]
NOTICES = ["LICENSE", "THIRD_PARTY.md", "docs/xrpld-LICENSE.md",
           "docs/lz4-flex-LICENSE.txt", "docs/zstd-LICENSE.txt"]


def run(*args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True, stderr=subprocess.PIPE).strip()


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def inventory(host):
    data = json.loads(run("cargo", "metadata", "--locked", "--offline",
                          "--format-version", "1", "--filter-platform", host))
    lock = tomllib.loads((ROOT/"Cargo.lock").read_text())
    pins = {(p["name"], p["version"]): p.get("checksum") for p in lock["package"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    seen, todo = set(), [data["resolve"]["root"]]
    while todo:
        key = todo.pop()
        if key in seen:
            continue
        seen.add(key)
        todo.extend(d["pkg"] for d in nodes[key]["deps"]
                    if any(k["kind"] != "dev" for k in d["dep_kinds"]))
    crates = []
    for pkg in data["packages"]:
        if pkg["id"] in seen:
            crates.append(dict(name=pkg["name"], version=pkg["version"], license=pkg["license"],
                               features=nodes[pkg["id"]]["features"],
                               checksum=pins[pkg["name"], pkg["version"]]))
    return crates


def native(binary, host):
    if "darwin" in host:
        return sorted(Path(line.strip().split(" (")[0]).name
                      for line in run("otool", "-L", binary).splitlines()[1:])
    return sorted(re.findall(r"Shared library: \[([^\]]+)\]", run("readelf", "-d", binary)))


def checksums(folder):
    return "".join(f"{sha(f)}  {f.name}\n" for f in sorted(folder.iterdir())
                   if f.name not in {"SHA256SUMS", "test.sig"})


def verify(folder):
    if (folder/"SHA256SUMS").read_text() != checksums(folder):
        raise ValueError("artifact digest mismatch")
    run("openssl", "pkeyutl", "-verify", "-pubin", "-inkey", "test-public.pem", "-rawin",
        "-in", "SHA256SUMS", "-sigfile", "test.sig", cwd=folder)


def sign(folder, temp):
    key = temp/"ephemeral.pem"
    run("openssl", "genpkey", "-algorithm", "ED25519", "-out", key)
    run("openssl", "pkey", "-in", key, "-pubout", "-out", folder/"test-public.pem")
    (folder/"SHA256SUMS").write_text(checksums(folder))
    run("openssl", "pkeyutl", "-sign", "-inkey", key, "-rawin", "-in",
        folder/"SHA256SUMS", "-out", folder/"test.sig")
    verify(folder)
    with tempfile.TemporaryDirectory(dir=temp) as scratch:
        altered = Path(scratch)/"test"
        shutil.copytree(folder, altered)
        with (altered/"xrplite").open("ab") as f:
            f.write(b"tamper")
        try:
            verify(altered)
        except ValueError:
            pass
        else:
            raise ValueError("accepted changed binary")
        (altered/"SHA256SUMS").write_text(checksums(altered))
        try:
            verify(altered)
        except subprocess.CalledProcessError:
            pass
        else:
            raise ValueError("accepted replacement checksums")


def build(folder, temp, repeat):
    host = re.search(r"^host: (.+)$", run("rustc", "-vV"), re.M)[1]
    version = tomllib.loads((ROOT/"Cargo.toml").read_text())["package"]["version"]
    binary = folder/"xrplite"
    inputs = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml"] + [
        str(p.relative_to(ROOT)) for p in sorted((ROOT/"src").rglob("*.rs"))]
    digests = {name: sha(ROOT/name) for name in inputs}
    audit = manifest()
    clean = not run("git", "status", "--porcelain") and all(
        audit["sha256"].get(k) == v for k, v in digests.items())
    builds = []
    for i in range(2 if repeat else 1):
        src = temp/str(i)
        for name in inputs:
            (src/name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT/name, src/name)
            if sha(src/name) != digests[name]:
                raise ValueError("source changed")
        subprocess.run(["cargo", "build", "--locked", "--offline", "--release", "-j", "2"],
                       check=True, cwd=src, env=dict(os.environ, CARGO_TARGET_DIR=str(src/"target")))
        compiled = src/"target/release/xrplite"
        builds.append(sha(compiled))
        if not i:
            shutil.copyfile(compiled, binary)
            binary.chmod(0o700)
    if run(binary, "version") != f"XRPLite {version}":
        raise ValueError("version mismatch")
    for name in NOTICES:
        shutil.copyfile(ROOT/name, folder/Path(name).name)
    provenance = dict(rehearsal=True, version=version, head=audit["commit"], clean=clean,
                      inputs=digests, host=host, compiler=run("rustc", "-vV"),
                      cargo=run("cargo", "-V"), flags=["--locked", "--offline", "--release", "-j", "2"],
                      builds=builds, same_bytes=builds[0] == builds[-1] if repeat else None)
    sbom = dict(scope="Cargo normal/build graph and direct native references",
                packages=inventory(host), native=native(binary, host))
    for name, value in [("provenance", provenance), ("sbom", sbom), ("head-audit", audit)]:
        (folder/(name+".json")).write_text(json.dumps(value, sort_keys=True, indent=2)+"\n")
    sign(folder, temp)
    print(json.dumps(dict(verified=True, clean=clean, builds=builds, target=host,
                          packages=len(sbom["packages"]), native=sbom["native"])))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--repeat", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    dest = args.output.absolute()
    dest.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory() as work:
        build(dest, Path(work), args.repeat)
