//! The language registry: the single source of truth for everything that differs per language.

mod c_family;
mod csharp;
mod go;
mod java;
mod jvm;
mod kotlin;
mod rust;

use std::path::Path;

use crate::model::{Abi, LanguageId, Role, ScannedFile, Span};

pub(crate) struct Language {
    /// Name in `check` output ("C/C++", "Java", "Kotlin", "Rust", "C#").
    pub(crate) name: &'static str,
    /// Zed language names served by this frontend; their concatenation over `LANGUAGES` must
    /// equal `languages` in extension.toml (unit test).
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "read by the extension.toml test")
    )]
    pub(crate) zed_languages: &'static [&'static str],
    /// File extensions without dot, case-sensitive.
    pub(crate) extensions: &'static [&'static str],
    pub(crate) abi: Abi,
    pub(crate) name_scope: NameScope,
    /// Lex and recognize one file. `path` is available for file-name based facts.
    pub(crate) scan: fn(path: &Path, source: &str) -> ScannedFile,
    /// Call sites of `name` in `source` (spans of the name), or `None` if callers in this
    /// language are not searched. In files other than the declaring one, `qualifier` is the
    /// endpoint's `container` (the innermost type declaring it); a language in which such calls
    /// name that type (`Type.name(…)`) may require it, others ignore it.
    pub(crate) find_calls: Option<FindCalls>,
    /// The name under a cursor at byte `offset` of `source`, found with the language's lexer:
    /// `None` in comments, literals (except in code inside them, such as interpolations) and
    /// punctuation, and on names that cannot denote an endpoint (such as C++ member names).
    /// Strings that spell a symbol (`EntryPoint = "s"`) are resolved by the index instead
    /// (`Endpoint::key_ranges`).
    pub(crate) name_at: fn(source: &str, offset: usize) -> Option<NameAt>,
}

/// The name under the cursor, as found by `Language::name_at`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NameAt {
    pub(crate) name: String,
}

/// See `Language::find_calls`.
pub(crate) type FindCalls = fn(source: &str, name: &str, qualifier: Option<&str>) -> Vec<Span>;

/// How an identifier under the cursor is resolved.
pub(crate) enum NameScope {
    /// Declarations with that name in the same file (any visibility); if none, non-private ones
    /// in files with the same `group` and package. Java and Kotlin share the group "jvm".
    Package { group: &'static str },
    /// The identifier names a symbol in a global (linker) namespace, such as a C function:
    /// keys are derived for a synthetic item with role `role` and `symbol = name` and matched
    /// directly, whether or not the identifier is a definition.
    Symbol { role: Role },
}

/// Some foreign uses have no declaration to index. Search for them only when
/// navigating an export, and allow the same uses to resolve back to it.
pub(crate) struct ImplicitImports {
    pub(crate) language: &'static str,
    pub(crate) find: fn(&str, &str) -> Vec<Span>,
}

pub(crate) fn implicit_imports(target: LanguageId) -> Option<ImplicitImports> {
    (language(target).name == go::LANGUAGE.name).then_some(ImplicitImports {
        language: c_family::LANGUAGE.name,
        find: c_family::uses,
    })
}

/// Registry order determines the order of the `check` "Indexed …" line.
pub(crate) static LANGUAGES: &[Language] = &[
    c_family::LANGUAGE,
    java::LANGUAGE,
    kotlin::LANGUAGE,
    rust::LANGUAGE,
    csharp::LANGUAGE,
    go::LANGUAGE,
];

pub(crate) fn language(id: LanguageId) -> &'static Language {
    &LANGUAGES[usize::from(id.0)]
}

/// The language of a file, by its (case-sensitive) extension.
pub(crate) fn for_path(path: &Path) -> Option<LanguageId> {
    let extension = path.extension()?.to_str()?;
    let position = LANGUAGES
        .iter()
        .position(|language| language.extensions.contains(&extension))?;
    Some(LanguageId(
        u8::try_from(position).expect("fewer than 256 languages"),
    ))
}

