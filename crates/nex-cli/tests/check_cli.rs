use clap::Parser;
use nex_cli::check_pipeline::{
    CheckHookInstallStatus, install_check_hook, pre_merge_commit_hook_script,
};
use nex_cli::cli::{Cli, Commands};
use nex_cli::output::format_report;
use nex_core::{ConflictKind, ConflictReport, SemanticConflict, SemanticUnit, Severity, UnitKind};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn sample_unit(id_byte: u8, qualified_name: &str) -> SemanticUnit {
    SemanticUnit {
        id: [id_byte; 32],
        kind: UnitKind::Function,
        name: qualified_name
            .rsplit("::")
            .next()
            .expect("unit name")
            .to_string(),
        qualified_name: qualified_name.to_string(),
        file_path: PathBuf::from("src/lib.rs"),
        byte_range: 0..32,
        signature_hash: u64::from(id_byte),
        body_hash: u64::from(id_byte) + 1,
        dependencies: vec![],
    }
}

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

fn commit(repo: &git2::Repository, msg: &str) {
    let mut index = repo.index().expect("get index");
    let tree_oid = index.write_tree().expect("write tree");
    let tree = repo.find_tree(tree_oid).expect("find tree");
    let sig = repo.signature().expect("sig");
    let parents: Vec<git2::Commit> = match repo.head() {
        Ok(head) => vec![head.peel_to_commit().expect("peel")],
        Err(_) => vec![],
    };
    let refs: Vec<&git2::Commit> = parents.iter().collect();
    repo.commit(Some("HEAD"), &sig, &sig, msg, &tree, &refs)
        .expect("commit");
}

fn setup_repo() -> (tempfile::TempDir, git2::Repository) {
    let (dir, repo) = init_temp_repo();
    write_and_stage(
        &repo,
        "handler.ts",
        r#"function validate(input: string): boolean { return input.length > 0; }
function processRequest(req: string): void { validate(req); }
"#,
    );
    commit(&repo, "initial");
    (dir, repo)
}

#[test]
fn check_command_parses_refs() {
    let cli =
        Cli::try_parse_from(["nex", "check", "feature/a", "feature/b"]).expect("parse check refs");

    match cli.command {
        Commands::Check {
            branch_a,
            branch_b,
            install_hook,
            ..
        } => {
            assert_eq!(branch_a.as_deref(), Some("feature/a"));
            assert_eq!(branch_b.as_deref(), Some("feature/b"));
            assert!(!install_hook);
        }
        other => panic!("expected check command, got {other:?}"),
    }
}

#[test]
fn check_command_parses_install_hook_without_refs() {
    let cli = Cli::try_parse_from(["nex", "check", "--install-hook"]).expect("parse install hook");

    match cli.command {
        Commands::Check {
            branch_a,
            branch_b,
            install_hook,
            force,
            ..
        } => {
            assert!(branch_a.is_none());
            assert!(branch_b.is_none());
            assert!(install_hook);
            assert!(!force);
        }
        other => panic!("expected check command, got {other:?}"),
    }
}

#[test]
fn install_check_hook_writes_default_pre_merge_hook() {
    let (_dir, repo) = setup_repo();
    let repo_path = repo.workdir().unwrap();

    let result = install_check_hook(repo_path, false).expect("install hook");
    let hook_path = repo.path().join("hooks").join("pre-merge-commit");

    assert_eq!(result.hook_path, hook_path);
    assert_eq!(result.status, CheckHookInstallStatus::Installed);
    assert!(!result.uses_custom_hooks_path);
    assert_eq!(
        std::fs::read_to_string(&hook_path).expect("read hook"),
        pre_merge_commit_hook_script()
    );
}

#[test]
fn install_check_hook_uses_custom_hooks_path_when_configured() {
    let (_dir, repo) = setup_repo();
    let repo_path = repo.workdir().unwrap();
    repo.config()
        .expect("get config")
        .set_str("core.hooksPath", ".githooks")
        .expect("set hooks path");

    let result = install_check_hook(repo_path, false).expect("install hook");
    let hook_path = repo_path.join(".githooks").join("pre-merge-commit");

    assert_eq!(result.hook_path, hook_path);
    assert!(result.uses_custom_hooks_path);
    assert_eq!(result.status, CheckHookInstallStatus::Installed);
}

