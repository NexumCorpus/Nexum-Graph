# Nexum Graph VS Code Extension

This extension starts `nex-lsp` for JavaScript, TypeScript, Python, and Rust workspaces and surfaces Nexum Graph overlays inside VS Code.

What you get:

- lock-aware code lenses from `nex-lsp`
- validation diagnostics merged with upstream diagnostics
- a command to inspect semantic diff for the current file
- per-language upstream proxy configuration

## Install

1. Download the archive for your platform from [Releases](https://github.com/NexumCorpus/Nexum-Graph/releases).
   Check the digest in `SHA256SUMS.txt`, extract both executables into the same
   directory and check `nex --version` and `nex-lsp --version` from that directory.
   From a source checkout you can also review and use [install.sh](../../install.sh)
   or [install.ps1](../../install.ps1).

2. Download `nexum-graph-vscode-X.Y.Z.vsix` from the latest [GitHub Release](https://github.com/NexumCorpus/Nexum-Graph/releases).
3. Install the `.vsix` from VS Code:

   1. Open Extensions
   2. Select `...`
   3. Choose `Install from VSIX...`
   4. Pick the downloaded package

4. Make sure `nex-lsp` is on your `PATH`, or point the extension at it with `nexumGraph.nexPath`.

## Prerequisites

Install an upstream server if you want proxied standard LSP behavior through `nex-lsp`:

- TypeScript / JavaScript: `npm install -g typescript-language-server typescript`
- Python: `npm install -g pyright`
- Rust: install `rust-analyzer`

If an upstream command is missing, the extension falls back to overlay-only mode for that language instead of failing.

## Build from source

```bash
cargo build --release -p nex-lsp -p nex-cli
cd extensions/vscode
npm ci
npm test
npm run package
```

Packaging extracts the VSIX with `tar.exe` on Windows or `unzip` on macOS and Linux.
It loads the shipped language client and exercises all three commands against a
stub VS Code API in an empty workspace. This check runs without an editor or LSP server.

## Key Settings

- `nexumGraph.nexPath`
- `nexumGraph.baseRef`
- `nexumGraph.eventPollMs`
- `nexumGraph.typescript.*`
- `nexumGraph.python.*`
- `nexumGraph.rust.*`

Set an upstream command to an empty string to run `nex-lsp` without proxying that language server.

## Commands

- `Nexum Graph: Show Semantic Diff for Current File`
- `Nexum Graph: Restart Language Clients`
- `Nexum Graph: Show Output`
