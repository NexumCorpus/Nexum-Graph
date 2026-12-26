//! Python semantic extractor.
//!
//! Implements SemanticExtractor using tree-sitter-python.
//! Extracts: function_definition, class_definition, decorated methods/functions,
//! and named lambda assignments.

use crate::SemanticExtractor;
use nex_core::{CodexError, CodexResult, DepKind, SemanticId, SemanticUnit, UnitKind};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use tree_sitter::{Node, Parser, Tree};

const EXTENSIONS: &[&str] = &["py"];

/// Python semantic extractor backed by tree-sitter.
#[derive(Debug, Default, Clone, Copy)]
pub struct PythonExtractor;

#[derive(Debug, Clone)]
struct UnitInfo {
    unit: SemanticUnit,
    body_range: Option<Range<usize>>,
    heritage: Vec<(String, DepKind)>,
}

#[derive(Debug, Clone)]
struct ImportSymbol {
    local_name: String,
    module_name: String,
    /// A direct, absolute `from module import name` at module scope.
    direct_from: bool,
}

impl PythonExtractor {
    /// Create a new Python extractor.
    pub fn new() -> Self {
        let mut parser = Parser::new();
        let language = tree_sitter_python::LANGUAGE.into();
        parser
            .set_language(&language)
            .expect("tree-sitter Python grammar must load");
        Self
    }

    fn parse(&self, path: &Path, source: &[u8]) -> CodexResult<Tree> {
        let mut parser = Parser::new();
        let language = tree_sitter_python::LANGUAGE.into();
        parser
            .set_language(&language)
            .map_err(|err| parse_error(path, format!("failed to load Python grammar: {err}")))?;

        parser
            .parse(source, None)
            .ok_or_else(|| parse_error(path, "tree-sitter returned no parse tree"))
    }

    fn analyze(&self, path: &Path, source: &[u8]) -> CodexResult<(Tree, Vec<UnitInfo>)> {
        let tree = self.parse(path, source)?;
        let root = tree.root_node();
        let mut units = Vec::new();
        self.collect_program_units(root, path, source, &mut units)?;
        Ok((tree, units))
    }

    fn collect_program_units(
        &self,
        node: Node<'_>,
        path: &Path,
        source: &[u8],
        units: &mut Vec<UnitInfo>,
    ) -> CodexResult<()> {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "function_definition" => {
                    if let Some(unit) = self.function_unit(child, path, source, None) {
                        units.push(unit);
                    }
                }
                "class_definition" => self.collect_class_units(child, path, source, units, None)?,
                "decorated_definition" => {
                    self.collect_decorated_definition(child, path, source, units)?
                }
                "assignment" => {
                    if let Some(unit) = self.lambda_assignment_unit(child, path, source) {
                        units.push(unit);
                    }
                }
                "expression_statement" => {
                    self.collect_expression_statement(child, path, source, units)
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn collect_expression_statement(
        &self,
        node: Node<'_>,
        path: &Path,
        source: &[u8],
        units: &mut Vec<UnitInfo>,
    ) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() != "assignment" {
                continue;
            }
            if let Some(unit) = self.lambda_assignment_unit(child, path, source) {
                units.push(unit);
            }
        }
    }

    fn collect_decorated_definition(
        &self,
        node: Node<'_>,
        path: &Path,
        source: &[u8],
        units: &mut Vec<UnitInfo>,
    ) -> CodexResult<()> {
        let Some(definition) = node.child_by_field_name("definition") else {
            return Ok(());
        };

        match definition.kind() {
            "function_definition" => {
                if let Some(unit) =
                    self.function_unit(definition, path, source, Some(node.byte_range()))
                {
                    units.push(unit);
                }
            }
            "class_definition" => {
                self.collect_class_units(definition, path, source, units, Some(node.byte_range()))?
            }
            _ => {}
        }

        Ok(())
    }