#[test]
fn install_check_hook_requires_force_to_replace_existing_script() {
    let (_dir, repo) = setup_repo();
    let repo_path = repo.workdir().unwrap();
    let hook_path = repo.path().join("hooks").join("pre-merge-commit");
    std::fs::create_dir_all(hook_path.parent().expect("hook dir")).expect("create hook dir");
    std::fs::write(&hook_path, "#!/usr/bin/env sh\necho custom\n").expect("write custom hook");

    let error = install_check_hook(repo_path, false).expect_err("expected replace error");
    assert!(
        error.to_string().contains("pass --force to replace"),
        "unexpected error: {error}"
    );

    let forced = install_check_hook(repo_path, true).expect("force install hook");
    assert_eq!(forced.status, CheckHookInstallStatus::Updated);
    assert_eq!(
        std::fs::read_to_string(&hook_path).expect("read updated hook"),
        pre_merge_commit_hook_script()
    );
}

#[test]
fn install_check_hook_is_idempotent_when_current_script_is_present() {
    let (_dir, repo) = setup_repo();
    let repo_path = repo.workdir().unwrap();

    let first = install_check_hook(repo_path, false).expect("install hook");
    let second = install_check_hook(repo_path, false).expect("reinstall hook");

    assert_eq!(first.status, CheckHookInstallStatus::Installed);
    assert_eq!(second.status, CheckHookInstallStatus::Unchanged);
}

#[test]
fn format_check_text_report_includes_merge_risk_reasons() {
    let report = ConflictReport {
        conflicts: vec![
            SemanticConflict {
                kind: ConflictKind::ConcurrentBodyEdit { unit: [1; 32] },
                severity: Severity::Error,
                unit_a: sample_unit(1, "auth::validate"),
                unit_b: sample_unit(2, "auth::validate"),
                description: "Both branches modified auth::validate in incompatible ways.".into(),
                suggestion: Some("Merge the intended validation behavior before landing.".into()),
            },
            SemanticConflict {
                kind: ConflictKind::DeletedDependency {
                    deleted: [3; 32],
                    dependent: [4; 32],
                },
                severity: Severity::Warning,
                unit_a: sample_unit(3, "billing::charge"),
                unit_b: sample_unit(4, "api::submit_order"),
                description: "feature/orders still depends on billing::charge.".into(),
                suggestion: Some("Retarget submit_order before merging.".into()),
            },
        ],
        branch_a: "main".into(),
        branch_b: "feature/orders".into(),
        merge_base: "abc123".into(),
    };

    let text = format_report(&report, "text");

    assert!(text.contains("Merge risk: High merge risk (80/100)"));
    assert!(text.contains("Why this scored this way:"));
    assert!(text.contains("Recommended next actions:"));
    assert!(text.contains("1 blocking semantic error(s) must be resolved before merge."));
    assert!(text.contains("One branch removed units that the other branch still depends on"));
    assert!(text.contains("Both branches changed the same semantic unit body"));
    assert!(text.contains("Manually reconcile concurrent edits on the same semantic unit."));
}

#[test]
fn format_check_github_report_includes_merge_risk_reasons() {
    let report = ConflictReport {
        conflicts: vec![SemanticConflict {
            kind: ConflictKind::DeletedDependency {
                deleted: [3; 32],
                dependent: [4; 32],
            },
            severity: Severity::Warning,
            unit_a: sample_unit(3, "billing::charge"),
            unit_b: sample_unit(4, "api::submit_order"),
            description: "feature/orders still depends on billing::charge.".into(),
            suggestion: Some("Retarget submit_order before merging.".into()),
        }],
        branch_a: "main".into(),
        branch_b: "feature/orders".into(),
        merge_base: "abc123".into(),
    };

    let github = format_report(&report, "github");

    assert!(github.contains("**Merge risk**: **Review recommended** (40/100)"));
    assert!(github.contains("## Why this scored this way"));
    assert!(github.contains("## Recommended next actions"));
    assert!(github.contains("- 1 warning-level semantic conflict(s) still need review."));
    assert!(github.contains("- One branch removed units that the other branch still depends on"));
    assert!(
        github.contains(
            "- Update or restore callers and dependents that still point at removed units."
        )
    );
}

