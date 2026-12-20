"""Offline Cargo package rehearsal for the current sources. Never upload packages."""
import json
import re
import shutil
import subprocess

REV = "b5877b3a0dc07bb3ae637662745937718fb5c947"


def version(manifest):
    return re.search(r'^version = "([^"]+)"$', manifest.read_text(), re.M)[1]


def prepare(root, work, client, env):
    """Rehearse Cargo's version-only dependencies without uploading either package."""
    staging = work / "packages"
    core, protocol = staging / "turnforge", staging / "acp-client"
    protocol.mkdir(parents=True)
    archive = subprocess.check_output(["git", "-C", client, "archive", REV])
    subprocess.run(["tar", "-x", "-C", protocol], input=archive, check=True)
    (staging / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["turnforge", "acp-client"]\nresolver = "3"\n')
    shutil.copyfile(root / "Cargo.lock", staging / "Cargo.lock")
    shutil.copytree(root / "src", core / "src")
    for name in ("LICENSE-MIT", "README.md"):
        shutil.copyfile(root / name, core / name)
    manifest = (root / "Cargo.toml").read_text().split("[workspace]")[0]
    git = f'git = "https://github.com/yitom486/acp-client-rs", rev = "{REV}"'
    if manifest.count(git) != 1:
        raise ValueError("Unexpected acp-client revision")
    (core / "Cargo.toml").write_text(manifest.replace(git, 'path = "../acp-client"'))
    target = root / "target/validation/cargo-check"
    subprocess.run(["cargo", "package", "--workspace", "--offline", "--allow-dirty",
                    "--features", "turnforge/native,turnforge/chord", "--target-dir", target],
                   cwd=staging, env=env, check=True)
    packages = {}
    for dep in (core, protocol):
        name = f"{dep.name}-{version(dep / 'Cargo.toml')}"
        package = target / "package" / name
        if not (package / "src/lib.rs").is_file() or not (package.parent / f"{name}.crate").is_file():
            raise ValueError(f"Missing verified package: {name}")
        packages[dep.name] = package
    package = packages["turnforge"]
    if (package / "LICENSE-MIT").read_bytes() != (root / "LICENSE-MIT").read_bytes():
        raise ValueError("Changed MIT license")
    manifest = (package / "Cargo.toml").read_text()
    client_dep = manifest.split("[dependencies.acp-client]")[1].split("\n[", 1)[0]
    required = version(protocol / "Cargo.toml")
    if (f'version = "={required}"' not in client_dep or "optional = true" not in client_dep
            or re.search(r"^(git|path|registry) =", client_dep, re.M) or "turnforge-native" in manifest):
        raise ValueError("Expected a version-only optional acp-client")
    return packages


def configure(app, packages):
    """Keep version-only app manifests. Route the unpublished crates locally for testing."""
    directory = app / ".cargo"
    directory.mkdir()
    config = "[patch.crates-io]\n" + "".join(
        f"{name} = {{ path = {json.dumps(str(path))} }}\n" for name, path in packages.items())
    (directory / "config.toml").write_text(config)
    return version(packages["turnforge"] / "Cargo.toml")
