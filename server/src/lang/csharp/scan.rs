//! The C# recognizer: finds P/Invoke declarations (`[DllImport]`, `[LibraryImport]`) and
//! functions exported under a C name (`[UnmanagedCallersOnly(EntryPoint = "…")]`).

use std::path::Path;

use super::constants::{self, Evaluator};
use super::lex;
use crate::lex::{TokenKind, Tokens};
use crate::model::{
    Annotation, Container, ContainerKind, Item, Role, ScannedFile, Span, Visibility,
};

/// Attributes whose method is implemented by a native function named by `EntryPoint`, or by
/// the method name.
const IMPORTS: &[&str] = &["DllImport", "LibraryImport"];
/// The attribute that exports a method under the C name given by `EntryPoint`.
const EXPORT: &str = "UnmanagedCallersOnly";
/// Access modifiers that make a member visible outside its file.
const NON_PRIVATE: &[&str] = &["public", "internal", "protected"];
/// Modifiers that may precede a method's return type (a `(` after one starts a tuple type).
const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "internal",
    "static",
    "extern",
    "unsafe",
    "partial",
    "new",
    "readonly",
    "ref",
    "virtual",
    "override",
    "sealed",
    "abstract",
    "async",
];

/// Returns the P/Invoke declarations (imports) and exported functions of a C# file.
///
/// C# namespaces do not limit visibility (assemblies do, and they are not known from a
/// file), so every file gets the empty package: non-private declarations are resolved and their
/// callers searched in all C# files. The enclosing types are recorded, because callers in other
/// files name the declaring type (`NativeMethods.f(…)`).
pub(crate) fn scan(_path: &Path, source: &str) -> ScannedFile {
    let tokens = lex::lex(source).without(|token| token.kind == TokenKind::Directive);
    let mut items = Vec::new();
    let mut partial_types = Vec::new();
    let mut namespaces = Vec::new();
    // Enclosing type declarations with their name and the index of their closing brace,
    // outermost first.
    let mut types: Vec<(Container, &str, usize)> = Vec::new();
    fn type_names<'s>(types: &[(Container, &'s str, usize)]) -> Vec<&'s str> {
        types.iter().map(|&(_, name, _)| name).collect()
    }
    // `const string` declarations, and the items whose entry point is an expression that may
    // use them (with its token range and the enclosing types).
    let mut constants = Vec::new();
    let mut expressions = Vec::new();
    // Attribute sections (token ranges inside `[…]`) directly before the current token.
    let mut sections: Vec<(usize, usize)> = Vec::new();
    // Whether a declaration may start at the current token.
    let mut at_start = true;
    let mut i = 0;
    while i < tokens.len() {
        while types.last().is_some_and(|&(_, _, close)| close < i) {
            types.pop();
        }
        while namespaces.last().is_some_and(|&(_, close)| close < i) {
            namespaces.pop();
        }
        // Keep namespace qualification for partial types, including file-scoped namespaces.
        if tokens.is_ident(i, "namespace") {
            let mut j = i + 1;
            let mut name = String::new();
            while j < tokens.len() && (tokens.ident(j).is_some() || tokens.is_punct(j, ".")) {
                name.push_str(tokens.text(j));
                j += 1;
            }
            if tokens.is_open(j, b'{') || tokens.is_punct(j, ";") {
                namespaces.push((name, tokens.partner(j).unwrap_or(tokens.len())));
            }
        }
        if tokens.is_ident(i, "const") {
            constants.extend(constants::declared_at(&tokens, i, &type_names(&types)));
        }
        if at_start
            && tokens.is_open(i, b'[')
            && let Some(close) = tokens.partner(i)
        {
            sections.push((i + 1, close));
            i = close + 1;
            continue;
        }
        if !sections.is_empty() {
            let attributes = attributes(&tokens, &sections);
            sections.clear();
            if let Some((mut item, name, expression)) = declaration(&tokens, i, &attributes) {
                item.containers = types
                    .iter()
                    .map(|(container, _, _)| container.clone())
                    .collect();
                if let Some(expression) = expression {
                    expressions.push((items.len(), expression, type_names(&types)));
                }
                items.push(item);
                at_start = false;
                i = name + 1;
                continue;
            }
        }
        if let Some((container, name, open)) = type_declaration(&tokens, i) {
            if tokens.is_ident(i.wrapping_sub(1), "partial") {
                let qualified = namespaces
                    .iter()
                    .map(|(ns, _)| ns.as_str())
                    .chain(type_names(&types))
                    .chain([name])
                    .collect::<Vec<_>>()
                    .join(".");
                let end = tokens
                    .partner(open)
                    .map_or(source.len(), |close| tokens.span(close).end);
                partial_types.push((qualified, tokens.span(open).start..end));
            }
            types.push((
                container,
                name,
                tokens.partner(open).unwrap_or(tokens.len()),
            ));
        }
        at_start = tokens.is_punct(i, ";") || tokens.is_open(i, b'{') || tokens.is_close(i, b'}');
        i += 1;
    }
    let evaluator = Evaluator {
        tokens: &tokens,
        constants: &constants,
    };
    for (item, (start, end), scope) in expressions {
        items[item].symbol = evaluator.value(start, end, &scope);
    }
    ScannedFile {
        package: Some(String::new()),
        partial_types,
        items,
        ..ScannedFile::default()
    }
}