    fn collect_class_units(
        &self,
        node: Node<'_>,
        path: &Path,
        source: &[u8],
        units: &mut Vec<UnitInfo>,
        range_override: Option<Range<usize>>,
    ) -> CodexResult<()> {
        let Some(name_node) = node.child_by_field_name("name") else {
            return Ok(());
        };
        let Some(class_name) = node_text(name_node, source) else {
            return Ok(());
        };

        let body = node.child_by_field_name("body");
        units.push(UnitInfo {
            unit: build_unit(
                UnitKind::Class,
                class_name.clone(),
                class_name.clone(),
                path,
                range_override.unwrap_or_else(|| node.byte_range()),
                hash_u64(b""),
                body.map_or_else(|| hash_u64(b""), |body| normalized_body_hash(body, source)),
            ),
            body_range: None,
            heritage: collect_class_heritage(node, source),
        });

        let Some(body) = body else {
            return Ok(());
        };

        let mut cursor = body.walk();
        for child in body.named_children(&mut cursor) {
            match child.kind() {
                "function_definition" => {
                    if let Some(unit) = self.method_unit(child, &class_name, path, source, None) {
                        units.push(unit);
                    }
                }
                "decorated_definition" => {
                    let Some(definition) = child.child_by_field_name("definition") else {
                        continue;
                    };
                    if definition.kind() != "function_definition" {
                        continue;
                    }
                    if let Some(unit) = self.method_unit(
                        definition,
                        &class_name,
                        path,
                        source,
                        Some(child.byte_range()),
                    ) {
                        units.push(unit);
                    }
                }
                _ => {}
            }
        }

        Ok(())
    }

    fn function_unit(
        &self,
        node: Node<'_>,
        path: &Path,
        source: &[u8],
        range_override: Option<Range<usize>>,
    ) -> Option<UnitInfo> {
        let name_node = node.child_by_field_name("name")?;
        let name = node_text(name_node, source)?;
        let body = node.child_by_field_name("body");

        Some(UnitInfo {
            unit: build_unit(
                UnitKind::Function,
                name.clone(),
                name,
                path,
                range_override.unwrap_or_else(|| node.byte_range()),
                signature_hash(node, source),
                body.map_or_else(|| hash_u64(b""), |body| normalized_body_hash(body, source)),
            ),
            body_range: body.map(|body| body.byte_range()),
            heritage: Vec::new(),
        })
    }

    fn method_unit(
        &self,
        node: Node<'_>,
        class_name: &str,
        path: &Path,
        source: &[u8],
        range_override: Option<Range<usize>>,
    ) -> Option<UnitInfo> {
        let name_node = node.child_by_field_name("name")?;
        let name = node_text(name_node, source)?;
        let body = node.child_by_field_name("body");

        Some(UnitInfo {
            unit: build_unit(
                UnitKind::Method,
                name.clone(),
                format!("{class_name}::{name}"),
                path,
                range_override.unwrap_or_else(|| node.byte_range()),
                signature_hash(node, source),
                body.map_or_else(|| hash_u64(b""), |body| normalized_body_hash(body, source)),
            ),
            body_range: body.map(|body| body.byte_range()),
            heritage: Vec::new(),
        })
    }

    fn lambda_assignment_unit(
        &self,
        node: Node<'_>,
        path: &Path,
        source: &[u8],
    ) -> Option<UnitInfo> {
        let left = node.child_by_field_name("left")?;
        let right = node.child_by_field_name("right")?;
        if right.kind() != "lambda" {
            return None;
        }

        let name = assignment_name(left, source)?;
        let body = right.child_by_field_name("body");

        Some(UnitInfo {
            unit: build_unit(
                UnitKind::Function,
                name.clone(),
                name,
                path,
                node.byte_range(),
                signature_hash(right, source),
                body.map_or_else(|| hash_u64(b""), |body| normalized_body_hash(body, source)),
            ),
            body_range: body.map(|body| body.byte_range()),
            heritage: Vec::new(),
        })
    }
}

