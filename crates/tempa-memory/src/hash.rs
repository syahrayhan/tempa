use tree_sitter::Node;

use crate::language::{Language, parse};
use crate::symbols::{extract, find};

/// Bytes of the BLAKE3 digest kept in the hex string.
const HASH_BYTES: usize = 16;

/// Hashes the syntax of `symbol` in `source`, or of the whole file when
/// `symbol` is `None`.
///
/// The hash is built from node kinds and leaf token text, so it is stable
/// across reformatting and comment edits and changes when code tokens change.
/// `symbol` matches a plain name (`open`) or a qualified name (`Store::open`);
/// `.` is accepted as a separator too. Returns `None` if the symbol is not
/// found or the source cannot be parsed.
pub fn ast_hash(source: &str, language: Language, symbol: Option<&str>) -> Option<String> {
    let tree = parse(source, language)?;
    let root = tree.root_node();
    let node = match symbol {
        None => root,
        Some(query) => {
            let found = extract(root, source, language);
            find(&found, query)?.node
        }
    };
    Some(hash_subtree(node, source))
}

/// Hashes a byte string with ASCII whitespace runs collapsed, for files whose
/// language has no grammar.
pub(crate) fn normalized_bytes_hash(bytes: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new();
    for token in bytes
        .split(u8::is_ascii_whitespace)
        .filter(|token| !token.is_empty())
    {
        hasher.update(token);
        hasher.update(b" ");
    }
    to_hex(&hasher)
}

