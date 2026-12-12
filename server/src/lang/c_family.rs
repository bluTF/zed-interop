//! C, C++, Objective-C and CUDA: function definitions with C linkage are C symbols other
//! languages link to.

mod lex;
mod macros;
mod scan;

use super::{Language, NameAt, NameScope};
use crate::lex::TokenKind;
use crate::model::{Abi, Role, Visibility};
use crate::text;

pub(crate) const LANGUAGE: Language = Language {
    name: "C/C++",
    zed_languages: &["C", "C++"],
    extensions: &[
        "c", "h", "cc", "cpp", "cxx", "c++", "hh", "hpp", "hxx", "h++", "inl", "ipp", "m", "mm",
        "cu", "cuh",
    ],
    abi: Abi::C,
    name_scope: NameScope::Symbol { role: Role::Export },
    scan: scan::scan,
    // Callers in C and C++ are found by clangd.
    find_calls: None,
    name_at,
};

/// An identifier that can name a C symbol: not a member (`x.f`, `p->f`) or a qualified name
/// (`Class::f`, `ns::f`; `::f` is global), which are not C linker symbols. In a preprocessor
/// directive, which is a single token, the identifier around the cursor.
fn name_at(source: &str, offset: usize) -> Option<NameAt> {
    let tokens = lex::lex(source);
    // A directive runs to the end of its line, so the cursor can be right after its last name.
    let directive_before = || {
        let i = tokens.at(offset.checked_sub(1)?)?;
        (tokens.kind(i) == Some(TokenKind::Directive)).then_some(i)
    };
    let i = tokens.at(offset).or_else(directive_before)?;
    let name = match tokens.kind(i)? {
        TokenKind::Ident => {
            // A definition's name is a symbol only if the definition exports one (it is not a
            // member function, `static`, in a named namespace without `extern "C"`, ...).
            let span = tokens.span(i);
            let defined = || {
                if !tokens.is_open(i + 1, b'(') {
                    return None;
                }
                let definitions = scan::definitions(source);
                let found = definitions.iter().find(|found| found.name_span == span);
                found.map(|found| found.visibility == Some(Visibility::Public))
            };
            if qualified(&tokens, i) || defined() == Some(false) {
                return None;
            }
            tokens.text(i)
        }
        TokenKind::Directive => {
            let span = tokens.span(i);
            text::identifier_at(&source[span.clone()], offset - span.start)?
        }
        _ => return None,
    };
    Some(NameAt {
        name: name.to_string(),
    })
}

/// Only literal includes and simple aliases or function-pointer declarators.
pub(super) fn preamble_declarations(
    source: &str,
) -> (Vec<crate::model::Span>, Vec<std::path::PathBuf>) {
    let t = lex::lex(source);
    let mut names = Vec::new();
    let mut includes = Vec::new();
    for i in 0..t.len() {
        if t.kind(i) == Some(TokenKind::Directive)
            && let Some(rest) = t
                .text(i)
                .strip_prefix('#')
                .and_then(|s| s.trim_start().strip_prefix("include"))
        {
            let rest = rest.trim_start();
            let path = rest
                .strip_prefix('"')
                .and_then(|s| s.split_once('"'))
                .or_else(|| rest.strip_prefix('<').and_then(|s| s.split_once('>')));
            if let Some((path, _)) = path
                && !path.is_empty()
            {
                includes.push(path.into());
            }
        }
        if !t.is_ident(i, "typedef") {
            continue;
        }
        let mut j = i + 1;
        while t.ident(j).is_some() || t.is_punct(j, "*") {
            j += 1;
        }
        if j >= i + 3 && t.is_punct(j, ";") && t.ident(j - 1).is_some() {
            names.push(t.span(j - 1));
        } else if t.is_open(j, b'(')
            && t.is_punct(j + 1, "*")
            && t.ident(j + 2).is_some()
            && t.is_close(j + 3, b')')
            && t.is_open(j + 4, b'(')
        {
            names.push(t.span(j + 2));
        }
    }
    (names, includes)
}

/// Preambles are C translation units in which even static helpers are callable.
pub(super) fn preamble_definitions(
    source: &str,
) -> impl Iterator<Item = (crate::model::Span, bool)> {
    scan::definitions(source)
        .into_iter()
        .filter(|definition| definition.pasted.is_none())
        .map(|definition| {
            (
                definition.name_span,
                definition.visibility == Some(Visibility::Public),
            )
        })
}

/// Calls and prototypes of a foreign function. Ignore definitions and member
/// names just as we do for cursor lookup.
pub(super) fn uses(source: &str, name: &str) -> Vec<crate::model::Span> {
    let tokens = lex::lex(source);
    let definitions = scan::definitions(source);
    (0..tokens.len())
        .filter(|&i| {
            tokens.is_ident(i, name) && tokens.is_open(i + 1, b'(') && !qualified(&tokens, i)
        })
        .map(|i| tokens.span(i))
        .filter(|span| !definitions.iter().any(|d| d.name_span == *span))
        .collect()
}

fn qualified(tokens: &crate::lex::Tokens<'_>, i: usize) -> bool {
    let before = i.wrapping_sub(1);
    tokens.is_punct(before, ".")
        || tokens.is_punct(before, "->")
        || (tokens.is_punct(before, "::")
            && i.checked_sub(2).is_some_and(|q| {
                tokens.kind(q) == Some(TokenKind::Ident) || tokens.is_punct(q, ">")
            }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_uses_include_prototypes_and_calls_but_not_members_or_definitions() {
        let source =
            "void GoFn(); void f() { GoFn(); x.GoFn(); a->GoFn(); ns::GoFn(); } void GoFn() {}";
        let found = uses(source, "GoFn");
        assert_eq!(found, [5..9, 24..28]);
    }

    /// The name at the `|` in `marked`.
    fn name(marked: &str) -> Option<String> {
        let offset = marked.find('|').expect("a cursor mark");
        name_at(&marked.replacen('|', "", 1), offset).map(|found| found.name)
    }

    #[test]
    fn finds_names_that_can_be_c_symbols() {
        assert_eq!(
            name("JNIEXPORT void JNICALL |Java_p_C_m(JNIEnv*)"),
            Some("Java_p_C_m".to_string())
        );
        assert_eq!(
            name("return Java_p_C_m|(env);"),
            Some("Java_p_C_m".to_string())
        );
        assert_eq!(
            name("::|GetWindowRect(hwnd, &rect);"),
            Some("GetWindowRect".to_string())
        );
        assert_eq!(name("BOOL Window::|GetWindowRect() {}"), None);
        assert_eq!(name("Box<T>::|get();"), None);
        assert_eq!(name("window.|SetFocus();"), None);
        assert_eq!(name("window->|SetFocus();"), None);
        assert_eq!(name("// |Java_p_C_m"), None);
        assert_eq!(name("const char* s = \"|Java_p_C_m\";"), None);
        assert_eq!(name("int x = 1|0;"), None);
        assert_eq!(name("class W { BOOL |SetFocus() { return 0; } };"), None);
        assert_eq!(name("static int |helper() { return 0; }"), None);
        assert_eq!(
            name("int |exported() { return 0; }"),
            Some("exported".to_string())
        );
    }

    #[test]
    fn finds_names_in_directives() {
        assert_eq!(
            name("#define ENTRY |Java_p_C_m\nint x;"),
            Some("Java_p_C_m".to_string())
        );
        assert_eq!(
            name("#define ENTRY Java_p_C_m|\nint x;"),
            Some("Java_p_C_m".to_string())
        );
        assert_eq!(name("#define ENTRY Java_p_C_m |\nint x;"), None);
    }
}
