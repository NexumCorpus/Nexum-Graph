"""Check an extracted or installed CLI and language server, without relying on PATH."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent


def check_pair(directory: Path, version: str) -> None:
    binaries = []
    for name in ("nex", "nex-lsp"):
        exe = directory / (name + (".exe" if os.name == "nt" else ""))
        if not exe.is_file():
            raise ValueError(f"missing {exe}")
        text = subprocess.check_output([exe, "--version"], timeout=15, text=True).strip()
        if text != f"{name} {version}":
            raise ValueError(f"expected {name} {version}, got {text!r}")
        print(text, flush=True)
        binaries.append(exe)
    cli, lsp = binaries
    python = [sys.executable, "-I", "-B", "-X", "utf8"]
    demo = HERE.parent / "examples" / "merge-risk-demo.py"
    for extra in ([], ["--same-name"]):
        subprocess.run([*python, demo, "--nex", cli, *extra], check=True, timeout=90)
    subprocess.run([*python, HERE / "smoke_lsp.py", lsp], check=True, timeout=30)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="folder with both trusted executables")
    parser.add_argument("version", help="expected version, with or without the v prefix")
    args = parser.parse_args()
    if not re.fullmatch(r"v?\d+\.\d+\.\d+", args.version):
        parser.error("expected a version like 0.2.1")
    try:
        check_pair(args.directory.resolve(strict=True), args.version.removeprefix("v"))
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Pair check failed: {error}\n")
