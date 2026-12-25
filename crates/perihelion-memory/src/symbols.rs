use std::collections::HashSet;
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use tree_sitter::Node;

use crate::language::{Language, parse};

/// Longest signature kept, in characters.
const MAX_SIGNATURE_CHARS: usize = 160;
/// Identifiers shorter than this are too common to carry ranking signal.
const MIN_IDENTIFIER_LEN: usize = 3;

/// What kind of definition a [`Symbol`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    /// A free function.
    Function,
    /// A function defined inside an impl block, trait or class.
    Method,
    /// A struct (Rust, Go).
    Struct,
    /// An enum.
    Enum,
    /// A trait (Rust).
    Trait,
    /// A class.
    Class,
    /// An interface (TypeScript, Go).
    Interface,
    /// A constant or static.
    Const,
    /// A type alias.
    TypeAlias,
    /// A module or namespace.
    Module,
}

impl SymbolKind {
    /// A stable lowercase name for the kind.
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Method => "method",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Trait => "trait",
            SymbolKind::Class => "class",
            SymbolKind::Interface => "interface",
            SymbolKind::Const => "const",
            SymbolKind::TypeAlias => "type_alias",
            SymbolKind::Module => "module",
        }
    }
}

/// A named definition found in a source file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Symbol {
    /// The plain name, for example `open`.
    pub name: String,
    /// The name with its enclosing types and modules, for example
    /// `Store::open`. Equal to `name` for top-level definitions.
    pub qualified_name: String,
    /// The kind of definition.
    pub kind: SymbolKind,
    /// First line of the definition, 1-based.
    pub start_line: usize,
    /// Last line of the definition, 1-based.
    pub end_line: usize,
    /// First line of the definition, trimmed, at most 160 characters.
    pub signature: String,
}

/// A symbol together with the syntax node that defines it.
pub(crate) struct Found<'t> {
    pub symbol: Symbol,
    /// The node that is hashed for this symbol (including `export` and
    /// decorator wrappers).
    pub node: Node<'t>,
}

/// Everything extracted from one parse of a file.
pub(crate) struct Analysis {
    pub symbols: Vec<Symbol>,
    /// Identifier tokens used in the file, used to rank files by references.
    pub identifiers: HashSet<String>,
}

/// Lists the definitions in `source`, in document order.
///
/// Methods carry a qualified name such as `Store::open`. Nested definitions
/// inside function bodies are not listed. A file with syntax errors yields the
/// definitions the parser could still recognise.
pub fn list_symbols(source: &str, language: Language) -> Vec<Symbol> {
    let Some(tree) = parse(source, language) else {
        return Vec::new();
    };
    extract(tree.root_node(), source, language)
        .into_iter()
        .map(|found| found.symbol)
        .collect()
}

/// Parses once and returns both symbols and identifier references.
pub(crate) fn analyze(source: &str, language: Language) -> Option<Analysis> {
    let tree = parse(source, language)?;
    let root = tree.root_node();
    let symbols = extract(root, source, language)
        .into_iter()
        .map(|found| found.symbol)
        .collect();
    Some(Analysis {
        symbols,
        identifiers: identifiers(root, source),
    })
}

/// Finds the symbol matching `query` by qualified name first, then plain name.
/// `.` and `::` are treated as the same separator.
pub(crate) fn find<'a, 't>(found: &'a [Found<'t>], query: &str) -> Option<&'a Found<'t>> {
    let query = normalize_separators(query);
    found
        .iter()
        .find(|f| normalize_separators(&f.symbol.qualified_name) == query)
        .or_else(|| found.iter().find(|f| f.symbol.name == query))
}

fn normalize_separators(name: &str) -> String {
    name.replace('.', "::")
}

#[derive(Default)]
struct Scope {
    prefix: String,
    /// Whether definitions directly inside are members of a type.
    in_type: bool,
}

impl Scope {
    fn qualify(&self, name: &str) -> String {
        if self.prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{}::{name}", self.prefix)
        }
    }

    fn enter(&self, name: &str, in_type: bool) -> Scope {
        Scope {
            prefix: if name.is_empty() {
                self.prefix.clone()
            } else {
                self.qualify(name)
            },
            in_type,
        }
    }

    fn function_kind(&self) -> SymbolKind {
        if self.in_type {
            SymbolKind::Method
        } else {
            SymbolKind::Function
        }
    }
}

