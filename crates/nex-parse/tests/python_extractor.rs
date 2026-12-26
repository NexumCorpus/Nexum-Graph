//! Integration tests for the Python SemanticExtractor.
//!
//! These tests extend the Phase 0 acceptance criteria to the Python P0
//! extractor called out in the implementation spec.

use nex_core::{DepKind, UnitKind};
use nex_parse::SemanticExtractor;
use std::path::Path;

fn py_extractor() -> Box<dyn SemanticExtractor> {
    nex_parse::python_extractor()
}

#[test]
fn extracts_top_level_function_and_class_methods() {
    let source = br#"
def greet(name: str) -> str:
    return f"hello {name}"

class AuthManager:
    def validate_token(self, token: str) -> bool:
        return len(token) > 0

    async def refresh_session(self) -> str:
        return "ok"
"#;

    let extractor = py_extractor();
    let units = extractor.extract(Path::new("auth.py"), source).unwrap();

    assert!(units.iter().any(|unit| {
        unit.name == "greet" && unit.kind == UnitKind::Function && unit.qualified_name == "greet"
    }));
    assert!(
        units
            .iter()
            .any(|unit| unit.name == "AuthManager" && unit.kind == UnitKind::Class)
    );
    assert!(
        units
            .iter()
            .any(|unit| unit.name == "validate_token" && unit.kind == UnitKind::Method)
    );
    assert!(
        units
            .iter()
            .any(|unit| unit.name == "refresh_session" && unit.kind == UnitKind::Method)
    );
}

#[test]
fn extracts_decorated_function_and_named_lambda() {
    let source = br#"
@cached
def load_user(user_id: str) -> str:
    return user_id

normalize_name = lambda name: name.strip()
"#;

    let extractor = py_extractor();
    let units = extractor.extract(Path::new("users.py"), source).unwrap();

    assert!(
        units
            .iter()
            .any(|unit| unit.name == "load_user" && unit.kind == UnitKind::Function)
    );
    assert!(
        units
            .iter()
            .any(|unit| unit.name == "normalize_name" && unit.kind == UnitKind::Function)
    );
}

#[test]
fn method_qualified_name_includes_class() {
    let source = br#"
class PaymentProcessor:
    def process_payment(self, amount: int) -> int:
        return amount
"#;

    let extractor = py_extractor();
    let units = extractor.extract(Path::new("payment.py"), source).unwrap();
    let method = units
        .iter()
        .find(|unit| unit.name == "process_payment")
        .unwrap();

    assert_eq!(method.qualified_name, "PaymentProcessor::process_payment");
}

#[test]
fn same_source_produces_same_hashes() {
    let source = br#"
def add(a: int, b: int) -> int:
    return a + b
"#;

    let extractor = py_extractor();
    let first = extractor.extract(Path::new("math.py"), source).unwrap();
    let second = extractor.extract(Path::new("math.py"), source).unwrap();

    assert_eq!(first[0].signature_hash, second[0].signature_hash);
    assert_eq!(first[0].body_hash, second[0].body_hash);
    assert_eq!(first[0].id, second[0].id);
}

#[test]
fn body_change_detected_signature_stable() {
    let before = br#"
def add(a: int, b: int) -> int:
    return a + b
"#;
    let after = br#"
def add(a: int, b: int) -> int:
    print("adding")
    return a + b
"#;

    let extractor = py_extractor();
    let first = extractor.extract(Path::new("math.py"), before).unwrap();
    let second = extractor.extract(Path::new("math.py"), after).unwrap();

    assert_eq!(first[0].signature_hash, second[0].signature_hash);
    assert_ne!(first[0].body_hash, second[0].body_hash);
}

#[test]
fn signature_change_detected() {
    let before = br#"
def validate(token: str) -> bool:
    return len(token) > 0
"#;
    let after = br#"
def validate(token: str, strict: bool) -> bool:
    return len(token.strip()) > 0 if strict else len(token) > 0
"#;

    let extractor = py_extractor();
    let first = extractor.extract(Path::new("auth.py"), before).unwrap();
    let second = extractor.extract(Path::new("auth.py"), after).unwrap();

    assert_ne!(first[0].signature_hash, second[0].signature_hash);
}

#[test]
fn extracts_call_and_inheritance_dependencies() {
    let source = br#"
class BaseHandler:
    pass

class RequestHandler(BaseHandler):
    def handle(self, request: str) -> bool:
        return validate(request)

def validate(token: str) -> bool:
    return len(token) > 0
"#;

    let extractor = py_extractor();
    let units = extractor.extract(Path::new("handler.py"), source).unwrap();
    let deps = extractor.dependencies(&units, source).unwrap();

    let validate_id = units
        .iter()
        .find(|unit| unit.name == "validate")
        .unwrap()
        .id;
    let handle_id = units.iter().find(|unit| unit.name == "handle").unwrap().id;
    let base_id = units
        .iter()
        .find(|unit| unit.name == "BaseHandler")
        .unwrap()
        .id;
    let request_handler_id = units
        .iter()
        .find(|unit| unit.name == "RequestHandler")
        .unwrap()
        .id;

    assert!(deps.iter().any(|(from, to, kind)| {
        *from == handle_id && *to == validate_id && *kind == DepKind::Calls
    }));
    assert!(deps.iter().any(|(from, to, kind)| {
        *from == request_handler_id && *to == base_id && *kind == DepKind::Inherits
    }));
}

