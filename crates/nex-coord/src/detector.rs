//! Semantic conflict detection engine.
//!
//! Implements the Phase 1 pipeline from the spec:
//! 1. Find merge base via git2
//! 2. Build three CodeGraphs: base, branch_a, branch_b
//! 3. Compute SemanticDiff base->A and base->B
//! 4. Cross-reference: for each removed/renamed/signature-changed unit
//!    in diff_a, check if graph_b depends on the old version. Vice versa.
//! 5. For units modified in both diffs, classify as independent, additive,
//!    or conflicting.

use git2::{ObjectType, TreeWalkMode, TreeWalkResult};
use nex_core::{
    ChangeKind, CodexError, CodexResult, ConflictKind, ConflictReport, SemanticConflict,
    SemanticDiff, SemanticUnit, Severity,
};
use nex_graph::CodeGraph;
use nex_parse::SemanticExtractor;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Semantic conflict detector.
///
/// Stateless engine - call `detect()` with a repo and two branch refs.
pub struct ConflictDetector;

impl ConflictDetector {
    /// Detect semantic conflicts between two branches.
    ///
    /// Internally computes the merge base, builds three CodeGraphs
    /// (base, branch_a, branch_b), diffs them, and cross-references
    /// the changes to find conflicts.
    pub fn detect(repo_path: &Path, branch_a: &str, branch_b: &str) -> CodexResult<ConflictReport> {
        let repo =
            git2::Repository::open(repo_path).map_err(|err| CodexError::Git(err.to_string()))?;
        // Resolve each ref once so that the merge base and both graphs describe
        // the same commits even when a branch advances during extraction.
        let tip_a = resolve_commit(&repo, branch_a)?;
        let tip_b = resolve_commit(&repo, branch_b)?;
        let merge_base = repo
            .merge_base(tip_a, tip_b)
            .map_err(|err| CodexError::Git(err.to_string()))?;
        let extractors: Vec<Box<dyn SemanticExtractor>> = nex_parse::default_extractors();

        let graph_base = snapshot(&repo, merge_base, &extractors)?.graph;
        let a = snapshot(&repo, tip_a, &extractors)?;
        let b = snapshot(&repo, tip_b, &extractors)?;

        let ambiguous = ambiguous_names([&graph_base, &a.graph, &b.graph]);
        let mut diff_a = conflict_diff(&graph_base, &a.graph, &ambiguous);
        let mut diff_b = conflict_diff(&graph_base, &b.graph, &ambiguous);
        remove_shared_edits(&a, &b, &mut diff_a, &mut diff_b);
        let mut conflicts = cross_reference(
            &diff_a,
            &diff_b,
            &graph_base,
            &a.graph,
            &b.graph,
            &ambiguous,
        );
        conflicts.sort_by(|left, right| {
            severity_rank(left.severity)
                .cmp(&severity_rank(right.severity))
                .then_with(|| left.description.cmp(&right.description))
                .then_with(|| left.unit_a.file_path.cmp(&right.unit_a.file_path))
                .then_with(|| left.unit_b.file_path.cmp(&right.unit_b.file_path))
        });

        Ok(ConflictReport {
            conflicts,
            branch_a: branch_a.to_string(),
            branch_b: branch_b.to_string(),
            merge_base: merge_base.to_string(),
        })
    }
}

fn resolve_commit(repo: &git2::Repository, name: &str) -> CodexResult<git2::Oid> {
    repo.revparse_single(name)
        .and_then(|object| object.peel_to_commit())
        .map(|commit| commit.id())
        .map_err(|err| CodexError::Git(err.to_string()))
}

struct Snapshot {
    graph: CodeGraph,
    sources: HashMap<PathBuf, Vec<u8>>,
}

impl Snapshot {
    fn source(&self, unit: &SemanticUnit) -> Option<&[u8]> {
        self.sources
            .get(&unit.file_path)?
            .get(unit.byte_range.clone())
    }
}

fn snapshot(
    repo: &git2::Repository,
    commit: git2::Oid,
    extractors: &[Box<dyn SemanticExtractor>],
) -> CodexResult<Snapshot> {
    let files = collect_files_at_ref(repo, commit, extractors)?;
    let graph = build_graph_from_files(&files, extractors)?;
    let sources = files
        .into_iter()
        .map(|(path, bytes)| (PathBuf::from(path), bytes))
        .collect();
    Ok(Snapshot { graph, sources })
}

