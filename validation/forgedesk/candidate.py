"""Stage the native package for Git testing or crates.io without changing either checkout."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess


REV = "c4cfe96a021d3ad5a9219d685331b5d7bde8b0dd"


def replace_once(path, old, new):
    text = path.read_text()
    if text.count(old) != 1:
        raise ValueError(f"Expected one {old!r} in {path}")
    path.write_text(text.replace(old, new))


def verify_lock(project, client, env, *, prime=False):
    """Let Cargo resolve the Git source. Reject any other lockfile changes."""
    lock = project / "Cargo.lock"
    before = lock.read_text()
    result = subprocess.check_output(
        ["cargo", "tree", "-p", "acp-client", "--depth", "0", *([] if prime else ["--offline"])],
        cwd=project, env=env, text=True)
    source = f'source = "git+{client.as_uri()}?rev={REV}#{REV}"\n'
    current = lock.read_text()
    if current.count(source) != 1 or current.replace(source, "") != before:
        raise ValueError(f"Unexpected lock changes in {project} for {REV}")
    if f"#{REV[:8]}" not in result or current.count('name = "acp-client"\n') != 1:
        raise ValueError(f"Expected just one Git client, got {result}")
    print(f"Verified single pinned client for {project.name}: {result.strip()}", flush=True)


def native_sources(root, dest):
    """Stage the production library without the legacy adapter or mock peers."""
    source = root / "bindings/native"
    if dest.is_relative_to(source):
        raise ValueError("Keep generated candidates outside the source package")
    dest.mkdir(parents=True, exist_ok=False)
    preview = source / "preview"
    shutil.copytree(source / "src", dest / "src", ignore=shutil.ignore_patterns("legacy.rs"))
    shutil.copyfile(source / "README.md", dest / "README.md")
    shutil.copyfile(root / "LICENSE-MIT", dest / "LICENSE-MIT")
    manifest = dest / "Cargo.toml"
    text = (preview / "Cargo.toml").read_text()
    # The preview explicitly locates shared targets outside its own directory.
    manifest.write_text(text[:text.index("[lib]")] + text[text.index("[workspace]"):])


def registry_sources(root, dest):
    """Only the generated package can publish, with both dependencies from crates.io."""
    native_sources(root, dest)
    manifest = dest / "Cargo.toml"
    replace_once(manifest, "publish = false", 'publish = ["crates-io"]')
    for dep, path in [("turnforge", "../../.."), ("acp-client", "../../../../acp-client")]:
        replace_once(manifest, f'{dep} = {{ path = "{path}", version = "=', f'{dep} = {{ version = "=')


def stage(root, dest, client, env):
    """Build from the runtime manifest, with normal Cargo library and test discovery."""
    native_sources(root, dest)
    source = root / "bindings/native"
    preview = source / "preview"
    shutil.copytree(source / "tests", dest / "tests")
    for test in (preview / "tests").iterdir():
        target = dest / "tests" / test.name
        if target.exists():
            raise ValueError(f"Conflicting test target: {test.name}")
        if test.is_dir():
            shutil.copytree(test, target)
        else:
            shutil.copyfile(test, target)
    shutil.copyfile(preview / "Cargo.lock", dest / "Cargo.lock")
    manifest = dest / "Cargo.toml"
    replace_once(manifest, 'path = "../../.."', "path = " + json.dumps(str(root)))
    replace_once(manifest, 'path = "../../../../acp-client"',
                 f'git = {json.dumps(client.as_uri())}, rev = "{REV}"')
    verify_lock(dest, client, env, prime=True)


def migrate_app(app, client, env):
    replace_once(app / "Cargo.toml", '"../turnforge/bindings/native/preview"',
                 '"../turnforge/bindings/native"')
    verify_lock(app, client, env)

if __name__ == "__main__":
    root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="New directory for the candidate")
    parser.add_argument("--registry", action="store_true", help="Stage a version-only crate for crates.io")
    parser.add_argument("--client", type=Path, default=root.parent / "acp-client")
    args = parser.parse_args()
    if args.output.exists():
        parser.error("Choose a new output directory")
    if args.registry:
        registry_sources(root, args.output.resolve())
    else:
        stage(root, args.output.resolve(), args.client.resolve(), os.environ)
