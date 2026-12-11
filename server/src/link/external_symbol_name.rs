//! Kotlin/Native and Kotlin/Wasm `@ExternalSymbolName("symbol")`: the annotated declaration is
//! implemented by the C function named exactly `symbol`.

use super::{Connection, Stat};
use crate::model::{FileFacts, Item, KeySpace, Role};

pub(crate) const CONNECTION: Connection = Connection {
    name: "external-symbol-name",
    keys,
    report: &[
        Stat::ImportKeys {
            label: "  @ExternalSymbolName targets found",
            unmatched: "@ExternalSymbolName targets not found",
        },
        Stat::LinkedExports {
            label: "Implementations linked via @ExternalSymbolName",
        },
    ],
};

const ANNOTATION: &str = "ExternalSymbolName";

fn keys(_file: &FileFacts<'_>, item: &Item, out: &mut Vec<(KeySpace, String)>) {
    if item.role != Role::Import {
        return;
    }
    // The annotation is not repeatable; like the compiler, the last one written counts.
    let symbol = item
        .annotations
        .iter()
        .rev()
        .find(|annotation| annotation.name == ANNOTATION)
        .and_then(|annotation| annotation.argument.clone());
    if let Some(symbol) = symbol {
        out.push((KeySpace::CSymbol, symbol));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::tests::{annotation, facts, item};
    use crate::model::Abi;

    fn derived(item: &Item) -> Vec<(KeySpace, String)> {
        let mut out = Vec::new();
        keys(&facts("/p/A.kt", Abi::Jvm, Some("p"), &[]), item, &mut out);
        out
    }

    #[test]
    fn imports_name_their_symbol_exactly() {
        let mut import = item(Role::Import, "Paint_nMake");
        assert!(derived(&import).is_empty());
        import.annotations = vec![
            annotation("Suppress", Some("x")),
            annotation("ExternalSymbolName", Some("org_p_Paint__1nMake")),
        ];
        assert_eq!(
            derived(&import),
            vec![(KeySpace::CSymbol, "org_p_Paint__1nMake".to_string())]
        );
        import.annotations = vec![annotation("ExternalSymbolName", None)];
        assert!(derived(&import).is_empty());
    }

    #[test]
    fn exports_derive_nothing() {
        let mut export = item(Role::Export, "f");
        export.annotations = vec![annotation("ExternalSymbolName", Some("f"))];
        assert!(derived(&export).is_empty());
    }
}
