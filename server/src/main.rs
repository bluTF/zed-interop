//! `interop-ls`: a language server linking declarations to their implementations in other
//! languages, in both directions: Java `native` methods and Kotlin `external` functions (JNI and
//! `@ExternalSymbolName`) and C# P/Invoke declarations to C/C++ and Rust functions, and C#
//! `[UnmanagedCallersOnly]` exports to their declarations.
//!
//! Pipeline: a language frontend (`lang`, on the shared tokens of `lex`) scans each file into
//! items; the connections (`link`) derive link keys from them; the index (`index`) turns items into
//! endpoints (imports and exports) and links those of opposite roles that share a key. The query
//! engine (`query`) answers the LSP requests (`server`); `check` and `dump` report on a directory.

mod check;
mod index;
mod lang;
mod lex;
mod link;
mod model;
mod query;
mod server;
mod text;
mod uri;

use std::env;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: interop-ls [--stdio]   run the language server on stdin/stdout
       interop-ls check [DIR]  report how many declarations in DIR are linked
       interop-ls dump [DIR]   list every item found in DIR with its link keys
       interop-ls --version";

/// The exit status shells report for a process killed by SIGPIPE (128 + 13), as `cat` or
/// `grep` are when their reader exits first.
const BROKEN_PIPE: u8 = 141;

fn main() -> ExitCode {
    return_large_blocks_to_the_system();
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        None | Some("--stdio") => match server::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{}: {error}", env!("CARGO_PKG_NAME"));
                ExitCode::FAILURE
            }
        },
        Some(command @ ("check" | "dump")) => {
            let root = args
                .next()
                .map(PathBuf::from)
                .or_else(|| env::current_dir().ok())
                .unwrap_or_default();
            if let Err(error) = std::fs::read_dir(&root) {
                eprintln!("{}: {}: {error}", env!("CARGO_PKG_NAME"), root.display());
                return ExitCode::FAILURE;
            }
            let mut out = BufWriter::new(io::stdout().lock());
            let written = if command == "check" {
                check::run(&root, &mut out)
            } else {
                check::dump(&root, &mut out)
            };
            match written.and_then(|()| out.flush()) {
                Ok(()) => ExitCode::SUCCESS,
                // The reader went away (`interop-ls dump | head`): stop quietly, with the status
                // of a process killed by SIGPIPE, which Rust programs ignore.
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                    ExitCode::from(BROKEN_PIPE)
                }
                Err(error) => {
                    eprintln!("{}: {error}", env!("CARGO_PKG_NAME"));
                    ExitCode::FAILURE
                }
            }
        }
        Some("--version") => {
            println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(argument) => {
            eprintln!("unknown argument `{argument}`\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Makes glibc's `malloc` return every block of at least 1 MiB to the system when it is freed.
/// By default the threshold grows after the first such block, and the token lists of big files
/// freed after indexing would stay resident in the per-thread heaps.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn return_large_blocks_to_the_system() {
    /// `M_MMAP_THRESHOLD` in glibc's `malloc.h`.
    const M_MMAP_THRESHOLD: i32 = -3;
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    // SAFETY: `mallopt` only changes allocator parameters; it is called before any thread is
    // started.
    unsafe { mallopt(M_MMAP_THRESHOLD, 1 << 20) };
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn return_large_blocks_to_the_system() {}
