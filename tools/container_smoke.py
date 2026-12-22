"""Use an isolated, offline Compose project with a fresh disposable volume."""
import argparse
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time


def rehearse(image, tmpfs):
    project = "xrplite-test-" + secrets.token_hex(8)
    with tempfile.TemporaryDirectory() as temp:
        base = Path(temp)
        config = Path("deploy/xrplite.cfg").read_text().replace(
            "[node]", "[guard_path]\n/var/lib/xrplite/protected\n[node]\nxrpld_version_check=false")
        for name, text in [("test", config), ("restore", config.replace("/mainnet", "/restored"))]:
            path = base / (name+".cfg")
            path.write_text(text)
            path.chmod(0o644)
        override = base/"isolated.json"
        storage = {"volumes": {"node": {"driver": "local", "driver_opts": {
            "type": "tmpfs", "device": "tmpfs", "o": "size=768m,uid=10001,gid=10001,mode=0700"
        }}}} if tmpfs else {}
        override.write_text(json.dumps({**storage, "services": {"xrplite": {
            "image": image, "network_mode": "none", "volumes": [
                f"{base}/test.cfg:/etc/xrplite/xrplite.cfg:ro",
                f"{base}/restore.cfg:/etc/xrplite/restore.cfg:ro"]}}}))
        prefix = ["docker", "compose", "-p", project, "-f", "deploy/compose.yaml", "-f", str(override)]

        def docker(*args, check=True):
            return subprocess.run(["docker", *args], check=check, capture_output=True,
                                  text=True, timeout=120)

        def compose(*args):
            return docker(*prefix[1:], *args).stdout.strip()

        cfg = "/etc/xrplite/xrplite.cfg"
        new = "/etc/xrplite/restore.cfg"
        store = "/var/lib/xrplite"
        def offline(*args):
            output = compose("run", "--rm", "--no-deps", "--pull", "never", "xrplite", *args)
            if not args[0].endswith("-bodies"):
                return json.loads(output)
        keeper = None
        try:
            config = json.loads(compose("config", "--format", "json"))
            service = config["services"]["xrplite"]
            if (service["network_mode"] != "none" or not service["read_only"] or
                    config["volumes"]["node"]["name"] != project+"_node" or
                    any(p["host_ip"] != "127.0.0.1" for p in service["ports"])):
                raise ValueError("unexpected isolation settings")
            if tmpfs:
                keeper = compose("run", "--detach", "--no-deps", "--pull", "never",
                                 "--entrypoint", "sleep", "xrplite", "300")
            for _ in range(2):
                cid = compose("run", "--detach", "--no-deps", "--pull", "never", "xrplite")
                user = docker("inspect", "-f", "{{.Config.User}}", cid).stdout.strip()
                if user != "10001:10001":
                    raise ValueError("unexpected container user")
                probe = ["exec", cid, "xrplite", "health", "--config", cfg]
                for _ in range(20):
                    response = docker(*probe, check=False)
                    if response.returncode == 0:
                        break
                    if docker("inspect", "-f", "{{.State.Running}}", cid).stdout.strip() == "false":
                        failure = docker("logs", "--tail", "3", cid).stderr
                        raise RuntimeError("offline startup failed " + failure)
                    time.sleep(1)
                else:
                    raise RuntimeError("liveness failed " + response.stderr)
                if docker(*probe, "--ready", check=False).returncode != 1:
                    raise RuntimeError("unexpected offline readiness")
                docker("stop", "--timeout", "60", cid)
                if docker("wait", cid).stdout.strip() != "0":
                    raise RuntimeError("unclean shutdown")
                docker("rm", cid)
                offline("verify-store", "--config", cfg)
            offline("backup", "--config", cfg, store+"/snapshot")
            offline("restore", "--config", new, store+"/snapshot", "--trusted-guard", store+"/protected")
            for op, version in [("rollback-bodies", 0), ("migrate-bodies", 1)]:
                offline(op, "--config", new)
                if offline("verify-store", "--config", new)["body_store_version"] != version:
                    raise RuntimeError("conversion did not persist")
            print("Offline container start, probes, restart, backup, restore and conversion passed")
        finally:
            if keeper:
                docker("stop", "--timeout", "5", keeper, check=False)
                docker("rm", keeper, check=False)
            compose("down", "--volumes", "--remove-orphans", "--timeout", "60")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    for key in ("COMPOSE_FILE", "COMPOSE_PROJECT_NAME"):
        os.environ.pop(key, None)
    parser.add_argument("--tmpfs", action="store_true", help="use a capped 768 MiB test volume")
    args = parser.parse_args()
    rehearse(args.image, args.tmpfs)
