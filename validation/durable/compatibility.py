"""Probe the pinned SQLite dependencies without changing TurnForge's lockfile."""
import json
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
CORE = 'agent-effects = "=0.2.1"'
EFFECTS = CORE + '\nagent-effects-sqlite = "=0.2.1"\nsqlx = {version = "=0.9.1", default-features = false}'
DURARE = ('durare = {version = "=0.5.0", default-features = false, features = ["sqlite"]}\n'
          'sqlx = {version = "=0.8.6", default-features = false}')


def check(label, deps, sqlite=True, features=()):
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp)
        (path / 'src').mkdir()
        (path / 'src/lib.rs').write_text('')
        (path / 'Cargo.toml').write_text(f"""[workspace]
[package]
name = "durable-compat"
version = "0.0.0"
edition = "2024"
publish = false
[dependencies]
turnforge = {{ path = {json.dumps(str(ROOT))}, default-features = {str(sqlite).lower()}, features = {json.dumps(features)} }}
{deps}
""")
        result = subprocess.run(
            ['cargo', 'check', '--offline', '--quiet', '--target-dir', str(ROOT / 'target/validation')],
            cwd=path, capture_output=True, text=True, check=False,
        )
        if result.returncode == 0:
            print(label, 'compatible', flush=True)
        elif 'libsqlite3-sys' in result.stderr and 'links' in result.stderr:
            print(label, 'SQLite link conflict', result.stderr, flush=True)
            if not sqlite or deps == CORE:
                raise SystemExit(1)
        else:
            raise SystemExit(result.stderr)


if __name__ == '__main__':
    check('agent-effects core + TurnForge SQLite', CORE)
    for name, candidate in [('agent-effects-sqlite', EFFECTS), ('durare SQLite', DURARE)]:
        check(name + ' + TurnForge SQLite', candidate)
        check(name + ' + TurnForge without SQLite', candidate, sqlite=False)
        check(name + ' + TurnForge acp-runtime', candidate, sqlite=False, features=['acp-runtime'])
    check('agent-effects-sqlite + TurnForge host features', EFFECTS, sqlite=False,
          features=['acp-runtime', 'chord', 'durable-effects', 'code-mode'])
