//! JNI: the JVM looks native methods up by symbol name, as specified in the JNI "Resolving
//! Native Method Names" section. Imports in JVM files provide the short names
//! (`Java_<class>_<method>`) of every binary class that may hold them; `Java_…` exports provide
//! their own name and, for an overloaded long name (`<short>__<signature>`), its short prefix.

use std::fmt::Write as _;

use super::{Connection, Stat};
use crate::model::{Abi, ContainerKind, FileFacts, Item, KeySpace, Role};

pub(crate) const CONNECTION: Connection = Connection {
    name: "jni",
    keys,
    report: &[
        Stat::Imports {
            label: "JVM native declarations with an implementation",
            unmatched: "JVM native declarations without implementation",
        },
        Stat::Exports {
            label: "JNI functions (Java_*) with a declaration",
            unmatched: "JNI functions without declaration",
        },
    ],
};

const PREFIX: &str = "Java_";

fn keys(file: &FileFacts<'_>, item: &Item, out: &mut Vec<(KeySpace, String)>) {
    match item.role {
        Role::Import if file.abi == Abi::Jvm => {
            let package = file.package.unwrap_or("");
            let method = last_annotation_argument(&item.annotations, "JvmName")
                .unwrap_or(item.name.as_str());
            for class in class_names(file, item) {
                out.push((KeySpace::JniName, short_name(package, &class, method)));
            }
        }
        Role::Export => {
            if let Some(symbol) = &item.symbol
                && symbol.starts_with(PREFIX)
            {
                for name in lookup_names(symbol) {
                    out.push((KeySpace::JniName, name.to_string()));
                }
            }
        }
        Role::Import => {}
    }
}

/// The argument of the last annotation named `name` (annotations are not repeatable; the last
/// one written counts), if it has a string argument.
fn last_annotation_argument<'a>(
    annotations: &'a [crate::model::Annotation],
    name: &str,
) -> Option<&'a str> {
    annotations
        .iter()
        .rev()
        .find(|annotation| annotation.name == name)
        .and_then(|annotation| annotation.argument.as_deref())
}

/// The binary class names (relative to the package) that may hold the native method.
///
/// Top-level functions live in the Kotlin file facade class. Members of a companion object are
/// compiled into the companion class, or with `@JvmStatic` into the outer class as well, so both
/// are candidates.
fn class_names(file: &FileFacts<'_>, item: &Item) -> Vec<String> {
    let Some(innermost) = item.containers.last() else {
        let file_class = file
            .file_annotations
            .iter()
            .find(|annotation| annotation.name == "JvmName")
            .and_then(|annotation| annotation.argument.clone())
            .unwrap_or_else(|| {
                let file_name = file
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy())
                    .unwrap_or_default();
                kotlin_file_class(&file_name)
            });
        return vec![file_class];
    };
    let join = |containers: &[crate::model::Container]| {
        containers
            .iter()
            .map(|container| container.name.as_str())
            .collect::<Vec<_>>()
            .join("$")
    };
    let full = join(&item.containers);
    if innermost.kind != ContainerKind::Companion || item.containers.len() < 2 {
        return vec![full];
    }
    let outer = join(&item.containers[..item.containers.len() - 1]);
    let is_jvm_static = item
        .annotations
        .iter()
        .any(|annotation| annotation.name == "JvmStatic");
    if is_jvm_static {
        vec![outer, full]
    } else {
        vec![full, outer]
    }
}

/// Returns the short JNI symbol (`Java_<class>_<method>`) for a native method.
///
/// `class` is the binary class name relative to `package`, with `$` separating nested classes.
pub(crate) fn short_name(package: &str, class: &str, method: &str) -> String {
    let mut name = String::from(PREFIX);
    for segment in package.split('.').filter(|segment| !segment.is_empty()) {
        name.push_str(&mangle(segment));
        name.push('_');
    }
    name.push_str(&mangle(class));
    name.push('_');
    name.push_str(&mangle(method));
    name
}

/// Returns the short names a JNI symbol may be looked up by: the symbol itself and, for an
/// overloaded "long" symbol (`<short>__<argument signature>`), its short prefix.
pub(crate) fn lookup_names(symbol: &str) -> Vec<&str> {
    let mut names = vec![symbol];
    let mut search_from = 0;
    while let Some(found) = symbol[search_from..].find("__") {
        let separator = search_from + found;
        // An overloaded method without parameters has an empty signature (`<short>__`).
        let signature = &symbol[separator + 2..];
        if signature.is_empty() || is_signature_start(signature) {
            names.push(&symbol[..separator]);
        }
        search_from = separator + 1;
    }
    names
}

