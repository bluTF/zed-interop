//! Plain C linkage: an item with a C-level symbol provides that symbol as a key.

use super::Connection;
use crate::model::{FileFacts, Item, KeySpace};

pub(crate) const CONNECTION: Connection = Connection {
    name: "c-symbol",
    keys,
    report: &[],
};

fn keys(_file: &FileFacts<'_>, item: &Item, out: &mut Vec<(KeySpace, String)>) {
    if let Some(symbol) = &item.symbol {
        out.push((KeySpace::CSymbol, symbol.clone()));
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
