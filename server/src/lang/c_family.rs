//! C, C++, Objective-C and CUDA: function definitions with C linkage are C symbols other
//! languages link to.

mod lex;
mod macros;
mod scan;

use super::{Language, NameAt, NameScope};
use crate::lex::TokenKind;
use crate::model::{Abi, Role};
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
            let before = i.checked_sub(1);
            let member =
                before.is_some_and(|b| tokens.is_punct(b, ".") || tokens.is_punct(b, "->"));
            let qualified = before.is_some_and(|b| tokens.is_punct(b, "::"))
                && i.checked_sub(2).is_some_and(|q| {
                    tokens.kind(q) == Some(TokenKind::Ident) || tokens.is_punct(q, ">")
                });
            // A definition's name is a symbol only if the definition exports one (it is not a
            // member function, `static`, in a named namespace without `extern "C"`, ...).
            let span = tokens.span(i);
            let defined = || {
                if !tokens.is_open(i + 1, b'(') {
                    return None;
                }
                let definitions = scan::definitions(source);
                let found = definitions.iter().find(|found| found.name_span == span);
                found.map(|found| found.exported)
            };
            if member || qualified || defined() == Some(false) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