struct Def<'t> {
    name: String,
    qualified: String,
    kind: SymbolKind,
    node: Node<'t>,
    /// Scope for definitions nested inside this one, if it can contain any.
    body: Option<Scope>,
}

enum Visit<'t> {
    /// The node defines these symbols.
    Defs(Vec<Def<'t>>),
    /// The node defines nothing but opens a scope for its children.
    Enter(Scope),
    /// Keep looking in the children with the same scope.
    Recurse,
}

/// Walks the tree in document order and collects definitions.
pub(crate) fn extract<'t>(root: Node<'t>, source: &str, language: Language) -> Vec<Found<'t>> {
    let mut out = Vec::new();
    // Explicit stack so deeply nested syntax cannot overflow the call stack.
    let mut stack: Vec<(Node<'t>, Rc<Scope>)> = Vec::new();
    push_children(&mut stack, root, Rc::new(Scope::default()));
    while let Some((node, scope)) = stack.pop() {
        match visit(node, source, language, &scope) {
            Visit::Recurse => push_children(&mut stack, node, scope),
            Visit::Enter(inner) => push_children(&mut stack, node, Rc::new(inner)),
            Visit::Defs(defs) => {
                for def in defs {
                    let outer = outer_of(def.node);
                    out.push(Found {
                        symbol: make_symbol(&def, outer, source),
                        node: outer,
                    });
                    if let Some(body) = def.body {
                        push_children(&mut stack, def.node, Rc::new(body));
                    }
                }
            }
        }
    }
    out
}

fn push_children<'t>(stack: &mut Vec<(Node<'t>, Rc<Scope>)>, node: Node<'t>, scope: Rc<Scope>) {
    let mut cursor = node.walk();
    let children: Vec<Node<'t>> = node.children(&mut cursor).collect();
    for child in children.into_iter().rev() {
        stack.push((child, Rc::clone(&scope)));
    }
}

/// The node whose text and range describe the definition: the definition
/// itself, or its `export` / decorator / declaration wrapper.
fn outer_of(node: Node<'_>) -> Node<'_> {
    let Some(parent) = node.parent() else {
        return node;
    };
    match parent.kind() {
        "export_statement" | "decorated_definition" | "expression_statement" => parent,
        // A grouped `type ( A int; B string )` shares one declaration node, so
        // only a lone spec owns it.
        "type_declaration" | "const_declaration" if parent.named_child_count() == 1 => parent,
        _ => node,
    }
}

fn make_symbol(def: &Def<'_>, outer: Node<'_>, source: &str) -> Symbol {
    let start = outer.start_position();
    let end = outer.end_position();
    // A node that ends at the start of a line does not include that line.
    let end_row = if end.column == 0 && end.row > start.row {
        end.row - 1
    } else {
        end.row
    };
    Symbol {
        name: def.name.clone(),
        qualified_name: def.qualified.clone(),
        kind: def.kind,
        start_line: start.row + 1,
        end_line: end_row + 1,
        signature: signature_of(outer, source),
    }
}

/// First line of the node that is not a decorator, trimmed and capped.
fn signature_of(node: Node<'_>, source: &str) -> String {
    let text = source.get(node.byte_range()).unwrap_or_default();
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('@'))
        .unwrap_or_default();
    line.chars().take(MAX_SIGNATURE_CHARS).collect()
}

fn text<'s>(node: Node<'_>, source: &'s str) -> &'s str {
    source.get(node.byte_range()).unwrap_or_default()
}

fn field_text(node: Node<'_>, field: &str, source: &str) -> String {
    node.child_by_field_name(field)
        .map(|n| text(n, source).trim().to_owned())
        .unwrap_or_default()
}

fn simple_def<'t>(
    node: Node<'t>,
    source: &str,
    scope: &Scope,
    kind: SymbolKind,
    body: Option<Scope>,
) -> Visit<'t> {
    let name = field_text(node, "name", source);
    if name.is_empty() {
        return Visit::Recurse;
    }
    let qualified = scope.qualify(&name);
    Visit::Defs(vec![Def {
        name,
        qualified,
        kind,
        node,
        body,
    }])
}

fn visit<'t>(node: Node<'t>, source: &str, language: Language, scope: &Scope) -> Visit<'t> {
    match language {
        Language::Rust => visit_rust(node, source, scope),
        Language::Python => visit_python(node, source, scope),
        Language::TypeScript | Language::Tsx | Language::JavaScript => {
            visit_script(node, source, scope)
        }
        Language::Go => visit_go(node, source, scope),
    }
}