impl SemanticExtractor for PythonExtractor {
    fn extensions(&self) -> &[&str] {
        EXTENSIONS
    }

    fn extract(&self, path: &Path, source: &[u8]) -> CodexResult<Vec<SemanticUnit>> {
        let (_, units) = self.analyze(path, source)?;
        Ok(units.into_iter().map(|info| info.unit).collect())
    }

    fn dependencies(
        &self,
        units: &[SemanticUnit],
        source: &[u8],
    ) -> CodexResult<Vec<(SemanticId, SemanticId, DepKind)>> {
        if units.is_empty() {
            return Ok(Vec::new());
        }

        // `units` spans the whole snapshot, so the source's own path must be
        // resolved from content rather than assumed to be the first unit's.
        let (tree, analyzed_units) = self.analyze(Path::new("<memory.py>"), source)?;
        let root = tree.root_node();
        let source_paths =
            crate::resolve_source_paths(units, analyzed_units.iter().map(|info| &info.unit));

        let unit_by_id: HashMap<SemanticId, &UnitInfo> = source_paths
            .iter()
            .flat_map(|path| {
                analyzed_units.iter().map(move |info| {
                    (
                        crate::semantic_unit_id(
                            &info.unit.qualified_name,
                            path,
                            info.unit.body_hash,
                        ),
                        info,
                    )
                })
            })
            .collect();

        let mut by_name: HashMap<&str, Vec<&SemanticUnit>> = HashMap::new();
        for unit in units.iter().filter(|unit| is_python_unit(unit)) {
            by_name.entry(unit.name.as_str()).or_default().push(unit);
        }

        let imports = collect_imports(root, source);
        let mut edges: HashSet<(SemanticId, SemanticId, DepKind)> = HashSet::new();

        for unit in units.iter().filter(|unit| is_python_unit(unit)) {
            let Some(info) = unit_by_id.get(&unit.id).copied() else {
                continue;
            };

            for (target_name, dep_kind) in &info.heritage {
                if let Some(targets) = by_name.get(target_name.as_str()) {
                    for target in targets {
                        if target.id != unit.id {
                            edges.insert((unit.id, target.id, *dep_kind));
                        }
                    }
                }
            }

            let Some(body_range) = &info.body_range else {
                continue;
            };
            let Some(body_node) = find_node_by_range(root, body_range) else {
                continue;
            };

            let called_names = collect_called_names(body_node, source);
            for (called_name, direct) in called_names {
                let Some(targets) = by_name.get(called_name.as_str()) else {
                    continue;
                };
                let resolved = if direct && targets.len() > 1 {
                    direct_import_target(&called_name, &imports, targets, &unit.file_path)
                } else {
                    None
                };
                for target in targets {
                    if target.id != unit.id && resolved.is_none_or(|id| id == target.id) {
                        edges.insert((unit.id, target.id, DepKind::Calls));
                    }
                }
            }

            let used_identifiers = collect_identifier_names(body_node, source);
            for import in &imports {
                if used_identifiers.contains(import.local_name.as_str()) {
                    edges.insert((
                        unit.id,
                        external_unit_id(&import.module_name, &import.local_name),
                        DepKind::Imports,
                    ));
                }
            }
        }

        let mut edges: Vec<_> = edges.into_iter().collect();
        edges.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then(left.1.cmp(&right.1))
                .then(dep_kind_rank(left.2).cmp(&dep_kind_rank(right.2)))
        });
        Ok(edges)
    }
}

fn build_unit(
    kind: UnitKind,
    name: String,
    qualified_name: String,
    path: &Path,
    byte_range: Range<usize>,
    signature_hash: u64,
    body_hash: u64,
) -> SemanticUnit {
    SemanticUnit {
        id: crate::semantic_unit_id(&qualified_name, path, body_hash),
        kind,
        name,
        qualified_name,
        file_path: path.to_path_buf(),
        byte_range,
        signature_hash,
        body_hash,
        dependencies: Vec::new(),
    }
}

