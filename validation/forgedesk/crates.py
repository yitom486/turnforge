"""Offline Cargo package rehearsal for the current sources. Never upload packages."""
import json
import re
import shutil
import subprocess

import candidate


def version(manifest):
    return re.search(r'^version = "([^"]+)"$', manifest.read_text(), re.M)[1]


def prepare(root, work, client, env):
    """Use a disposable workspace so Cargo verifies the three crates together."""
    staging = work / "packages"
    staging.mkdir()
    core, protocol, native = (staging / name for name in ("turnforge", "acp-client", "turnforge-native"))
    (staging / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["turnforge", "acp-client", "turnforge-native"]\nresolver = "3"\n')
    shutil.copyfile(root / "bindings/native/preview/Cargo.lock", staging / "Cargo.lock")
    for origin, dest in [(root, core), (client, protocol)]:
        shutil.copytree(origin / "src", dest / "src")
        shutil.copyfile(origin / "README.md", dest / "README.md")
        manifest = (origin / "Cargo.toml").read_text().split("[workspace]")[0]
        if (origin / "LICENSE-MIT").exists():
            shutil.copyfile(origin / "LICENSE-MIT", dest / "LICENSE-MIT")
        if dest == protocol:
            # The CLI test peers and examples belong to the separate fixture build.
            manifest = re.sub(r"(?ms)^\[\[(?:bin|example)\]\].*?(?=^\[|\Z)", "", manifest)
            manifest = manifest.replace("publish = false", 'publish = ["crates-io"]')
        (dest / "Cargo.toml").write_text(manifest)
    candidate.registry_sources(root, native)
    manifest = native / "Cargo.toml"
    candidate.replace_once(manifest, "[workspace]", "")
    # Let Cargo resolve the two unpublished workspace members for this rehearsal only.
    for dep in (core, protocol):
        candidate.replace_once(manifest, f'{dep.name} = {{ version =',
                               f'{dep.name} = {{ path = "../{dep.name}", version =')
    target = root / "target/validation/cargo-check"
    subprocess.run(["cargo", "package", "--workspace", "--offline", "--allow-dirty",
                    "--target-dir", target], cwd=staging, env=env, check=True)
    # Use only Cargo's verified, normalized package contents in the desktop graph.
    packages = {}
    for dep in (core, protocol, native):
        name = f"{dep.name}-{version(dep / 'Cargo.toml')}"
        package = target / "package" / name
        if not (package / "src/lib.rs").is_file() or not (package.parent / f"{name}.crate").is_file():
            raise ValueError(f"Missing verified package: {name}")
        if dep != protocol and (package / "LICENSE-MIT").read_bytes() != (root / "LICENSE-MIT").read_bytes():
            raise ValueError(f"Missing or changed MIT license in {name}")
        if dep == native:
            normalized = (package / "Cargo.toml").read_text()
            for upstream in (core, protocol):
                header = f"[dependencies.{upstream.name}]"
                section = normalized.split(header, 1)[-1].split("\n[", 1)[0]
                required = version(upstream / "Cargo.toml")
                if (header not in normalized or f'version = "={required}"' not in section
                        or re.search(r"^(git|path|registry) =", section, re.M)):
                    raise ValueError(f"Expected version-only dependency on {upstream.name}")
            if (package / "src/legacy.rs").exists():
                raise ValueError("Unexpected legacy source in the native crate")
        packages[dep.name] = package
    return packages


def configure(app, packages):
    """Keep version-only app manifests. Route the unpublished crates locally for testing."""
    directory = app / ".cargo"
    directory.mkdir()
    config = "[patch.crates-io]\n" + "".join(
        f"{name} = {{ path = {json.dumps(str(path))} }}\n" for name, path in packages.items())
    (directory / "config.toml").write_text(config)
    return version(packages["turnforge-native"] / "Cargo.toml")
