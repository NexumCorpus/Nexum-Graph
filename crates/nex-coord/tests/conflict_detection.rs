//! Integration tests for the nex-coord conflict detection engine.
//!
//! These tests create temporary git repositories with two diverging branches,
//! then run `ConflictDetector::detect()` and assert on the `ConflictReport`.
//!
//! Test categories:
//! 1. Clean merges (no conflicts)
//! 2. Single-conflict scenarios (one type at a time)
//! 3. Multi-conflict scenarios
//! 4. Report utility methods (exit codes, counts)
//!
//! IMPORTANT: These tests exercise the full Phase 1 stack:
//! git2 → nex-parse → nex-graph → SemanticDiff → cross-reference → ConflictReport

use nex_coord::ConflictDetector;
use nex_core::{ConflictKind, Severity};
use std::path::Path;

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Create a temporary git repo with author config.
fn init_temp_repo() -> (tempfile::TempDir, git2::Repository) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let repo = git2::Repository::init(dir.path()).expect("init repo");

    let mut config = repo.config().expect("get config");
    config.set_str("user.name", "Test").expect("set name");
    config
        .set_str("user.email", "test@example.com")
        .expect("set email");

    (dir, repo)
}

/// Write a file into the repo working directory, stage it.
fn write_and_stage(repo: &git2::Repository, relative_path: &str, content: &str) {
    let full_path = repo.workdir().unwrap().join(relative_path);
    if let Some(parent) = full_path.parent() {
        std::fs::create_dir_all(parent).expect("create dirs");
    }
    std::fs::write(&full_path, content).expect("write file");

    let mut index = repo.index().expect("get index");
    index
        .add_path(Path::new(relative_path))
        .expect("add to index");
    index.write().expect("write index");
}

/// Remove a file from the working directory and stage the removal.
fn remove_and_stage(repo: &git2::Repository, relative_path: &str) {
    let full_path = repo.workdir().unwrap().join(relative_path);
    if full_path.exists() {
        std::fs::remove_file(&full_path).expect("remove file");
    }
    let mut index = repo.index().expect("get index");
    index
        .remove_path(Path::new(relative_path))
        .expect("remove from index");
    index.write().expect("write index");
}

/// Create a commit on current HEAD and return its OID.
fn commit(repo: &git2::Repository, message: &str) -> git2::Oid {
    let mut index = repo.index().expect("get index");
    let tree_oid = index.write_tree().expect("write tree");
    let tree = repo.find_tree(tree_oid).expect("find tree");
    let sig = repo.signature().expect("get signature");

    let parents: Vec<git2::Commit> = match repo.head() {
        Ok(head) => vec![head.peel_to_commit().expect("peel to commit")],
        Err(_) => vec![],
    };
    let parent_refs: Vec<&git2::Commit> = parents.iter().collect();

    repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parent_refs)
        .expect("create commit")
}

/// Create a branch at the given commit and switch HEAD + working directory to it.
fn create_branch_at(repo: &git2::Repository, name: &str, oid: git2::Oid) {
    let target_commit = repo.find_commit(oid).expect("find commit");
    repo.branch(name, &target_commit, false)
        .expect("create branch");
    repo.set_head(&format!("refs/heads/{name}"))
        .expect("set HEAD");
    repo.checkout_head(Some(
        git2::build::CheckoutBuilder::new()
            .force()
            .remove_untracked(true),
    ))
    .expect("checkout HEAD");
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. Clean merge (no conflicts)
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn clean_merge_no_conflicts() {
    let (_dir, repo) = init_temp_repo();

    // Base: two independent files
    write_and_stage(
        &repo,
        "src/lib.ts",
        "export function helper(): number { return 42; }",
    );
    write_and_stage(&repo, "src/main.ts", "function main(): void {}");
    let base = commit(&repo, "base");

    // Branch A: adds a new function in a new file (no overlap with B)
    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "src/featureA.ts",
        "export function featureA(): void {}",
    );
    commit(&repo, "add featureA");

    // Branch B: adds a different function in a different file
    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "src/featureB.ts",
        "export function featureB(): void {}",
    );
    commit(&repo, "add featureB");

    let report = ConflictDetector::detect(repo.workdir().unwrap(), "branch_a", "branch_b")
        .expect("detect conflicts");

    assert_eq!(report.conflicts.len(), 0, "expected no conflicts");
    assert_eq!(report.exit_code(), 0);
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. Single-conflict scenarios
// ─────────────────────────────────────────────────────────────────────────────