fn changed_units(diff: &SemanticDiff) -> impl Iterator<Item = &SemanticUnit> {
    diff.added
        .iter()
        .chain(diff.modified.iter().map(|m| &m.after))
}

fn location(unit: &SemanticUnit) -> (&str, &Path) {
    (&unit.qualified_name, &unit.file_path)
}

/// A unique name may move between files. Only disambiguate names that
/// actually coexist at different paths in at least one of the three trees.
fn ambiguous_names(graphs: [&CodeGraph; 3]) -> HashSet<&str> {
    let mut ambiguous = HashSet::new();
    for graph in graphs {
        let mut paths = HashMap::new();
        for unit in graph.units() {
            let (name, path) = location(unit);
            if paths.insert(name, path).is_some_and(|seen| seen != path) {
                ambiguous.insert(name);
            }
        }
    }
    ambiguous
}

/// The public graph diff selects one representative per qualified name.
/// During conflict checks a second definition can otherwise hide a real
/// change (e.g. stats.total shadowing pricing.total). Recompute just those
/// entries per file using the same diff rules. Keep the original graphs
/// for cross-file dependency lookups.
fn conflict_diff(base: &CodeGraph, tip: &CodeGraph, ambiguous: &HashSet<&str>) -> SemanticDiff {
    let mut diff = base.diff(tip);
    if ambiguous.is_empty() {
        return diff;
    }
    let unique = |unit: &SemanticUnit| !ambiguous.contains(unit.qualified_name.as_str());
    diff.added.retain(unique);
    diff.removed.retain(unique);
    diff.modified.retain(|m| unique(&m.after));
    diff.moved.retain(|m| unique(&m.unit));

    let mut by_file: HashMap<&Path, [CodeGraph; 2]> = HashMap::new();
    for (index, graph) in [base, tip].into_iter().enumerate() {
        for unit in graph.units().into_iter().filter(|unit| !unique(unit)) {
            by_file.entry(&unit.file_path).or_default()[index].add_unit(unit.clone());
        }
    }
    for [before, after] in by_file.into_values() {
        let local = before.diff(&after);
        diff.added.extend(local.added);
        diff.removed.extend(local.removed);
        diff.modified.extend(local.modified);
    }
    diff
}

/// A cherry-picked change can be new relative to the base on both branches.
/// If both tips already have the same definition, neither introduces a new
/// contract to the other. Compare the actual source: IDs omit signatures and
/// normalized hashes can discard significant whitespace. Keep both graphs
/// intact so shared callers still participate in checks of unrelated changes.
fn remove_shared_edits(
    a: &Snapshot,
    b: &Snapshot,
    diff_a: &mut SemanticDiff,
    diff_b: &mut SemanticDiff,
) {
    let by_location: HashMap<_, _> = changed_units(diff_b)
        .map(|unit| (location(unit), unit))
        .collect();
    let shared: HashSet<_> = changed_units(diff_a)
        .filter(|left| {
            let Some(right) = by_location.get(&location(left)) else {
                return false;
            };
            left.kind == right.kind
                && same_content(left, right)
                && a.source(left)
                    .zip(b.source(right))
                    .is_some_and(|(x, y)| !x.is_empty() && x == y)
        })
        // IDs incorporate both the name and the path. Signature and source
        // equality were checked explicitly above, before using them as keys.
        .map(|unit| unit.id)
        .collect();
    for diff in [diff_a, diff_b] {
        diff.added.retain(|unit| !shared.contains(&unit.id));
        diff.modified.retain(|m| !shared.contains(&m.after.id));
    }
}