fn external_unit_id(module_name: &str, symbol_name: &str) -> SemanticId {
    let digest = blake3::hash(format!("external:{module_name}:{symbol_name}").as_bytes());
    *digest.as_bytes()
}

fn hash_u64(bytes: &[u8]) -> u64 {
    let digest = blake3::hash(bytes);
    let mut truncated = [0u8; 8];
    truncated.copy_from_slice(&digest.as_bytes()[..8]);
    u64::from_le_bytes(truncated)
}

fn signature_hash(node: Node<'_>, source: &[u8]) -> u64 {
    let params = node
        .child_by_field_name("parameters")
        .and_then(|params| node_text(params, source))
        .unwrap_or_default();
    let return_type = node
        .child_by_field_name("return_type")
        .and_then(|return_type| node_text(return_type, source))
        .unwrap_or_default();

    let mut signature = params;
    signature.push_str(&return_type);
    hash_u64(signature.as_bytes())
}

fn normalized_body_hash(node: Node<'_>, source: &[u8]) -> u64 {
    let mut tokens = Vec::new();
    collect_leaf_tokens(node, source, &mut tokens);
    hash_u64(tokens.join(" ").as_bytes())
}

fn collect_leaf_tokens(node: Node<'_>, source: &[u8], tokens: &mut Vec<String>) {
    if node.is_extra() || node.kind() == "comment" {
        return;
    }

    if node.child_count() == 0 {
        if let Some(text) = node_text(node, source)
            && !text.trim().is_empty()
        {
            tokens.push(text);
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_leaf_tokens(child, source, tokens);
    }
}

fn collect_class_heritage(node: Node<'_>, source: &[u8]) -> Vec<(String, DepKind)> {
    let Some(superclasses) = node.child_by_field_name("superclasses") else {
        return Vec::new();
    };

    let mut heritage = Vec::new();
    let mut cursor = superclasses.walk();
    for child in superclasses.named_children(&mut cursor) {
        if let Some(name) = reference_name(child, source) {
            heritage.push((name, DepKind::Inherits));
        }
    }
    heritage
}

fn collect_imports(root: Node<'_>, source: &[u8]) -> Vec<ImportSymbol> {
    let mut imports = Vec::new();
    collect_imports_recursive(root, source, &mut imports);

    // Prove only the easy case. Outside imports, every occurrence of this
    // name must be the callee in a bare call. That excludes parameters,
    // assignments, local definitions and destructuring without pretending
    // to implement Python's scope and control-flow rules.
    let mut candidates: HashSet<_> = imports
        .iter()
        .filter(|import| import.direct_from)
        .map(|import| import.local_name.clone())
        .collect();
    if root.has_error() {
        candidates.clear();
    } else {
        retain_bare_calls(root, source, &mut candidates);
    }
    for import in &mut imports {
        import.direct_from &= candidates.contains(&import.local_name);
    }
    imports
}

fn retain_bare_calls(node: Node<'_>, source: &[u8], candidates: &mut HashSet<String>) {
    if candidates.is_empty() {
        return;
    }
    let mut cursor = node.walk();
    match node.kind() {
        "import_from_statement" | "import_statement" | "future_import_statement" => {
            // A star can replace any explicit binding, even in a conditional.
            if node
                .named_children(&mut cursor)
                .any(|child| child.kind() == "wildcard_import")
            {
                candidates.clear();
            }
        }
        "identifier" => {
            let bare = node.parent().is_some_and(|parent| {
                parent.kind() == "call" && parent.child_by_field_name("function") == Some(node)
            });
            if !bare {
                match node.utf8_text(source) {
                    Ok(name) => {
                        candidates.remove(name);
                    }
                    Err(_) => candidates.clear(),
                }
            }
        }
        _ => {
            for child in node.named_children(&mut cursor) {
                retain_bare_calls(child, source, candidates);
            }
        }
    }
}

fn collect_imports_recursive(node: Node<'_>, source: &[u8], imports: &mut Vec<ImportSymbol>) {
    if matches!(
        node.kind(),
        "import_statement" | "import_from_statement" | "future_import_statement"
    ) {
        imports.extend(import_symbols_from_statement(node, source));
    }

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect_imports_recursive(child, source, imports);
    }
}