#[test]
fn format_check_insights_json_includes_structured_risk_fields() {
    let report = ConflictReport {
        conflicts: vec![SemanticConflict {
            kind: ConflictKind::DeletedDependency {
                deleted: [3; 32],
                dependent: [4; 32],
            },
            severity: Severity::Warning,
            unit_a: sample_unit(3, "billing::charge"),
            unit_b: sample_unit(4, "api::submit_order"),
            description: "feature/orders still depends on billing::charge.".into(),
            suggestion: Some("Retarget submit_order before merging.".into()),
        }],
        branch_a: "main".into(),
        branch_b: "feature/orders".into(),
        merge_base: "abc123".into(),
    };

    let payload: Value =
        serde_json::from_str(&format_report(&report, "insights-json")).expect("parse insights");

    assert_eq!(payload["merge_risk"]["label"], "Review recommended");
    assert_eq!(payload["merge_risk"]["score"], 40);
    assert_eq!(payload["merge_risk"]["warning_conflicts"], 1);
    assert_eq!(
        payload["recommended_actions"][1],
        "Update or restore callers and dependents that still point at removed units."
    );
    assert_eq!(payload["report"]["branch_a"], "main");
}

#[test]
fn format_check_sarif_includes_results_and_rule_ids() {
    let report = ConflictReport {
        conflicts: vec![SemanticConflict {
            kind: ConflictKind::DeletedDependency {
                deleted: [3; 32],
                dependent: [4; 32],
            },
            severity: Severity::Warning,
            unit_a: sample_unit(3, "billing::charge"),
            unit_b: sample_unit(4, "api::submit_order"),
            description: "feature/orders still depends on billing::charge.".into(),
            suggestion: Some("Retarget submit_order before merging.".into()),
        }],
        branch_a: "main".into(),
        branch_b: "feature/orders".into(),
        merge_base: "abc123".into(),
    };

    let payload: Value =
        serde_json::from_str(&format_report(&report, "sarif")).expect("parse sarif");

    assert_eq!(payload["version"], "2.1.0");
    assert_eq!(payload["runs"][0]["tool"]["driver"]["name"], "Nexum Graph");
    assert_eq!(
        payload["runs"][0]["results"][0]["ruleId"],
        "nex.deleted-dependency"
    );
    assert_eq!(payload["runs"][0]["results"][0]["level"], "warning");
    assert_eq!(
        payload["runs"][0]["results"][0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
        "src/lib.rs"
    );
}

#[test]
fn format_check_html_report_has_visual_sections() {
    let report = ConflictReport {
        conflicts: vec![SemanticConflict {
            kind: ConflictKind::ConcurrentBodyEdit { unit: [1; 32] },
            severity: Severity::Error,
            unit_a: sample_unit(1, "auth::validate"),
            unit_b: sample_unit(2, "auth::validate"),
            description: "Both branches modified auth::validate in incompatible ways.".into(),
            suggestion: Some("Merge the intended validation behavior before landing.".into()),
        }],
        branch_a: "main".into(),
        branch_b: "feature/risk".into(),
        merge_base: "abc123".into(),
    };

    let html = format_report(&report, "html");

    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("Nexum Graph Semantic Check"));
    assert!(html.contains("Merge risk score"));
    assert!(html.contains("How to unblock this merge"));
    assert!(html.contains("Both branches modified auth::validate in incompatible ways."));
    assert!(html.contains("Suggested move"));
}

#[test]
fn format_check_html_report_handles_clean_merge() {
    let report = ConflictReport {
        conflicts: vec![],
        branch_a: "main".into(),
        branch_b: "feature/clean".into(),
        merge_base: "def456".into(),
    };

    let html = format_report(&report, "html");

    assert!(html.contains("No blocking semantic conflicts detected."));
    assert!(html.contains("good candidate for merge"));
}

#[test]
fn dependency_reports_label_roles_when_the_second_branch_changed_the_api() {
    let mut caller = sample_unit(2, "checkout");
    caller.file_path = PathBuf::from("src/sales|retail\n<test>.rs");
    let report = ConflictReport {
        conflicts: vec![SemanticConflict {
            kind: ConflictKind::SignatureMismatch {
                function: [1; 32],
                caller: caller.id,
            },
            severity: Severity::Error,
            unit_a: sample_unit(1, "total"),
            unit_b: caller,
            description: "Branch B changed the signature of `total`.".into(),
            suggestion: None,
        }],
        branch_a: "feature/client".into(),
        branch_b: "feature/api".into(),
        merge_base: "abc123".into(),
    };

    let text = format_report(&report, "text");
    assert!(text.contains("Definition: total (src/lib.rs)"));
    assert!(text.contains("Caller: checkout (src/sales|retail\\n<test>.rs)"));
    let github = format_report(&report, "github");
    assert!(github.contains("Caller `checkout (src/sales\\|retail\\n<test>.rs)`"));
    let html = format_report(&report, "html");
    assert!(html.contains("<strong>Definition:</strong> total (src/lib.rs)"));
    assert!(
        html.contains("<strong>Caller:</strong> checkout (src/sales|retail\\n&lt;test&gt;.rs)")
    );
    assert!(!html.contains("<strong>feature/client:</strong> total"));
}