#[test]
fn extracts_import_dependencies() {
    let source = br#"
from validators import validate as validate_input
import logging

def process_request(req: str) -> None:
    validate_input(req)
    logging.info(req)
"#;

    let extractor = py_extractor();
    let units = extractor.extract(Path::new("handler.py"), source).unwrap();
    let deps = extractor.dependencies(&units, source).unwrap();

    assert!(deps.iter().any(|(_, _, kind)| *kind == DepKind::Imports));
}

#[test]
fn extractor_reports_correct_extensions() {
    let extractor = py_extractor();
    assert_eq!(extractor.extensions(), ["py"]);
}

fn targets_of_total_call(source: &str, paths: &[&str]) -> Vec<String> {
    let extractor = py_extractor();
    let mut units = extractor
        .extract(Path::new("consumer.py"), source.as_bytes())
        .unwrap();
    for path in paths {
        units.extend(
            extractor
                .extract(
                    Path::new(path),
                    b"def total(items):\n    return sum(items)\n",
                )
                .unwrap(),
        );
    }
    let mut targets = Vec::new();
    for (_, to, kind) in extractor.dependencies(&units, source.as_bytes()).unwrap() {
        if kind == DepKind::Calls {
            let unit = units.iter().find(|u| u.id == to).unwrap();
            targets.push(unit.file_path.to_string_lossy().into_owned());
        }
    }
    targets.sort();
    targets
}

#[test]
fn direct_import_resolves_duplicate_function_names_by_module() {
    let source = "from reports.stats import total\n\ndef run():\n    return total([])\n";
    for path in ["src/reports/stats.py", "reports/stats/__init__.py"] {
        assert_eq!(targets_of_total_call(source, &[path, "pricing.py"]), [path]);
        assert_eq!(targets_of_total_call(source, &["pricing.py", path]), [path]);
    }
}

#[test]
fn unresolved_or_indirect_calls_keep_conservative_dependencies() {
    let paths = ["pricing.py", "stats.py"];
    for source in [
        "def run():\n    return total([])\n",
        "from missing import total\n\ndef run():\n    return total([])\n",
        "from .stats import total\n\ndef run():\n    return total([])\n",
        "from stats import total\nfrom pricing import total\n\ndef run():\n    return total([])\n",
        "from stats import total\n\ndef run(client):\n    return client.total([])\n",
        "from stats import total\n\ndef run(client):\n    return total([]) + client.total([])\n",
        "def run():\n    from stats import total\n    return total([])\n",
    ] {
        assert_eq!(targets_of_total_call(source, &paths), paths, "{source}");
    }
    let paths = ["first/stats.py", "second/stats.py"];
    let source = "from stats import total\n\ndef run():\n    return total([])\n";
    assert_eq!(targets_of_total_call(source, &paths), paths);
}

#[test]
fn uncertain_bindings_do_not_narrow_call_targets() {
    let paths = ["pricing.py", "stats.py"];
    for rest in [
        "from pricing import *\ndef run():\n    return total([])\n",
        "if flag:\n    from pricing import *\ndef run():\n    return total([])\n",
        "import pricing\ntotal = pricing.total\ndef run():\n    return total([])\n",
        "def run(total):\n    return total([])\n",
        "def run():\n    return [total([]) for total in helpers]\n",
        "def run():\n    def total(items): return 0\n    return total([])\n",
        "def run():\n    return total([])\nif (\n",
    ] {
        let source = format!("from stats import total\n{rest}");
        assert_eq!(targets_of_total_call(&source, &paths), paths, "{rest}");
    }
}

#[test]
fn empty_file_produces_no_units() {
    let extractor = py_extractor();
    let units = extractor.extract(Path::new("empty.py"), b"").unwrap();
    assert!(units.is_empty());
}

/// `dependencies()` receives every unit of the snapshot. It must resolve the
/// source's own file from content, not assume it is the first unit's file.
#[test]
fn resolves_dependencies_for_file_that_is_not_first_in_snapshot() {
    let helper_source = b"def open_readonly(path):\n    return open(path)\n";
    let caller_source = b"def collect(db):\n    return open_readonly(db).read()\n";

    let extractor = py_extractor();
    let mut units = extractor
        .extract(Path::new("a/helpers.py"), helper_source)
        .unwrap();
    units.extend(
        extractor
            .extract(Path::new("b/caller.py"), caller_source)
            .unwrap(),
    );
    // A byte-identical copy of the caller file must get its edges too.
    units.extend(
        extractor
            .extract(Path::new("c/twin.py"), caller_source)
            .unwrap(),
    );

    let callee_id = units.iter().find(|u| u.name == "open_readonly").unwrap().id;
    let caller_ids: Vec<_> = units
        .iter()
        .filter(|u| u.name == "collect")
        .map(|u| u.id)
        .collect();
    assert_eq!(caller_ids.len(), 2);

    let deps = extractor.dependencies(&units, caller_source).unwrap();
    for caller_id in caller_ids {
        assert!(
            deps.iter().any(|(from, to, kind)| {
                *from == caller_id && *to == callee_id && *kind == DepKind::Calls
            }),
            "missing call edge"
        );
    }

    // A source that is not part of `units` yields no edges rather than
    // attributing its calls to some other file.
    let stranger = b"def other(db):\n    return open_readonly(db)\n";
    assert!(extractor.dependencies(&units, stranger).unwrap().is_empty());
}