fn visit_rust<'t>(node: Node<'t>, source: &str, scope: &Scope) -> Visit<'t> {
    let name = field_text(node, "name", source);
    match node.kind() {
        "function_item" | "function_signature_item" => {
            simple_def(node, source, scope, scope.function_kind(), None)
        }
        "struct_item" | "union_item" => simple_def(node, source, scope, SymbolKind::Struct, None),
        "enum_item" => simple_def(node, source, scope, SymbolKind::Enum, None),
        "trait_item" => simple_def(
            node,
            source,
            scope,
            SymbolKind::Trait,
            Some(scope.enter(&name, true)),
        ),
        "const_item" | "static_item" => simple_def(node, source, scope, SymbolKind::Const, None),
        "type_item" => simple_def(node, source, scope, SymbolKind::TypeAlias, None),
        "mod_item" => simple_def(
            node,
            source,
            scope,
            SymbolKind::Module,
            Some(scope.enter(&name, false)),
        ),
        "impl_item" => {
            let type_name = node
                .child_by_field_name("type")
                .map(|n| rust_type_name(text(n, source)))
                .unwrap_or_default();
            Visit::Enter(scope.enter(&type_name, true))
        }
        _ => Visit::Recurse,
    }
}

/// Reduces a Rust type such as `&mut a::Store<T>` to `Store`.
fn rust_type_name(raw: &str) -> String {
    let without_generics = raw.split('<').next().unwrap_or(raw);
    let last = without_generics
        .rsplit("::")
        .next()
        .unwrap_or(without_generics);
    last.trim_start_matches(['&', '*'])
        .trim_start_matches("mut ")
        .trim()
        .to_owned()
}

fn visit_python<'t>(node: Node<'t>, source: &str, scope: &Scope) -> Visit<'t> {
    match node.kind() {
        "function_definition" => simple_def(node, source, scope, scope.function_kind(), None),
        "class_definition" => {
            let name = field_text(node, "name", source);
            simple_def(
                node,
                source,
                scope,
                SymbolKind::Class,
                Some(scope.enter(&name, true)),
            )
        }
        "assignment" if scope.prefix.is_empty() && !scope.in_type => {
            let Some(left) = node.child_by_field_name("left") else {
                return Visit::Recurse;
            };
            let name = text(left, source).trim();
            let is_constant = left.kind() == "identifier"
                && name.chars().any(|c| c.is_ascii_uppercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
            if is_constant {
                Visit::Defs(vec![Def {
                    name: name.to_owned(),
                    qualified: name.to_owned(),
                    kind: SymbolKind::Const,
                    node,
                    body: None,
                }])
            } else {
                Visit::Recurse
            }
        }
        _ => Visit::Recurse,
    }
}

fn visit_script<'t>(node: Node<'t>, source: &str, scope: &Scope) -> Visit<'t> {
    match node.kind() {
        "function_declaration" | "generator_function_declaration" => {
            simple_def(node, source, scope, scope.function_kind(), None)
        }
        "class_declaration" | "abstract_class_declaration" => {
            let name = field_text(node, "name", source);
            simple_def(
                node,
                source,
                scope,
                SymbolKind::Class,
                Some(scope.enter(&name, true)),
            )
        }
        "method_definition" => simple_def(node, source, scope, SymbolKind::Method, None),
        "interface_declaration" => simple_def(node, source, scope, SymbolKind::Interface, None),
        "type_alias_declaration" => simple_def(node, source, scope, SymbolKind::TypeAlias, None),
        "enum_declaration" => simple_def(node, source, scope, SymbolKind::Enum, None),
        "internal_module" | "module" => {
            let name = field_text(node, "name", source)
                .trim_matches(['"', '\''])
                .to_owned();
            simple_def(
                node,
                source,
                scope,
                SymbolKind::Module,
                Some(scope.enter(&name, false)),
            )
        }
        "lexical_declaration" | "variable_declaration" => script_variables(node, source, scope),
        _ => Visit::Recurse,
    }
}

