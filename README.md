# Nexum Graph

**Catch a broken caller before the merge.** `nex check` compares two Git refs and
their common ancestor. It follows dependencies across files in Python, TypeScript,
TSX and Rust. The check runs locally without a model, account or server.

[Run the example](#run-the-example) · [Check your branches](#check-your-branches) · [GitHub Actions](#github-actions) · [Releases](https://github.com/NexumCorpus/Nexum-Graph/releases) · [MIT](./LICENSE)

## A clean merge that breaks an invoice

One branch adds a required tax argument and updates checkout. A second branch
adds an invoice that calls the original function. Each branch works on its own.

```python
# tax branch · pricing.py
def total(items, tax_cents):
    return sum(items) + tax_cents

# invoice branch · invoice.py
def invoice():
    return total([1200, 300])
```

Git can merge those files cleanly. Which call should a reviewer look at?
The existing checkout was already migrated. The new invoice is the one at risk.

| Invoice implementation | Git merge | `nex check` | Run the merged invoice |
| --- | --- | --- | --- |
| Calls `total([1200, 300])` | Clean | `SignatureMismatch` · exit 1 | `TypeError` · missing `tax_cents` |
| Calls `checkout()` | Clean | No findings · exit 0 | 1,620 cents, including tax |

## Run the example

Get the [example script](./examples/merge-risk-demo.py) and a
[release binary](https://github.com/NexumCorpus/Nexum-Graph/releases/latest).
With Git, Python 3.10+ and `nex` on PATH, run this from a clone.

```sh
python examples/merge-risk-demo.py
```

Use `python3` where needed. To run the downloaded script on its own, use
`python merge-risk-demo.py --nex path/to/nex`. The script creates a temporary
repository, runs each branch, checks the JSON findings in both branch orders,
performs both Git merges and runs the merged code. It exits nonzero on any
unexpected result. It leaves your working tree alone.

```text
nex check tax invoice  (exit 1)
  SignatureMismatch   invoice.py / invoice -> pricing.py / total
  Git merged cleanly
  Python TypeError: total() missing 1 required positional argument: 'tax_cents'

nex check tax via-cart  (exit 0)
  No findings
  Git merged cleanly
  Python invoice() returned 1620 cents
```

Only the example runs the Python programs. `nex check` itself reads committed
source from Git. For a second case with two callers and a removed function,
run [`sh examples/merge-risk-demo.sh`](./examples/merge-risk-demo.sh) with Git
that supports `merge-tree --write-tree`. It prints the path of a repo you can explore.

### Install or build

The [v0.2.1 release](https://github.com/NexumCorpus/Nexum-Graph/releases/tag/v0.2.1)
contains `nex`, `nex-lsp`, checksums and a VS Code extension. Choose Windows x64,
Linux x64, or macOS for Intel or Apple Silicon. The Linux v0.2.1 binary requires
glibc 2.35 or newer. On older systems, build from source.

From a clone, review and run [install.sh](./install.sh) with `sh install.sh`
or [install.ps1](./install.ps1) with `.\install.ps1` in PowerShell. These
install the latest published release. For a specific version, pass
`--version v0.2.1` or `-Version v0.2.1`. Review the destination first.
See [safe upgrades and recovery](./RELEASING.md#upgrading-an-installed-pair).

**To try the changes on main**, use stable Rust with a C compiler and Git.
This builds the local CLI without installing it.

```sh
git clone https://github.com/NexumCorpus/Nexum-Graph.git
cd Nexum-Graph
cargo build --locked --bin nex
python examples/merge-risk-demo.py --nex target/debug/nex
```

On Windows the executable is `target\debug\nex.exe`. See [NEWS.md](./NEWS.md)
for the difference between main and the release.

For a harder case, run **0.2.1 or newer** against two functions named `total`.
With the release on PATH, omit `--nex target/debug/nex`.

```sh
python examples/merge-risk-demo.py --nex target/debug/nex --same-name
```

Every branch now adds the same `stats.py` helper. The call to `pricing.total`
still breaks. An invoice importing `stats.total` instead runs and returns
1,200 cents. The script checks both outcomes and rejects a finding that names
the wrong file.

## Check your branches

Use refs available in the local repository. Fetch enough history for Git to
find their merge base. Uncommitted work is outside the comparison.

```sh
nex start
nex diff origin/main HEAD
nex check origin/main HEAD
nex check origin/main HEAD --format insights-json
nex check origin/main HEAD --format html > merge-review.html
```

`diff` lists added, removed, modified and moved units. `check` looks for changes
that interfere across the two branches. Its reports distinguish a changed
definition from each caller that may survive the merge.

| Exit | Meaning for a completed check | Review |
| --- | --- | --- |
| 0 | No errors or warnings | Run the project's tests |
| 1 | Blocking finding | Inspect the named units and reconcile the branches |
| 2 | Warnings only | Review concurrent edits |

A Git or execution error can also exit 1. For automation, require a valid
`--format json` or `--format insights-json` report before counting a finding.
The latter adds the risk score, reasons and next actions. `github` renders
Markdown, and `sarif` emits a code scanning report. A score is a rule-based
summary, never a probability.

### What the check can miss

- The extractors build a graph from syntax. A changed signature can still
  accept an old call. Dynamic dispatch and indirect calls can hide dependencies.
- On main, checks distinguish duplicate definitions by file. For a direct
  Python call, a unique top-level `from module import name` can identify
  the target. Wildcard imports or possible shadowing can produce extra
  findings. Aliases, re-exports and runtime rebinding can hide real callers.
  The standalone diff groups by name.
- A definition shared by both branches can contain a bug already present on
  both. Check the merged program with your compiler and test suite.
- Unsupported languages and changes to business rules without a corresponding
  structural change can pass silently.

The [conflict tests](./crates/nex-coord/tests/conflict_detection.rs) exercise
both detected breaks and clean controls. [PR #5](https://github.com/NexumCorpus/Nexum-Graph/pull/5)
documents an earlier small study with planted breaks. See the
[behavioral contracts](./CORE_INVARIANTS.md) for the exact comparison rules.

## GitHub Actions

Start in advisory mode while reviewing findings on your own pull requests.
`nex github init --gate-mode advisory --no-pr-comment --no-sarif` writes a workflow into the current repo.
Inspect it with `nex github status`. Review the requested permissions and run a
trial PR before requiring a passing check.

The [reusable workflow](./.github/workflows/reusable-semantic-check.yml)
can publish a PR comment and upload SARIF. This GitHub.com example uses both.
Enable code scanning first. For a report with read-only permissions, use the
[advisory example](./docs/github-rollout.md#advisory).

```yaml
name: Semantic check
on: pull_request
permissions:
  contents: read
  pull-requests: write
  security-events: write
jobs:
  review:
    uses: NexumCorpus/Nexum-Graph/.github/workflows/reusable-semantic-check.yml@v0.2.1
    with:
      gate-mode: errors-only
      post-pr-comment: true
      upload-sarif: true
```

- `advisory`: never fail the action for semantic conflicts
- `errors-only`: block on errors, keep warnings advisory
- `strict`: block on errors and warnings

See [docs/github-rollout.md](./docs/github-rollout.md) for rollout options and
[the composite action](./action.yml) for custom jobs. For local merge commits,
`nex check --install-hook` installs a `pre-merge-commit` hook.

## Beyond review

| Need | Start here |
| --- | --- |
| Inspect the current project | `nex demo --format html > snapshot.html` |
| Coordinate edits to a named unit | `nex lock alice validate write`, then `nex validate alice --base HEAD~1` and `nex unlock alice validate` |
| Inspect recorded operations | `nex log`, `nex replay --help` and `nex rollback --help` |
| Evaluate a local coordination server | Read [SECURITY.md](./SECURITY.md) before using `nex auth`, `nex serve` or `nex audit verify` |
| Use the editor integration | Install the release VSIX and review the [VS Code extension](./extensions/vscode) |

## Review the implementation

Follow a check from the [extractors](./crates/nex-parse/src/lib.rs), through
[graph diffing](./crates/nex-graph/src/lib.rs) and [conflict detection](./crates/nex-coord/src/detector.rs),
to the [report formats](./crates/nex-cli/src/output.rs). The
[implementation spec](./docs/Nexum_Graph_Final_Implementation_Spec.md) and
[whitepaper](./docs/Nexum_Graph_Whitepaper_v3.md) describe the design and longer-term goals.

```sh
cargo test --locked -p nex-coord --test conflict_detection
cargo test --locked -p nex-cli --test check_cli
python tools/project_facts.py check-readme
```

<details>
<summary>Workspace facts</summary>

<!-- project-facts:start -->
<!-- Generated by tools/project_facts.py. Do not edit this block by hand. -->
- 8 Rust crates in one workspace
- 15 CLI commands
- Guided first run via `nex start`
- TypeScript, Python, and Rust semantic extraction
- Semantic diff, coordination, validation, event log, HTTP server, and LSP integration
- 346 source-defined automated tests (300 Rust, 46 Python)
- MIT licensed
<!-- project-facts:end -->

</details>

[Contributing](./CONTRIBUTING.md) · [Fuzzing](./FUZZING.md) · [Release process](./RELEASING.md) · [Nexum Corpus](https://github.com/NexumCorpus)