fn to_hex(hasher: &blake3::Hasher) -> String {
    let digest = hasher.finalize();
    digest.as_bytes()[..HASH_BYTES]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn is_comment(node: &Node<'_>) -> bool {
    node.kind().contains("comment")
}

fn hash_subtree(root: Node<'_>, source: &str) -> String {
    let bytes = source.as_bytes();
    let mut hasher = blake3::Hasher::new();
    let mut cursor = root.walk();
    // Iterative pre-order walk; every non-comment node is written as
    // `(kind ... )` and leaves also carry their length-prefixed text.
    loop {
        let node = cursor.node();
        if !is_comment(&node) {
            hasher.update(b"(");
            hasher.update(node.kind().as_bytes());
            if node.child_count() == 0 {
                let token = bytes.get(node.byte_range()).unwrap_or_default();
                hasher.update(&(token.len() as u64).to_le_bytes());
                hasher.update(token);
                hasher.update(b")");
            } else if cursor.goto_first_child() {
                continue;
            }
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return to_hex(&hasher);
            }
            hasher.update(b")");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUST: &str = "\
struct Store;

impl Store {
    // opens
    pub fn open(path: &str) -> usize {
        let n = path.len();
        n + 1
    }

    pub fn close(&self) {}
}

fn free(a: i32) -> i32 { a * 2 }
";

    #[test]
    fn whitespace_and_comment_edits_keep_the_hash() {
        let reformatted = "\
struct Store;
impl Store {
    /// Now documented.
    pub fn open(
        path: &str
    ) -> usize {
        /* block */
        let n = path.len(); // trailing
        n + 1
    }
    pub fn close(&self) {}
}
fn free(a: i32) -> i32 {
    a * 2
}
";
        for symbol in [None, Some("open"), Some("Store::open"), Some("free")] {
            let a = ast_hash(RUST, Language::Rust, symbol);
            let b = ast_hash(reformatted, Language::Rust, symbol);
            assert!(a.is_some());
            assert_eq!(a, b, "symbol {symbol:?}");
        }
    }

    #[test]
    fn token_change_alters_the_hash_of_that_symbol_only() {
        let changed = RUST.replace("n + 1", "n + 2");
        let before = ast_hash(RUST, Language::Rust, Some("Store::open"));
        let after = ast_hash(&changed, Language::Rust, Some("Store::open"));
        assert_ne!(before, after);
        assert_ne!(
            ast_hash(RUST, Language::Rust, None),
            ast_hash(&changed, Language::Rust, None)
        );
        assert_eq!(
            ast_hash(RUST, Language::Rust, Some("free")),
            ast_hash(&changed, Language::Rust, Some("free"))
        );
        assert_eq!(
            ast_hash(RUST, Language::Rust, Some("close")),
            ast_hash(&changed, Language::Rust, Some("close"))
        );
    }

    #[test]
    fn renaming_an_identifier_alters_the_hash() {
        let renamed = RUST.replace("let n =", "let m =").replace("n + 1", "m + 1");
        assert_ne!(
            ast_hash(RUST, Language::Rust, Some("open")),
            ast_hash(&renamed, Language::Rust, Some("open"))
        );
    }

    #[test]
    fn lookup_by_plain_and_qualified_name() {
        let plain = ast_hash(RUST, Language::Rust, Some("open"));
        let qualified = ast_hash(RUST, Language::Rust, Some("Store::open"));
        let dotted = ast_hash(RUST, Language::Rust, Some("Store.open"));
        assert!(plain.is_some());
        assert_eq!(plain, qualified);
        assert_eq!(plain, dotted);
        assert_eq!(ast_hash(RUST, Language::Rust, Some("missing")), None);
        assert_eq!(ast_hash(RUST, Language::Rust, Some("Other::open")), None);
    }

    #[test]
    fn hash_is_32_hex_chars() {
        let hash = ast_hash(RUST, Language::Rust, None).unwrap();
        assert_eq!(hash.len(), 32);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn python_class_method() {
        let source = "\
class Store:
    def open(self, path):
        # note
        return len(path)

    def close(self):
        pass
";
        let reformatted = "\
class Store:

    def open( self,
              path ):
        return len( path )   # different comment

    def close(self):
        pass
";
        let changed = source.replace("len(path)", "len(path) + 1");
        let a = ast_hash(source, Language::Python, Some("Store::open")).unwrap();
        assert_eq!(
            Some(a.clone()),
            ast_hash(reformatted, Language::Python, Some("Store.open"))
        );
        assert_eq!(
            Some(a.clone()),
            ast_hash(source, Language::Python, Some("open"))
        );
        assert_ne!(
            Some(a),
            ast_hash(&changed, Language::Python, Some("Store::open"))
        );
        assert_eq!(
            ast_hash(source, Language::Python, Some("Store::close")),
            ast_hash(&changed, Language::Python, Some("Store::close"))
        );
    }

    #[test]
    fn typescript_class_method() {
        let source = "\
export class Store {
  // opens
  open(path: string): number {
    return path.length;
  }
  close(): void {}
}
";
        let reformatted = "\
export class Store {
  open(
    path: string
  ): number { /* c */ return path.length; }
  close(): void {}
}
";
        let changed = source.replace("path.length", "path.length + 1");
        let a = ast_hash(source, Language::TypeScript, Some("Store::open"));
        assert!(a.is_some());
        assert_eq!(
            a,
            ast_hash(reformatted, Language::TypeScript, Some("Store::open"))
        );
        assert_ne!(
            a,
            ast_hash(&changed, Language::TypeScript, Some("Store::open"))
        );
        assert_eq!(
            ast_hash(source, Language::TypeScript, Some("Store::close")),
            ast_hash(&changed, Language::TypeScript, Some("Store::close"))
        );
    }

    #[test]
    fn go_function() {
        let source = "package main\nfunc Add(a, b int) int {\n\treturn a + b\n}\n";
        let spaced = "package main\n\nfunc Add(a, b int) int { return a + b } // sum\n";
        assert_eq!(
            ast_hash(source, Language::Go, Some("Add")),
            ast_hash(spaced, Language::Go, Some("Add"))
        );
    }

    #[test]
    fn raw_bytes_hash_normalises_whitespace() {
        assert_eq!(
            normalized_bytes_hash(b"a  b\n\tc\n"),
            normalized_bytes_hash(b"a b c")
        );
        assert_ne!(
            normalized_bytes_hash(b"a b c"),
            normalized_bytes_hash(b"a b d")
        );
    }
}
