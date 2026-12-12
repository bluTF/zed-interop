//! Core types shared by the language frontends, the linkers and the index.
//!
//! Frontends (`lang/`) turn a source file into [`Item`]s with byte spans; linkers (`link/`)
//! derive [`LinkKey`]s from an item and the facts of its file. Two items are linked iff they have
//! opposite [`Role`]s and share a key (same space and name).

use std::path::Path;

/// Byte offsets into a source text.
pub(crate) type Span = std::ops::Range<usize>;

/// Which side of a language boundary an item is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Role {
    /// Declared here, implemented in another language (for example a method without a body
    /// whose implementation the runtime or linker looks up by name).
    Import,
    /// Implemented here, usable from another language (for example a function definition with
    /// a linker-visible symbol).
    Export,
}

impl Role {
    pub(crate) fn opposite(self) -> Self {
        match self {
            Self::Import => Self::Export,
            Self::Export => Self::Import,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Visibility {
    Public,
    Private,
    /// A C helper and its uses confined to one translation unit.
    FileLocal,
    /// A static inline definition available through an explicit include.
    Header,
}

/// What a language's declarations compile to; linkers dispatch on this, never on a language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Abi {
    /// Symbols in the C linker namespace.
    C,
    /// Members of JVM classes.
    Jvm,
}

/// An annotation as written: simple name (last segment of a qualified name) and, if the argument
/// list is exactly one string literal, that literal's raw contents (escapes not processed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Annotation {
    pub(crate) name: String,
    pub(crate) argument: Option<String>,
    /// Named arguments (`Name = value`, as C# attributes have) with the value's tokens as
    /// written, without whitespace (`CharSet = CharSet.Unicode` is `("CharSet",
    /// "CharSet.Unicode")`). Recorded only by frontends whose connections read them.
    pub(crate) named: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContainerKind {
    Class,
    Interface,
    Enum,
    Record,
    Object,
    Companion,
}

/// An enclosing type declaration; for a companion object `name` is its name or "Companion".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Container {
    pub(crate) name: String,
    pub(crate) kind: ContainerKind,
}

/// A cross-language item found by a language frontend, before key derivation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) role: Role,
    /// The name as written (used for resolution under the cursor and caller search).
    pub(crate) name: String,
    pub(crate) name_span: Span,
    pub(crate) visibility: Visibility,
    /// Annotations attached to the declaration.
    pub(crate) annotations: Vec<Annotation>,
    /// Enclosing type declarations, outermost first (empty = top level).
    pub(crate) containers: Vec<Container>,
    /// The C-level symbol this item defines (exports) or refers to (imports), if any.
    pub(crate) symbol: Option<String>,
    /// Spans of the contents of string literals in the declaration's annotations or
    /// attributes (`@ExternalSymbolName("s")`, `EntryPoint = "s"`, `export_name = "s"`). Those
    /// that spell one of the item's link keys stand for the item under the cursor.
    pub(crate) string_spans: Vec<Span>,
}

/// Everything a frontend extracts from one file.
#[derive(Debug, Default)]
pub(crate) struct ScannedFile {
    /// Package or namespace for languages resolved by `NameScope::Package`: `Some("")` for a
    /// file without a package clause, `None` for languages without packages.
    pub(crate) package: Option<String>,
    /// Qualified names and body spans of partial types that share private members across files.
    pub(crate) partial_types: Vec<(String, Span)>,
    /// Direct C includes in a cgo preamble.
    pub(crate) includes: Vec<std::path::PathBuf>,
    /// File-level annotations.
    pub(crate) file_annotations: Vec<Annotation>,
    /// Items in source order (by `name_span.start`).
    pub(crate) items: Vec<Item>,
}

/// Context handed to linkers together with an item.
pub(crate) struct FileFacts<'a> {
    pub(crate) path: &'a Path,
    pub(crate) abi: Abi,
    pub(crate) package: Option<&'a str>,
    pub(crate) file_annotations: &'a [Annotation],
    pub(crate) has_includes: bool,
}

/// A namespace in which link keys are compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum KeySpace {
    /// Source-level C identifier with C linkage (not the object-file symbol).
    CSymbol,
    /// A C name scoped to the endpoint’s source file.
    LocalC,
    /// C header helpers, scoped by the importing file’s include paths.
    HeaderC,
    /// JNI short name (`Java_<class>_<method>`) as looked up by the JVM; exports also provide the
    /// short prefix of an overloaded long name (`…__<signature>`).
    JniName,
}

/// Index into `link::CONNECTIONS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ConnectionId(pub(crate) u8);

/// A link key. Two endpoints are linked iff they have opposite roles and share (space, name).
/// `via` is only used for reporting.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LinkKey {
    pub(crate) space: KeySpace,
    pub(crate) name: String,
    pub(crate) via: ConnectionId,
}

/// Index into `lang::LANGUAGES`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct LanguageId(pub(crate) u8);

/// Interned file path id (stable for the lifetime of an `Index`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct FileId(pub(crate) u32);

/// An endpoint: item `index` of file `file` (one endpoint list per file, so ids are unambiguous).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct EndpointId {
    pub(crate) file: FileId,
    pub(crate) index: u32,
}

/// An indexed item: what the index keeps after key derivation.
#[derive(Debug)]
pub(crate) struct Endpoint {
    pub(crate) role: Role,
    pub(crate) name: String,
    pub(crate) name_range: lsp_types::Range,
    pub(crate) visibility: Visibility,
    /// Name of the innermost enclosing type declaration, if any (see `Language::find_calls`).
    pub(crate) container: Option<String>,
    pub(crate) keys: Vec<LinkKey>,
    /// Ranges of string literals in the declaration that spell one of `keys` (from
    /// `Item::string_spans`): a cursor there resolves to this endpoint.
    pub(crate) key_ranges: Vec<lsp_types::Range>,
}
