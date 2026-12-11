//! String constants of a C# file, for entry points given by a constant expression
//! (`EntryPoint = Prefix + "name"`, `EntryPoint = Names.Inner.Name`, `$"{Prefix}name"`).
//!
//! Only constants declared in the same file are known. A name is looked up in the enclosing
//! types from the innermost outwards; a qualified name not found that way resolves to the one
//! constant whose enclosing types end with its qualifier. Anything else (another file's
//! constant, an ambiguous name, a method call) has no value.

use crate::lex::{TokenKind, Tokens};

use super::scan::string_value;

/// How many constants an expression may go through (deeper means a cycle).
const MAX_DEPTH: usize = 32;

/// A `const string` declaration: the names of its enclosing types (outermost first), its name
/// and the token range of its value.
pub(super) struct Constant<'s> {
    pub(super) types: Vec<&'s str>,
    pub(super) name: &'s str,
    pub(super) value: (usize, usize),
}

/// The `const string` declarators starting at token `i` (the `const` keyword), with `types`
/// the enclosing types; empty if `i` does not start one.
pub(super) fn declared_at<'s>(
    tokens: &Tokens<'s>,
    i: usize,
    types: &[&'s str],
) -> Vec<Constant<'s>> {
    let mut constants = Vec::new();
    if !tokens.is_ident(i, "const") {
        return constants;
    }
    // `string`, `String` or `System.String`.
    let mut j = i + 1;
    if tokens.is_ident(j, "System") && tokens.is_punct(j + 1, ".") {
        j += 2;
    }
    if !(tokens.is_ident(j, "string") || tokens.is_ident(j, "String")) {
        return constants;
    }
    j += 1;
    // `A = value, B = value;`
    loop {
        let Some(name) = tokens.ident(j) else {
            return constants;
        };
        if !tokens.is_punct(j + 1, "=") {
            return constants;
        }
        let start = j + 2;
        let mut end = start;
        while end < tokens.len() && !tokens.is_punct(end, ",") && !tokens.is_punct(end, ";") {
            match tokens.kind(end) {
                Some(TokenKind::Open) => match tokens.partner(end) {
                    Some(close) => end = close,
                    None => return constants,
                },
                Some(TokenKind::Close) => return constants,
                _ => {}
            }
            end += 1;
        }
        constants.push(Constant {
            types: types.to_vec(),
            name,
            value: (start, end),
        });
        if !tokens.is_punct(end, ",") {
            return constants;
        }
        j = end + 1;
    }
}

/// Evaluates constant expressions with the constants of one file.
pub(super) struct Evaluator<'a, 's> {
    pub(super) tokens: &'a Tokens<'s>,
    pub(super) constants: &'a [Constant<'s>],
}

impl Evaluator<'_, '_> {
    /// The value of the expression in tokens `start..end`, written inside the types `scope`.
    pub(super) fn value(&self, start: usize, end: usize, scope: &[&str]) -> Option<String> {
        self.expression(start, end, scope, 0)
    }

    fn expression(&self, start: usize, end: usize, scope: &[&str], depth: usize) -> Option<String> {
        if depth > MAX_DEPTH || start >= end {
            return None;
        }
        let mut value = String::new();
        let mut term = start;
        let mut j = start;
        while j <= end {
            if j == end || self.tokens.is_punct(j, "+") {
                value.push_str(&self.term(term, j, scope, depth)?);
                term = j + 1;
            } else if self.tokens.kind(j) == Some(TokenKind::Open) {
                j = self.tokens.partner(j).filter(|&close| close < end)?;
            }
            j += 1;
        }
        Some(value)
    }