/// Branch A deletes a function that branch B's code graph still depends on.
#[test]
fn detects_deleted_dependency() {
    let (_dir, repo) = init_temp_repo();

    // Base: shared function + consumer that calls it
    write_and_stage(
        &repo,
        "src/shared.ts",
        "export function shared(): number { return 42; }",
    );
    write_and_stage(
        &repo,
        "src/consumer.ts",
        "function useShared(): number { return shared(); }",
    );
    let base = commit(&repo, "base");

    // Branch A: deletes the shared function entirely
    create_branch_at(&repo, "branch_a", base);
    remove_and_stage(&repo, "src/shared.ts");
    write_and_stage(
        &repo,
        "src/replacement.ts",
        "export function newApi(): number { return 99; }",
    );
    commit(&repo, "delete shared, add newApi");

    // Branch B: keeps shared unchanged, adds another consumer
    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "src/more.ts",
        "function moreStuff(): number { return shared() + 1; }",
    );
    commit(&repo, "add more consumer of shared");

    let report = ConflictDetector::detect(repo.workdir().unwrap(), "branch_a", "branch_b")
        .expect("detect conflicts");

    // Branch A deleted `shared`, but branch B's graph still depends on it
    let deleted_deps: Vec<_> = report
        .conflicts
        .iter()
        .filter(|c| matches!(c.kind, ConflictKind::DeletedDependency { .. }))
        .collect();
    assert!(
        !deleted_deps.is_empty(),
        "expected at least one DeletedDependency conflict"
    );
    assert!(
        deleted_deps.iter().all(|c| c.severity == Severity::Error),
        "DeletedDependency should be Error severity"
    );
    assert_eq!(report.exit_code(), 1, "errors → exit code 1");
}

/// Branch A changes a function's signature while branch B still calls it
/// with the old signature.
#[test]
fn detects_signature_mismatch() {
    let (_dir, repo) = init_temp_repo();

    // Base: function with specific signature + caller
    write_and_stage(
        &repo,
        "src/math.ts",
        "export function calculate(a: number, b: number): number { return a + b; }",
    );
    write_and_stage(
        &repo,
        "src/app.ts",
        "function run(): number { return calculate(1, 2); }",
    );
    let base = commit(&repo, "base");

    // Branch A: changes calculate's signature (adds a third parameter)
    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "src/math.ts",
        "export function calculate(a: number, b: number, precision: number): number { return +(a + b).toFixed(precision); }",
    );
    commit(&repo, "add precision param to calculate");

    // Branch B: no change to math.ts, but adds another caller of calculate
    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "src/extra.ts",
        "function extra(): number { return calculate(10, 20); }",
    );
    commit(&repo, "add extra caller of calculate");

    let report = ConflictDetector::detect(repo.workdir().unwrap(), "branch_a", "branch_b")
        .expect("detect conflicts");

    let sig_mismatches: Vec<_> = report
        .conflicts
        .iter()
        .filter(|c| matches!(c.kind, ConflictKind::SignatureMismatch { .. }))
        .collect();
    assert!(
        !sig_mismatches.is_empty(),
        "expected at least one SignatureMismatch conflict"
    );
    assert!(
        sig_mismatches.iter().all(|c| c.severity == Severity::Error),
        "SignatureMismatch should be Error severity"
    );
}

/// Both branches modify the body of the same function (but leave signature intact).
/// This is a Warning, not an Error, because the merge _might_ be reconcilable.
#[test]
fn detects_concurrent_body_edit() {
    let (_dir, repo) = init_temp_repo();

    // Base: a shared function
    write_and_stage(
        &repo,
        "src/logic.ts",
        "export function process(input: string): string { return input.trim(); }",
    );
    let base = commit(&repo, "base");

    // Branch A: changes body (different implementation)
    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "src/logic.ts",
        "export function process(input: string): string { return input.trim().toLowerCase(); }",
    );
    commit(&repo, "add toLowerCase");

    // Branch B: also changes body (different implementation)
    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "src/logic.ts",
        "export function process(input: string): string { return input.trim().toUpperCase(); }",
    );
    commit(&repo, "add toUpperCase");

    let report = ConflictDetector::detect(repo.workdir().unwrap(), "branch_a", "branch_b")
        .expect("detect conflicts");

    let body_edits: Vec<_> = report
        .conflicts
        .iter()
        .filter(|c| matches!(c.kind, ConflictKind::ConcurrentBodyEdit { .. }))
        .collect();
    assert!(
        !body_edits.is_empty(),
        "expected at least one ConcurrentBodyEdit conflict"
    );
    // Body-only edits are Warning severity per spec
    assert!(
        body_edits.iter().all(|c| c.severity == Severity::Warning),
        "ConcurrentBodyEdit (body only) should be Warning severity"
    );
    assert_eq!(report.exit_code(), 2, "warnings only → exit code 2");
}

/// Both branches add a function with the same qualified name in different files.
#[test]
fn detects_naming_collision() {
    let (_dir, repo) = init_temp_repo();

    // Base: just a main file
    write_and_stage(&repo, "src/main.ts", "function main(): void {}");
    let base = commit(&repo, "base");

    // Branch A: adds "processData" in file A
    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "src/processorA.ts",
        "export function processData(input: string): string { return input.toLowerCase(); }",
    );
    commit(&repo, "add processData in A");

    // Branch B: also adds "processData" in file B
    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "src/processorB.ts",
        "export function processData(input: number): number { return input * 2; }",
    );
    commit(&repo, "add processData in B");

    let report = ConflictDetector::detect(repo.workdir().unwrap(), "branch_a", "branch_b")
        .expect("detect conflicts");

    let naming_collisions: Vec<_> = report
        .conflicts
        .iter()
        .filter(|c| matches!(c.kind, ConflictKind::NamingCollision { .. }))
        .collect();
    assert!(
        !naming_collisions.is_empty(),
        "expected at least one NamingCollision conflict"
    );
}

