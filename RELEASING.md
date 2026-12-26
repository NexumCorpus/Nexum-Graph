# Releasing Nexum Graph

Nexum Graph releases are GitHub Releases driven by semver tags in `vX.Y.Z` form.

## Before tagging

1. Keep the release version in sync across:
   - `crates/nex-cli/Cargo.toml`
   - `crates/nex-lsp/Cargo.toml`
   - `extensions/vscode/package.json`
2. Regenerate the public spec docs if the archival `.docx` sources changed:

```bash
python tools/export_spec_markdown.py
```
3. Run the release checks locally:

```bash
python tools/release_tools.py assert-version-parity --tag vX.Y.Z
python tools/project_facts.py check-readme
python -m unittest discover -s tools -p "test_installers.py"
python -m unittest discover -s tools -p "test_action_contracts.py"
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --check
npm --prefix extensions/vscode ci
npm --prefix extensions/vscode test
npm --prefix extensions/vscode run package
```

## Cutting a release

1. Commit the version bump, release notes, and any regenerated spec docs.
2. Create the annotated tag:

```bash
git tag -a vX.Y.Z -m "Nexum Graph vX.Y.Z"
git push origin main --follow-tags
```

3. Wait for the `Release` workflow to finish.
4. Verify the GitHub Release contains:
   - one bundle per supported target
   - `nexum-graph-vscode-X.Y.Z.vsix`
   - `SHA256SUMS.txt`
5. Spot-check install and automation flows with:
   - `install.sh`
   - `install.ps1`
   - `nex demo`
   - `uses: NexumCorpus/Nexum-Graph@vX.Y.Z` on a test pull request
   - `nex check --install-hook` in a local clone
   - VS Code `Install from VSIX...`

## Manual rerun

If you need to rebuild assets for an existing tag, run the `Release` workflow manually and provide the exact tag, for example `v0.1.0`.

## Upgrading an installed pair

Close the language server and finish outstanding CLI jobs. Use a trusted release
source. The installers verify the archive against that source's checksum list
and execute both staged programs with `--version`. Checksums detect changed
bytes. They do not authenticate a publisher.

Use a new directory first. For example, for this release run one of these
from a reviewed checkout, choosing a fresh local path.

```sh
sh install.sh --version v0.2.1 --install-dir ./pair
python tools/smoke_pair.py ./pair 0.2.1
```

```powershell
.\install.ps1 -Version v0.2.1 -InstallDir .\pair
python tools/smoke_pair.py .\pair 0.2.1
```

The second command needs Git and Python 3.10+. It runs both invoice cases
in a temporary repository, then sends document edits to the language server
over standard I/O. It does not open VS Code or change PATH.

`--force` and `-Force` permit replacement of an existing pair. Each executable
has its own rename. A running reader could see different versions during an
update. After a hard interruption or a failed rollback, the next install
stops at `.nex-install`. Check for an active installer and preserve that
directory and both destinations. Inspect `old-nex` and `old-nex-lsp` (with
`.exe` on Windows). Keep using a separate verified pair until both originals
or both replacements have been recovered and checked.
