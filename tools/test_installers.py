from __future__ import annotations

import http.server
import json
import os
import platform
import socketserver
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import release_tools


class InstallerServer:
    def __init__(self, root: Path) -> None:
        handler = self._handler_factory(root)
        self._server = socketserver.TCPServer(("127.0.0.1", 0), handler)
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def _handler_factory(self, root: Path):
        class Handler(http.server.SimpleHTTPRequestHandler):
            def __init__(self, *args, **kwargs):
                super().__init__(*args, directory=str(root), **kwargs)

            def log_message(self, format: str, *args) -> None:
                return

        return Handler

    def __enter__(self) -> "InstallerServer":
        self._thread.start()
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)


class InstallerTests(unittest.TestCase):
    def build_release_fixture(self, root: Path, target: str, binaries: dict[str, bytes]) -> str:
        version = "0.1.0"
        source_dir = root / "source"
        source_dir.mkdir()
        for name, payload in binaries.items():
            (source_dir / name).write_bytes(payload)

        bundle_dir = root / "download" / f"v{version}"
        bundle_dir.mkdir(parents=True)
        archive_path = release_tools.package_bundle(
            version=version,
            target=target,
            source_dir=source_dir,
            output_dir=bundle_dir,
            license_path=REPO_ROOT / "LICENSE",
            install_note_path=REPO_ROOT / "packaging" / "INSTALL.txt",
        )
        release_tools.write_checksums([archive_path], bundle_dir / "SHA256SUMS.txt")

        api_dir = root / "api" / "releases"
        api_dir.mkdir(parents=True)
        (api_dir / "latest.json").write_text(json.dumps({"tag_name": f"v{version}"}), encoding="utf-8")
        return version

    def exercise_pair(self, root, target, binaries, command, force, version_flag):
        version = self.build_release_fixture(root, target, binaries)
        install_dir = root / "custom bin [test]"
        install_dir.mkdir()
        cli, lsp = (install_dir / name for name in binaries)
        with InstallerServer(root) as server:
            base = f"http://127.0.0.1:{server.port}"
            env = dict(
                os.environ,
                NEXUM_GRAPH_RELEASE_BASE_URL=base,
                NEXUM_GRAPH_API_URL=f"{base}/api/releases/latest.json",
            )

            # powershell.exe must resolve its own modules, including Get-FileHash.
            # Python launched by pwsh can otherwise pass along PowerShell 7 modules.
            if sys.platform == "win32":
                env.pop("PSMODULEPATH", None)

            def run(*flags, error=None, lsp_version=version):
                result = subprocess.run(
                    [*command, str(install_dir), *flags], cwd=REPO_ROOT,
                    env=dict(env, NEX_TEST_LSP_VERSION=lsp_version),
                    capture_output=True, text=True, timeout=30,
                )
                output = result.stdout + result.stderr
                if error is None:
                    self.assertEqual(result.returncode, 0, output)
                else:
                    self.assertNotEqual(result.returncode, 0, output)
                    self.assertIn(error.lower(), output.lower())
                self.assertFalse((install_dir / ".nex-install").exists(), output)

            # A collision on the second name must leave the first one absent.
            lsp.write_bytes(b"existing server")
            run(error="refusing to overwrite")
            self.assertFalse(cli.exists())
            self.assertEqual(lsp.read_bytes(), b"existing server")

            cli.write_bytes(b"existing cli")
            run(force, error=f"expected 'nex-lsp {version}'", lsp_version="0.0.9")
            self.assertEqual(cli.read_bytes(), b"existing cli")
            self.assertEqual(lsp.read_bytes(), b"existing server")

            if target.endswith("-windows-msvc"):
                # The second file can pass preflight, then deny replacement.
                with lsp.open("rb"):
                    run(force, error="Replace")
                self.assertEqual(cli.read_bytes(), b"existing cli")
                self.assertEqual(lsp.read_bytes(), b"existing server")

            run(force)
            for name, payload in binaries.items():
                self.assertEqual((install_dir / name).read_bytes(), payload)

            cli.unlink()
            lsp.unlink()
            run(version_flag, "v" + version)
            self.assertTrue(cli.is_file() and lsp.is_file())

            archive = root / "download" / f"v{version}" / release_tools.release_bundle_name(version, target)
            archive.write_bytes(b"corrupt")
            run(force, error="checksum mismatch")
            for name, payload in binaries.items():
                self.assertEqual((install_dir / name).read_bytes(), payload)

    @unittest.skipUnless(sys.platform == "win32", "Windows only")
    def test_powershell_installer(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            # Windows PowerShell's built-in compiler makes an actual --version probe.
            powershell = ["powershell.exe", "-NoProfile", "-NonInteractive"]
            subprocess.run(
                [
                    *powershell, "-Command",
                    "Add-Type -TypeDefinition ([Console]::In.ReadToEnd()) "
                    "-OutputAssembly probe.exe -OutputType ConsoleApplication -ErrorAction Stop",
                ],
                cwd=root, text=True, check=True, timeout=30,
                input="""
using System;
public class Probe {
    public static int Main(string[] args) {
        if (args.Length != 1 || args[0] != "--version") return 1;
        var name = System.IO.Path.GetFileNameWithoutExtension(Environment.GetCommandLineArgs()[0]);
        var version = name == "nex-lsp" ? Environment.GetEnvironmentVariable("NEX_TEST_LSP_VERSION") : null;
        Console.WriteLine(name + " " + (version ?? "0.1.0"));
        return 0;
    }
}""",
            )
            probe = (root / "probe.exe").read_bytes()
            self.exercise_pair(
                root, "x86_64-pc-windows-msvc", {"nex.exe": probe, "nex-lsp.exe": probe},
                [*powershell, "-File", str(REPO_ROOT / "install.ps1"), "-InstallDir"], "-Force", "-Version",
            )

    @unittest.skipIf(sys.platform == "win32", "Unix only")
    def test_shell_installer(self):
        machine = platform.machine().lower()
        arch = {"amd64": "x86_64", "arm64": "aarch64"}.get(machine, machine)
        target = f"{arch}-apple-darwin" if sys.platform == "darwin" else f"{arch}-unknown-linux-gnu"
        if target not in release_tools.SUPPORTED_TARGETS:
            self.skipTest(f"No release binary for {target}")
        with tempfile.TemporaryDirectory() as temp_dir:
            self.exercise_pair(
                Path(temp_dir), target, {
                    "nex": b'#!/bin/sh\n[ "$1" = --version ] || exit 1\necho "nex 0.1.0"\n',
                    "nex-lsp": b'#!/bin/sh\n[ "$1" = --version ] || exit 1\necho "nex-lsp $NEX_TEST_LSP_VERSION"\n',
                },
                ["sh", str(REPO_ROOT / "install.sh"), "--install-dir"], "--force", "--version",
            )


if __name__ == "__main__":
    unittest.main()