/// Both branches change the signature of the same function.
/// Per spec, concurrent signature edits are Error severity (not Warning).
#[test]
fn detects_concurrent_signature_edit_as_error() {
    let (_dir, repo) = init_temp_repo();

    // Base: a function with specific signature
    write_and_stage(
        &repo,
        "src/api.ts",
        "export function fetchData(url: string): string { return url; }",
    );
    let base = commit(&repo, "base");

    // Branch A: changes return type
    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "src/api.ts",
        "export function fetchData(url: string): number { return url.length; }",
    );
    commit(&repo, "change return to number");

    // Branch B: changes parameter type
    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "src/api.ts",
        "export function fetchData(url: number): string { return String(url); }",
    );
    commit(&repo, "change param to number");

    let report = ConflictDetector::detect(repo.workdir().unwrap(), "branch_a", "branch_b")
        .expect("detect conflicts");

    // Both modified signature → ConcurrentBodyEdit with Error severity
    let concurrent_edits: Vec<_> = report
        .conflicts
        .iter()
        .filter(|c| matches!(c.kind, ConflictKind::ConcurrentBodyEdit { .. }))
        .collect();
    assert!(
        !concurrent_edits.is_empty(),
        "expected ConcurrentBodyEdit for concurrent signature changes"
    );
    assert!(
        concurrent_edits
            .iter()
            .all(|c| c.severity == Severity::Error),
        "concurrent signature edits should be Error severity"
    );
    assert_eq!(report.exit_code(), 1, "errors → exit code 1");
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Multi-conflict scenarios
// ─────────────────────────────────────────────────────────────────────────────

/// A realistic scenario with multiple conflict types in one check.
#[test]
fn multiple_conflicts_in_single_check() {
    let (_dir, repo) = init_temp_repo();

    // Base: several functions with dependencies
    write_and_stage(
        &repo,
        "src/utils.ts",
        concat!(
            "export function formatName(name: string): string { return name.trim(); }\n",
            "export function validate(input: string): boolean { return input.length > 0; }",
        ),
    );
    write_and_stage(
        &repo,
        "src/app.ts",
        concat!(
            "function processUser(name: string): string {\n",
            "    if (validate(name)) { return formatName(name); }\n",
            "    return '';\n",
            "}",
        ),
    );
    let base = commit(&repo, "base");

    // Branch A: deletes validate, changes formatName signature
    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "src/utils.ts",
        "export function formatName(first: string, last: string): string { return `${first} ${last}`; }",
    );
    commit(&repo, "remove validate, change formatName sig");

    // Branch B: modifies formatName body, adds new caller of validate
    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "src/utils.ts",
        concat!(
            "export function formatName(name: string): string { return name.trim().toUpperCase(); }\n",
            "export function validate(input: string): boolean { return input.length > 0; }",
        ),
    );
    write_and_stage(
        &repo,
        "src/registration.ts",
        "function register(email: string): boolean { return validate(email); }",
    );
    commit(&repo, "modify formatName body, add registration");

    let report = ConflictDetector::detect(repo.workdir().unwrap(), "branch_a", "branch_b")
        .expect("detect conflicts");

    // Should detect multiple conflicts:
    // - formatName: A changed signature, B changed body → at least ConcurrentBodyEdit
    // - validate: A deleted it, B's graph depends on it → DeletedDependency
    assert!(
        report.conflicts.len() >= 2,
        "expected at least 2 conflicts, got {}",
        report.conflicts.len()
    );
    assert_eq!(report.exit_code(), 1, "should have errors");
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. Report utility methods
// ─────────────────────────────────────────────────────────────────────────────