/// The type declared by the keyword at token `i` (`class`, `struct`, `interface`, `record`,
/// `record struct`) and the index of its body's `{`; `None` for a type without a body and for
/// the keywords in constraints (`where T : class`).
pub(super) fn type_declaration<'s>(
    tokens: &Tokens<'s>,
    i: usize,
) -> Option<(Container, &'s str, usize)> {
    let kind = match tokens.ident(i)? {
        "class" | "struct" => ContainerKind::Class,
        "interface" => ContainerKind::Interface,
        "record" => ContainerKind::Record,
        _ => return None,
    };
    if tokens.is_punct(i.wrapping_sub(1), ":") || tokens.is_ident(i.wrapping_sub(1), "record") {
        return None;
    }
    let mut name = i + 1;
    if kind == ContainerKind::Record
        && (tokens.is_ident(name, "struct") || tokens.is_ident(name, "class"))
    {
        name += 1;
    }
    let text = tokens.ident(name).filter(|&text| text != "where")?;
    let mut j = name + 1;
    while j < tokens.len() {
        if tokens.is_open(j, b'{') {
            let container = Container {
                name: text.to_string(),
                kind,
            };
            return Some((container, text, j));
        }
        if tokens.is_punct(j, ";")
            || tokens.is_punct(j, "=")
            || tokens.kind(j) == Some(TokenKind::Close)
        {
            return None;
        }
        if tokens.kind(j) == Some(TokenKind::Open) {
            j = tokens.partner(j)?;
        }
        j += 1;
    }
    None
}

/// An attribute as written: its simple name without the optional `Attribute` suffix and the
/// token range inside its argument list, if it has one.
struct Attribute<'s> {
    name: &'s str,
    arguments: Option<(usize, usize)>,
}

/// The attributes that apply to a method in `sections`: those without a target or with the
/// `method:` target (not `return:`, `assembly:` and so on).
fn attributes<'s>(tokens: &Tokens<'s>, sections: &[(usize, usize)]) -> Vec<Attribute<'s>> {
    let mut attributes = Vec::new();
    for &(mut start, end) in sections {
        if tokens.kind(start) == Some(TokenKind::Ident) && tokens.is_punct(start + 1, ":") {
            if !tokens.is_ident(start, "method") {
                continue;
            }
            start += 2;
        }
        for (start, end) in split_commas(tokens, start, end) {
            // A (possibly qualified or generic) name, then an optional argument list.
            let mut name = None;
            let mut j = start;
            while j < end {
                match tokens.kind(j) {
                    Some(TokenKind::Ident) => name = tokens.ident(j),
                    Some(TokenKind::Open) => break,
                    _ if tokens.is_punct(j, "<") => break,
                    _ => {}
                }
                j += 1;
            }
            let Some(name) = name else {
                continue;
            };
            let arguments = (j < end && tokens.is_open(j, b'('))
                .then(|| tokens.partner(j))
                .flatten()
                .map(|close| (j + 1, close));
            attributes.push(Attribute {
                name: name
                    .strip_suffix("Attribute")
                    .filter(|stripped| !stripped.is_empty())
                    .unwrap_or(name),
                arguments,
            });
        }
    }
    attributes
}

/// Splits the tokens `start..end` at commas outside brackets.
fn split_commas(tokens: &Tokens<'_>, start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut parts = Vec::new();
    let mut part = start;
    let mut j = start;
    while j < end {
        if tokens.is_punct(j, ",") {
            parts.push((part, j));
            part = j + 1;
        } else if tokens.kind(j) == Some(TokenKind::Open)
            && let Some(close) = tokens.partner(j)
            && close < end
        {
            j = close;
        }
        j += 1;
    }
    if part < end {
        parts.push((part, end));
    }
    parts
}

