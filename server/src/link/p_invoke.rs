//! Platform invoke (.NET `[DllImport]`/`[LibraryImport]`): a declaration binds to the native
//! function named by its entry point, which defaults to the method name.
//!
//! On Windows, a `DllImport` without `ExactSpelling = true` also binds to the name with an `A`
//! (`CharSet.Ansi`/`None`, the default) or `W` (`CharSet.Unicode`/`Auto`) suffix. `LibraryImport`
//! and ordinals (`#12`) are never suffixed.

use super::{Connection, Stat};
use crate::model::{FileFacts, Item, KeySpace, Role};

pub(crate) const CONNECTION: Connection = Connection {
    name: "p-invoke",
    keys,
    report: &[
        Stat::ImportKeys {
            label: "P/Invoke entry points found",
            unmatched: "P/Invoke entry points not found",
        },
        Stat::LinkedExports {
            label: "Implementations linked via P/Invoke",
        },
    ],
};

const ANNOTATIONS: &[&str] = &["DllImport", "LibraryImport"];

fn keys(_file: &FileFacts<'_>, item: &Item, out: &mut Vec<(KeySpace, String)>) {
    if item.role != Role::Import
        || !item
            .annotations
            .iter()
            .any(|annotation| ANNOTATIONS.contains(&annotation.name.as_str()))
    {
        return;
    }
    let Some(symbol) = &item.symbol else {
        return;
    };
    out.push((KeySpace::CSymbol, symbol.clone()));
    if let Some(suffix) = windows_suffix(item) {
        out.push((KeySpace::CSymbol, format!("{symbol}{suffix}")));
    }
}

/// The suffix (`A` or `W`) the runtime also tries for the entry point of `item` on Windows.
fn windows_suffix(item: &Item) -> Option<char> {
    if item.symbol.as_ref()?.starts_with('#') {
        return None;
    }
    let annotation = item
        .annotations
        .iter()
        .rfind(|annotation| annotation.name == "DllImport")?;
    let named = |name: &str| {
        annotation
            .named
            .iter()
            .rfind(|(argument, _)| argument == name)
            .map(|(_, value)| value.as_str())
    };
    if !matches!(named("ExactSpelling"), None | Some("false")) {
        return None;
    }
    // `CharSet.Unicode`, also qualified (`System.Runtime.InteropServices.CharSet.Unicode`).
    let char_set = named("CharSet").map(|value| {
        value
            .strip_prefix("System.Runtime.InteropServices.")
            .unwrap_or(value)
    });
    match char_set {
        None | Some("CharSet.None" | "CharSet.Ansi") => Some('A'),
        Some("CharSet.Unicode" | "CharSet.Auto") => Some('W'),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::tests::{annotation, facts, item};
    use crate::model::Abi;

    fn derived(item: &Item) -> Vec<(KeySpace, String)> {
        let mut out = Vec::new();
        keys(&facts("/N.cs", Abi::C, Some(""), &[]), item, &mut out);
        out
    }

    #[test]
    fn imports_name_their_entry_point() {
        let mut import = item(Role::Import, "Read");
        import.symbol = Some("SystemNative_Read".to_string());
        assert!(derived(&import).is_empty(), "no P/Invoke attribute");
        for name in ANNOTATIONS {
            import.annotations = vec![
                annotation("SuppressGCTransition", None),
                annotation(name, None),
            ];
            let mut expected = vec![(KeySpace::CSymbol, "SystemNative_Read".to_string())];
            if *name == "DllImport" {
                expected.push((KeySpace::CSymbol, "SystemNative_ReadA".to_string()));
            }
            assert_eq!(derived(&import), expected);
        }
        import.symbol = None;
        assert!(derived(&import).is_empty(), "unknown entry point");
    }

    fn import(symbol: &str, attribute: &str, named: &[(&str, &str)]) -> Item {
        let mut import = item(Role::Import, "F");
        import.symbol = Some(symbol.to_string());
        let mut annotation = annotation(attribute, None);
        annotation.named = named
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        import.annotations = vec![annotation];
        import
    }

    fn names(item: &Item) -> Vec<String> {
        derived(item).into_iter().map(|(_, name)| name).collect()
    }

    #[test]
    fn dll_imports_without_exact_spelling_also_name_suffixed_entry_points() {
        for (named, expected) in [
            (&[][..], &["MessageBox", "MessageBoxA"][..]),
            (
                &[("CharSet", "CharSet.Ansi")],
                &["MessageBox", "MessageBoxA"],
            ),
            (
                &[("CharSet", "CharSet.None")],
                &["MessageBox", "MessageBoxA"],
            ),
            (
                &[("CharSet", "CharSet.Unicode")],
                &["MessageBox", "MessageBoxW"],
            ),
            (
                &[("CharSet", "System.Runtime.InteropServices.CharSet.Auto")],
                &["MessageBox", "MessageBoxW"],
            ),
            (
                &[("CharSet", "CharSet.Unicode"), ("ExactSpelling", "false")],
                &["MessageBox", "MessageBoxW"],
            ),
            (
                &[("CharSet", "CharSet.Unicode"), ("ExactSpelling", "true")],
                &["MessageBox"],
            ),
            (&[("ExactSpelling", "Exact")], &["MessageBox"]),
            (&[("CharSet", "Charset")], &["MessageBox"]),
        ] {
            assert_eq!(
                names(&import("MessageBox", "DllImport", named)),
                expected,
                "{named:?}"
            );
        }
        let library = import(
            "MessageBox",
            "LibraryImport",
            &[("StringMarshalling", "StringMarshalling.Utf16")],
        );
        assert_eq!(names(&library), ["MessageBox"], "LibraryImport is exact");
        assert_eq!(names(&import("#12", "DllImport", &[])), ["#12"], "ordinal");
    }

    #[test]
    fn exports_derive_nothing() {
        let mut export = item(Role::Export, "Add");
        export.symbol = Some("add".to_string());
        export.annotations = vec![annotation("DllImport", None)];
        assert!(derived(&export).is_empty());
    }
}
