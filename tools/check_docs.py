"""Check repository documentation and a fixed set of offline examples."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import tomllib
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]


def anchors(page):
    values = set()
    for heading in re.findall(r"^#{1,6} (.+)$", page, re.M):
        slug = re.sub(r"[^\w\- ]", "", heading.lower()).replace(" ", "-")
        name, i = slug, 0
        while name in values:
            i += 1
            name = f"{slug}-{i}"
        values.add(name)
    return values


def markdown(path):
    parts = re.split(r"^\x60{3}([^\n]*)\n?", path.read_text(), flags=re.M)
    if len(parts) % 4 != 1:
        raise ValueError(f"unclosed code block in {path.name}")
    for i in range(1, len(parts), 4):
        lang, code = parts[i:i+2]
        if lang == "jsonl":
            for line in code.splitlines():
                json.loads(line)
        if lang == "json":
            json.loads(code)
    for link in re.findall(r"\]\(([^\s)]+)\)", "\n".join(parts[::4])):
        if re.match(r"[a-z]+:", link):
            continue
        name, _, tag = unquote(link).partition("#")
        target = (path.parent/name).resolve() if name else path
        if not target.is_relative_to(ROOT) or not target.exists():
            raise ValueError(f"{path.name} missing target {link}")
        if tag and target.suffix == ".md" and tag not in anchors(target.read_text()):
            raise ValueError(f"{path.name} missing heading {link}")


def expect(value, reason):
    if not value:
        raise ValueError(reason)


def check(binary):
    pages = [*ROOT.glob("*.md"), *(ROOT/"docs").rglob("*.md"),
             *(ROOT/"tests").rglob("*.md")]
    for page in pages:
        markdown(page)
    version = tomllib.loads((ROOT/"Cargo.toml").read_text())["package"]["version"]
    packages = tomllib.loads((ROOT/"Cargo.lock").read_text())["package"]
    expect([p["version"] for p in packages if p["name"] == "xrplite"] == [version], "lockfile")
    expect(subprocess.check_output([binary, "version"], text=True).strip() ==
           "XRPLite "+version, "CLI version")
    help_text = subprocess.check_output([binary, "--help"], text=True)
    for command in ("run", "check", "verify-store", "compact", "health", "backup", "restore",
                    "migrate-bodies", "rollback-bodies", "check-xrpld"):
        expect(command in help_text, "missing CLI usage for "+command)
    subprocess.run([binary, "check", "--config", ROOT/"deploy/local.cfg"], check=True)
    image = (ROOT/"Dockerfile").read_text()
    compose = (ROOT/"deploy/compose.yaml").read_text()
    guide = (ROOT/"docs/installation.md").read_text()
    toolchain = tomllib.loads((ROOT/"rust-toolchain.toml").read_text())["toolchain"]["channel"]
    expect("rust:"+toolchain+"-" in image and "USER 10001:10001" in image and "10001" in guide,
           "container toolchain or UID")
    for word in ("127.0.0.1:5105:5005", "127.0.0.1:6106:6006", "node:/var/lib/xrplite"):
        expect(word in compose and word in guide, "container configuration "+word)
    for path, ip in [("local.cfg", "127.0.0.1"), ("xrplite.cfg", "0.0.0.0")]:
        cfg = (ROOT/"deploy"/path).read_text()
        for port in (5005, 6006):
            expect(f"ip={ip}\nport={port}\n" in cfg, path+" listener")
    expect("xrpld 3.5.0" in (ROOT/"docs/verification.md").read_text() and
           "const REVIEWED: Version = Version([3, 5, 0]);" in (ROOT/"src/node/upstream.rs").read_text()
           and "xrpld 3.5.0" in (ROOT/"tools/protocol.py").read_text(), "reviewed xrpld pin")
    dashboard = json.loads((ROOT/"deploy/dashboard.json").read_text())
    expect(len(dashboard["panels"]) >= 8 and all(p["targets"] for p in dashboard["panels"]),
           "empty dashboard")
    print(f"Checked {len(pages)} guides, deployment examples and XRPLite {version}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT/"target/release/xrplite")
    check(parser.parse_args().binary)
