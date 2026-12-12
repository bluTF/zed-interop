# Zed Interop

A [Zed](https://zed.dev) extension for navigating between declarations and their implementations
in other languages, in both directions.

Interop connects Java and Kotlin JNI methods, Kotlin/Native and Kotlin/Wasm
`@ExternalSymbolName` declarations, and C# P/Invoke methods to implementations in C/C++,
Rust, Go, or C#. It also links Go and C/C++ through cgo. It matches symbols in source files
without building your project.

## Install

1. Install stable Rust through `rustup`. From the root of this repository, build and install
   the language server.

   ```sh
   cargo install --locked --path server
   ```

   If `~/.cargo/bin` is missing from your `PATH`, set the binary path in
   [Configuration](#configuration).

2. In Zed, run `zed: install dev extension` from the command palette and select this directory.
   Zed builds the extension. For C# files, also install Zed's C# extension.

To update the server after pulling changes, rerun the install command and restart the
language server in Zed. See the [changelog](CHANGELOG.md) for release notes.

## Usage

**Go to Definition** and **Go to Implementation** follow the link in either direction.
**Find All References** also shows callers of the linked Java, Kotlin, or C# declarations.
Zed merges these results with those from your other language servers.

| Start on | Jump to |
| --- | --- |
| Java `native` method, Kotlin `external fun`, or a call to either | Matching JNI or `@ExternalSymbolName` implementations |
| C# P/Invoke declaration or call | Implementations of the entry point |
| Go `C.name(...)` call | C/C++ definition, preamble helper, or matching export such as a Rust function |
| C/C++ call or prototype of a Go export | Go function marked `//export Name` |
| Go `//export` directive or exported function | C/C++ calls and prototypes, plus linked declarations |
| C/C++ or Rust function, or C# `[UnmanagedCallersOnly]` export | Java, Kotlin, or C# declarations and Go cgo calls that use the exported symbol |
| C/C++ macro argument used to form function names | Declarations for all the functions generated from that argument |

You can also navigate from a symbol string in `@ExternalSymbolName`, `EntryPoint`, or
`export_name`. Caller searches include calls in Kotlin string templates and C# interpolated strings.

Interop indexes the workspace at startup and updates it as you edit. Disk scans and file
watcher updates respect workspace ignore rules. If you open an ignored file, Interop indexes
it until you close it.

### How Declarations Are Matched

- **JNI** uses the short name `Java_<package>_<class>_<method>` with JNI escapes. Interop
  recognizes Kotlin file classes (`Foo.kt` becomes `FooKt`), nested classes, objects,
  companions, `@JvmStatic`, and `@JvmName`. It also matches exports with a `__<signature>`
  suffix by their short name, so you may see multiple overloads.
- **Kotlin/Native and Kotlin/Wasm** use the exact symbol in `@ExternalSymbolName("symbol")`.
- **C/C++** matches function definitions, excluding members, `static` functions, templates,
  and functions in a namespace unless they have C linkage. If a macro defines
  `vector_##T##_new`, navigation to `vector_int_new` lands on `int` in a call such as
  `DEFINE_VECTOR(int)` in the same file.
- **Go** requires `import "C"` in the same file. Each direct `C.name(...)` call is a
  separate import. A matching `//export Name` in the function’s doc comment exports
  its C symbol. Function definitions in the comment immediately above `import "C"`
  are navigation targets too. A `static` wrapper only matches calls in that Go file.
  Other definitions can be reached from another file through the same C symbol.
  For `static inline` helpers, Interop checks headers included directly in the
  preamble. It prefers a header beside the Go file, then tries a unique path
  suffix among matching definitions in the workspace.
  C/C++ calls and prototypes for Go exports are found on demand, so they
  do not contribute to link counts in `dump`.
- **Rust** recognizes `#[no_mangle]` and `#[export_name = "symbol"]`, including their
  `#[unsafe(...)]` forms. It also recognizes functions marked `#[ffi_export]` or
  `#[safer_ffi::ffi_export]`. Navigating from a renamed function uses its exported symbol.
- **C#** uses the `EntryPoint` of `[DllImport]` or `[LibraryImport]`, falling back to the
  method name when omitted. Interop resolves literals, `nameof`, and string constants in
  the same file. For `[DllImport]` without `ExactSpelling = true`, it also tries the Windows
  `A` or `W` suffix according to `CharSet`. `[UnmanagedCallersOnly(EntryPoint = "symbol")]`
  exports `symbol`.

### Limitations

- Interop does not resolve `RegisterNatives`, the Foreign Function & Memory API,
  `NativeLibrary.GetExport`, function pointers, or constants from other files.
- Macro support is limited to direct C/C++ invocations that paste one identifier between
  a fixed prefix and suffix. Interop does not follow transitive includes, evaluate
  build flags, or expand Rust macros that generate functions.
- Caller searches use names. Java and Kotlin searches stay within the package. C# searches
  cover the declaring file, other parts of the same partial type, and qualified calls such as
  `NativeMethods.f(...)`. Private methods stay within their declaring file or partial type.
- Go skips cgo helpers such as `C.CString` and common conversions such as `C.int`
  and `C.bool` because they have no C function definition. It also recognizes simple
  preamble typedefs, including function pointers, and types used in Go variable
  and parameter declarations. Conversions
  involving other types, including types defined only in included headers, can look
  like calls, as can a selector on a local variable named `C`.
- C/C++ calls to C# or Rust exports do not navigate to those exports.
- For [cross-language call hierarchy](docs/development.md#call-hierarchy), use
  **Find All References** on the implementation to reach a caller, then **Show Incoming Calls**
  there.

## Configuration

You can set the path and arguments for `interop-ls` in Zed's `settings.json`.

```jsonc
"lsp": {
  "interop-ls": {
    "binary": {
      "path": "/path/to/interop-ls",
      "arguments": ["--stdio"]
    }
  }
}
```

To turn Interop off for a language, exclude it from that language's servers.

```jsonc
"languages": {
  "Java": {
    "language_servers": ["!interop-ls", "..."]
  }
}
```

## Checking a Project

`interop-ls check [DIR]` reports how many declarations have an implementation and lists
up to 50 unmatched entries per category. It omits categories with nothing to count.
For cgo, each call site counts separately. If a common runtime function such as
`free` has no workspace definition, `check` reports it as likely external and excludes
it from the ratio. This classification uses a list of names. The call stays in
`dump`, and a workspace implementation always takes precedence.

For example, Skiko has both JNI and `@ExternalSymbolName` links.

```console
$ interop-ls check ~/source/skiko
Indexed 271 C/C++, 1 Java and 663 Kotlin files in 9ms.

JVM native declarations with an implementation: 1220/1245 (98.0%)
  @ExternalSymbolName targets found: 1041/1047 (99.4%)
JNI functions (Java_*) with a declaration: 1185/1186 (99.9%)
Implementations linked via @ExternalSymbolName: 1044
```

`Implementations linked via ...` counts distinct implementations. One implementation can
serve several declarations, and a declaration can have several implementations.

Use `interop-ls dump [DIR]` to inspect individual symbols, link keys, and match counts.
Both commands default to the current directory and report an error if they cannot open it.

## Benchmarks

The 0.1.1 baseline covers ten repositories. Each project link points to the revision tested.
The two link columns show how many declarations have at least one match in that checkout.
JVM counts include Kotlin `@ExternalSymbolName` declarations.

| Project | Files indexed | JVM linked | P/Invoke linked | Time | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| [OpenJDK][jdk] | 61,858 | 4,097/4,937 | — | 331.9 ms | 98.6 MiB |
| [dotnet/runtime][runtime] | 38,442 | 5/5 | 5,137/7,169 | 329.4 ms | 246.0 MiB |
| [LWJGL 3][lwjgl3] | 9,795 | 8,178/8,189 | — | 72.8 ms | 34.3 MiB |
| [RocksDB][rocksdb] | 1,763 | 1,562/1,568 | — | 22.2 ms | 18.4 MiB |
| [OpenCvSharp][opencvsharp] | 1,444 | — | 4,711/4,720 | 12.2 ms | 13.2 MiB |
| [Windows Terminal][terminal] | 1,237 | — | 4/125 | 10.0 ms | 10.7 MiB |
| [libsignal][libsignal] | 1,088 | 6/959 | — | 9.4 ms | 9.8 MiB |
| [Skiko][skiko] | 935 | 1,220/1,245 | — | 10.1 ms | 14.1 MiB |
| [Realm .NET][realm-dotnet] | 576 | — | 175/175 | 7.3 ms | 9.9 MiB |
| [SQLite JDBC][sqlite-jdbc] | 112 | 61/61 | — | 3.7 ms | 6.7 MiB |

A low match rate can reflect how a project supplies its implementations. For example,
Windows Terminal imports Windows APIs from system libraries, and libsignal generates
JNI wrappers with Rust procedural macros.

Time and peak resident memory are means over 20 warm-cache runs of the release build on
Linux with an AMD Ryzen 7 9800X3D (8 cores, 16 threads). [hyperfine](https://github.com/sharkdp/hyperfine)
measures the entire `interop-ls check` command, including startup and reporting. The time
printed by `check` covers indexing alone.

```sh
cargo build --locked --release -p interop-ls
hyperfine --shell=none --warmup 2 --runs 20 'target/release/interop-ls check /path/to/project'
```

[jdk]: https://github.com/openjdk/jdk/tree/1998c30d3b3b7a690519292c53442b8258262f8b
[runtime]: https://github.com/dotnet/runtime/tree/74577ce339c34adea97645d46dbc34381e46a76a
[lwjgl3]: https://github.com/LWJGL/lwjgl3/tree/8adda2367a10f0283ba7ac27a2222fcf7fc67212
[rocksdb]: https://github.com/facebook/rocksdb/tree/229494cad22c85176d3398f3f06f04c8b7de20bf
[opencvsharp]: https://github.com/shimat/opencvsharp/tree/81112930eb58b353fd16023ce2717824fc9d4440
[terminal]: https://github.com/microsoft/terminal/tree/5f3c142df103ee6b053012d56c3cc9dd4c0d30ba
[libsignal]: https://github.com/signalapp/libsignal/tree/ed4fb2a9f2d5b531db2bc16ecf047533aad185f1
[skiko]: https://github.com/JetBrains/skiko/tree/5db9b7ed084686b441350210f00792398c4f7685
[realm-dotnet]: https://github.com/realm/realm-dotnet/tree/113c01264fc00f6cedf3c829caa9cfb30b963914
[sqlite-jdbc]: https://github.com/xerial/sqlite-jdbc/tree/5467cef3e1786a011179d564c9e8c32c5d83756c

## Development

See [docs/development.md](docs/development.md) for building, testing, the architecture and how
to add a language or a connection.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