/// Cross-reference two diffs to detect semantic conflicts.
///
/// This is the core conflict detection algorithm:
/// - For each removed unit in diff_a, check if graph_b has callers -> DeletedDependency
/// - For each removed unit in diff_b, check if graph_a has callers -> DeletedDependency
/// - For each signature-changed unit in diff_a, check if graph_b calls it -> SignatureMismatch
/// - For each signature-changed unit in diff_b, check if graph_a calls it -> SignatureMismatch
///
///   A caller only counts as "branch X depends on it" when X's copy of the
///   caller can survive the merge: a caller X left identical to base while the
///   other branch modified or removed it is superseded by the other branch's
///   version in a 3-way merge, so it is skipped (see `superseded_in_merge`).
/// - For units modified in both diffs (at the same base location):
///   - Both modify body -> ConcurrentBodyEdit (Warning)
///   - Both modify signature -> ConcurrentBodyEdit (Error)
/// - For units added in both diffs with same qualified_name -> NamingCollision
pub(crate) fn cross_reference(
    diff_a: &SemanticDiff,
    diff_b: &SemanticDiff,
    graph_base: &CodeGraph,
    graph_a: &CodeGraph,
    graph_b: &CodeGraph,
    ambiguous: &HashSet<&str>,
) -> Vec<SemanticConflict> {
    let mut conflicts = Vec::new();
    let a_to_b = BranchPair {
        base: graph_base,
        changing: graph_a,
        dependent: graph_b,
        ambiguous,
        changing_label: "A",
        dependent_label: "B",
    };
    let b_to_a = BranchPair {
        base: graph_base,
        changing: graph_b,
        dependent: graph_a,
        ambiguous,
        changing_label: "B",
        dependent_label: "A",
    };

    push_deleted_dependency_conflicts(&mut conflicts, &diff_a.removed, &a_to_b);
    push_deleted_dependency_conflicts(&mut conflicts, &diff_b.removed, &b_to_a);
    push_signature_mismatch_conflicts(&mut conflicts, &diff_a.modified, &a_to_b);
    push_signature_mismatch_conflicts(&mut conflicts, &diff_b.modified, &b_to_a);
    push_concurrent_modification_conflicts(&mut conflicts, diff_a, diff_b);
    push_naming_collision_conflicts(&mut conflicts, diff_a, diff_b);

    conflicts
}

fn collect_files_at_ref(
    repo: &git2::Repository,
    commit: git2::Oid,
    extractors: &[Box<dyn SemanticExtractor>],
) -> CodexResult<Vec<(String, Vec<u8>)>> {
    let commit = repo
        .find_commit(commit)
        .map_err(|err| CodexError::Git(err.to_string()))?;
    let tree = commit
        .tree()
        .map_err(|err| CodexError::Git(err.to_string()))?;

    let mut files = Vec::new();
    let mut walk_error: Option<CodexError> = None;

    tree.walk(TreeWalkMode::PreOrder, |root, entry| {
        if entry.kind() != Some(ObjectType::Blob) {
            return TreeWalkResult::Ok;
        }

        let Some(name) = entry.name() else {
            return TreeWalkResult::Ok;
        };
        let full_path = format!("{root}{name}");
        let ext = Path::new(&full_path)
            .extension()
            .and_then(|ext| ext.to_str());
        let is_supported = ext.is_some_and(|ext| {
            extractors
                .iter()
                .any(|extractor| extractor.extensions().contains(&ext))
        });
        if !is_supported {
            return TreeWalkResult::Ok;
        }

        match repo.find_blob(entry.id()) {
            Ok(blob) => {
                files.push((full_path, blob.content().to_vec()));
                TreeWalkResult::Ok
            }
            Err(err) => {
                walk_error = Some(CodexError::Git(err.to_string()));
                TreeWalkResult::Abort
            }
        }
    })
    .map_err(|err| {
        walk_error
            .take()
            .unwrap_or_else(|| CodexError::Git(err.to_string()))
    })?;

    if let Some(err) = walk_error {
        return Err(err);
    }

    Ok(files)
}

fn build_graph_from_files(
    files: &[(String, Vec<u8>)],
    extractors: &[Box<dyn SemanticExtractor>],
) -> CodexResult<CodeGraph> {
    let mut parsed_files = Vec::new();
    let mut all_units = Vec::new();

    for (path, content) in files {
        let Some(ext) = Path::new(path).extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        let Some((extractor_index, extractor)) = extractors
            .iter()
            .enumerate()
            .find(|(_, extractor)| extractor.extensions().contains(&ext))
        else {
            continue;
        };

        let start = all_units.len();
        all_units.extend(extractor.extract(Path::new(path), content)?);
        parsed_files.push((extractor_index, content, start..all_units.len()));
    }

    let mut graph = CodeGraph::new();
    let mut all_dependencies = Vec::new();

    for (extractor_index, content, range) in parsed_files {
        // The extractor sees the entire snapshot and a source buffer without
        // its path. Equal declarations at equal offsets can match two files
        // with different imports. Only attach edges to this file's callers.
        let local: HashSet<_> = all_units[range].iter().map(|unit| unit.id).collect();
        let dependencies = extractors[extractor_index].dependencies(&all_units, content)?;
        all_dependencies.extend(
            dependencies
                .into_iter()
                .filter(|(from, _, _)| local.contains(from)),
        );
    }

    for unit in all_units {
        graph.add_unit(unit);
    }
    for (from_id, to_id, kind) in all_dependencies {
        graph.add_dep(from_id, to_id, kind);
    }

    Ok(graph)
}