/// `const f = () => {}` is a function; any other top-level `const` is a
/// constant. `let` and `var` bindings that are not functions are ignored.
fn script_variables<'t>(node: Node<'t>, source: &str, scope: &Scope) -> Visit<'t> {
    let is_const = node
        .child(0)
        .is_some_and(|keyword| text(keyword, source) == "const");
    let mut cursor = node.walk();
    let declarators: Vec<Node<'t>> = node
        .children(&mut cursor)
        .filter(|child| child.kind() == "variable_declarator")
        .collect();
    let single = declarators.len() == 1;
    let mut defs = Vec::new();
    for declarator in declarators {
        let Some(name_node) = declarator.child_by_field_name("name") else {
            continue;
        };
        if name_node.kind() != "identifier" {
            continue;
        }
        let is_function = declarator.child_by_field_name("value").is_some_and(|v| {
            matches!(
                v.kind(),
                "arrow_function" | "function_expression" | "function" | "generator_function"
            )
        });
        let kind = if is_function {
            scope.function_kind()
        } else if is_const && scope.prefix.is_empty() {
            SymbolKind::Const
        } else {
            continue;
        };
        let name = text(name_node, source).to_owned();
        defs.push(Def {
            qualified: scope.qualify(&name),
            name,
            kind,
            node: if single { node } else { declarator },
            body: None,
        });
    }
    if defs.is_empty() {
        Visit::Recurse
    } else {
        Visit::Defs(defs)
    }
}

fn visit_go<'t>(node: Node<'t>, source: &str, scope: &Scope) -> Visit<'t> {
    match node.kind() {
        "function_declaration" => simple_def(node, source, scope, SymbolKind::Function, None),
        "method_declaration" => {
            let name = field_text(node, "name", source);
            if name.is_empty() {
                return Visit::Recurse;
            }
            let receiver = node
                .child_by_field_name("receiver")
                .map(|n| go_receiver_type(text(n, source)))
                .unwrap_or_default();
            let qualified = if receiver.is_empty() {
                name.clone()
            } else {
                format!("{receiver}::{name}")
            };
            Visit::Defs(vec![Def {
                name,
                qualified,
                kind: SymbolKind::Method,
                node,
                body: None,
            }])
        }
        "type_spec" => {
            let kind = match node.child_by_field_name("type").map(|n| n.kind()) {
                Some("struct_type") => SymbolKind::Struct,
                Some("interface_type") => SymbolKind::Interface,
                _ => SymbolKind::TypeAlias,
            };
            simple_def(node, source, scope, kind, None)
        }
        "type_alias" => simple_def(node, source, scope, SymbolKind::TypeAlias, None),
        "const_spec" => simple_def(node, source, scope, SymbolKind::Const, None),
        _ => Visit::Recurse,
    }
}

/// Reduces a Go receiver such as `(s *Store[T])` to `Store`.
fn go_receiver_type(raw: &str) -> String {
    let inner = raw.trim().trim_start_matches('(').trim_end_matches(')');
    // `s *Store` or `*Store` or `Store`: the type is the last whitespace token.
    let ty = inner.split_whitespace().last().unwrap_or(inner);
    let ty = ty.trim_start_matches('*');
    ty.split('[').next().unwrap_or(ty).trim().to_owned()
}

