//! Helpers shared by the Java and Kotlin frontends: package clauses, annotations, declaration
//! prefixes, the stack of enclosing type declarations, and number literals.

use crate::lex::{Cursor, NEWLINE_BEFORE, SPACE_BEFORE, TokenKind, Tokens};
use crate::model::{Annotation, Container, Span};

/// The package named by the first `package` keyword that starts a line and is followed by a
/// (qualified) name and, if `require_semicolon`, a `;`.
pub(super) fn package_clause(tokens: &Tokens<'_>, require_semicolon: bool) -> Option<String> {
    (0..tokens.len())
        .filter(|&i| {
            tokens.is_ident(i, "package") && (i == 0 || tokens.has_flag(i, NEWLINE_BEFORE))
        })
        .find_map(|i| {
            let (name, end) = qualified_name(tokens, i + 1)?;
            (!require_semicolon || tokens.is_punct(end, ";")).then_some(name)
        })
}

/// `Ident(.Ident)*` starting at token `i`: the dotted name and the index after it.
pub(super) fn qualified_name(tokens: &Tokens<'_>, i: usize) -> Option<(String, usize)> {
    let mut name = tokens.ident(i)?.to_string();
    let mut end = i + 1;
    while tokens.is_punct(end, ".")
        && let Some(segment) = tokens.ident(end + 1)
    {
        name.push('.');
        name.push_str(segment);
        end += 2;
    }
    Some((name, end))
}

/// An annotation found by [`annotation_at`].
pub(super) struct Annotated<'s> {
    /// Use-site target (`file` in `@file:JvmName("x")`).
    pub(super) target: Option<&'s str>,
    pub(super) annotation: Annotation,
    /// Span of the contents of the string argument, if the annotation has one.
    pub(super) argument_span: Option<Span>,
    /// Index of the token after the annotation.
    pub(super) next: usize,
}

/// The annotation starting at token `i`: `@` directly followed by an optional use-site target
/// (`file:`), a qualified name and an optional argument list. Labels (`loop@`, `this@Outer`)
/// and `@interface` are not annotations.
pub(super) fn annotation_at<'s>(tokens: &Tokens<'s>, i: usize) -> Option<Annotated<'s>> {
    if !tokens.is_punct(i, "@") || tokens.has_flag(i + 1, SPACE_BEFORE) {
        return None;
    }
    if i > 0 && !tokens.has_flag(i, SPACE_BEFORE) && tokens.kind(i - 1) == Some(TokenKind::Ident) {
        return None;
    }
    let mut start = i + 1;
    let mut target = None;
    if tokens.ident(start).is_some()
        && tokens.is_punct(start + 1, ":")
        && tokens.ident(start + 2).is_some()
    {
        target = tokens.ident(start);
        start += 2;
    }
    let (name, end) = qualified_name(tokens, start)?;
    if target.is_none() && name == "interface" {
        return None;
    }
    let name = name.rsplit('.').next().unwrap_or_default().to_string();
    let mut argument = None;
    let mut argument_span = None;
    let mut next = end;
    if tokens.is_open(end, b'(') {
        match tokens.partner(end) {
            Some(close) => {
                if close == end + 2 && tokens.kind(end + 1) == Some(TokenKind::Str) {
                    argument = string_contents(tokens.text(end + 1)).map(str::to_string);
                    let literal = tokens.span(end + 1);
                    argument_span = argument
                        .is_some()
                        .then(|| literal.start + 1..literal.end - 1);
                }
                next = close + 1;
            }
            None => next = end + 1,
        }
    }
    Some(Annotated {
        target,
        annotation: Annotation {
            name,
            argument,
            named: Vec::new(),
        },
        argument_span,
        next,
    })
}

/// The raw contents of a plain `"…"` literal without unescaped quotes inside.
fn string_contents(literal: &str) -> Option<&str> {
    if literal.starts_with("\"\"\"") {
        return None;
    }
    let inner = literal.strip_prefix('"')?.strip_suffix('"')?;
    let mut bytes = inner.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next()?;
            }
            b'"' => return None,
            _ => {}
        }
    }
    Some(inner)
}

/// Annotations and modifier keywords seen since the last other token: the prefix of the
/// declaration that follows.
#[derive(Default)]
pub(super) struct Pending<'s> {
    pub(super) annotations: Vec<Annotation>,
    /// Spans of the string arguments of `annotations`.
    pub(super) string_spans: Vec<Span>,
    pub(super) modifiers: Vec<&'s str>,
}

impl Pending<'_> {
    pub(super) fn clear(&mut self) {
        self.annotations.clear();
        self.string_spans.clear();
        self.modifiers.clear();
    }

    pub(super) fn push_annotation(&mut self, annotated: Annotated<'_>) {
        self.annotations.push(annotated.annotation);
        self.string_spans.extend(annotated.argument_span);
    }

    pub(super) fn has_modifier(&self, modifier: &str) -> bool {
        self.modifiers.contains(&modifier)
    }
}

/// The type declarations enclosing the current token, each with the index of its closing brace
/// (the token count for an unterminated body, which extends to the end of the file).
#[derive(Default)]
pub(super) struct ContainerStack {
    open: Vec<(Container, usize)>,
}

impl ContainerStack {
    /// Leaves the containers whose body ends at or before token `i`.
    pub(super) fn leave_passed(&mut self, i: usize) {
        while self.open.last().is_some_and(|(_, close)| *close <= i) {
            self.open.pop();
        }
    }

    pub(super) fn enter(&mut self, container: Container, close: usize) {
        self.open.push((container, close));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// The enclosing containers, outermost first.
    pub(super) fn containers(&self) -> Vec<Container> {
        self.open
            .iter()
            .map(|(container, _)| container.clone())
            .collect()
    }
}

/// Whether the keyword at token `i` follows `.`, `::` or `:`, as in a class literal
/// (`Foo.class`, `Foo::class`).
pub(super) fn is_class_literal(tokens: &Tokens<'_>, i: usize) -> bool {
    i > 0
        && (tokens.is_punct(i - 1, ".")
            || tokens.is_punct(i - 1, "::")
            || tokens.is_punct(i - 1, ":"))
}

/// Skips a number literal: digits, letters (radix prefixes, suffixes, hex digits), `_`
/// separators, a decimal point followed by a digit, and exponent signs.
pub(super) fn skip_number(cursor: &mut Cursor<'_>) {
    cursor.bump(1);
    while let Some(byte) = cursor.peek(0) {
        match byte {
            b'e' | b'E' | b'p' | b'P'
                if matches!(cursor.peek(1), Some(b'+' | b'-'))
                    && cursor.peek(2).is_some_and(|next| next.is_ascii_digit()) =>
            {
                cursor.bump(2);
            }
            b'.' if cursor.peek(1).is_some_and(|next| next.is_ascii_digit()) => cursor.bump(1),
            _ if byte.is_ascii_alphanumeric() || byte == b'_' => cursor.bump(1),
            _ => return,
        }
    }
}