/// Test ConflictReport counting methods and exit codes directly.
#[test]
fn conflict_report_counts_and_exit_codes() {
    use nex_core::{ConflictReport, SemanticConflict, SemanticUnit, UnitKind};

    let dummy_unit = SemanticUnit {
        id: [0u8; 32],
        kind: UnitKind::Function,
        name: "dummy".into(),
        qualified_name: "dummy".into(),
        file_path: "test.ts".into(),
        byte_range: 0..10,
        signature_hash: 0,
        body_hash: 0,
        dependencies: vec![],
    };

    let error_conflict = SemanticConflict {
        kind: ConflictKind::DeletedDependency {
            deleted: [1u8; 32],
            dependent: [2u8; 32],
        },
        severity: Severity::Error,
        unit_a: dummy_unit.clone(),
        unit_b: dummy_unit.clone(),
        description: "test error".into(),
        suggestion: None,
    };

    let warning_conflict = SemanticConflict {
        kind: ConflictKind::ConcurrentBodyEdit { unit: [3u8; 32] },
        severity: Severity::Warning,
        unit_a: dummy_unit.clone(),
        unit_b: dummy_unit.clone(),
        description: "test warning".into(),
        suggestion: Some("merge manually".into()),
    };

    // Empty report → exit code 0
    let empty = ConflictReport {
        conflicts: vec![],
        branch_a: "a".into(),
        branch_b: "b".into(),
        merge_base: "abc123".into(),
    };
    assert_eq!(empty.error_count(), 0);
    assert_eq!(empty.warning_count(), 0);
    assert_eq!(empty.exit_code(), 0);

    // Warnings only → exit code 2
    let warnings = ConflictReport {
        conflicts: vec![warning_conflict.clone()],
        branch_a: "a".into(),
        branch_b: "b".into(),
        merge_base: "abc123".into(),
    };
    assert_eq!(warnings.error_count(), 0);
    assert_eq!(warnings.warning_count(), 1);
    assert_eq!(warnings.exit_code(), 2);

    // Errors present → exit code 1
    let errors = ConflictReport {
        conflicts: vec![error_conflict, warning_conflict],
        branch_a: "a".into(),
        branch_b: "b".into(),
        merge_base: "abc123".into(),
    };
    assert_eq!(errors.error_count(), 1);
    assert_eq!(errors.warning_count(), 1);
    assert_eq!(errors.exit_code(), 1);
}

/// The merge_base and branch names should be populated in the report.
#[test]
fn merge_base_is_populated_in_report() {
    let (_dir, repo) = init_temp_repo();

    write_and_stage(&repo, "src/app.ts", "function main(): void {}");
    let base = commit(&repo, "base");

    create_branch_at(&repo, "branch_a", base);
    write_and_stage(&repo, "src/a.ts", "function a(): void {}");
    commit(&repo, "branch a commit");

    create_branch_at(&repo, "branch_b", base);
    write_and_stage(&repo, "src/b.ts", "function b(): void {}");
    commit(&repo, "branch b commit");

    let report = ConflictDetector::detect(repo.workdir().unwrap(), "branch_a", "branch_b")
        .expect("detect conflicts");

    assert_eq!(report.branch_a, "branch_a");
    assert_eq!(report.branch_b, "branch_b");
    assert!(!report.merge_base.is_empty(), "merge_base should be set");
    // Merge base should be a hex string (40 chars for full SHA-1)
    assert!(
        report.merge_base.len() >= 7,
        "merge_base should be a valid hex string"
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. Merge-aware caller attribution (Night Adversary regressions)
// ─────────────────────────────────────────────────────────────────────────────

fn detect(repo: &git2::Repository) -> nex_core::ConflictReport {
    ConflictDetector::detect(repo.workdir().unwrap(), "branch_a", "branch_b")
        .expect("detect conflicts")
}

fn conflict_callers(report: &nex_core::ConflictReport) -> Vec<String> {
    let mut callers: Vec<String> = report
        .conflicts
        .iter()
        .map(|conflict| conflict.unit_b.name.clone())
        .collect();
    callers.sort();
    callers
}

const PRICE: &str = "def total(items):\n    return sum(items)\n";
const TAX: &str = "def total(items, tax_cents):\n    return sum(items) + tax_cents\n";
const STATS: &str = "def total(data, lower, upper):\n    return sum(data[lower:upper])\n";
const INVOICE: &str =
    "from pricing import total\n\ndef invoice():\n    return total([1200, 300])\n";

/// Both branches add a statistics helper. One also changes pricing and the
/// other introduces an invoice that calls the old API. The helper must not
/// replace the definition we compare, regardless of Git tree walk order.
#[test]
fn same_named_helper_cannot_hide_or_steal_a_signature_mismatch() {
    for (path, at_base) in [
        ("stats.py", false),
        ("analytics.py", false),
        ("stats.py", true),
    ] {
        let (_dir, repo) = init_temp_repo();
        write_and_stage(&repo, "pricing.py", PRICE);
        if at_base {
            write_and_stage(&repo, path, STATS);
        }
        let base = commit(&repo, "base");
        for branch in ["tax", "invoice"] {
            create_branch_at(&repo, branch, base);
            write_and_stage(&repo, path, STATS);
            if branch == "tax" {
                write_and_stage(&repo, "pricing.py", TAX);
            } else {
                write_and_stage(&repo, "invoice.py", INVOICE);
            }
            commit(&repo, branch);
        }
        for (a, b) in [("tax", "invoice"), ("invoice", "tax")] {
            let report = ConflictDetector::detect(repo.workdir().unwrap(), a, b).unwrap();
            assert_eq!(
                report.exit_code(),
                1,
                "{a} vs {b}, {path}, at_base={at_base}"
            );
            assert_eq!(report.conflicts.len(), 1, "{:?}", report.conflicts);
            let conflict = &report.conflicts[0];
            assert_eq!(conflict.unit_a.file_path, Path::new("pricing.py"));
            assert_eq!(conflict.unit_b.file_path, Path::new("invoice.py"));
            assert_eq!(conflict.unit_a.name, "total");
            assert_eq!(conflict.unit_b.name, "invoice");
            assert_eq!(
                conflict.kind,
                ConflictKind::SignatureMismatch {
                    function: conflict.unit_a.id,
                    caller: conflict.unit_b.id
                }
            );
        }
    }
}

/// The inverse control calls stats.total, not the changed pricing.total.
#[test]
fn unambiguous_import_of_the_shared_helper_is_clean() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(&repo, "pricing.py", PRICE);
    let base = commit(&repo, "base");
    create_branch_at(&repo, "tax", base);
    write_and_stage(&repo, "pricing.py", TAX);
    write_and_stage(&repo, "stats.py", STATS);
    commit(&repo, "tax plus stats");
    create_branch_at(&repo, "invoice", base);
    write_and_stage(&repo, "stats.py", STATS);
    write_and_stage(
        &repo,
        "invoice.py",
        "from stats import total\n\ndef invoice():\n    return total([1200, 300], 0, 1)\n",
    );
    commit(&repo, "invoice uses stats");
    for (a, b) in [("tax", "invoice"), ("invoice", "tax")] {
        let report = ConflictDetector::detect(repo.workdir().unwrap(), a, b).unwrap();
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    }
}

#[test]
fn competing_wildcard_import_cannot_hide_a_broken_caller() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(&repo, "pricing.py", PRICE);
    write_and_stage(
        &repo,
        "metrics.py",
        "def total(items):\n    return max(items)\n",
    );
    let base = commit(&repo, "base");

    create_branch_at(&repo, "tax", base);
    write_and_stage(&repo, "pricing.py", TAX);
    commit(&repo, "require tax");
    create_branch_at(&repo, "invoice", base);
    write_and_stage(
        &repo,
        "invoice.py",
        "from metrics import total\nfrom pricing import *\n\ndef invoice():\n    return total([1200, 300])\n",
    );
    commit(&repo, "wildcard replaces the metrics import");

    for (a, b) in [("tax", "invoice"), ("invoice", "tax")] {
        let report = ConflictDetector::detect(repo.workdir().unwrap(), a, b).unwrap();
        assert_eq!(report.exit_code(), 1);
        assert_eq!(conflict_callers(&report), ["invoice"]);
        let conflict = &report.conflicts[0];
        assert!(matches!(
            conflict.kind,
            ConflictKind::SignatureMismatch { .. }
        ));
        assert_eq!(conflict.unit_a.file_path, Path::new("pricing.py"));
        assert_eq!(conflict.unit_b.file_path, Path::new("invoice.py"));
    }
}