fn import_symbols_from_statement(node: Node<'_>, source: &[u8]) -> Vec<ImportSymbol> {
    match node.kind() {
        "import_statement" | "future_import_statement" => {
            let mut imports = Vec::new();
            let mut cursor = node.walk();
            for child in node.children_by_field_name("name", &mut cursor) {
                match child.kind() {
                    "aliased_import" => {
                        let alias = child
                            .child_by_field_name("alias")
                            .and_then(|alias| node_text(alias, source));
                        let module_name = child
                            .child_by_field_name("name")
                            .and_then(|name| node_text(name, source));
                        if let (Some(local_name), Some(module_name)) = (alias, module_name) {
                            imports.push(ImportSymbol {
                                local_name,
                                module_name,
                                direct_from: false,
                            });
                        }
                    }
                    "dotted_name" => {
                        if let Some(module_name) = node_text(child, source) {
                            imports.push(ImportSymbol {
                                local_name: root_name(&module_name).to_string(),
                                module_name,
                                direct_from: false,
                            });
                        }
                    }
                    _ => {}
                }
            }
            imports
        }
        "import_from_statement" => {
            let module_name = node
                .child_by_field_name("module_name")
                .and_then(|module_name| node_text(module_name, source))
                .unwrap_or_default();
            if module_name.is_empty() {
                return Vec::new();
            }

            let mut imports = Vec::new();
            let mut cursor = node.walk();
            for child in node.children_by_field_name("name", &mut cursor) {
                match child.kind() {
                    "aliased_import" => {
                        let alias = child
                            .child_by_field_name("alias")
                            .and_then(|alias| node_text(alias, source));
                        let imported_name = child
                            .child_by_field_name("name")
                            .and_then(|name| node_text(name, source));
                        if let (Some(local_name), Some(imported_name)) = (alias, imported_name) {
                            imports.push(ImportSymbol {
                                local_name,
                                module_name: format!("{module_name}.{imported_name}"),
                                direct_from: false,
                            });
                        }
                    }
                    "dotted_name" => {
                        if let Some(imported_name) = node_text(child, source) {
                            imports.push(ImportSymbol {
                                local_name: tail_name(&imported_name).to_string(),
                                module_name: format!("{module_name}.{imported_name}"),
                                direct_from: !module_name.starts_with('.')
                                    && node
                                        .parent()
                                        .is_some_and(|parent| parent.kind() == "module"),
                            });
                        }
                    }
                    _ => {}
                }
            }
            imports
        }
        _ => Vec::new(),
    }
}

/// Narrow a bare call only for a unique explicit binding and a unique
/// matching module file. Multiple roots or competing imports fall back
/// to the usual conservative name-based dependencies.
fn direct_import_target(
    name: &str,
    imports: &[ImportSymbol],
    targets: &[&SemanticUnit],
    caller_path: &Path,
) -> Option<SemanticId> {
    let mut bindings = imports.iter().filter(|import| import.local_name == name);
    let binding = bindings.next()?;
    if !binding.direct_from
        || bindings.next().is_some()
        || targets.iter().any(|u| u.file_path == caller_path)
    {
        return None;
    }
    let (module, _) = binding.module_name.rsplit_once('.')?;
    let module: std::path::PathBuf = module.split('.').collect();
    let file = module.with_extension("py");
    let package = module.join("__init__.py");
    let mut matches = targets.iter().filter(|unit| {
        unit.qualified_name == name
            && (unit.file_path.ends_with(&file) || unit.file_path.ends_with(&package))
    });
    let target = matches.next()?;
    matches.next().is_none().then_some(target.id)
}

