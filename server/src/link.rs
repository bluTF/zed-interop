//! The connection registry: kinds of cross-language links and the link keys they derive.
//!
//! A connection looks at an item and the facts of its file and derives (space, name) keys. Two
//! endpoints are linked iff they have opposite roles and share a key; connections never look
//! at each other or at a specific language, only at roles, ABIs, symbols and annotations.

mod c_symbol;
mod external_symbol_name;
mod jni;
mod p_invoke;

use crate::model::{ConnectionId, FileFacts, Item, KeySpace, LinkKey};

pub(crate) struct Connection {
    /// Short name for diagnostics ("c-symbol", "jni", "external-symbol-name").
    #[cfg_attr(not(test), expect(dead_code, reason = "read by tests"))]
    pub(crate) name: &'static str,
    /// Appends (space, name) keys for `item`; `derive_keys` adds `via`.
    pub(crate) keys: fn(file: &FileFacts<'_>, item: &Item, out: &mut Vec<(KeySpace, String)>),
    /// `check` report lines contributed by this connection, printed only for projects in which
    /// some endpoint holds a key via it (and, for ratios, only if some endpoint is counted).
    pub(crate) report: &'static [Stat],
}

/// A `check` report line about the endpoints that hold a key via one connection.
pub(crate) enum Stat {
    /// Direct call sites. Separate likely external symbols only when no
    /// workspace definition was found.
    Calls {
        language: &'static str,
        label: &'static str,
        unmatched: &'static str,
        external: &'static str,
        exports: &'static str,
        is_external: fn(&str) -> bool,
    },
    /// Imports with a key via this connection; linked = has any counterpart. The unmatched list
    /// shows the endpoint name.
    Imports {
        label: &'static str,
        unmatched: &'static str,
    },
    /// Imports with a key via this connection; linked = some export has one of those keys (same
    /// space and name). The unmatched list shows the first such key's name.
    ImportKeys {
        label: &'static str,
        unmatched: &'static str,
    },
    /// Exports with a key via this connection; linked = has any counterpart. The unmatched list
    /// shows the endpoint name.
    Exports {
        label: &'static str,
        unmatched: &'static str,
    },
    /// Count only: exports with a counterpart reached through a key that the counterpart
    /// (import) holds via this connection.
    LinkedExports { label: &'static str },
}

pub(crate) static CONNECTIONS: &[Connection] = &[
    c_symbol::CONNECTION,
    jni::CONNECTION,
    external_symbol_name::CONNECTION,
    p_invoke::CONNECTION,
];

/// Keys of `item` from all connections in registry order, each tagged with the contributing
/// connection. Exact duplicates (same space, name and via) are removed; the same (space, name)
/// from two connections is kept twice, because reports look at `via`.
pub(crate) fn derive_keys(file: &FileFacts<'_>, item: &Item) -> Vec<LinkKey> {
    let mut keys: Vec<LinkKey> = Vec::new();
    let mut found = Vec::new();
    for (index, connection) in CONNECTIONS.iter().enumerate() {
        let via = ConnectionId(u8::try_from(index).expect("fewer than 256 connections"));
        found.clear();
        (connection.keys)(file, item, &mut found);
        for (space, name) in found.drain(..) {
            let key = LinkKey { space, name, via };
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    keys
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use super::*;
    use crate::model::{Abi, Annotation, Role, Visibility};

    /// A public item named `name` with no annotations, containers or symbol.
    pub(crate) fn item(role: Role, name: &str) -> Item {
        Item {
            role,
            name: name.to_string(),
            name_span: 0..name.len(),
            visibility: Visibility::Public,
            annotations: Vec::new(),
            containers: Vec::new(),
            symbol: None,
            string_spans: Vec::new(),
        }
    }

    pub(crate) fn annotation(name: &str, argument: Option<&str>) -> Annotation {
        Annotation {
            name: name.to_string(),
            argument: argument.map(str::to_string),
            named: Vec::new(),
        }
    }

    pub(crate) fn facts<'a>(
        path: &'a str,
        abi: Abi,
        package: Option<&'a str>,
        file_annotations: &'a [Annotation],
    ) -> FileFacts<'a> {
        FileFacts {
            path: Path::new(path),
            abi,
            package,
            file_annotations,
            has_includes: false,
        }
    }

    #[test]
    fn connection_names_are_unique() {
        for (index, connection) in CONNECTIONS.iter().enumerate() {
            assert!(
                CONNECTIONS[..index]
                    .iter()
                    .all(|other| other.name != connection.name),
                "{}",
                connection.name
            );
        }
    }

    /// Exports of any language (C/C++, Rust, C#) can hold a key via any connection, so the
    /// export-side report lines must not name the language of the implementations.
    #[test]
    fn export_report_lines_name_no_implementing_language() {
        for connection in CONNECTIONS {
            for stat in connection.report {
                let label = match stat {
                    Stat::Exports { label, unmatched } => format!("{label} {unmatched}"),
                    Stat::LinkedExports { label } => label.to_string(),
                    Stat::Calls { .. } | Stat::Imports { .. } | Stat::ImportKeys { .. } => continue,
                };
                for language in crate::lang::LANGUAGES {
                    if language.abi == crate::model::Abi::C {
                        assert!(!label.contains(language.name), "{label}");
                    }
                }
            }
        }
    }

    #[test]
    fn tags_keys_with_their_connection_and_removes_exact_duplicates() {
        let mut export = item(Role::Export, "Java_p_C_m__I");
        export.symbol = Some("Java_p_C_m__I".to_string());
        let keys = derive_keys(&facts("/a.c", Abi::C, None, &[]), &export);
        let described: Vec<(KeySpace, &str, &str)> = keys
            .iter()
            .map(|key| {
                let via = CONNECTIONS[usize::from(key.via.0)].name;
                (key.space, key.name.as_str(), via)
            })
            .collect();
        assert_eq!(
            described,
            vec![
                (KeySpace::CSymbol, "Java_p_C_m__I", "c-symbol"),
                (KeySpace::JniName, "Java_p_C_m__I", "jni"),
                (KeySpace::JniName, "Java_p_C_m", "jni"),
            ]
        );
    }

    #[test]
    fn the_same_key_from_two_connections_is_kept_twice() {
        let mut import = item(Role::Import, "f");
        import.symbol = Some("f".to_string());
        import.annotations = vec![annotation("ExternalSymbolName", Some("f"))];
        let keys = derive_keys(&facts("/a.x", Abi::C, None, &[]), &import);
        assert_eq!(keys.len(), 2);
        assert!(
            keys.iter()
                .all(|key| key.space == KeySpace::CSymbol && key.name == "f")
        );
        assert_ne!(keys[0].via, keys[1].via);
    }
}