#[test]
fn identical_caller_bodies_keep_their_own_imports() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(&repo, "pricing.py", PRICE);
    write_and_stage(
        &repo,
        "metrics.py",
        "def total(items):\n    return max(items)\n",
    );
    let base = commit(&repo, "base");
    create_branch_at(&repo, "tax", base);
    write_and_stage(&repo, "pricing.py", TAX);
    commit(&repo, "require tax");
    create_branch_at(&repo, "invoice", base);
    // Same declaration, byte offset and length. Only the import differs.
    write_and_stage(&repo, "invoice.py", INVOICE);
    write_and_stage(&repo, "reports.py", &INVOICE.replace("pricing", "metrics"));
    commit(&repo, "one caller per module");

    for (a, b) in [("tax", "invoice"), ("invoice", "tax")] {
        let report = ConflictDetector::detect(repo.workdir().unwrap(), a, b).unwrap();
        assert_eq!(conflict_callers(&report), ["invoice"]);
        assert_eq!(
            report.conflicts[0].unit_b.file_path,
            Path::new("invoice.py")
        );
    }
}

#[test]
fn shared_homonym_does_not_hide_a_deleted_dependency() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(&repo, "pricing.py", PRICE);
    let base = commit(&repo, "base");
    create_branch_at(&repo, "branch_a", base);
    remove_and_stage(&repo, "pricing.py");
    write_and_stage(&repo, "stats.py", STATS);
    commit(&repo, "remove pricing");
    create_branch_at(&repo, "branch_b", base);
    write_and_stage(&repo, "stats.py", STATS);
    write_and_stage(&repo, "invoice.py", INVOICE);
    commit(&repo, "add invoice");

    for (a, b) in [("branch_a", "branch_b"), ("branch_b", "branch_a")] {
        let report = ConflictDetector::detect(repo.workdir().unwrap(), a, b).unwrap();
        assert_eq!(conflict_callers(&report), ["invoice"]);
        let conflict = &report.conflicts[0];
        assert!(matches!(
            conflict.kind,
            ConflictKind::DeletedDependency { .. }
        ));
        assert_eq!(conflict.unit_a.file_path, Path::new("pricing.py"));
        assert_eq!(conflict.unit_b.file_path, Path::new("invoice.py"));
    }
}

#[test]
fn two_independent_body_edits_to_distinct_homonyms_are_clean() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(&repo, "pricing.py", PRICE);
    write_and_stage(&repo, "stats.py", STATS);
    let base = commit(&repo, "base");
    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "pricing.py",
        "def total(items):\n    return sum(items) + 1\n",
    );
    commit(&repo, "adjust price");
    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "stats.py",
        "def total(data, lower, upper):\n    return sum(data[lower:upper + 1])\n",
    );
    commit(&repo, "change bounds");
    assert!(detect(&repo).conflicts.is_empty());
}

