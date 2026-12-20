"""Exercise the trusted local ForgeDesk checkout with TurnForge, without editing it."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
DESK = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT.parent / "forge-desk"
BUILD = ROOT / "target" / "validation" / "desktop"
PEERS = DESK / "target" / "test-peer" / "bin"
for binary in ("codex-test-server", "acp-test-agent"):
    if not (PEERS / binary).is_file():
        sys.exit("Build ForgeDesk test peers first with scripts/build-test-peer.sh")

BUILD.mkdir(parents=True, exist_ok=True)
env = dict(os.environ, CARGO_TARGET_DIR=str(BUILD / "target"),
           FORGEDESK_TEST_CODEX=str(PEERS / "codex-test-server"))
with TemporaryDirectory(dir=BUILD) as temp:
    copy = Path(temp)
    shutil.copytree(DESK / "src", copy / "src")
    for name in ("Cargo.toml", "Cargo.lock"):
        shutil.copyfile(DESK / name, copy / name)
    with (copy / "Cargo.toml").open("a") as manifest:
        manifest.write("""
[workspace]

[patch."https://github.com/yitom486/turnforge"]
turnforge = { path = "../../../.." }

""")
    subprocess.run(["patch", "--batch", "--forward", "--fuzz=0", "-p1", "-i",
                    str(HERE / "usage.patch")], cwd=copy, check=True)
    tree = subprocess.check_output(
        ["cargo", "tree", "--offline", "-p", "turnforge", "--depth", "0"],
        cwd=copy, env=env, text=True,
    )
    if f"({ROOT})" not in tree:
        sys.exit("Cargo did not select local TurnForge")
    subprocess.run(["cargo", "test", "--offline", "--locked", "--", "--include-ignored"],
                   cwd=copy, env=env, check=True)

    # The subscriber and its dependencies only enter the separate probe build.
    with (copy / "Cargo.toml").open("a") as manifest:
        manifest.write("""
[dev-dependencies]
tracing = "0.1"
tracing-subscriber = { version = "0.3", default-features = false, features = ["fmt"] }
""")
    with (copy / "src/acp_tests.rs").open("a") as tests:
        tests.write("\n" + (HERE / "probe.rs").read_text())
    probe = "tests::acp_tests::turnforge_desktop_usage"
    result = subprocess.run(
        ["cargo", "test", "--offline", "--", "--exact", probe],
        cwd=copy, env=env, text=True, stdout=subprocess.PIPE,
    )
    print(result.stdout)
    result.check_returncode()
    if "1 passed" not in result.stdout:
        sys.exit("The usage probe did not run")