/// Returns the name of the class Kotlin generates for top-level declarations of a file.
pub(crate) fn kotlin_file_class(file_name: &str) -> String {
    let stem = file_name.strip_suffix(".kt").unwrap_or(file_name);
    let mut class = String::with_capacity(stem.len() + 2);
    for (position, character) in stem.chars().enumerate() {
        let character = if position == 0 {
            character.to_ascii_uppercase()
        } else {
            character
        };
        let valid = if position == 0 {
            character.is_alphabetic() || character == '_' || character == '$'
        } else {
            character.is_alphanumeric() || character == '_' || character == '$'
        };
        class.push(if valid { character } else { '_' });
    }
    class.push_str("Kt");
    class
}

fn mangle(identifier: &str) -> String {
    let mut mangled = String::with_capacity(identifier.len());
    for unit in identifier.encode_utf16() {
        match unit {
            0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A => mangled.push(char::from(unit as u8)),
            0x5F => mangled.push_str("_1"),
            0x3B => mangled.push_str("_2"),
            0x5B => mangled.push_str("_3"),
            0x2E | 0x2F => mangled.push('_'),
            _ => {
                write!(mangled, "_0{unit:04x}").expect("writing to a String cannot fail");
            }
        }
    }
    mangled
}

/// Whether `rest` can be a mangled argument signature, which starts with a primitive type
/// letter, an object type (`L`) or an array (`[`, mangled as `_3`).
fn is_signature_start(rest: &str) -> bool {
    rest.starts_with(['B', 'C', 'D', 'F', 'I', 'J', 'L', 'S', 'Z']) || rest.starts_with("_3")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::tests::{annotation, facts, item};
    use crate::model::{Annotation, Container};

    #[test]
    fn mangles_underscores_and_nested_classes() {
        assert_eq!(
            short_name("org.jetbrains.skia", "PaintKt", "Paint_nMake"),
            "Java_org_jetbrains_skia_PaintKt_Paint_1nMake"
        );
        assert_eq!(
            short_name(
                "org.jetbrains.skia.impl",
                "RefCnt$Companion",
                "_nGetFinalizer"
            ),
            "Java_org_jetbrains_skia_impl_RefCnt_00024Companion__1nGetFinalizer"
        );
        assert_eq!(short_name("", "Main", "run"), "Java_Main_run");
    }

    #[test]
    fn finds_short_names_of_overloaded_symbols() {
        assert_eq!(
            lookup_names("Java_p_C_m__JI"),
            vec!["Java_p_C_m__JI", "Java_p_C_m"]
        );
        assert_eq!(
            lookup_names("Java_p_C_m___3BLjava_lang_String_2"),
            vec!["Java_p_C_m___3BLjava_lang_String_2", "Java_p_C_m"]
        );
        assert_eq!(lookup_names("Java_p_C__1nMake"), vec!["Java_p_C__1nMake"]);
        assert_eq!(
            lookup_names("Java_p_C_m__"),
            vec!["Java_p_C_m__", "Java_p_C_m"]
        );
    }

    #[test]
    fn derives_kotlin_file_classes() {
        assert_eq!(kotlin_file_class("Paint.kt"), "PaintKt");
        assert_eq!(kotlin_file_class("RefCnt.jvm.kt"), "RefCnt_jvmKt");
        assert_eq!(kotlin_file_class("display.kt"), "DisplayKt");
    }

    fn container(name: &str, kind: ContainerKind) -> Container {
        Container {
            name: name.to_string(),
            kind,
        }
    }

    fn jni_names(
        path: &str,
        package: &str,
        file_annotations: &[Annotation],
        item: &Item,
    ) -> Vec<String> {
        let mut out = Vec::new();
        keys(
            &facts(path, Abi::Jvm, Some(package), file_annotations),
            item,
            &mut out,
        );
        assert!(out.iter().all(|(space, _)| *space == KeySpace::JniName));
        out.into_iter().map(|(_, name)| name).collect()
    }

    #[test]
    fn top_level_functions_use_the_file_class() {
        let import = item(Role::Import, "Paint_nMake");
        assert_eq!(
            jni_names("/src/Paint.kt", "org.example", &[], &import),
            vec!["Java_org_example_PaintKt_Paint_1nMake"]
        );
        assert_eq!(
            jni_names("/src/RefCnt.jvm.kt", "p", &[], &import),
            vec!["Java_p_RefCnt_1jvmKt_Paint_1nMake"]
        );
    }

    #[test]
    fn file_jvm_name_renames_the_file_class() {
        let import = item(Role::Import, "real");
        let file_annotations = [annotation("JvmName", Some("Bindings"))];
        assert_eq!(
            jni_names("/src/a.kt", "p", &file_annotations, &import),
            vec!["Java_p_Bindings_real"]
        );
    }

    #[test]
    fn companion_members_may_live_in_the_outer_class() {
        let mut import = item(Role::Import, "_nGetFinalizer");
        import.containers = vec![
            container("RefCnt", ContainerKind::Class),
            container("Companion", ContainerKind::Companion),
        ];
        assert_eq!(
            jni_names("/src/RefCnt.jvm.kt", "p", &[], &import),
            vec![
                "Java_p_RefCnt_00024Companion__1nGetFinalizer",
                "Java_p_RefCnt__1nGetFinalizer",
            ]
        );
        import.annotations = vec![annotation("JvmStatic", None)];
        assert_eq!(
            jni_names("/src/RefCnt.jvm.kt", "p", &[], &import),
            vec![
                "Java_p_RefCnt__1nGetFinalizer",
                "Java_p_RefCnt_00024Companion__1nGetFinalizer",
            ]
        );
    }

    #[test]
    fn a_top_level_companion_has_no_outer_class() {
        let mut import = item(Role::Import, "f");
        import.containers = vec![container("Companion", ContainerKind::Companion)];
        assert_eq!(
            jni_names("/src/A.kt", "p", &[], &import),
            vec!["Java_p_Companion_f"]
        );
    }

    #[test]
    fn objects_and_nested_classes() {
        let mut import = item(Role::Import, "glFinish");
        import.containers = vec![container("OpenGLApi", ContainerKind::Object)];
        assert_eq!(
            jni_names("/src/OpenGLApi.kt", "p", &[], &import),
            vec!["Java_p_OpenGLApi_glFinish"]
        );
        let mut nested = item(Role::Import, "inner");
        nested.containers = vec![
            container("OpenGLApi", ContainerKind::Object),
            container("Inner", ContainerKind::Class),
        ];
        assert_eq!(
            jni_names("/src/OpenGLApi.kt", "p", &[], &nested),
            vec!["Java_p_OpenGLApi_00024Inner_inner"]
        );
    }

    #[test]
    fn jvm_name_renames_the_method() {
        let mut import = item(Role::Import, "original");
        import.annotations = vec![annotation("JvmName", Some("renamed"))];
        assert_eq!(
            jni_names("/src/A.kt", "p", &[], &import),
            vec!["Java_p_AKt_renamed"]
        );
    }

    #[test]
    fn java_nested_class_with_underscore_in_the_method_name() {
        let mut import = item(Role::Import, "draw_it");
        import.containers = vec![
            container("Outer", ContainerKind::Class),
            container("Inner", ContainerKind::Class),
        ];
        assert_eq!(
            jni_names("/src/Outer.java", "org.example", &[], &import),
            vec!["Java_org_example_Outer_00024Inner_draw_1it"]
        );
    }

    #[test]
    fn imports_outside_jvm_files_derive_nothing() {
        let import = item(Role::Import, "f");
        let mut out = Vec::new();
        keys(&facts("/a.c", Abi::C, None, &[]), &import, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn exports_provide_their_lookup_names() {
        let mut export = item(Role::Export, "Java_p_C_m__JI");
        export.symbol = Some("Java_p_C_m__JI".to_string());
        let mut out = Vec::new();
        keys(&facts("/a.c", Abi::C, None, &[]), &export, &mut out);
        assert_eq!(
            out,
            vec![
                (KeySpace::JniName, "Java_p_C_m__JI".to_string()),
                (KeySpace::JniName, "Java_p_C_m".to_string()),
            ]
        );
        export.symbol = Some("Java_p_C__1nMake".to_string());
        out.clear();
        keys(&facts("/a.c", Abi::C, None, &[]), &export, &mut out);
        assert_eq!(
            out,
            vec![(KeySpace::JniName, "Java_p_C__1nMake".to_string())]
        );
        export.symbol = Some("org_p_C_m".to_string());
        out.clear();
        keys(&facts("/a.c", Abi::C, None, &[]), &export, &mut out);
        assert!(out.is_empty());
    }
}