#[test]
fn distinct_concurrent_edits_survive_a_shared_same_named_edit() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(&repo, "pricing.py", PRICE);
    write_and_stage(&repo, "stats.py", STATS);
    let base = commit(&repo, "base");
    for (branch, extra) in [("branch_a", 1), ("branch_b", 2)] {
        create_branch_at(&repo, branch, base);
        write_and_stage(
            &repo,
            "pricing.py",
            &format!("def total(items):\n    return sum(items) + {extra}\n"),
        );
        write_and_stage(
            &repo,
            "stats.py",
            "def total(data, lower, upper):\n    return sum(data[lower:upper + 1])\n",
        );
        commit(&repo, branch);
    }
    let report = detect(&repo);
    assert_eq!(report.exit_code(), 2);
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(
        report.conflicts[0].unit_a.file_path,
        Path::new("pricing.py")
    );
    assert_eq!(
        report.conflicts[0].unit_b.file_path,
        Path::new("pricing.py")
    );
}

/// Two independent commits pick up the same migration. A different file
/// header shifts all byte offsets, and only one branch adds a new client.
#[test]
fn shared_migration_is_clean_in_both_orders() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(
        &repo,
        "lib.py",
        "def total(items):\n    return sum(items)\n\ndef cart():\n    return total([5])\n",
    );
    let base = commit(&repo, "base");
    for branch in ["branch_a", "branch_b"] {
        create_branch_at(&repo, branch, base);
        write_and_stage(
            &repo,
            "lib.py",
            &format!(
                "{}def total(items, tax):\n    return sum(items) + tax\n\n\
                 def cart():\n    return total([5], 2)\n\n\
                 def empty():\n    return total([], 0)\n",
                if branch == "branch_b" {
                    "# totals\n"
                } else {
                    ""
                }
            ),
        );
        if branch == "branch_b" {
            write_and_stage(
                &repo,
                "report.py",
                "from lib import total\n\ndef report():\n    return total([5], 1)\n",
            );
        }
        commit(&repo, branch);
    }

    for (a, b) in [("branch_a", "branch_b"), ("branch_b", "branch_a")] {
        let report = ConflictDetector::detect(repo.workdir().unwrap(), a, b).unwrap();
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
        assert_eq!(report.exit_code(), 0);
    }
}

/// A shared patch must not hide a separate change to a different function.
#[test]
fn shared_edits_do_not_mask_a_stale_cross_file_caller() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(
        &repo,
        "lib.py",
        "def total(items):\n    return sum(items)\n",
    );
    let base = commit(&repo, "base");
    for branch in ["branch_a", "branch_b"] {
        create_branch_at(&repo, branch, base);
        // Both branches added this identical caller. It must stay in the
        // graphs even when the matching addition is removed from the diffs.
        write_and_stage(
            &repo,
            "report.py",
            "from lib import total\n\ndef report():\n    return total([5])\n",
        );
        if branch == "branch_a" {
            write_and_stage(
                &repo,
                "lib.py",
                "def total(items, tax):\n    return sum(items) + tax\n",
            );
        }
        commit(&repo, branch);
    }

    let report = detect(&repo);
    assert_eq!(conflict_callers(&report), ["report"]);
    let conflict = &report.conflicts[0];
    assert!(matches!(
        conflict.kind,
        ConflictKind::SignatureMismatch { .. }
    ));
    assert_eq!(conflict.unit_a.name, "total");
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn matching_semantic_ids_do_not_hide_distinct_signatures() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(
        &repo,
        "lib.py",
        "def total(items):\n    return sum(items)\n",
    );
    let base = commit(&repo, "base");
    for (branch, parameter) in [("branch_a", "tax"), ("branch_b", "fee")] {
        create_branch_at(&repo, branch, base);
        write_and_stage(
            &repo,
            "lib.py",
            &format!("def total(items, {parameter}):\n    return sum(items)\n"),
        );
        commit(&repo, branch);
    }

    let report = detect(&repo);
    assert_eq!(report.conflicts.len(), 1);
    let conflict = &report.conflicts[0];
    assert_eq!(conflict.unit_a.id, conflict.unit_b.id);
    assert_ne!(
        conflict.unit_a.signature_hash,
        conflict.unit_b.signature_hash
    );
    assert!(matches!(
        conflict.kind,
        ConflictKind::ConcurrentBodyEdit { .. }
    ));
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn identical_text_at_distinct_paths_is_still_a_naming_collision() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(&repo, "main.py", "def main():\n    pass\n");
    let base = commit(&repo, "base");
    for branch in ["branch_a", "branch_b"] {
        create_branch_at(&repo, branch, base);
        write_and_stage(
            &repo,
            &format!("{branch}.py"),
            "def ping():\n    return 1\n",
        );
        commit(&repo, branch);
    }

    let report = detect(&repo);
    assert_eq!(report.conflicts.len(), 1);
    assert!(matches!(
        report.conflicts[0].kind,
        ConflictKind::NamingCollision { .. }
    ));
}

