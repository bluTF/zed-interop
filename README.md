# Zed Interop

A [Zed](https://zed.dev) extension for navigating between declarations and their implementations
in other languages, in both directions.

It supports JNI (Java/Kotlin), Kotlin/Native `@ExternalSymbolName` and C# P/Invoke, with
implementations in C/C++ or Rust.

## Install

The extension is not published in the Extension Gallery. To install it from this repository:

1. Build the `interop-ls` language server and put it on your `PATH`:

   ```sh
   cargo install --path server
   ```

   If `~/.cargo/bin` is not on your `PATH`, set the binary path instead (see
   [Configuration](#configuration)).

2. In Zed, run `zed: install dev extension` from the command palette and select this directory.
   Zed builds the extension itself, which requires Rust installed through `rustup`.

## Usage

The extension adds the `interop-ls` language server to C, C++, Java, Kotlin, Rust and C# files
(C# needs Zed's C# extension). Zed merges its answers with those of the other language servers, so
the usual commands show cross-language results:

| From                  | On                                           | Go to Definition / Find All References          |
| --------------------- | -------------------------------------------- | ----------------------------------------------- |
| Java, Kotlin          | `native` method or `external fun`, or a call | C/C++ or Rust implementations                   |
| C#                    | P/Invoke declaration or call                 | C/C++ or Rust implementations                   |
| C/C++, Rust           | `Java_...` function                            | Java/Kotlin declaration (and callers)           |
| C/C++, Rust           | Function named by `@ExternalSymbolName`      | Kotlin declaration (and callers)                |
| C/C++, Rust           | Function named by a P/Invoke entry point     | C# declaration (and callers)                    |
| C#                    | `[UnmanagedCallersOnly]` export              | Java/Kotlin/C# declarations (and callers)       |

The workspace is indexed when the server starts (skipping files ignored by `.gitignore`) and kept
up to date as you edit. Matching is textual, so no build is needed.

### How Declarations Are Matched

- **JNI**: the JVM name `Java_<package>_<class>_<method>` (with the JNI escapes and the optional
  `__<signature>` overload suffix) is computed for each `native`/`external` declaration, including
  Kotlin file classes (`Foo.kt` becomes `FooKt`), nested classes, objects, companions, `@JvmStatic`
  and `@JvmName`.
- **Kotlin/Native and Kotlin/Wasm**: `@ExternalSymbolName("symbol")` names the C function exactly.
- **C/C++**: only functions with C linkage count: not members, `static`, templates, or in a
  namespace unless `extern "C"`. For a macro that defines functions named like
  `vector_##T##_new`, navigation goes to the argument in a direct invocation in the same file.
  From that argument you can jump back to all declarations it implements.
- **Rust**: functions with `#[no_mangle]` or `#[export_name = "symbol"]`.
- **C#**: `[DllImport]`/`[LibraryImport]` bind to their `EntryPoint` (a literal, `nameof` or a
  constant of the same file) or the method name; `[DllImport]` also tries the Windows `A`/`W`
  suffix. `[UnmanagedCallersOnly(EntryPoint = "symbol")]` exports `symbol`.

Placing the cursor on a symbol string (`@ExternalSymbolName("...")`, `EntryPoint = "..."`,
`export_name = "..."`) also navigates.

### Limitations

- Not resolved: `RegisterNatives`, the Foreign Function & Memory API, `NativeLibrary.GetExport`,
  function pointers, and constants from other files. Macro support is limited to pasting one
  identifier between a fixed prefix and suffix in C/C++. Includes and nested macros aren't expanded.
- Callers are searched by name: Java/Kotlin in the same package, C# in the declaring file, other parts
  of a partial type, and calls qualified with the declaring type (`NativeMethods.f(...)`).
- C/C++ is only the implementing side: a C call to a function exported from C# or Rust does not
  navigate.

## Configuration

To use a `interop-ls` binary that is not on your `PATH`, or to pass extra arguments, add the
following to your `settings.json`:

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

To turn the server off for a language, exclude it from that language's servers:

```jsonc
"languages": {
  "Java": {
    "language_servers": ["!interop-ls", "..."]
  }
}
```

## Checking a Project

`interop-ls check [DIR]` indexes a directory and reports how many declarations were linked,
listing those without a counterpart. Only what the project uses is reported: lines of a kind of
link no declaration in the project uses (such as P/Invoke in a JVM project), and ratios with
nothing to count, are omitted.

```console
$ interop-ls check ~/source/skiko
Indexed 271 C/C++, 1 Java and 663 Kotlin files in 10ms.

JVM native declarations with an implementation: 1220/1245 (98.0%)
  @ExternalSymbolName targets found: 1041/1047 (99.4%)
JNI functions (Java_*) with a declaration: 1185/1186 (99.9%)
Implementations linked via @ExternalSymbolName: 1044
```

"Implementations linked via ..." counts the functions (in any language) that implement at least one
declaration of that kind.

Unmatched entries are either implemented elsewhere (for example JavaScript interop functions or
system libraries), generated by macros, or dead code.

## Benchmarks

Time for `interop-ls check` to index the largest project tested for each language, which is also
roughly how long the server takes to start answering in that project. Measured with
[hyperfine](https://github.com/sharkdp/hyperfine) (mean of 10 runs, files in the page cache) on an
AMD Ryzen 7 9800X3D (8 cores, 16 threads):

| Language | Project | Files indexed | Time | Peak memory |
| -------- | ------- | ------------- | ---- | ----------- |
| Java, C/C++ | [OpenJDK](https://github.com/openjdk/jdk) | 53,545 Java, 8,313 C/C++ | 301 ms | 90 MiB |
| C# | [dotnet/runtime](https://github.com/dotnet/runtime) | 33,270 C#, 5,167 C/C++ | 306 ms | 258 MiB |
| Kotlin | [LWJGL 3](https://github.com/LWJGL/lwjgl3) | 2,054 Kotlin, 6,914 Java, 827 C/C++ | 63 ms | 31 MiB |
| Rust | [libsignal](https://github.com/signalapp/libsignal) | 616 Rust, 344 Java, 126 Kotlin | 9 ms | 9 MiB |

## TODO

- **Call hierarchy across languages**: blocked on Zed (see
  [docs/development.md](docs/development.md#call-hierarchy)). Until then, use Find All References
  on the C/C++ function to reach the JVM caller, then Show Incoming Calls there.

## Development

See [docs/development.md](docs/development.md) for building, testing, the architecture and how
to add a language or a connection.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