/// The two branch snapshots involved in one direction of cross-referencing:
/// `changing` removed or re-signed a unit, `dependent` may still call it.
struct BranchPair<'a> {
    base: &'a CodeGraph,
    changing: &'a CodeGraph,
    dependent: &'a CodeGraph,
    ambiguous: &'a HashSet<&'a str>,
    changing_label: &'a str,
    dependent_label: &'a str,
}

impl<'a> BranchPair<'a> {
    fn counterpart(&self, original: &SemanticUnit) -> Option<&'a SemanticUnit> {
        if self.ambiguous.contains(original.qualified_name.as_str()) {
            find_unit_at(self.dependent, original)
        } else {
            find_unit_by_name(self.dependent, &original.qualified_name)
        }
    }
}

/// Whether the dependent branch's copy of `caller` is superseded in a 3-way
/// merge: the dependent branch left it identical to base (same file, same
/// signature and body) while the changing branch modified or removed it. Git
/// then keeps the changing branch's version, so the dependent branch's stale
/// copy is not what calls the changed unit after the merge.
///
/// A caller the dependent branch added or modified is never superseded, and
/// neither is one that both branches left untouched.
fn superseded_in_merge(caller: &SemanticUnit, pair: &BranchPair<'_>) -> bool {
    let Some(base_caller) = find_unit_at(pair.base, caller) else {
        return false;
    };
    if !same_content(base_caller, caller) {
        return false;
    }
    match find_unit_at(pair.changing, caller) {
        Some(changing_caller) => !same_content(base_caller, changing_caller),
        None => true,
    }
}

fn find_unit_at<'a>(graph: &'a CodeGraph, like: &SemanticUnit) -> Option<&'a SemanticUnit> {
    graph
        .units()
        .into_iter()
        .find(|unit| unit.qualified_name == like.qualified_name && unit.file_path == like.file_path)
}

fn same_content(left: &SemanticUnit, right: &SemanticUnit) -> bool {
    left.signature_hash == right.signature_hash && left.body_hash == right.body_hash
}

fn push_deleted_dependency_conflicts(
    conflicts: &mut Vec<SemanticConflict>,
    removed_units: &[SemanticUnit],
    pair: &BranchPair<'_>,
) {
    let other_graph = pair.dependent;
    let deleted_branch = pair.changing_label;
    let dependent_branch = pair.dependent_label;
    for removed_unit in removed_units {
        let Some(other_unit) = pair.counterpart(removed_unit) else {
            continue;
        };

        for caller in other_graph.callers_of(&other_unit.id) {
            if superseded_in_merge(caller, pair) {
                continue;
            }
            conflicts.push(SemanticConflict {
                kind: ConflictKind::DeletedDependency {
                    deleted: removed_unit.id,
                    dependent: caller.id,
                },
                severity: Severity::Error,
                unit_a: removed_unit.clone(),
                unit_b: caller.clone(),
                description: format!(
                    "Branch {deleted_branch} deleted `{}` but branch {dependent_branch} depends on it via `{}`",
                    removed_unit.name, caller.name
                ),
                suggestion: Some(format!(
                    "Consider keeping `{}` or updating callers in branch {dependent_branch}",
                    removed_unit.name
                )),
            });
        }
    }
}

