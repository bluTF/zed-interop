# Repository Guidelines

## Project Structure

This Rust workspace contains the Zed extension in `src/interop.rs` and the
`interop-ls` language server in `server/`. The extension launches the server.
The server matches declarations to implementations through shared link keys.

- Add language scanners under `server/src/lang/`, register them in `lang.rs`,
  and keep the Zed language names in `extension.toml` in sync.
- Add link rules under `server/src/link/` and register them in `link.rs`.
- Keep indexing in `index.rs`, navigation in `query.rs`, and LSP message
  handling in `server.rs`. See [Development](docs/development.md) for examples.

## Build and Local Development

Run commands from the repository root with stable Rust installed through rustup.

- `cargo build -p interop-ls` builds the debug server.
- `cargo run -p interop-ls -- dump server/tests/fixtures/workspace` shows
  declarations, implementations, link keys, and match counts.
- `cargo install --path server` installs the server. Ensure `interop-ls` is on
  your `PATH`, then run `zed: install dev extension` in Zed and select this directory.
- `cargo build --release --target wasm32-wasip2 -p zed_interop` reproduces the
  CI extension build. Install the target with `rustup target add wasm32-wasip2`.

## Coding Style

Follow Rust 2024 and `rustfmt.toml`. Use four-space indentation, `snake_case`
for modules and functions, `UpperCamelCase` for types, and `SCREAMING_SNAKE_CASE`
for constants. Run `cargo fmt --all --check` and
`cargo clippy --workspace --all-targets -- -D warnings` before submitting.

## Testing

Run `cargo test --workspace`. Place Rust unit tests beside the code and name
them after the behavior, such as `extension_toml_lists_every_zed_language`.
Use `server/tests/lsp.rs` for end-to-end navigation tests and
`server/tests/fixtures/workspace/` for cross-language examples.

For intentional changes to `check` or `dump` output, run
`INTEROP_BLESS=1 cargo test -p interop-ls --test check`. Tests that rewrite
golden files fail by design. Review `git diff -- server/tests/fixtures`, then
rerun the suite without `INTEROP_BLESS`.

## Commits and Pull Requests

Use a short imperative subject, such as “Reject invalid check and dump
directories”. In the PR, describe the behavior change, link relevant issues,
and list the checks you ran. Explain any golden file changes. Update
`README.md` when adding a language or connection.