/// Tokens `start..end`.
type TokenRange = (usize, usize);

/// The value of a named attribute argument such as `EntryPoint = "name"`.
enum Named<'s> {
    Absent,
    /// A string literal without escapes (with the span of its value) or `nameof(x)`.
    Value(&'s str, Option<Span>),
    /// Another expression (tokens `start..end`), whose value may be given by constants.
    Expression(usize, usize),
}

fn named_argument<'s>(tokens: &Tokens<'s>, attribute: &Attribute<'s>, name: &str) -> Named<'s> {
    let Some((start, end)) = attribute.arguments else {
        return Named::Absent;
    };
    for (start, end) in split_commas(tokens, start, end) {
        if !(tokens.is_ident(start, name) && tokens.is_punct(start + 1, "=")) {
            continue;
        }
        let value = start + 2;
        if end == value + 1 && tokens.kind(value) == Some(TokenKind::Str) {
            // An interpolated string (or one with escapes) goes to the evaluator.
            return string_value(tokens.text(value))
                .map_or(Named::Expression(value, end), |text| {
                    Named::Value(text, Some(tokens.subspan(value, text)))
                });
        }
        if end == value + 4
            && tokens.is_ident(value, "nameof")
            && tokens.is_open(value + 1, b'(')
            && let Some(argument) = tokens.ident(value + 2)
        {
            return Named::Value(argument, None);
        }
        return Named::Expression(value, end);
    }
    Named::Absent
}

/// The named arguments of `attribute` (`Name = value`), with the value's tokens joined.
fn named_arguments(tokens: &Tokens<'_>, attribute: &Attribute<'_>) -> Vec<(String, String)> {
    let Some((start, end)) = attribute.arguments else {
        return Vec::new();
    };
    split_commas(tokens, start, end)
        .into_iter()
        .filter_map(|(start, end)| {
            let name = tokens.ident(start)?;
            (tokens.is_punct(start + 1, "=") && start + 2 < end).then(|| {
                let value: String = (start + 2..end).map(|j| tokens.text(j)).collect();
                (name.to_string(), value)
            })
        })
        .collect()
}

/// The value of a regular, verbatim or raw string literal that needs no unescaping.
pub(super) fn string_value(literal: &str) -> Option<&str> {
    let (verbatim, literal) = match literal.strip_prefix('@') {
        Some(rest) => (true, rest),
        None => (false, literal),
    };
    let quotes = literal.bytes().take_while(|&byte| byte == b'"').count();
    if quotes >= 3 {
        let inner = literal.get(quotes..literal.len().checked_sub(quotes)?)?;
        let closed = literal.len() >= 2 * quotes && literal.ends_with(&literal[..quotes]);
        return (closed && !inner.contains(['\n', '"'])).then_some(inner);
    }
    let inner = literal.strip_prefix('"')?.strip_suffix('"')?;
    let escaped = if verbatim {
        inner.contains('"')
    } else {
        inner.contains('\\')
    };
    (!escaped).then_some(inner)
}