/// Collects identifier-like leaf tokens (names of functions, types, fields,
/// variables) used anywhere in the tree.
fn identifiers(root: Node<'_>, source: &str) -> HashSet<String> {
    let mut found = HashSet::new();
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        if node.child_count() == 0 && node.kind().ends_with("identifier") {
            let name = text(node, source);
            if name.len() >= MIN_IDENTIFIER_LEN {
                found.insert(name.to_owned());
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return found;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(symbols: &[Symbol]) -> Vec<(&str, SymbolKind)> {
        symbols
            .iter()
            .map(|s| (s.qualified_name.as_str(), s.kind))
            .collect()
    }

    #[test]
    fn rust_symbols_with_impl_methods() {
        let source = "\
pub struct Store { path: String }

impl Store {
    /// Opens the store.
    pub fn open(path: &str) -> Store {
        fn helper() {}
        Store { path: path.to_owned() }
    }
}

impl<T> Reader for Wrapper<T> {
    fn read(&self) {}
}

pub trait Reader {
    fn read(&self);
    fn skip(&self) {}
}

pub enum Mode { A, B }
pub const LIMIT: usize = 3;
pub type Alias = Vec<u8>;
pub fn free() {}
mod inner {
    pub fn deep() {}
}
";
        let symbols = list_symbols(source, Language::Rust);
        assert_eq!(
            names(&symbols),
            vec![
                ("Store", SymbolKind::Struct),
                ("Store::open", SymbolKind::Method),
                ("Wrapper::read", SymbolKind::Method),
                ("Reader", SymbolKind::Trait),
                ("Reader::read", SymbolKind::Method),
                ("Reader::skip", SymbolKind::Method),
                ("Mode", SymbolKind::Enum),
                ("LIMIT", SymbolKind::Const),
                ("Alias", SymbolKind::TypeAlias),
                ("free", SymbolKind::Function),
                ("inner", SymbolKind::Module),
                ("inner::deep", SymbolKind::Function),
            ]
        );
        let open = &symbols[1];
        assert_eq!(open.name, "open");
        assert_eq!(open.signature, "pub fn open(path: &str) -> Store {");
        assert_eq!((open.start_line, open.end_line), (5, 8));
    }

    #[test]
    fn python_class_methods_and_constants() {
        let source = "\
MAX_RETRIES = 3
lowercase = 1

class Store:
    LIMIT = 2

    @staticmethod
    def open(path):
        def inner():
            pass
        return path

def free():
    pass
";
        let symbols = list_symbols(source, Language::Python);
        assert_eq!(
            names(&symbols),
            vec![
                ("MAX_RETRIES", SymbolKind::Const),
                ("Store", SymbolKind::Class),
                ("Store::open", SymbolKind::Method),
                ("free", SymbolKind::Function),
            ]
        );
        let open = &symbols[2];
        assert_eq!(open.signature, "def open(path):");
        assert_eq!(open.start_line, 7);
        assert_eq!(open.end_line, 11);
    }

    #[test]
    fn typescript_symbols() {
        let source = "\
export interface Options { verbose: boolean }
export type Id = string;
export enum Color { Red, Green }
export class Store {
  open(path: string): void {}
  private close() {}
}
export function free(): void {}
export const handler = async () => {};
export const LIMIT = 3;
namespace Util { export function help() {} }
";
        let symbols = list_symbols(source, Language::TypeScript);
        assert_eq!(
            names(&symbols),
            vec![
                ("Options", SymbolKind::Interface),
                ("Id", SymbolKind::TypeAlias),
                ("Color", SymbolKind::Enum),
                ("Store", SymbolKind::Class),
                ("Store::open", SymbolKind::Method),
                ("Store::close", SymbolKind::Method),
                ("free", SymbolKind::Function),
                ("handler", SymbolKind::Function),
                ("LIMIT", SymbolKind::Const),
                ("Util", SymbolKind::Module),
                ("Util::help", SymbolKind::Function),
            ]
        );
        assert_eq!(
            symbols[0].signature,
            "export interface Options { verbose: boolean }"
        );
    }

    #[test]
    fn javascript_and_tsx_symbols() {
        let js = "class A { run() {} }\nfunction go() {}\nconst f = function () {};\n";
        assert_eq!(
            names(&list_symbols(js, Language::JavaScript)),
            vec![
                ("A", SymbolKind::Class),
                ("A::run", SymbolKind::Method),
                ("go", SymbolKind::Function),
                ("f", SymbolKind::Function),
            ]
        );
        let tsx = "export function App(): JSX.Element { return <div/>; }\n";
        assert_eq!(
            names(&list_symbols(tsx, Language::Tsx)),
            vec![("App", SymbolKind::Function)]
        );
    }

    #[test]
    fn go_symbols() {
        let source = "\
package main

type Store struct{ path string }
type Reader interface{ Read() }
type ID string

const Limit = 3

func Free() {}

func (s *Store) Open() {}
func (s Store) Close() {}
";
        let symbols = list_symbols(source, Language::Go);
        assert_eq!(
            names(&symbols),
            vec![
                ("Store", SymbolKind::Struct),
                ("Reader", SymbolKind::Interface),
                ("ID", SymbolKind::TypeAlias),
                ("Limit", SymbolKind::Const),
                ("Free", SymbolKind::Function),
                ("Store::Open", SymbolKind::Method),
                ("Store::Close", SymbolKind::Method),
            ]
        );
        assert_eq!(symbols[0].signature, "type Store struct{ path string }");
    }

    #[test]
    fn signature_is_capped_at_160_chars() {
        let long = "x".repeat(300);
        let source = format!("fn f(a: &str, {long}: u8) {{}}\n");
        let symbols = list_symbols(&source, Language::Rust);
        assert_eq!(symbols[0].signature.chars().count(), 160);
    }

    #[test]
    fn broken_source_does_not_panic() {
        let symbols = list_symbols("fn ( {{{ struct", Language::Rust);
        assert!(symbols.len() <= 2);
        assert!(list_symbols("", Language::Go).is_empty());
    }
}