    fn term(&self, start: usize, end: usize, scope: &[&str], depth: usize) -> Option<String> {
        let tokens = self.tokens;
        if end == start + 1 && tokens.kind(start) == Some(TokenKind::Str) {
            let literal = tokens.text(start);
            return match literal.strip_prefix('$') {
                Some(interpolated) => self.interpolated(interpolated, scope, depth),
                None => string_value(literal).map(str::to_string),
            };
        }
        if tokens.is_open(start, b'(') && tokens.partner(start) == Some(end - 1) {
            return self.expression(start + 1, end - 1, scope, depth);
        }
        if tokens.is_ident(start, "nameof")
            && tokens.is_open(start + 1, b'(')
            && tokens.partner(start + 1) == Some(end - 1)
        {
            // `nameof(A.B.c)` is `c`.
            let path = dotted(tokens, start + 2, end - 1)?;
            return path.last().map(|name| name.to_string());
        }
        let path = dotted(tokens, start, end)?;
        self.named(&path, scope, depth)
    }

    /// `$"text{Name}text"`: holes that are (qualified) constant names or `nameof(…)`, without
    /// alignment or format, and no escapes.
    fn interpolated(&self, literal: &str, scope: &[&str], depth: usize) -> Option<String> {
        let inner = literal.strip_prefix('"')?.strip_suffix('"')?;
        if inner.contains(['\\', '"']) {
            return None;
        }
        let mut value = String::new();
        let mut rest = inner;
        while let Some(open) = rest.find(['{', '}']) {
            let (text, hole) = rest.split_at(open);
            value.push_str(text);
            let close = hole.find('}').filter(|_| hole.starts_with('{'))?;
            let code = hole[1..close].trim();
            let name_of = code
                .strip_prefix("nameof")
                .and_then(|rest| rest.trim_start().strip_prefix('('))
                .and_then(|rest| rest.strip_suffix(')'));
            let path: Vec<&str> = name_of.unwrap_or(code).split('.').map(str::trim).collect();
            let simple = |name: &&str| {
                let mut chars = name.chars();
                chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
                    && chars.all(|c| c == '_' || c.is_alphanumeric())
            };
            if !path.iter().all(simple) {
                return None;
            }
            match name_of {
                Some(_) => value.push_str(path.last()?),
                None => value.push_str(&self.named(&path, scope, depth)?),
            }
            rest = &hole[close + 1..];
        }
        value.push_str(rest);
        Some(value)
    }

    /// The value of the constant `path` (`Name`, `Type.Name`, `Outer.Inner.Name`) seen from
    /// inside the types `scope`.
    fn named(&self, path: &[&str], scope: &[&str], depth: usize) -> Option<String> {
        let (name, qualifier) = path.split_last()?;
        let declares = |constant: &&Constant<'_>, types: &[&str]| {
            constant.name == *name && constant.types == types
        };
        // Innermost enclosing type first: `scope[..n] + qualifier`.
        let found = (0..=scope.len()).rev().find_map(|n| {
            let types = [&scope[..n], qualifier].concat();
            let mut matching = self
                .constants
                .iter()
                .filter(|constant| declares(constant, &types));
            let first = matching.next()?;
            // Two declarations (in `#if` branches, say) leave the value open.
            Some(matching.next().is_none().then_some(first))
        });
        let constant = match found {
            Some(constant) => constant?,
            // A name qualified by a namespace (`N.Type.Name`: namespaces are not recorded) or
            // by some of the types around it (`Inner.Name` for `Outer.Inner.Name`): the one
            // constant whose types and qualifier end alike.
            None if !qualifier.is_empty() => {
                let mut matching = self.constants.iter().filter(|constant| {
                    let types = &constant.types;
                    constant.name == *name
                        && !types.is_empty()
                        && (types.ends_with(qualifier) || qualifier.ends_with(types))
                });
                let first = matching.next()?;
                matching.next().is_none().then_some(first)?
            }
            None => return None,
        };
        let (start, end) = constant.value;
        self.expression(start, end, &constant.types, depth + 1)
    }
}

