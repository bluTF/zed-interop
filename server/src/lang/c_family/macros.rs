//! Direct uses of function-like macros that paste an argument into a function name.
//! Keep templates local to the file and point navigation at the argument in each invocation.

use std::collections::{HashMap, VecDeque};

use super::lex;
use super::scan::{self, Definition};
use crate::lex::{NEWLINE_BEFORE, SPACE_BEFORE, TokenKind, Tokens};
use crate::model::Visibility;

#[derive(Default)]
pub(super) struct Macros<'s> {
    pending: VecDeque<(usize, &'s str)>,
    active: HashMap<String, Template>,
}

struct Template {
    arity: usize,
    names: Vec<PastedName>,
}

struct PastedName {
    prefix: String,
    argument: usize,
    suffix: String,
}

/// Walk back over `identifier ##` pairs so linkage is checked at the start of the name.
pub(super) fn name_start(tokens: &Tokens<'_>, mut i: usize) -> usize {
    while i >= 3
        && tokens.is_punct(i - 1, "#")
        && tokens.is_punct(i - 2, "#")
        && tokens.ident(i - 3).is_some()
    {
        i -= 3;
    }
    i
}

impl<'s> Macros<'s> {
    /// Directives are removed before the scanner walks the file. Replay them in
    /// source order at each invocation, starting with the first possible template.
    pub(super) fn directive(&mut self, start: usize, text: &'s str) {
        let directive = text[1..].trim_start();
        if (directive.starts_with("define") || directive.starts_with("undef"))
            && (!self.pending.is_empty() || has_paste_pair(directive))
        {
            self.pending.push_back((start, directive));
        }
    }

    pub(super) fn expand(
        &mut self,
        tokens: &Tokens<'_>,
        i: usize,
        close: usize,
        out: &mut Vec<Definition>,
    ) {
        if self.pending.is_empty() && self.active.is_empty() {
            return;
        }
        if i > 0
            && !matches!(tokens.text(i - 1), ";" | "{" | "}")
            && !(tokens.is_close(i - 1, b')') && tokens.has_flag(i, NEWLINE_BEFORE))
        {
            return;
        }
        while let Some(&(start, directive)) = self.pending.front() {
            if start >= tokens.span(i).start {
                break;
            }
            self.pending.pop_front();
            if !self.active.is_empty() || has_paste_pair(directive) {
                self.apply(directive);
            }
        }
        let Some(template) = self.active.get(tokens.text(i)) else {
            return;
        };
        let Some(args) = arguments(tokens, i + 2, close) else {
            return;
        };
        if args.len() != template.arity {
            return;
        }
        for name in &template.names {
            let arg = args[name.argument];
            if !tokens.is_punct(arg + 1, "::") {
                out.push(Definition {
                    name_span: tokens.span(arg),
                    pasted: Some(format!(
                        "{}{}{}",
                        name.prefix,
                        tokens.text(arg),
                        name.suffix
                    )),
                    visibility: Some(Visibility::Public),
                });
            }
        }
    }

    fn apply(&mut self, directive: &str) {
        let text = directive.replace("\\\r\n", "").replace("\\\n", "");
        let tokens = lex::lex(&text);
        let Some(name) = tokens.ident(1) else {
            return;
        };
        self.active.remove(name);
        if !tokens.is_ident(0, "define")
            || !tokens.is_open(2, b'(')
            || tokens.has_flag(2, SPACE_BEFORE)
            || !has_paste_pair(&text)
        {
            return;
        }
        let Some(close) = tokens.partner(2) else {
            return;
        };
        let Some(params) = arguments(&tokens, 3, close) else {
            return;
        };
        if params.iter().any(|&i| tokens.is_punct(i + 1, "::")) {
            return;
        }
        let params: Vec<_> = params.iter().map(|&i| tokens.text(i)).collect();
        let source = &text[tokens.span(close).end..];
        let body = lex::lex(source);
        // A macro that opens a class or a block may only define members.
        if (0..body.len()).any(|i| {
            matches!(body.kind(i), Some(TokenKind::Open | TokenKind::Close))
                && body.partner(i).is_none()
        }) {
            return;
        }
        let mut names: Vec<_> = scan::walk(&body, None)
            .into_iter()
            .filter(|definition| definition.visibility == Some(Visibility::Public))
            .filter_map(|definition| PastedName::parse(&source[definition.name_span], &params))
            .collect();
        if !names.is_empty() {
            // Endpoints follow source order at the invocation.
            names.sort_by_key(|name| name.argument);
            self.active.insert(
                name.to_string(),
                Template {
                    arity: params.len(),
                    names,
                },
            );
        }
    }
}

