#!/usr/bin/env python3
"""Prints the licences of the libraries that are part of righthost.exe."""

import json
import subprocess
import sys
from pathlib import Path

TARGET = "x86_64-pc-windows-msvc"


def cargo(*args):
    command = ["cargo", *args, "--locked"]
    return subprocess.run(command, check=True, capture_output=True, encoding="utf-8").stdout


def licence_in_source(folder):
    """Some libraries keep their licence in the first comment of the code."""
    code = (folder / "src/lib.rs").read_text(encoding="utf-8")
    comment = code.split("*/")[0].lstrip("/* \n")
    if "copyright" not in comment.lower():
        sys.exit(f"No licence text was found in {folder.name}.")
    return "\n".join(line.strip().removeprefix("*").strip() for line in comment.splitlines()).strip()


def main():
    sys.stdout.reconfigure(encoding="utf-8", newline="\n")
    used = {
        tuple(line.split()[:2])
        for line in cargo("tree", "--target", TARGET, "-e", "normal,no-proc-macro", "--prefix", "none").splitlines()
    }
    data = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", TARGET))
    packages = [p for p in data["packages"] if (p["name"], "v" + p["version"]) in used and p["source"]]

    print("RightHost includes the libraries below, and the Rust standard library")
    print("(https://www.rust-lang.org, MIT or Apache-2.0).")
    for package in sorted(packages, key=lambda p: p["name"]):
        print(f"\n{'=' * 78}\n{package['name']} {package['version']}, {package['license']}")
        print(package["repository"] or "")
        folder = Path(package["manifest_path"]).parent
        texts = sorted(
            f for f in folder.iterdir()
            if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE"))
        )
        # Where a library offers several licences, the MIT one is used.
        mit = [f for f in texts if "MIT" in f.name.upper()]
        for file in mit or texts:
            print(f"\n{file.read_text(encoding='utf-8', errors='replace').strip()}")
        if not texts:
            print(f"\n{licence_in_source(folder)}")


if __name__ == "__main__":
    main()