/// The identifiers of `A.B.c` in tokens `start..end` (also `global::A.B.c`).
fn dotted<'s>(tokens: &Tokens<'s>, mut start: usize, end: usize) -> Option<Vec<&'s str>> {
    if tokens.is_ident(start, "global") && tokens.is_punct(start + 1, "::") {
        start += 2;
    }
    let mut path = Vec::new();
    let mut j = start;
    loop {
        path.push(tokens.ident(j).filter(|_| j < end)?);
        if j + 1 == end {
            return Some(path);
        }
        if !tokens.is_punct(j + 1, ".") {
            return None;
        }
        j += 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::csharp::lex::lex;

    /// The value of the expression after `EntryPoint = ` in `source`, written in the type
    /// `scope`, with the constants of `source` (each declared in the types named before it by
    /// `class X {`).
    fn value(source: &str, scope: &[&str]) -> Option<String> {
        let tokens = lex(source);
        let mut constants = Vec::new();
        let mut types: Vec<(&str, usize)> = Vec::new();
        for i in 0..tokens.len() {
            while types.last().is_some_and(|&(_, close)| close < i) {
                types.pop();
            }
            if tokens.is_ident(i, "class")
                && let Some(name) = tokens.ident(i + 1)
                && tokens.is_open(i + 2, b'{')
            {
                types.push((name, tokens.partner(i + 2).unwrap()));
            }
            let names: Vec<&str> = types.iter().map(|&(name, _)| name).collect();
            constants.extend(declared_at(&tokens, i, &names));
        }
        let name = (0..tokens.len())
            .find(|&i| tokens.is_ident(i, "EntryPoint"))
            .unwrap();
        let (start, end) = (name + 2, tokens.partner(name - 1).unwrap());
        let evaluator = Evaluator {
            tokens: &tokens,
            constants: &constants,
        };
        evaluator.value(start, end, scope)
    }

    #[test]
    fn evaluates_literals_names_and_concatenations() {
        let source = r#"class A {
            const string Lib = "lib", Prefix = Lib + "_";
            private const System.String Name = nameof(Name);
            const string Cycle = Cycle + "x";
            (EntryPoint = Prefix + (nameof(B.c) + Name) + @"d" + $"{Lib}{Prefix}e")
        }"#;
        assert_eq!(
            value(source, &["A"]),
            Some("lib_cNamedliblib_e".to_string())
        );
        assert_eq!(
            value(
                &source.replace("EntryPoint = ", "EntryPoint = Cycle + "),
                &["A"]
            ),
            None
        );
        assert_eq!(value(source, &[]), None, "not visible outside A");
        for unknown in [
            "Lib.Length",
            "F()",
            "$\"{Lib,4}\"",
            "$\"{{Lib}}\"",
            "\"a\\x\"",
        ] {
            let source =
                format!("class A {{ const string Lib = \"l\"; (EntryPoint = {unknown}) }}");
            assert_eq!(value(&source, &["A"]), None, "{unknown}");
        }
    }

    #[test]
    fn looks_names_up_from_the_innermost_type() {
        // As in dotnet/runtime's LibraryImportGenerator tests.
        let source = r#"class Tests {
            class EntryPoints {
                const string ReturnLength = "return_length";
                const string UShortSuffix = "_ushort";
                public class UShort {
                    public const string ReturnLength = EntryPoints.ReturnLength + UShortSuffix;
                }
            }
            class Native { (EntryPoint = EntryPoints.UShort.ReturnLength) }
        }
        namespace N { class Config { public const string Name = "config"; } }"#;
        assert_eq!(
            value(source, &["Tests", "Native"]),
            Some("return_length_ushort".to_string())
        );
        let qualified = source.replace("EntryPoints.UShort.ReturnLength", "N.Config.Name");
        assert_eq!(value(&qualified, &["Tests"]), Some("config".to_string()));
        let ambiguous = format!("{source} class Config {{ const string Name = \"other\"; }}");
        let ambiguous = ambiguous.replace("EntryPoints.UShort.ReturnLength", "N.Config.Name");
        assert_eq!(value(&ambiguous, &["Tests"]), None);
    }

    #[test]
    fn declarations_in_two_branches_have_no_value() {
        let source = "class A {\n#if X\nconst string Lib = \"x\";\n#else\nconst string Lib = \"y\";\n#endif\n(EntryPoint = Lib) }";
        assert_eq!(value(source, &["A"]), None);
    }
}
