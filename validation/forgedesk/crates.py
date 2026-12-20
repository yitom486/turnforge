"""Offline Cargo package rehearsal for the current sources. Never upload packages."""
import json
import re
import subprocess

REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def version(manifest):
    return re.search(r'^version = "([^"]+)"$', manifest.read_text(), re.M)[1]


def registry_entry(lock, name):
    """Require a single official registry package and its checksum in Cargo.lock."""
    matches = [part for part in lock.read_text().split("[[package]]")
               if part.strip().startswith(f'name = "{name}"\n')]
    if len(matches) != 1 or f'source = "{REGISTRY}"' not in matches[0]:
        raise ValueError(f"Expected one crates.io {name} in {lock}")
    entry = matches[0]
    return (re.search(r'^version = "([^"]+)"$', entry, re.M)[1],
            re.search(r'^checksum = "([a-f0-9]{64})"$', entry, re.M)[1])


def prepare(root, env):
    """Verify the actual root archive against the released client."""
    target = root / "target/validation/cargo-check"
    subprocess.run(["cargo", "package", "-p", "turnforge", "--locked", "--offline",
                    "--allow-dirty", "--features", "native,chord", "--target-dir", target],
                   cwd=root, env=env, check=True)
    name = f"turnforge-{version(root / 'Cargo.toml')}"
    package = target / "package" / name
    if not (package / "src/native.rs").is_file() or not (package.parent / f"{name}.crate").is_file():
        raise ValueError(f"Missing verified package: {name}")
    if (package / "LICENSE-MIT").read_bytes() != (root / "LICENSE-MIT").read_bytes():
        raise ValueError("Changed MIT license")
    manifest = (package / "Cargo.toml").read_text()
    client_dep = manifest.split("[dependencies.acp-client]")[1].split("\n[", 1)[0]
    required, checksum = registry_entry(root / "Cargo.lock", "acp-client")
    if registry_entry(package / "Cargo.lock", "acp-client") != (required, checksum):
        raise ValueError("Packaged client differs from the locked crates.io release")
    if (f'version = "={required}"' not in client_dep or "optional = true" not in client_dep
            or re.search(r"^(git|path|registry) =", client_dep, re.M) or "turnforge-native" in manifest):
        raise ValueError("Expected a version-only optional acp-client")
    return package


def configure(app, package):
    """Override only TurnForge during the pre-release rehearsal."""
    directory = app / ".cargo"
    directory.mkdir()
    config = f"[patch.crates-io]\nturnforge = {{ path = {json.dumps(str(package))} }}\n"
    (directory / "config.toml").write_text(config)