/// The method declared at token `i` after `attributes`, if it is a P/Invoke declaration (no
/// body) or an exported function (with a body); returns the item, the index of its name and
/// the token range of an entry point given by an expression (the item has no symbol yet).
///
/// Anything that is not a method (fields, properties, types) reaches `;`, `=`, `{` or `}`
/// before a parameter list.
fn declaration(
    tokens: &Tokens<'_>,
    i: usize,
    attributes: &[Attribute<'_>],
) -> Option<(Item, usize, Option<TokenRange>)> {
    let import = attributes
        .iter()
        .rev()
        .find(|attribute| IMPORTS.contains(&attribute.name));
    let export = attributes
        .iter()
        .rev()
        .find(|attribute| attribute.name == EXPORT);
    if import.is_none() && export.is_none() {
        return None;
    }
    let name = method_name(tokens, i)?;
    let method = tokens.ident(name)?;
    let has_body = body_follows(tokens, tokens.partner(name + 1)? + 1)?;
    let mut string_spans = Vec::new();
    let mut expression = None;
    let (role, symbol) = match (import, export, has_body) {
        (Some(import), _, false) => {
            let symbol = match named_argument(tokens, import, "EntryPoint") {
                Named::Absent => Some(method),
                Named::Value(symbol, span) => {
                    string_spans.extend(span);
                    Some(symbol)
                }
                Named::Expression(start, end) => {
                    expression = Some((start, end));
                    None
                }
            };
            (Role::Import, symbol)
        }
        (_, Some(export), true) => {
            let symbol = match named_argument(tokens, export, "EntryPoint") {
                Named::Absent => return None,
                Named::Value(symbol, span) => {
                    string_spans.extend(span);
                    Some(symbol)
                }
                Named::Expression(start, end) => {
                    expression = Some((start, end));
                    None
                }
            };
            (Role::Export, symbol)
        }
        _ => return None,
    };
    let visibility = if (i..name).any(|j| {
        tokens
            .ident(j)
            .is_some_and(|word| NON_PRIVATE.contains(&word))
    }) {
        Visibility::Public
    } else {
        Visibility::Private
    };
    let annotations = attributes
        .iter()
        .map(|attribute| Annotation {
            name: attribute.name.to_string(),
            argument: attribute.arguments.and_then(|(start, end)| {
                (end == start + 1 && tokens.kind(start) == Some(TokenKind::Str))
                    .then(|| string_value(tokens.text(start)))
                    .flatten()
                    .map(str::to_string)
            }),
            named: named_arguments(tokens, attribute),
        })
        .collect();
    let item = Item {
        role,
        name: method.to_string(),
        name_span: tokens.span(name),
        visibility,
        annotations,
        containers: Vec::new(),
        symbol: symbol.map(str::to_string),
        string_spans,
    };
    Some((item, name, expression))
}

/// The index of the method name in the declaration starting at token `i`: the identifier that
/// is not a modifier directly before the first `(` outside brackets (a tuple return type is
/// skipped), unless `;`, `=`, `{`, `}` or `)` comes first.
fn method_name(tokens: &Tokens<'_>, i: usize) -> Option<usize> {
    let mut j = i;
    while j < tokens.len() {
        if tokens.is_open(j, b'(') {
            if j > i
                && let Some(word) = tokens.ident(j - 1)
                // `@private` is a verbatim identifier, not a keyword.
                && (!MODIFIERS.contains(&word) || (j >= 2 && tokens.is_punct(j - 2, "@")))
            {
                return Some(j - 1);
            }
            j = tokens.partner(j)?;
        } else if tokens.is_open(j, b'[') {
            j = tokens.partner(j)?;
        } else if tokens.is_punct(j, ";")
            || tokens.is_punct(j, "=")
            || tokens.is_open(j, b'{')
            || tokens.kind(j) == Some(TokenKind::Close)
        {
            return None;
        }
        j += 1;
    }
    None
}

/// Whether the declaration whose parameter list ends before token `j` has a body (`{` or
/// `=>`) rather than ending with `;`, skipping constraint clauses; `None` if neither follows.
fn body_follows(tokens: &Tokens<'_>, mut j: usize) -> Option<bool> {
    while j < tokens.len() {
        if tokens.is_punct(j, ";") {
            return Some(false);
        }
        if tokens.is_open(j, b'{') || (tokens.is_punct(j, "=") && tokens.is_punct(j + 1, ">")) {
            return Some(true);
        }
        if tokens.kind(j) == Some(TokenKind::Close) || tokens.is_punct(j, "=") {
            return None;
        }
        if tokens.kind(j) == Some(TokenKind::Open) {
            j = tokens.partner(j)?;
        }
        j += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lex::tests::random_text;

    /// `(role, name, symbol, visibility)` of every item.
    fn items(source: &str) -> Vec<(Role, String, Option<String>, Visibility)> {
        scan(Path::new("/A.cs"), source)
            .items
            .into_iter()
            .map(|item| (item.role, item.name, item.symbol, item.visibility))
            .collect()
    }

    fn import(
        name: &str,
        symbol: &str,
        visibility: Visibility,
    ) -> (Role, String, Option<String>, Visibility) {
        (
            Role::Import,
            name.to_string(),
            Some(symbol.to_string()),
            visibility,
        )
    }

    use Visibility::{Private, Public};

    #[test]
    fn finds_dll_and_library_imports() {
        let source = r#"
using System.Runtime.InteropServices;
namespace N;

internal static partial class NativeMethods
{
    [DllImport("lib", CallingConvention = CallingConvention.Cdecl)]
    public static extern IntPtr core_Mat_new1();

    [DllImport(Lib, EntryPoint = "real_name", CharSet = CharSet.Ansi), SuppressUnmanagedCodeSecurity]
    [return: MarshalAs(UnmanagedType.U1)]
    internal static extern bool Renamed([MarshalAs(UnmanagedType.LPStr)] string s, int[] a);

    [LibraryImport(Libraries.SystemNative, EntryPoint = "SystemNative_Read", SetLastError = true)]
    internal static unsafe partial int Read(SafeHandle fd, byte* buffer, int count);

    [System.Runtime.InteropServices.DllImportAttribute("lib")]
    static extern void @private(delegate* unmanaged[Cdecl]<int, void> callback);

    [method: global::System.Runtime.InteropServices.DllImport("lib", EntryPoint = @"verbatim")]
    private static extern (int, int) Tuple();

    [DllImport("lib", EntryPoint = """raw""")] protected static extern void Raw();
    [DllImport("lib", EntryPoint = nameof(Named))] public static extern void NameOf();
}
"#;
        assert_eq!(
            items(source),
            vec![
                import("core_Mat_new1", "core_Mat_new1", Public),
                import("Renamed", "real_name", Public),
                import("Read", "SystemNative_Read", Public),
                import("private", "private", Private),
                import("Tuple", "verbatim", Private),
                import("Raw", "raw", Public),
                import("NameOf", "Named", Public),
            ]
        );
        let scanned = scan(Path::new("/A.cs"), source);
        assert_eq!(scanned.package.as_deref(), Some(""));
        let first = &scanned.items[0];
        assert_eq!(&source[first.name_span.clone()], "core_Mat_new1");
        assert_eq!(
            first.annotations,
            vec![Annotation {
                name: "DllImport".to_string(),
                argument: None,
                named: vec![(
                    "CallingConvention".to_string(),
                    "CallingConvention.Cdecl".to_string()
                )],
            }]
        );
        let verbatim = &scanned.items[3];
        assert_eq!(&source[verbatim.name_span.clone()], "private");
        assert_eq!(verbatim.annotations[0].argument.as_deref(), Some("lib"));
    }

    #[test]
    fn finds_exports_with_an_entry_point() {
        let source = r#"
public static class Exports
{
    [UnmanagedCallersOnly(EntryPoint = "add")]
    public static int Add(int a, int b) => a + b;

    [UnmanagedCallersOnly(EntryPoint = "Java_p_C_m", CallConvs = new[] { typeof(CallConvCdecl) })]
    static void Jni(IntPtr env, IntPtr cls) { }

    [UnmanagedCallersOnly]
    static void NotExported() { }

    [UnmanagedCallersOnly(EntryPoint = Names.Constant)]
    public static void Unknown() { }
}
"#;
        assert_eq!(
            items(source),
            vec![
                (
                    Role::Export,
                    "Add".to_string(),
                    Some("add".to_string()),
                    Public
                ),
                (
                    Role::Export,
                    "Jni".to_string(),
                    Some("Java_p_C_m".to_string()),
                    Private
                ),
                (Role::Export, "Unknown".to_string(), None, Public),
            ]
        );
    }

    #[test]
    fn ignores_other_declarations_and_attribute_lookalikes() {
        let source = r#"
// [DllImport("lib")] static extern void InComment();
/* [DllImport("lib")] static extern void InBlock(); */
class C
{
    const string S = "[DllImport(\"lib\")] static extern void InString();";
    string T = $"{x}[DllImport(\"lib\")] static extern void InInterpolation();";
    [DllImport("lib")]
    static extern int Field;
    [DllImport("lib")]
    static void HasBody() { }
    [UnmanagedCallersOnly(EntryPoint = "e")]
    static extern void ExportWithoutBody();
    [MethodImpl(MethodImplOptions.InternalCall)]
    static extern void InternalCall();
    [Obsolete] [DllImport("lib")] class NotAMethod { }
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    delegate void Callback(int x);
    void M()
    {
        var a = arr[0];
        var d = new Dictionary<string, int> { ["DllImport"] = 1 };
        Call(x => x[0]);
    }
}
"#;
        assert!(items(source).is_empty(), "{:?}", items(source));
    }

    #[test]
    fn directives_between_attributes_and_declarations_are_skipped() {
        let source = r#"
class C
{
#if NET7_0_OR_GREATER
    [LibraryImport("lib", EntryPoint = "f")]
    internal static partial int F();
#else
    [DllImport("lib", EntryPoint = "f")]
#if WINDOWS
    [SuppressGCTransition]
#endif
    internal static extern int F();
#endif
    // A brace in an unbalanced branch does not hide the next declaration.
#if A
    void G() {
#else
    void G() {
#endif
    }
    [DllImport("lib")] static extern void After();
}
"#;
        assert_eq!(
            items(source),
            vec![
                import("F", "f", Public),
                import("F", "f", Public),
                import("After", "After", Private),
            ]
        );
    }

    #[test]
    fn finds_local_functions_and_nested_types() {
        let source = r#"
class Outer
{
    class Inner
    {
        [DllImport("lib")] public static extern void InInner();
    }
    void M()
    {
        Local();
        [DllImport("lib")] static extern void Local();
    }
}
"#;
        assert_eq!(
            items(source),
            vec![
                import("InInner", "InInner", Public),
                import("Local", "Local", Private),
            ]
        );
    }

    #[test]
    fn records_enclosing_types() {
        let source = r#"
static partial class Interop
{
    internal static partial class Sys<T> where T : class
    {
        [DllImport("lib")] internal static extern void Read();
    }
    record R(int X);
    record struct S { [DllImport("lib")] public static extern void InStruct(); }
    [DllImport("lib")] internal static extern void InInterop();
}
[DllImport("lib")] static extern void TopLevel();
"#;
        let containers: Vec<(String, Vec<(String, ContainerKind)>)> =
            scan(Path::new("/A.cs"), source)
                .items
                .into_iter()
                .map(|item| {
                    let containers = item
                        .containers
                        .into_iter()
                        .map(|container| (container.name, container.kind))
                        .collect();
                    (item.name, containers)
                })
                .collect();
        let class = |name: &str| (name.to_string(), ContainerKind::Class);
        assert_eq!(
            containers,
            vec![
                ("Read".to_string(), vec![class("Interop"), class("Sys")]),
                (
                    "InStruct".to_string(),
                    vec![class("Interop"), ("S".to_string(), ContainerKind::Record)]
                ),
                ("InInterop".to_string(), vec![class("Interop")]),
                ("TopLevel".to_string(), vec![]),
            ]
        );
    }

    #[test]
    fn entry_points_given_by_constants_of_the_file() {
        let source = r#"
class Native
{
    const string Prefix = "lib_";
    [DllImport("lib", EntryPoint = Prefix + "open")] static extern int Open();
    [DllImport("lib", EntryPoint = Names.Close)] static extern int Close();
    [UnmanagedCallersOnly(EntryPoint = $"{Prefix}{nameof(Exported)}")] static void Exported() { }
    class Names { public const string Close = Prefix + nameof(Close); }
    [DllImport("lib", EntryPoint = Other.Name)] static extern int Elsewhere();
}
"#;
        let symbols: Vec<Option<String>> = scan(Path::new("/A.cs"), source)
            .items
            .into_iter()
            .map(|item| item.symbol)
            .collect();
        assert_eq!(
            symbols,
            vec![
                Some("lib_open".to_string()),
                Some("lib_Close".to_string()),
                Some("lib_Exported".to_string()),
                None,
            ]
        );
    }

    #[test]
    fn entry_points_with_escapes_are_unknown() {
        assert_eq!(string_value(r#""a""#), Some("a"));
        assert_eq!(string_value(r#""a\x""#), None);
        assert_eq!(string_value(r#"@"a\x""#), Some(r"a\x"));
        assert_eq!(string_value(r#"@"a""b""#), None);
        assert_eq!(string_value(r#""""a""""#), Some("a"));
        assert_eq!(string_value(r#""""a"#), None);
        assert_eq!(string_value(r#"$"a""#), None);
        let source = "[DllImport(\"lib\", EntryPoint = \"a\\u0062\")] static extern void F();";
        assert_eq!(
            items(source),
            vec![(Role::Import, "F".to_string(), None, Private)]
        );
    }

    #[test]
    fn random_input_does_not_panic() {
        for seed in 0..200 {
            let text = random_text(seed, 400);
            let _ = scan(Path::new("/A.cs"), &text);
        }
        for text in [
            "[",
            "[DllImport",
            "[DllImport(",
            "[DllImport] static extern void",
            "[DllImport] static extern void F(",
            "[DllImport] static extern void F()",
            "[DllImport(EntryPoint =)] static extern void F();",
            "[DllImport(EntryPoint = nameof(",
            "[method:] F();",
            "[UnmanagedCallersOnly(EntryPoint = \"x\")] void F() =",
        ] {
            let _ = scan(Path::new("/A.cs"), text);
        }
    }
}
