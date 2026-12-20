"""Reopen a disposable TurnForge v0.1.4 ledger with local TurnForge and a pinned Rust client."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

import candidate
import crates

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("desk", nargs="?", type=Path, default=ROOT.parent / "forge-desk")
parser.add_argument("client", nargs="?", type=Path, default=ROOT.parent / "acp-client")
parser.add_argument("--legacy-desk", type=Path,
                    help="Seed with this pre-migration ForgeDesk, then reopen with the migrated desk using preview.")
parser.add_argument("--preview", action="store_true", help="Test the local runtime catalog and groups")
parser.add_argument("--peers", type=Path, help="Directory with the two pinned ForgeDesk test binaries")
PREVIEWS = {
    candidate.REV[:7]: candidate.REV,
    "d980a0a": "d980a0a324d49cdb2b8acffb7e85cdd43ee9b7b0",
    "6b809e9": "6b809e9fa507a86de04122bfd71018288553c642",
    "cae28e8": "cae28e8aa553a5f1d3c5b90a26e39b4db80f8911",
    "edb3ee4": "edb3ee42a664b28f150ee5138dc3d42eab27606d",
    "647fc4c": "647fc4c19b514cd28b0927abd952970123e1c035",
}
parser.add_argument("--preview-rev", choices=PREVIEWS, help="Select a pinned runtime revision and enable preview")
modes = parser.add_mutually_exclusive_group()
modes.add_argument("--crate-candidate", action="store_true",
                   help="Test the desktop with local, versioned .crate archives")
modes.add_argument("--git-candidate", action="store_true",
                    help="Rehearse switching a desktop copy to the native Git release candidate")
args = parser.parse_args()
if args.git_candidate or args.crate_candidate:
    if not args.legacy_desk:
        parser.error("Candidate testing requires --legacy-desk")
    if args.preview_rev and args.preview_rev != candidate.REV[:7]:
        parser.error("Candidate testing requires the recommended runtime revision")
    args.preview_rev = candidate.REV[:7]
DESK = args.desk.resolve()
CLIENT = args.client.resolve()
DUAL = args.legacy_desk is not None
LEGACY = args.legacy_desk.resolve() if DUAL else DESK
PREVIEW = DUAL or args.preview or args.preview_rev is not None
REV = (PREVIEWS[args.preview_rev or "cae28e8"] if PREVIEW
       else "dc5bf2110e3e9deb0b8082f21520114e545e89d7")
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


def check_migrated_app(app, native, version=None):
    # Package names are reported even when aliased in Cargo.toml.
    data = json.loads(cargo(app, "metadata", "--format-version", "1", "--no-deps",
                            "--locked", "--offline"))
    deps = data["packages"][0]["dependencies"]
    forbidden = {"acp-client", "agent-client-protocol", "agent-client-protocol-schema", "turnforge"}
    found = {d["name"] for d in deps} & forbidden
    if found:
        sys.exit(f"Unexpected direct dependencies in migrated app: {sorted(found)}")

    def matches(d):
        if version:
            return d["req"] == f"={version}" and not d.get("path") and (d.get("source") or "").startswith("registry+")
        return Path(d.get("path") or "").resolve() == native

    if not any(d["name"] == "turnforge-native" and d.get("rename") == "turnforge"
               and "chord" in d["features"] and matches(d) for d in deps):
        sys.exit(f"Expected turnforge-native from {native} with chord")
    print("Verified migrated app uses only turnforge-native for its runtime", flush=True)


BUILD.mkdir(parents=True, exist_ok=True)
with TemporaryDirectory(dir=BUILD) as temp:
    work = Path(temp)
    seed, reopen = work / "seed", work / "forge-desk"
    copy_app(LEGACY, seed, "seed")
    copy_app(DESK, reopen, "reopen")
    if DUAL:
        # Only advance the local core in the temporary desktop copy, never the Git seed.
        lock = reopen / "Cargo.lock"
        old = 'name = "turnforge"\nversion = "0.1.4"\ndependencies = ['
        if old in lock.read_text():
            current = crates.version(ROOT / "Cargo.toml")
            candidate.replace_once(lock, old, old.replace("0.1.4", current))
    env = dict(os.environ, CARGO_TARGET_DIR=str(BUILD / "target"),
               FORGEDESK_TEST_CODEX=str(PEERS / ("codex-test-server" + EXE)),
               FORGEDESK_MIGRATION_DIR=str(work / "ledger"))

    for package, rev in [("turnforge", "1051d50739dd64da98fafbf01bf3dd0d14cb775d"),
                         ("acp-client", "29ad5a2b6eb1dfac901339d4d907d4cbbe86e2e4")]:
        tree = cargo(seed, "tree", "--locked", "--offline", "-p", package, "--depth", "0")
        if rev[:8] not in tree or f'#{rev}"' not in (seed / "Cargo.lock").read_text():
            sys.exit(f"Unexpected baseline {tree}")

    client = work / ("peer-sources" if args.git_candidate or args.crate_candidate else "acp-client")
    client.mkdir()
    archive = subprocess.check_output(["git", "-C", CLIENT, "archive", REV])
    subprocess.run(["tar", "-x", "-C", client], input=archive, check=True)
    native = ROOT / "bindings/native"
    if PREVIEW:
        with (client / "Cargo.toml").open("a") as manifest:
            manifest.write("\n[workspace]\n")
    version = None
    if args.crate_candidate:
        packages = crates.prepare(ROOT, work, client, env)
        native = packages["turnforge-native"]
        version = crates.configure(reopen, packages)
        candidate.replace_once(reopen / "Cargo.toml", 'path = "../turnforge/bindings/native/preview"',
                               f'version = "={version}"')
    elif args.git_candidate:
        native = work / "turnforge/bindings/native"
        candidate.stage(ROOT, native, CLIENT, env)
        candidate.migrate_app(reopen, CLIENT, env)
    elif PREVIEW:
        copy = work / "turnforge/bindings/native"
        shutil.copytree(native, copy, ignore=shutil.ignore_patterns("target"))
        native = copy / "preview"
        path = native / "Cargo.toml"
        manifest = path.read_text()
        core = 'path = "../../.."'
        if manifest.count(core) != 1:
            sys.exit("Unexpected preview manifest")
        path.write_text(manifest.replace(core, "path = " + json.dumps(str(ROOT))))

    if args.crate_candidate:
        expected = packages
    else:
        expected = {"turnforge": ROOT}
        if not args.git_candidate:
            expected["acp-client"] = client
    if DUAL:
        check_migrated_app(reopen, native, version)
        expected["turnforge-native"] = native
    else:
        # Compatibility mode: retest the old application's own protocol adapters.
        with (reopen / "Cargo.toml").open("a") as manifest:
            for repo, package in [("turnforge", "turnforge"), ("acp-client-rs", "acp-client")]:
                manifest.write(f'\n[patch."https://github.com/yitom486/{repo}"]\n')
                manifest.write(f'{package} = {{ path = {json.dumps(str(expected[package]))} }}\n')
    for package, path in expected.items():
        flags = ["--locked"] if DUAL else []
        tree = cargo(reopen, "tree", "--offline", *flags, "-p", package, "--depth", "0")
        if f"({path})" not in tree:
            sys.exit(f"Unexpected candidate {tree}")
    test(seed, "seed")
    test(reopen, "reopen")

    env["CARGO_TARGET_DIR"] = str(ROOT / "target/native")
    if PREVIEW and not args.crate_candidate:
        mode = "Git candidate" if args.git_candidate else "runtime preview"
        print(f"Testing {mode} at {REV}", flush=True)
        # The fixtures have identical Cargo package names across protocol revisions.
        peers_target = ROOT / "target/validation/runtime-peers" / REV
        peer_env = dict(env, CARGO_TARGET_DIR=str(peers_target), CARGO_PROFILE_DEV_DEBUG="0")
        subprocess.run(["cargo", "build", "--locked", "--offline", "--features",
                        "test-agent,runtimes", "--bin", "codex-test-server",
                        "--bin", "runtime-test-agent"], cwd=client, env=peer_env, check=True)
        env["TURNFORGE_RUNTIME_PEERS"] = str(peers_target / "debug")
        features = "chord" if REV == PREVIEWS["cae28e8"] else "chord,codex-reconcile"
        if REV in (PREVIEWS["6b809e9"], PREVIEWS["d980a0a"], candidate.REV):
            features += ",runtime-events"
        if REV in (PREVIEWS["d980a0a"], candidate.REV):
            features += ",runtime-mcp"
        if REV == candidate.REV:
            features += ",native-events"
        if args.git_candidate:
            subprocess.run(["cargo", "check", "--locked", "--offline", "--no-default-features",
                            "--features", features], cwd=native, env=env, check=True)
            subprocess.run(["cargo", "clippy", "--locked", "--offline", "--all-targets",
                            "--features", features, "--", "-D", "warnings"], cwd=native, env=env, check=True)
        subprocess.run(["cargo", "test", "--locked", "--offline", "--features", features,
                        "--", "--include-ignored"], cwd=native, env=env, check=True)

    # A clean, separate Cargo graph. The consumer has no direct protocol dependencies.
    consumer = work / "consumer"
    (consumer / "src").mkdir(parents=True)
    shutil.copyfile(HERE / "consumer.rs", consumer / "src/main.rs")
    if args.crate_candidate:
        crates.configure(consumer, packages)
        dependency = f'version = "={version}"'
    else:
        dependency = "path = " + json.dumps(str(native))
    (consumer / "Cargo.toml").write_text("""
[workspace]
[package]
name = "turnforge-desktop-consumer"
version = "0.0.0"
edition = "2024"
[dependencies]
turnforge = { package = "turnforge-native", NATIVE_SOURCE, features = ["chord"] }
""".replace("NATIVE_SOURCE", dependency))
    if args.crate_candidate:
        for package, path in packages.items():
            tree = cargo(consumer, "tree", "--offline", "-p", package, "--depth", "0")
            if f"({path})" not in tree:
                sys.exit(f"Unexpected standalone dependency {tree}")
    subprocess.run(["cargo", "run", "--offline"], cwd=consumer, env=env, check=True)