fn has_paste_pair(text: &str) -> bool {
    text.split_once("##")
        .is_some_and(|(_, rest)| rest.contains("##"))
}

/// The first token of each argument. Allow qualified types like cv::Point for
/// arguments that do not contribute to a symbol.
fn arguments(tokens: &Tokens<'_>, mut i: usize, close: usize) -> Option<Vec<usize>> {
    let mut args = Vec::new();
    loop {
        tokens.ident(i)?;
        args.push(i);
        i += 1;
        while tokens.is_punct(i, "::") {
            tokens.ident(i + 1)?;
            i += 2;
        }
        if i == close {
            return Some(args);
        }
        if !tokens.is_punct(i, ",") {
            return None;
        }
        i += 1;
    }
}

impl PastedName {
    /// Require a fixed prefix and suffix around exactly one parameter. One-sided
    /// pastes often produce internal helpers whose linkage depends on other macros.
    fn parse(name: &str, params: &[&str]) -> Option<Self> {
        let mut parts = name.split("##").map(str::trim);
        let prefix = parts.next()?;
        let param = parts.next()?;
        let suffix = parts.next()?;
        if parts.next().is_some()
            || params.contains(&prefix)
            || params.contains(&suffix)
            || !prefix
                .chars()
                .chain(suffix.chars())
                .all(crate::lex::is_ident_continue)
        {
            return None;
        }
        Some(Self {
            prefix: prefix.to_string(),
            argument: params.iter().position(|&p| p == param)?,
            suffix: suffix.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::scan;

    fn symbols(source: &str) -> Vec<String> {
        scan::scan(Path::new("api.h"), source)
            .items
            .into_iter()
            .filter_map(|item| item.symbol)
            .collect()
    }

    #[test]
    fn pastes_the_selected_argument_into_each_export() {
        let source = r#"
#define REGION(T, Name) \
    JNIEXPORT void JNICALL Java_p_C_get ## Name ## Region(T *a) { read(a); } \
    JNIEXPORT void JNICALL Java_p_C_set##Name##Region(T *a) { write(a); }
REGION(ns::Byte, Byte)
REGION(int, Int)
"#;
        let expected = [
            "Java_p_C_getByteRegion",
            "Java_p_C_setByteRegion",
            "Java_p_C_getIntRegion",
            "Java_p_C_setIntRegion",
        ];
        assert_eq!(symbols(source), expected);
        assert_eq!(symbols(&source.replace('\n', "\r\n")), expected);
    }

    #[test]
    fn respects_definition_order_undef_and_redefinition() {
        let source = r#"
MAKE(before)
#define MAKE(N) void a_##N##_run() {}
MAKE(first)
#undef MAKE
MAKE(undefined)
#define MAKE(N) void b_##N##_run() {}
MAKE(second)
#define MAKE(N) void prototype();
MAKE(replaced)
"#;
        assert_eq!(symbols(source), ["a_first_run", "b_second_run"]);
    }

    #[test]
    fn only_expands_direct_calls_with_simple_arguments_and_c_linkage() {
        let source = r#"
#define MAKE(N) void api_##N##_run() {}
#define INDIRECT(N) MAKE(N)
INDIRECT(nested)
MAKE()
MAKE(a, b)
MAKE(ns::name)
MAKE(expr + 1)
MAKE(call())
static
MAKE(internal)
WRAP(
    MAKE(nested)
)
class C { MAKE(member) };
namespace ns { MAKE(mangled) }
extern "C++" { MAKE(cpp) }
void other() {
    MAKE(local)
}
extern "C" { MAKE(valid) }
"#;
        assert_eq!(symbols(source), ["other", "api_valid_run"]);
    }

    #[test]
    fn rejects_incomplete_and_non_exporting_macro_bodies() {
        let source = r#"
#define API(N) static void a_##N##_run() {} void b_##N##_run();
#define MEMBER(N) class C { void c_##N##_run() {}
#define PAIR(N, M) void d_##N##M() {}
#define HELPER(N) void helper_##N() {}
#define STRING(N) const char* text = "void s_##N##_run() {}";
API(foo)
MEMBER(foo)
PAIR(foo, bar)
HELPER(foo)
STRING(foo)
"#;
        assert!(symbols(source).is_empty());
    }
}