#[test]
fn divergent_new_definitions_are_paired_with_their_own_files() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(&repo, "main.py", "def main():\n    pass\n");
    let base = commit(&repo, "base");
    for (branch, value) in [("branch_a", 1), ("branch_b", 2)] {
        create_branch_at(&repo, branch, base);
        for path in ["pricing.py", "stats.py"] {
            write_and_stage(&repo, path, &format!("def total():\n    return {value}\n"));
        }
        write_and_stage(&repo, "shared.py", PRICE);
        commit(&repo, branch);
    }
    let report = detect(&repo);
    assert_eq!(report.conflicts.len(), 2);
    for (finding, path) in report.conflicts.iter().zip(["pricing.py", "stats.py"]) {
        assert!(matches!(finding.kind, ConflictKind::NamingCollision { .. }));
        assert_eq!(finding.unit_a.file_path, Path::new(path));
        assert_eq!(finding.unit_b.file_path, Path::new(path));
    }
}

/// Normalized body hashes alone lose indentation in Python. The return
/// below changes scope even though the sequence of leaf tokens is identical.
#[test]
fn equal_tokens_with_different_control_flow_still_require_review() {
    let (_dir, repo) = init_temp_repo();
    write_and_stage(&repo, "lib.py", "def check(flag):\n    return 0\n");
    let base = commit(&repo, "base");
    for (branch, indent) in [("branch_a", "    "), ("branch_b", "        ")] {
        create_branch_at(&repo, branch, base);
        write_and_stage(
            &repo,
            "lib.py",
            &format!("def check(flag):\n    if flag:\n        flag = False\n{indent}return 1\n"),
        );
        commit(&repo, branch);
    }

    let report = detect(&repo);
    assert_eq!(report.conflicts.len(), 1);
    assert!(matches!(
        report.conflicts[0].kind,
        ConflictKind::ConcurrentBodyEdit { .. }
    ));
    assert_eq!(report.exit_code(), 2);
}

/// zen-bridge#47 shape: branch A adds new cross-file callers of an existing
/// helper; branch B renames the helper and updates every caller that existed
/// at base. After merge, exactly A's new calls dangle. Neither new caller is
/// in the first file of the snapshot, which used to leave them without edges.
#[test]
fn detects_new_cross_file_calls_to_function_renamed_by_other_branch() {
    let (_dir, repo) = init_temp_repo();

    write_and_stage(&repo, "aaa/first.py", "def unrelated():\n    return 1\n");
    write_and_stage(
        &repo,
        "tools/stats.py",
        "def _open_readonly(path):\n    return open(path)\n\n\
         def load_terms(path):\n    return _open_readonly(path).read()\n",
    );
    write_and_stage(
        &repo,
        "tests/test_stats.py",
        "from tools.stats import _open_readonly\n\n\
         def test_stats_readonly():\n    assert _open_readonly('x')\n",
    );
    let base = commit(&repo, "base");

    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "tools/gap.py",
        "from tools.stats import _open_readonly\n\n\
         def collect_candidates(db):\n    return _open_readonly(db).read()\n",
    );
    write_and_stage(
        &repo,
        "tests/test_gap.py",
        "from tools.stats import _open_readonly\n\n\
         def test_gap_readonly():\n    assert _open_readonly('y')\n",
    );
    commit(&repo, "add gap tool");

    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "tools/stats.py",
        "def _open_readonly_v2(path):\n    return open(path)\n\n\
         def load_terms(path):\n    return _open_readonly_v2(path).read()\n",
    );
    write_and_stage(
        &repo,
        "tests/test_stats.py",
        "from tools.stats import _open_readonly_v2\n\n\
         def test_stats_readonly():\n    assert _open_readonly_v2('x')\n",
    );
    commit(&repo, "rename _open_readonly");

    let report = detect(&repo);
    assert!(
        report.conflicts.iter().all(|conflict| matches!(
            conflict.kind,
            ConflictKind::DeletedDependency { .. }
        ) && conflict.unit_a.name == "_open_readonly"),
        "unexpected conflicts: {:?}",
        report.conflicts
    );
    // B's updated callers (load_terms, test_stats_readonly) are what the merge
    // keeps, so only A's two new callers dangle.
    assert_eq!(
        conflict_callers(&report),
        vec![
            "collect_candidates".to_string(),
            "test_gap_readonly".to_string()
        ]
    );
}