fn push_signature_mismatch_conflicts(
    conflicts: &mut Vec<SemanticConflict>,
    modified_units: &[nex_core::ModifiedUnit],
    pair: &BranchPair<'_>,
) {
    let other_graph = pair.dependent;
    let changed_branch = pair.changing_label;
    let caller_branch = pair.dependent_label;
    for modified in modified_units {
        if !modified.changes.contains(&ChangeKind::SignatureChanged) {
            continue;
        }
        // Name-based diffing pairs same-named units from different files (bare
        // Python/TS names collide across modules). If the changing branch still
        // holds the base unit untouched at its original file, the "signature
        // change" is a new same-named unit elsewhere, not a change to this one.
        if find_unit_at(pair.changing, &modified.before)
            .is_some_and(|unit| same_content(unit, &modified.before))
        {
            continue;
        }

        let Some(other_unit) = pair.counterpart(&modified.before) else {
            continue;
        };

        for caller in other_graph.callers_of(&other_unit.id) {
            if superseded_in_merge(caller, pair) {
                continue;
            }
            conflicts.push(SemanticConflict {
                kind: ConflictKind::SignatureMismatch {
                    function: modified.after.id,
                    caller: caller.id,
                },
                severity: Severity::Error,
                unit_a: modified.after.clone(),
                unit_b: caller.clone(),
                description: format!(
                    "Branch {changed_branch} changed the signature of `{}`. Branch {caller_branch} calls it from `{}`.",
                    modified.after.qualified_name, caller.qualified_name
                ),
                suggestion: Some(format!(
                    "Check `{}` against the new signature of `{}`.",
                    caller.qualified_name, modified.after.qualified_name
                )),
            });
        }
    }
}

fn push_concurrent_modification_conflicts(
    conflicts: &mut Vec<SemanticConflict>,
    diff_a: &SemanticDiff,
    diff_b: &SemanticDiff,
) {
    let modified_b: HashMap<_, _> = diff_b
        .modified
        .iter()
        .map(|modified| (location(&modified.before), modified))
        .collect();

    for modified_a_unit in &diff_a.modified {
        let name = &modified_a_unit.after.qualified_name;
        let Some(modified_b_unit) = modified_b.get(&location(&modified_a_unit.before)).copied()
        else {
            continue;
        };

        let a_signature = modified_a_unit
            .changes
            .contains(&ChangeKind::SignatureChanged);
        let b_signature = modified_b_unit
            .changes
            .contains(&ChangeKind::SignatureChanged);
        let a_body = modified_a_unit.changes.contains(&ChangeKind::BodyChanged);
        let b_body = modified_b_unit.changes.contains(&ChangeKind::BodyChanged);

        let severity = if a_signature && b_signature {
            Severity::Error
        } else if a_body && b_body {
            Severity::Warning
        } else {
            continue;
        };

        conflicts.push(SemanticConflict {
            kind: ConflictKind::ConcurrentBodyEdit {
                unit: modified_a_unit.after.id,
            },
            severity,
            unit_a: modified_a_unit.after.clone(),
            unit_b: modified_b_unit.after.clone(),
            description: format!("Both branches modified `{name}`"),
            suggestion: Some("Manual merge required".to_string()),
        });
    }
}

fn added_by_name(diff: &SemanticDiff) -> HashMap<&str, BTreeMap<&Path, &SemanticUnit>> {
    let mut groups: HashMap<&str, BTreeMap<&Path, &SemanticUnit>> = HashMap::new();
    for unit in &diff.added {
        let (name, path) = location(unit);
        groups.entry(name).or_default().insert(path, unit);
    }
    groups
}

fn push_naming_collision_conflicts(
    conflicts: &mut Vec<SemanticConflict>,
    diff_a: &SemanticDiff,
    diff_b: &SemanticDiff,
) {
    let mut added_b = added_by_name(diff_b);
    for (name, mut left) in added_by_name(diff_a) {
        let Some(mut right) = added_b.remove(name) else {
            continue;
        };
        let mut record = |unit_a: &SemanticUnit, unit_b: &SemanticUnit| {
            conflicts.push(SemanticConflict {
                kind: ConflictKind::NamingCollision {
                    name: name.to_string(),
                },
                severity: Severity::Error,
                unit_a: unit_a.clone(),
                unit_b: unit_b.clone(),
                description: format!("Both branches added `{name}`"),
                suggestion: Some("Rename one of the functions to avoid collision".to_string()),
            })
        };
        // Report each same-path collision. Preserve one name-level finding
        // for unmatched additions on distinct paths, in stable path order.
        left.retain(|path, unit_a| {
            if let Some(unit_b) = right.remove(path) {
                record(unit_a, unit_b);
                false
            } else {
                true
            }
        });
        if let (Some(unit_a), Some(unit_b)) = (left.values().next(), right.values().next()) {
            record(unit_a, unit_b);
        }
    }
}

fn find_unit_by_name<'a>(graph: &'a CodeGraph, name: &str) -> Option<&'a SemanticUnit> {
    graph
        .units()
        .into_iter()
        .find(|unit| unit.qualified_name == name)
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
    }
}
