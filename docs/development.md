# Development

To develop this extension, see the [Developing Extensions](https://zed.dev/docs/extensions/developing-extensions)
section of the Zed docs.

The language server lives in [`server/`](../server). Its tests are unit tests, golden tests that run
`interop-ls check` and `interop-ls dump` on the fixture workspace in
[`server/tests/fixtures/workspace/`](../server/tests/fixtures/workspace), and an end-to-end test that
talks LSP to the binary:

```sh
cargo test --workspace
```

After a deliberate change to the output, rewrite the expected files
(`server/tests/fixtures/workspace.*.txt`) and review the diff; the run that rewrites them fails:

```sh
INTEROP_BLESS=1 cargo test -p interop-ls --test check
```

`interop-ls dump [DIR]` lists every declaration and implementation found in a directory with its
link keys and number of links. Comparing its output before and after a change on a real project
shows exactly what a change to a language or connection does.

## Architecture

- **Endpoints and link keys.** Each file is scanned into items: *imports* (declarations that are
  implemented elsewhere, such as Kotlin `external` functions and Java `native` methods) and
  *exports* (implementations, such as C/C++ function definitions). Connections derive *link keys*
  (a key space and a name) for every item, and an import and an export are linked if and only if
  they share a key. Requests are always answered with endpoints of the opposite role.
- **Language registry** ([`lang.rs`](../server/src/lang.rs)): `LANGUAGES` lists each language's
  name, Zed languages, file extensions, ABI, how a name under the cursor is resolved
  (`NameScope`), its scanner and its optional caller search (which receives the declaring type
  of the endpoint when it searches another file, for languages whose calls name it). Everything language-specific lives in
  `server/src/lang/`. The file watcher glob is derived from the registry, and a unit test checks
  that `extension.toml` lists the same Zed languages.
- **Connections** ([`link.rs`](../server/src/link.rs)): `CONNECTIONS` lists the kinds of links: C
  symbols, JNI names (`Java_...`, computed from packages, classes and annotations),
  `@ExternalSymbolName` and P/Invoke. A connection derives keys from an item and the facts of its
  file and contributes its lines (`Stat`) to the `check` report, which are printed only for
  projects in which some endpoint holds a key via it.
- **Frontends**: each language has a hand-written lexer on the shared tokens of
  [`lex.rs`](../server/src/lex.rs) and a recognizer that walks the tokens to find imports and exports
  with their containers, annotations and visibility. Brackets are matched with recovery, so an
  unbalanced `#if` branch does not hide the rest of a file. No parser libraries are used.
- **Index and queries** ([`index.rs`](../server/src/index.rs), [`query.rs`](../server/src/query.rs)):
  the index holds the endpoints of every file and a map from link keys to endpoints, which is
  updated per file on every change. Files are walked, read and scanned on worker threads and
  inserted in path order, so results do not depend on thread timing. The query
  engine resolves the name under the cursor (found by the language's `name_at` on its own tokens,
  or a string literal that spells a link key) to endpoints (or, for global symbols, directly to
  keys) and returns their counterparts; references also include the callers of JVM and C#
  declarations, which are searched on demand, in parallel, reading each file once per request.
  [`server.rs`](../server/src/server.rs) only translates LSP messages.
- **`check` and `dump`** ([`check.rs`](../server/src/check.rs)) are generic over both registries.

## How to Add a Language

1. Create `server/src/lang/<name>.rs` with a lexer on `lex::Cursor` and `lex::Builder`, a
   recognizer (`scan`, returning the file's items), `name_at` (the name under the cursor) and
   optionally `find_calls`, and a `LANGUAGE: Language` constant.
2. In `server/src/lang.rs`, add `mod <name>;` and append the language to `LANGUAGES`.
3. Add its Zed language names to `languages` in `extension.toml`.
4. Add fixture files, re-bless the golden files and review the diff; check a real project with
   `interop-ls dump`.
5. Update the supported languages and the usage table in the [README](../README.md).

## How to Add a Connection

1. Create `server/src/link/<name>.rs` with a `CONNECTION: Connection`: the rules that derive keys
   from an item and the facts of its file, and its `check` report lines (`Stat`).
2. In `server/src/link.rs`, add `mod <name>;` and append the connection to `CONNECTIONS`.
3. Reuse a `KeySpace` if its names denote the same thing (for example `CSymbol` for linker
   symbols), or add a variant in `server/src/model.rs`.
4. Add unit tests and fixture files, re-bless the golden files and review the diff.
5. Describe the connection in the [README](../README.md).

## Call Hierarchy

"Show Incoming Calls" on a `Java_...` function should list its Java/Kotlin callers, but this is
blocked on Zed: the call hierarchy view only uses the first item returned by any language server
for the symbol (`crates/call_hierarchy`), and incoming and outgoing calls go only to the server
that produced that item (`LspStore::incoming_calls`). Answering here would therefore race clangd,
take over its outgoing calls, and make deeper levels depend on this server's text search instead
of Kotlin LSP or JDT LS. This can be added once Zed merges call hierarchy results from several
servers.
