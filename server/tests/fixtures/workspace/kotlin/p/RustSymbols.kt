package p

@ExternalSymbolName("rust_sym")
external fun rustSym(): Int

@ExternalSymbolName("renamed_sym")
external fun renamed()

// Not exported by the Rust code (no #[no_mangle]): stays unmatched.
@ExternalSymbolName("not_exported")
external fun notExported()
