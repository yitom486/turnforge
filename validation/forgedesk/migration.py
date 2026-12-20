"""Reopen a disposable TurnForge v0.1.4 ledger with local TurnForge and a pinned Rust client."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

import crates

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("desk", nargs="?", type=Path, default=ROOT.parent / "forge-desk")
parser.add_argument("client", nargs="?", type=Path, default=ROOT.parent / "acp-client")
parser.add_argument("--legacy-desk", type=Path,
                    help="Seed with this pre-migration ForgeDesk, then reopen with the migrated desk using turnforge/native.")
parser.add_argument("--peers", type=Path, help="Directory with the two pinned ForgeDesk test binaries")
parser.add_argument("--crate-candidate", action="store_true",
                    help="Test an offline package rehearsal instead of the local checkout")
parser.add_argument("--git-candidate", "--preview", action="store_true",
                    help="Compatibility alias for testing the current checkout")
args = parser.parse_args()
if args.crate_candidate and (not args.legacy_desk or args.git_candidate):
    parser.error("--crate-candidate requires --legacy-desk and no preview flags")
DESK = args.desk.resolve()
CLIENT = args.client.resolve()
DUAL = args.legacy_desk is not None
LEGACY = args.legacy_desk.resolve() if DUAL else DESK
BUILD = ROOT / "target" / "validation" / "desktop"
PEERS = (args.peers or DESK / "target" / "test-peer" / "bin").resolve()
EXE = ".exe" if os.name == "nt" else ""
if DUAL and LEGACY == DESK:
    parser.error("--legacy-desk must be different from the migrated desk")
if "turnforge-native" in (LEGACY / "Cargo.toml").read_text():
    parser.error("Seed requires the pre-migration app. Pass --legacy-desk PATH to its sources.")
for name in ("codex-test-server", "acp-test-agent"):
    if not (PEERS / (name + EXE)).is_file():
        sys.exit("Build locked ForgeDesk test peers with scripts/build-test-peer.sh first")


def copy_app(source, dest, stage):
    dest.mkdir()
    for name in ("Cargo.toml", "Cargo.lock"):
        shutil.copyfile(source / name, dest / name)
    shutil.copytree(source / "src", dest / "src")
    tests = dest / "src/acp_tests.rs"
    code = tests.read_text()
    upgrade = (HERE / "migration.rs").read_text()
    isolation = (HERE / "isolated_interactions.rs").read_text()
    # Allow an old temporary seed that contains this exact pair of fixtures.
    code = code.removesuffix(upgrade + "\n" + isolation)
    if "fn turnforge_upgrade(" in code:
        sys.exit(f"Unexpected existing migration test in {source}")
    if "fn turnforge_isolated_interactions(" not in code:
        if DUAL and stage == "reopen":
            sys.exit("Migrated ForgeDesk is missing its interaction isolation test")
        code += "\n" + isolation
    tests.write_text(code + "\n" + upgrade)
    # Keep the two binaries distinct even with a shared Cargo dependency cache.
    with (dest / "Cargo.toml").open("a") as manifest:
        manifest.write(f'\n[workspace]\n[[bin]]\nname = "forge-desk-{stage}"\npath = "src/main.rs"\n')


def cargo(cwd, *params):
    return subprocess.check_output(["cargo", *params], cwd=cwd, env=env, text=True)


def test(app, stage):
    env["FORGEDESK_MIGRATION_STAGE"] = stage
    print(f"Testing {stage} with forge-desk-{stage}", flush=True)
    result = subprocess.run(
        ["cargo", "test", "--bin", f"forge-desk-{stage}", "--locked", "--offline",
         "--", "--include-ignored"], cwd=app, env=env, text=True, stdout=subprocess.PIPE)
    print(result.stdout, flush=True)
    result.check_returncode()
    required = ["acp_tests::turnforge_upgrade", "acp_tests::turnforge_isolated_interactions"]
    if DUAL and stage == "reopen":
        required += ["desktop_sources_do_not_import_agent_protocols",
                     "acp_tests::account_scoped_queue_and_replay_use_the_same_native_identity",
                     "acp_tests::closing_a_view_still_drains_cancellation_and_expires_its_reply"]
    lines = set(result.stdout.splitlines())
    for name in required:
        if f"test tests::{name} ... ok" not in lines:
            sys.exit(f"Missing successful {stage} test {name}")


def configure_app(app, packages):
    # Preserve the real host's feature choices, including opt-in native extensions.
    path = app / "Cargo.toml"
    text = path.read_text()
    entry = re.search(r'^turnforge\s*=\s*\{([^\n]*)\}\s*$', text, re.M)
    if not entry:
        sys.exit("Expected a turnforge dependency")
    spec = entry[1]
    if 'package = "turnforge-native"' in spec:
        spec = spec.replace('package = "turnforge-native", ', '')
        spec = spec.replace('features = [', 'features = ["native", ')
    source = dependency(app, packages)
    spec, count = re.subn(r'path = "\.\./turnforge(?:/bindings/native(?:/preview)?)?"', lambda _: source, spec)
    if count != 1:
        sys.exit("Expected a local TurnForge path")
    path.write_text(text[:entry.start(1)] + spec + text[entry.end(1):])
    # Let Cargo update only the disposable copy for the changed runtime graph.
    check_runtime(app, packages)
    data = json.loads(cargo(app, "metadata", "--format-version", "1", "--no-deps",
                            "--locked", "--offline"))
    deps = data["packages"][0]["dependencies"]
    forbidden = {"acp-client", "agent-client-protocol", "agent-client-protocol-schema", "turnforge-native"}
    found = {d["name"] for d in deps} & forbidden
    if found:
        sys.exit(f"Unexpected direct dependencies in migrated app: {sorted(found)}")
    runtime = [d for d in deps if d["name"] == "turnforge"]
    if len(runtime) != 1 or not {"native", "chord"}.issubset(runtime[0]["features"]):
        sys.exit("Expected one turnforge with native and chord")
    print("Verified migrated app uses only turnforge for its runtime", flush=True)


def dependency(app, packages):
    if packages:
        version = crates.configure(app, packages)
        return f'version = "={version}"'
    return "path = " + json.dumps(str(ROOT))


def check_runtime(app, packages):
    for name in ("turnforge", "acp-client"):
        tree = cargo(app, "tree", "--offline", "-p", name, "--depth", "0")
        source = packages.get(name) if packages else ROOT if name == "turnforge" else None
        if source and f"({source})" not in tree:
            sys.exit(f"Unexpected {name} source: {tree}")
        if not source and crates.REV[:8] not in tree:
            sys.exit(f"Expected pinned client: {tree}")


BUILD.mkdir(parents=True, exist_ok=True)
with TemporaryDirectory(dir=BUILD) as temp:
    work = Path(temp)
    seed, reopen = work / "seed", work / "forge-desk"
    copy_app(LEGACY, seed, "seed")
    copy_app(DESK, reopen, "reopen")
    env = dict(os.environ, CARGO_TARGET_DIR=str(BUILD / "target"),
               FORGEDESK_TEST_CODEX=str(PEERS / ("codex-test-server" + EXE)),
               FORGEDESK_MIGRATION_DIR=str(work / "ledger"))

    for package, rev in [("turnforge", "1051d50739dd64da98fafbf01bf3dd0d14cb775d"),
                         ("acp-client", "29ad5a2b6eb1dfac901339d4d907d4cbbe86e2e4")]:
        tree = cargo(seed, "tree", "--locked", "--offline", "-p", package, "--depth", "0")
        if rev[:8] not in tree or f'#{rev}"' not in (seed / "Cargo.lock").read_text():
            sys.exit(f"Unexpected baseline {tree}")

    packages = crates.prepare(ROOT, work, CLIENT, env) if args.crate_candidate else None
    if DUAL:
        configure_app(reopen, packages)
    else:
        # Retain the old app's own client while testing the new core.
        with (reopen / "Cargo.toml").open("a") as manifest:
            manifest.write('\n[patch."https://github.com/yitom486/turnforge"]\n')
            manifest.write(f'turnforge = {{ path = {json.dumps(str(ROOT))} }}\n')
        if f"({ROOT})" not in cargo(reopen, "tree", "--offline", "-p", "turnforge", "--depth", "0"):
            sys.exit("Expected local TurnForge")
    test(seed, "seed")
    test(reopen, "reopen")

    env["CARGO_TARGET_DIR"] = str(ROOT / "target/native")
    consumer = work / "consumer"
    (consumer / "src").mkdir(parents=True)
    shutil.copyfile(HERE / "consumer.rs", consumer / "src/main.rs")
    (consumer / "Cargo.toml").write_text(f"""
[workspace]
[package]
name = "turnforge-desktop-consumer"
version = "0.0.0"
edition = "2024"
[dependencies]
turnforge = {{ {dependency(consumer, packages)}, features = ["native", "chord"] }}
""")
    check_runtime(consumer, packages)
    subprocess.run(["cargo", "run", "--offline", "--locked"], cwd=consumer, env=env, check=True)
