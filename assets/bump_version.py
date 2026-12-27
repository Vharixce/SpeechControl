"""Bump SpeechControl once per completed task: 1.1 -> 1.2 ... -> 1.9 -> 2.0.

python assets/bump_version.py           # increment Cargo.toml and Cargo.lock
python assets/bump_version.py --set 1.1 # set an exact public major.minor version
python assets/bump_version.py --self-test
"""

import argparse
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = ROOT / "Cargo.toml"
CARGO_LOCK = ROOT / "Cargo.lock"


def parse_version(value):
    parts = value.strip().split(".")
    if len(parts) == 2:
        parts.append("0")
    if len(parts) != 3 or not all(part.isdigit() for part in parts):
        raise ValueError(f"Expected major.minor or major.minor.patch, got {value!r}")
    major, minor, patch = map(int, parts)
    if patch != 0:
        raise ValueError("SpeechControl uses major.minor.0 in Cargo; the patch part must be 0")
    return major, minor, patch


def cargo_version(value):
    major, minor, patch = parse_version(value)
    return f"{major}.{minor}.{patch}"


def display_version(value):
    major, minor, _ = parse_version(value)
    return f"{major}.{minor}"


def next_version(value):
    major, minor, _ = parse_version(value)
    if minor >= 9:
        return f"{major + 1}.0.0"
    return f"{major}.{minor + 1}.0"


def read_file(path):
    data = path.read_bytes().decode("utf-8")
    newline = "\r\n" if "\r\n" in data else "\n"
    return data.replace("\r\n", "\n"), newline


def write_file(path, text, newline, original):
    try:
        path.write_bytes(text.replace("\n", newline).encode("utf-8"))
    except Exception:
        path.write_bytes(original)
        raise


def replace_cargo_toml(text, version):
    pattern = re.compile(r'(?m)^version(\s*=\s*")[^"]+(")')
    updated, count = pattern.subn(lambda match: f"version{match.group(1)}{version}{match.group(2)}", text, count=1)
    if count != 1:
        raise ValueError("Could not find the package version in Cargo.toml")
    return updated


def replace_cargo_lock(text, version):
    pattern = re.compile(r'(\[\[package\]\]\nname = "speechcontrol"\nversion = ")[^"]+(")')
    updated, count = pattern.subn(lambda match: f"{match.group(1)}{version}{match.group(2)}", text, count=1)
    if count != 1:
        raise ValueError("Could not find the speechcontrol package in Cargo.lock")
    return updated


def self_test():
    cases = {
        "0.9.0": "1.0.0",
        "1.1.0": "1.2.0",
        "1.8.0": "1.9.0",
        "1.9.0": "2.0.0",
        "2.9.0": "3.0.0",
    }
    for current, expected in cases.items():
        assert next_version(current) == expected, (current, next_version(current), expected)
    assert display_version("1.1.0") == "1.1"
    assert display_version("1.9.0") == "1.9"
    assert display_version("2.0.0") == "2.0"
    assert cargo_version("1.1") == "1.1.0"
    print("Version self-test passed: 0.1 increments and 1.9 -> 2.0 rollover")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group()
    action.add_argument("--set", metavar="MAJOR.MINOR", help="set an exact version instead of incrementing")
    action.add_argument("--self-test", action="store_true", help="test the version rules without changing files")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return

    toml, toml_newline = read_file(CARGO_TOML)
    lock, lock_newline = read_file(CARGO_LOCK)
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', toml)
    if not match:
        raise ValueError("Could not read the current version from Cargo.toml")
    current = match.group(1)
    updated = cargo_version(args.set) if args.set else next_version(current)
    if updated == current and not args.set:
        raise ValueError(f"Version did not change: {current}")

    new_toml = replace_cargo_toml(toml, updated)
    new_lock = replace_cargo_lock(lock, updated)
    original_toml = CARGO_TOML.read_bytes()
    original_lock = CARGO_LOCK.read_bytes()
    try:
        write_file(CARGO_TOML, new_toml, toml_newline, original_toml)
        write_file(CARGO_LOCK, new_lock, lock_newline, original_lock)
    except Exception:
        CARGO_TOML.write_bytes(original_toml)
        CARGO_LOCK.write_bytes(original_lock)
        raise
    print(f"SpeechControl {current} -> {updated} (public version {display_version(updated)})")


if __name__ == "__main__":
    main()