/// WhatTheFed#4 shape: A changes `build_site`'s signature and updates its
/// caller `main`; B edits an unrelated function and never touches `main`.
/// The merge keeps A's `main`, so nothing is broken.
#[test]
fn signature_change_with_caller_updated_in_same_branch_is_clean() {
    let (_dir, repo) = init_temp_repo();

    write_and_stage(
        &repo,
        "scripts/site.py",
        "def run_ingestion(label):\n    return [label]\n\n\
         def build_site(*, output_dir):\n    return output_dir\n\n\
         def main():\n    build_site(output_dir='out')\n",
    );
    let base = commit(&repo, "base");

    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "scripts/site.py",
        "def run_ingestion(label):\n    return [label]\n\n\
         def build_site(*, output_dir, refresh=False):\n    return output_dir if refresh else None\n\n\
         def main():\n    build_site(output_dir='out', refresh=True)\n",
    );
    commit(&repo, "add refresh flag");

    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "scripts/site.py",
        "def run_ingestion(label):\n    return ['-u', label]\n\n\
         def build_site(*, output_dir):\n    return output_dir\n\n\
         def main():\n    build_site(output_dir='out')\n",
    );
    commit(&repo, "unbuffered ingestion");

    let report = detect(&repo);
    assert!(
        report.conflicts.is_empty(),
        "expected no conflicts, got: {:?}",
        report.conflicts
    );
}

/// Counterpart: when B itself modifies the caller and keeps the old call,
/// B's caller survives the merge and must still be flagged.
#[test]
fn signature_change_still_flagged_when_other_branch_modifies_caller() {
    let (_dir, repo) = init_temp_repo();

    write_and_stage(
        &repo,
        "scripts/site.py",
        "def build_site(*, output_dir):\n    return output_dir\n\n\
         def main():\n    build_site(output_dir='out')\n",
    );
    let base = commit(&repo, "base");

    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "scripts/site.py",
        "def build_site(*, output_dir, refresh):\n    return output_dir if refresh else None\n\n\
         def main():\n    build_site(output_dir='out', refresh=True)\n",
    );
    commit(&repo, "require refresh");

    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "scripts/site.py",
        "def build_site(*, output_dir):\n    return output_dir\n\n\
         def main():\n    print('building')\n    build_site(output_dir='out')\n",
    );
    commit(&repo, "log before build");

    let report = detect(&repo);
    let mismatches: Vec<_> = report
        .conflicts
        .iter()
        .filter(|conflict| matches!(conflict.kind, ConflictKind::SignatureMismatch { .. }))
        .collect();
    assert_eq!(mismatches.len(), 1, "conflicts: {:?}", report.conflicts);
    assert_eq!(mismatches[0].unit_a.name, "build_site");
    assert_eq!(mismatches[0].unit_b.name, "main");
}

/// Counterpart: a caller B adds with the old signature must still be flagged,
/// even though A updated the pre-existing caller.
#[test]
fn signature_change_still_flagged_for_caller_added_by_other_branch() {
    let (_dir, repo) = init_temp_repo();

    write_and_stage(
        &repo,
        "scripts/site.py",
        "def build_site(*, output_dir):\n    return output_dir\n\n\
         def main():\n    build_site(output_dir='out')\n",
    );
    let base = commit(&repo, "base");

    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "scripts/site.py",
        "def build_site(*, output_dir, refresh):\n    return output_dir if refresh else None\n\n\
         def main():\n    build_site(output_dir='out', refresh=True)\n",
    );
    commit(&repo, "require refresh");

    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "scripts/preview.py",
        "def preview():\n    return build_site(output_dir='preview')\n",
    );
    commit(&repo, "add preview caller");

    let report = detect(&repo);
    let flagged: Vec<_> = report
        .conflicts
        .iter()
        .filter(|conflict| matches!(conflict.kind, ConflictKind::SignatureMismatch { .. }))
        .map(|conflict| conflict.unit_b.name.as_str())
        .collect();
    assert_eq!(
        flagged,
        vec!["preview"],
        "conflicts: {:?}",
        report.conflicts
    );
}

/// CortexView#3 shape: A only adds a new `run` in another module. Bare
/// Python names collide, so the name-based diff pairs it with the untouched
/// `core/pipeline.py` `run` and calls it a signature change. The base `run` is
/// intact in A, so B's existing callers are not in conflict.
#[test]
fn same_named_function_added_in_another_file_is_not_a_signature_change() {
    let (_dir, repo) = init_temp_repo();

    write_and_stage(
        &repo,
        "core/pipeline.py",
        "def run(sources):\n    return list(sources)\n\n\
         def helper(x):\n    return x\n",
    );
    write_and_stage(
        &repo,
        "tests/test_pipeline.py",
        "def test_run():\n    assert run([1]) == [1]\n",
    );
    let base = commit(&repo, "base");

    create_branch_at(&repo, "branch_a", base);
    write_and_stage(
        &repo,
        "ml/synth.py",
        "def run(net, path):\n    return net(path)\n\n\
         def evaluate(net):\n    return run(net, 'x')\n",
    );
    commit(&repo, "add ml run");

    create_branch_at(&repo, "branch_b", base);
    write_and_stage(
        &repo,
        "core/pipeline.py",
        "def run(sources):\n    return list(sources)\n\n\
         def helper(x):\n    return x + 0\n",
    );
    commit(&repo, "touch helper");

    let report = detect(&repo);
    assert!(
        report
            .conflicts
            .iter()
            .all(|conflict| !matches!(conflict.kind, ConflictKind::SignatureMismatch { .. })),
        "unexpected SignatureMismatch: {:?}",
        report.conflicts
    );
}