#[test]
fn sarif_reuses_each_rule_without_losing_callers_or_mixing_descriptions() {
    let mut report = ConflictReport {
        conflicts: vec![],
        branch_a: "api".into(),
        branch_b: "client".into(),
        merge_base: "abc123".into(),
    };
    for (id, name) in [(2, "cart"), (3, "invoice"), (4, "preview")] {
        let caller = sample_unit(id, name);
        let kind = if id == 3 {
            ConflictKind::DeletedDependency {
                deleted: [1; 32],
                dependent: caller.id,
            }
        } else {
            ConflictKind::SignatureMismatch {
                function: [1; 32],
                caller: caller.id,
            }
        };
        report.conflicts.push(SemanticConflict {
            kind,
            severity: Severity::Error,
            unit_a: sample_unit(1, "total"),
            unit_b: caller,
            description: format!("Review {name}"),
            suggestion: Some(format!("Fix {name}")),
        });
    }

    let sarif: Value = serde_json::from_str(&format_report(&report, "sarif")).unwrap();
    let run = &sarif["runs"][0];
    let rules = run["tool"]["driver"]["rules"].as_array().unwrap();
    let results = run["results"].as_array().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(results.len(), 3);
    for finding in results {
        let index = finding["ruleIndex"].as_u64().unwrap() as usize;
        assert_eq!(finding["ruleId"], rules[index]["id"]);
    }
    assert_eq!(results[0]["ruleIndex"], results[2]["ruleIndex"]);
    assert_eq!(results[2]["message"]["text"], "Review preview");
    assert_eq!(results[2]["properties"]["suggestion"], "Fix preview");
    assert!(!rules[0].to_string().contains("cart"));
}

#[test]
fn sarif_distinguishes_same_named_callers_by_location_only_when_needed() {
    let finding = |path: &str| {
        let mut caller = sample_unit(2, "run");
        caller.file_path = path.into();
        SemanticConflict {
            kind: ConflictKind::SignatureMismatch {
                function: [1; 32],
                caller: caller.id,
            },
            severity: Severity::Error,
            unit_a: sample_unit(1, "total"),
            unit_b: caller,
            description: "Review the caller".into(),
            suggestion: None,
        }
    };
    let fingerprints = |report: &ConflictReport| {
        let sarif: Value = serde_json::from_str(&format_report(report, "sarif")).unwrap();
        sarif["runs"][0]["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|result| {
                result["partialFingerprints"]["primaryLocationLineHash"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>()
    };
    let mut report = ConflictReport {
        conflicts: vec![finding("sales/invoice.py")],
        branch_a: "tax".into(),
        branch_b: "client".into(),
        merge_base: "abc123".into(),
    };
    let legacy = "nex.signature-mismatch:total:run";
    assert_eq!(fingerprints(&report), [legacy]);

    report.conflicts.push(finding("other/invoice.py"));
    let original = fingerprints(&report);
    assert_ne!(original[0], original[1]);
    std::mem::swap(&mut report.branch_a, &mut report.branch_b);
    report.conflicts.reverse();
    report.conflicts[0].unit_b.byte_range = 99..121;
    report.conflicts[0].unit_b.body_hash += 1;
    assert_eq!(
        fingerprints(&report),
        [original[1].clone(), original[0].clone()]
    );

    report.conflicts.pop();
    assert_eq!(fingerprints(&report), [legacy]);
    report.conflicts.push(report.conflicts[0].clone());
    assert_eq!(fingerprints(&report), [legacy, legacy]);

    // A change in the definition path alone also distinguishes findings.
    report.conflicts[1].unit_a.file_path = "other/lib.rs".into();
    let original = fingerprints(&report);
    assert_ne!(original[0], original[1]);

    // Collisions, unlike dependency findings, exchange endpoints on reversal.
    for conflict in &mut report.conflicts {
        conflict.kind = ConflictKind::NamingCollision { name: "run".into() };
        conflict.unit_a.qualified_name = "run".into();
    }
    let original = fingerprints(&report);
    assert_ne!(original[0], original[1]);
    for conflict in &mut report.conflicts {
        std::mem::swap(&mut conflict.unit_a, &mut conflict.unit_b);
    }
    assert_eq!(fingerprints(&report), original);
}
