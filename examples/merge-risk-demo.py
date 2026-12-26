"""Run clean Git merges and check Nexum's findings against Python.

    python examples/merge-risk-demo.py
    python examples/merge-risk-demo.py --nex target/debug/nex
    python examples/merge-risk-demo.py --nex target/debug/nex --same-name

Only the small Python files created below are executed. No clone or server
is needed. All commits live in a temporary repository.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def expect(actual, expected, step: str) -> None:
    if actual != expected:
        raise RuntimeError(f"{step} expected {expected!r}, got {actual!r}")


def demonstrate(repo: Path, nex: str, same_name: bool = False) -> None:
    # An inherited GIT_DIR or GIT_INDEX_FILE can point outside the sandbox.
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)

    def run(*command: str, status: int = 0) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(
            command, cwd=repo, env=env, capture_output=True, text=True, encoding="utf-8"
        )
        if result.returncode != status:
            detail = result.stderr.strip() or result.stdout.strip()
            raise RuntimeError(
                f"{' '.join(command)} expected exit {status}, got {result.returncode}\n{detail}"
            )
        return result

    def git(*args: str) -> str:
        return run("git", *args).stdout.strip()

    def commit(message: str, **files: str) -> None:
        for name, source in files.items():
            (repo / f"{name}.py").write_text(source, encoding="utf-8")
        git("add", ".")
        git("commit", "-qm", message)

    def execute(module: str, cents: int | None) -> str:
        code = (
            "import sys; sys.path.insert(0, '.'); "
            f"from {module} import {module}; print({module}())"
        )
        result = run(sys.executable, "-I", "-B", "-S", "-c", code, status=int(cents is None))
        if cents is None:
            error = result.stderr.strip().splitlines()[-1]
            if not error.startswith("TypeError:") or "tax_cents" not in error:
                raise RuntimeError(f"expected a missing tax_cents argument, got {error!r}")
            return error
        expect(result.stdout.strip(), str(cents), f"{module}()")
        return f"{module}() returned {cents} cents"

    def check(left: str, right: str, blocked: bool) -> str:
        status = int(blocked)
        result = run(nex, "check", left, right, "--format", "json", status=status)
        # A missing ref also exits 1. Accept only a report about these commits
        # and the precise caller we expect to survive the merge.
        report = json.loads(result.stdout)
        expect((report["branch_a"], report["branch_b"]), (left, right), "checked refs")
        expect(report["merge_base"], base, "merge base")
        conflicts = report["conflicts"]
        if not blocked:
            expect(conflicts, [], "control conflicts")
            return "No findings"
        expect(len(conflicts), 1, "number of conflicts")
        finding = conflicts[0]
        definition, caller = finding["unit_a"], finding["unit_b"]
        expect(finding["severity"], "Error", "severity")
        expect(
            finding["kind"],
            {"SignatureMismatch": {"function": definition["id"], "caller": caller["id"]}},
            "conflict kind and endpoints",
        )
        expect((definition["file_path"], definition["name"]), ("pricing.py", "total"), "API")
        expect((caller["file_path"], caller["name"]), ("invoice.py", "invoice"), "caller")
        return (
            f"{next(iter(finding['kind']))}   {caller['file_path']} / {caller['name']}"
            f" -> {definition['file_path']} / {definition['name']}"
        )

    git("init", "-q", "-b", "main", "--template=")
    git("config", "user.name", "Local demo")
    git("config", "user.email", "demo@example.invalid")
    git("config", "core.autocrlf", "false")
    commit(
        "Base checkout",
        pricing="def total(items):\n    return sum(items)\n",
        checkout="from pricing import total\n\ndef checkout():\n    return total([1200, 300])\n",
    )
    base = git("rev-parse", "HEAD")
    shared = {}
    if same_name:
        shared["stats"] = "def total(data, lower, upper):\n    return sum(data[lower:upper])\n"
        print("Every branch adds the same stats.py / total alongside pricing.py / total.")
    git("checkout", "-qb", "tax")
    commit(
        "Require tax and migrate checkout",
        pricing="def total(items, tax_cents):\n    return sum(items) + tax_cents\n",
        checkout="from pricing import total\n\ndef checkout():\n    return total([1200, 300], 120)\n",
        **shared,
    )
    print("tax        ", execute("checkout", 1620))
    git("checkout", "-qb", "invoice", "main")
    commit(
        "Invoice calls the original API",
        invoice="from pricing import total\n\ndef invoice():\n    return total([1200, 300])\n",
        **shared,
    )
    print("invoice    ", execute("invoice", 1500))
    git("checkout", "-qb", "via-cart", "main")
    commit(
        "Invoice delegates to checkout",
        invoice="from checkout import checkout\n\ndef invoice():\n    return checkout()\n",
        **shared,
    )
    print("via-cart   ", execute("invoice", 1500))

    cases = [("invoice", None), ("via-cart", 1620)]
    if same_name:
        git("checkout", "-qb", "stats-only", "main")
        commit(
            "Invoice calls the unrelated statistics helper",
            invoice="from stats import total\n\ndef invoice():\n    return total([1200, 300], 0, 1)\n",
            **shared,
        )
        print("stats-only ", execute("invoice", 1200))
        cases.append(("stats-only", 1200))

    for branch, expected_cents in cases:
        blocked = expected_cents is None
        finding = check("tax", branch, blocked)
        expect(check(branch, "tax", blocked), finding, "reversed branches")
        print(f"\nnex check tax {branch}  (exit {int(blocked)})")
        print(f"  {finding}")
        git("checkout", "-q", "--detach", "tax")
        git("merge", "--no-ff", "-qm", "Test the merged code", branch)
        print("  Git merged cleanly")
        print("  Python", execute("invoice", expected_cents))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--nex", default=os.environ.get("NEX", "nex"), help="Path to nex")
    parser.add_argument(
        "--same-name", action="store_true",
        help="Test a second total() in another module (requires the updated source build).",
    )
    args = parser.parse_args()
    binary = shutil.which(args.nex)
    if not binary:
        parser.error(f"cannot find {args.nex!r}, pass --nex with the path to the binary")
    try:
        with tempfile.TemporaryDirectory(prefix="nex-merge-") as directory:
            demonstrate(Path(directory), str(Path(binary).resolve()), args.same_name)
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, IndexError) as error:
        print(f"Demo failed: {error}", file=sys.stderr)
        return 1
    print("\nPASS  Both branch orders and all merged programs matched expectations.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
