//! Plain C linkage: an item with a C-level symbol provides that symbol as a key.

use super::{Connection, Stat};
use crate::model::{FileFacts, Item, KeySpace, Visibility};

pub(crate) const CONNECTION: Connection = Connection {
    name: "c-symbol",
    keys,
    report: &[Stat::Calls {
        language: "Go",
        label: "cgo calls with a workspace implementation",
        unmatched: "Unresolved cgo calls",
        external: "Likely external cgo calls (excluded from ratio)",
        exports: "Go functions exported via //export",
        is_external,
    }],
};

// A conservative list of common C runtime functions. These names are
// still indexed normally, including projects with their own allocators.
fn is_external(name: &str) -> bool {
    matches!(
        name,
        "malloc"
            | "calloc"
            | "realloc"
            | "free"
            | "aligned_alloc"
            | "memcpy"
            | "memmove"
            | "memset"
            | "memcmp"
            | "strlen"
            | "strcmp"
            | "strcpy"
            | "strncpy"
            | "strdup"
            | "fopen"
            | "fclose"
            | "fread"
            | "fwrite"
            | "puts"
            | "printf"
            | "fprintf"
            | "snprintf"
            | "abort"
            | "exit"
            | "getenv"
            | "__lsan_do_leak_check"
    )
}

fn keys(file: &FileFacts<'_>, item: &Item, out: &mut Vec<(KeySpace, String)>) {
    if item.visibility == Visibility::Header {
        out.push((KeySpace::HeaderC, item.name.clone()));
    } else if item.visibility == Visibility::FileLocal {
        out.push((KeySpace::LocalC, item.name.clone()));
    } else if let Some(symbol) = &item.symbol {
        out.push((KeySpace::CSymbol, symbol.clone()));
        if file.has_includes && item.role == crate::model::Role::Import {
            out.push((KeySpace::HeaderC, symbol.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::tests::{facts, item};
    use crate::model::{Abi, Role};

    #[test]
    fn items_with_a_symbol_provide_it() {
        let mut export = item(Role::Export, "f");
        let mut out = Vec::new();
        keys(&facts("/a.c", Abi::C, None, &[]), &export, &mut out);
        assert!(out.is_empty());
        export.symbol = Some("f".to_string());
        keys(&facts("/a.c", Abi::C, None, &[]), &export, &mut out);
        assert_eq!(out, vec![(KeySpace::CSymbol, "f".to_string())]);
    }
}
