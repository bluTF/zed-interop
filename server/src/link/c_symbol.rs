//! Plain C linkage: an item with a C-level symbol provides that symbol as a key.

use super::Connection;
use crate::model::{FileFacts, Item, KeySpace, Visibility};

pub(crate) const CONNECTION: Connection = Connection {
    name: "c-symbol",
    keys,
    report: &[],
};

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