/// `**/*.{…}` over all extensions of all languages, in registry order, without duplicates.
pub(crate) fn watch_glob() -> String {
    let mut extensions: Vec<&str> = Vec::new();
    for extension in LANGUAGES.iter().flat_map(|language| language.extensions) {
        if !extensions.contains(extension) {
            extensions.push(extension);
        }
    }
    format!("**/*.{{{}}}", extensions.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server crate reads the extension manifest of the repository it lives in, so that the
    /// languages Zed starts the server for cannot drift from the languages it indexes.
    #[test]
    fn extension_toml_lists_every_zed_language() {
        let manifest = include_str!("../../extension.toml");
        let mut in_server_section = false;
        let mut listed = None;
        for line in manifest.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_server_section = line == "[language_servers.interop-ls]";
            } else if in_server_section && line.starts_with("languages") {
                let (_, value) = line.split_once('=').expect("languages = [...]");
                let names: Vec<String> = value
                    .split('"')
                    .skip(1)
                    .step_by(2)
                    .map(str::to_string)
                    .collect();
                listed = Some(names);
            }
        }
        let registered: Vec<String> = LANGUAGES
            .iter()
            .flat_map(|language| language.zed_languages)
            .map(|name| name.to_string())
            .collect();
        assert_eq!(
            listed.expect("languages line in extension.toml"),
            registered
        );
    }

    #[test]
    fn every_extension_maps_to_exactly_one_language() {
        for (index, language) in LANGUAGES.iter().enumerate() {
            for extension in language.extensions {
                let owners = LANGUAGES
                    .iter()
                    .filter(|other| other.extensions.contains(extension))
                    .count();
                assert_eq!(owners, 1, "{extension}");
                let path = format!("/p/dir.x/File.{extension}");
                assert_eq!(
                    for_path(Path::new(&path)),
                    Some(LanguageId(index as u8)),
                    "{path}"
                );
            }
        }
        for (path, name) in [
            ("a.c", "C/C++"),
            ("a.h", "C/C++"),
            ("a.cc", "C/C++"),
            ("a.cpp", "C/C++"),
            ("a.cxx", "C/C++"),
            ("a.c++", "C/C++"),
            ("a.hh", "C/C++"),
            ("a.hpp", "C/C++"),
            ("a.hxx", "C/C++"),
            ("a.h++", "C/C++"),
            ("a.inl", "C/C++"),
            ("a.ipp", "C/C++"),
            ("a.m", "C/C++"),
            ("a.mm", "C/C++"),
            ("a.cu", "C/C++"),
            ("a.cuh", "C/C++"),
            ("a.java", "Java"),
            ("a.kt", "Kotlin"),
            ("a.rs", "Rust"),
            ("a.cs", "C#"),
            ("a.go", "Go"),
        ] {
            let id = for_path(Path::new(path)).unwrap_or_else(|| panic!("{path}"));
            assert_eq!(language(id).name, name, "{path}");
        }
        for path in [
            "a.C",
            "a.kts",
            "a.csx",
            "a.txt",
            "Makefile",
            "/p/.kt",
            "/p/dir.kt/file",
        ] {
            assert_eq!(for_path(Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn watch_glob_lists_each_extension_once() {
        let glob = watch_glob();
        let list = glob
            .strip_prefix("**/*.{")
            .and_then(|rest| rest.strip_suffix('}'))
            .expect("**/*.{…}");
        let extensions: Vec<&str> = list.split(',').collect();
        for language in LANGUAGES {
            for extension in language.extensions {
                let count = extensions
                    .iter()
                    .filter(|listed| *listed == extension)
                    .count();
                assert_eq!(count, 1, "{extension} in {glob}");
            }
        }
        let total: usize = LANGUAGES
            .iter()
            .map(|language| language.extensions.len())
            .sum();
        assert_eq!(extensions.len(), total);
    }
}