fn collect_called_names(node: Node<'_>, source: &[u8]) -> HashSet<(String, bool)> {
    let mut names = HashSet::new();
    collect_called_names_recursive(node, source, &mut names);
    names
}

fn collect_called_names_recursive(
    node: Node<'_>,
    source: &[u8],
    names: &mut HashSet<(String, bool)>,
) {
    if node.kind() == "call"
        && let Some(function_node) = node.child_by_field_name("function")
        && let Some(name) = callee_name(function_node, source)
    {
        names.insert((name, function_node.kind() == "identifier"));
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_called_names_recursive(child, source, names);
    }
}

fn callee_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" => node_text(node, source),
        "attribute" => node
            .child_by_field_name("attribute")
            .and_then(|attribute| node_text(attribute, source))
            .or_else(|| {
                node.child_by_field_name("object")
                    .and_then(|object| callee_name(object, source))
            }),
        "call" | "parenthesized_expression" | "type" | "subscript" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(name) = callee_name(child, source) {
                    return Some(name);
                }
            }
            None
        }
        _ => None,
    }
}

fn collect_identifier_names(node: Node<'_>, source: &[u8]) -> HashSet<String> {
    let mut names = HashSet::new();
    collect_identifier_names_recursive(node, source, &mut names);
    names
}

fn collect_identifier_names_recursive(node: Node<'_>, source: &[u8], names: &mut HashSet<String>) {
    if node.kind() == "identifier"
        && let Some(name) = node_text(node, source)
    {
        names.insert(name);
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_identifier_names_recursive(child, source, names);
    }
}

fn reference_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" | "dotted_name" => {
            node_text(node, source).map(|name| tail_name(&name).to_string())
        }
        "attribute" => node
            .child_by_field_name("attribute")
            .and_then(|attribute| node_text(attribute, source))
            .or_else(|| {
                node.child_by_field_name("object")
                    .and_then(|object| reference_name(object, source))
            }),
        "type" | "subscript" | "generic_type" | "type_parameter" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(name) = reference_name(child, source) {
                    return Some(name);
                }
            }
            None
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(name) = reference_name(child, source) {
                    return Some(name);
                }
            }
            None
        }
    }
}

fn assignment_name(node: Node<'_>, source: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" => node_text(node, source),
        "pattern_list" | "tuple_pattern" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(name) = assignment_name(child, source) {
                    return Some(name);
                }
            }
            None
        }
        _ => None,
    }
}

fn node_text(node: Node<'_>, source: &[u8]) -> Option<String> {
    node.utf8_text(source).ok().map(ToOwned::to_owned)
}

fn find_node_by_range<'tree>(node: Node<'tree>, range: &Range<usize>) -> Option<Node<'tree>> {
    if node.start_byte() == range.start && node.end_byte() == range.end {
        return Some(node);
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.start_byte() <= range.start
            && child.end_byte() >= range.end
            && let Some(found) = find_node_by_range(child, range)
        {
            return Some(found);
        }
    }

    None
}

fn dep_kind_rank(kind: DepKind) -> u8 {
    match kind {
        DepKind::Calls => 0,
        DepKind::Imports => 1,
        DepKind::Inherits => 2,
        DepKind::Implements => 3,
        DepKind::Uses => 4,
    }
}

fn is_python_unit(unit: &SemanticUnit) -> bool {
    unit.file_path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| EXTENSIONS.contains(&ext))
}

fn root_name(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

fn tail_name(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn parse_error(path: &Path, message: impl Into<String>) -> CodexError {
    CodexError::Parse {
        path: path.display().to_string(),
        message: message.into(),
    }
}
