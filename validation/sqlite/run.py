"""Build standalone release binaries and measure one child per fresh on-disk database."""
import argparse
import csv
import os
from pathlib import Path
import shutil
import sqlite3
import statistics
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
TARGET = HERE.parents[1] / "target/validation/sqlite"
MODES = ["direct", "blocking", "sqlx"]
# Tokio workers, clients, requests, write percentage
CASES = {
    "read": (1, 1, 20000, 0),
    "write": (1, 1, 300, 100),
    "mixed": (1, 16, 3000, 10),
    "mixed4": (4, 16, 3000, 10),
    "lock": (1, 1, 1, 100),
}
FIELDS = ["link", "sqlite", "case", "round", "mode", "ops_s", "p50_us", "p99_us",
          "max_late_us", "rss_kib", "bytes"]


def build(link):
    env = os.environ.copy()
    env["LIBSQLITE3_SYS_USE_PKG_CONFIG"] = "1" if link == "system" else "0"
    programs = {}
    for mode in MODES:
        driver = "sqlx" if mode == "sqlx" else "rusqlite"
        command = ["cargo", "build", "--release", "--locked", "--manifest-path",
                   HERE / driver / "Cargo.toml", "--target-dir", TARGET]
        if mode == "blocking":
            command.extend(["--features", "blocking"])
        subprocess.run(command, check=True, env=env)
        programs[mode] = TARGET / f"{link}-{mode}"
        shutil.copy2(TARGET / "release" / f"bench-{driver}", programs[mode])
    return programs


def measure(program, case):
    with tempfile.TemporaryDirectory(dir=TARGET) as tmp:
        args = ["/usr/bin/time", "-f", "%M", "-o", "rss", program, *map(str, CASES[case])]
        with subprocess.Popen(args, cwd=tmp, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              text=True) as child:
            info = child.stdout.readline().strip()
            if not info:
                raise RuntimeError("worker failed during setup")
            connection = None
            if case == "lock":
                connection = sqlite3.connect(Path(tmp) / "data.sqlite")
                connection.execute("BEGIN IMMEDIATE")
            try:
                child.stdin.write("go\n")
                child.stdin.flush()
                if connection:
                    time.sleep(0.075)
            finally:
                if connection:
                    connection.close()
            output, _ = child.communicate(timeout=30)
            if child.returncode:
                raise RuntimeError(f"{program} failed with status {child.returncode}")
        metrics = list(map(float, output.strip().split(",")))
        assert len(metrics) == 4
        if case == "lock":
            assert metrics[1] >= 70000, "write did not wait for the test lock"
        return info.split(",")[0], metrics + [int((Path(tmp) / "rss").read_text()),
                                               program.stat().st_size]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--link", choices=["bundled", "system"], default="bundled")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--mixed-rounds", type=int, help="override round count for both mixed cases")
    options = parser.parse_args()
    if options.rounds < 1 or (options.mixed_rounds is not None and options.mixed_rounds < 1):
        parser.error("rounds must be positive")
    programs = build(options.link)
    results = TARGET / f"{options.link}.csv"
    with results.open("w", newline="") as output:
        writer = csv.writer(output, lineterminator="\n")
        writer.writerow(FIELDS)
        versions = set()
        for case in CASES:
            samples = {mode: [] for mode in MODES}
            rounds = options.rounds
            if case in ("mixed", "mixed4") and options.mixed_rounds is not None:
                rounds = options.mixed_rounds
            for i in range(rounds):
                pivot = i % len(MODES)
                for mode in MODES[pivot:] + MODES[:pivot]:
                    version, metrics = measure(programs[mode], case)
                    versions.add(version)
                    if options.link == "system":
                        assert len(versions) == 1, versions
                    writer.writerow([options.link, version, case, i + 1, mode, *metrics])
                    output.flush()
                    samples[mode].append(metrics)
            for mode in MODES:
                medians = [statistics.median(col) for col in zip(*samples[mode])]
                print(case, mode, *medians, flush=True)
    print(results, sorted(versions))


if __name__ == "__main__":
    main()
