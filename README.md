# OnethyCode (100% Pure Rust)

Independent pure-Rust rewrite of the OnethyCode platform — **zero Node/Bun**, **zero Electron**, and **zero legacy third-party runtime dependencies**.

## Architecture

- `crates/onethy-protocol` — Shared domain models, SSE events, provider/MCP/config schemas.
- `crates/onethy-storage` — Pure-Rust ACID storage (`redb`), Global Memory Bank (`%APPDATA%\onethycode\memory`), and `config.toml`.
- `crates/onethy-tools` — Workspace tools (`read_file`, `write_file`, `edit_file`, `list_dir`, `glob`, `grep`, `shell`, `git_status`, `git_diff`, `memory_*`) with `Autopilot` / `Interactive` permission guard.
- `crates/onethy-providers` — Streaming SSE clients for OpenAI-compatible endpoints, Anthropic, and Google Gemini using Windows SChannel (`native-tls`).
- `crates/onethy-core` — Session engine, multi-step agent loop, and stdio MCP client.
- `crates/onethy-server` — Native `axum` + `tokio` HTTP/SSE server with embedded Web UI.
- `crates/onethy-tui` — Terminal UI built with `ratatui` + `crossterm`.
- `crates/onethy-cli` — Standalone `onethy.exe` CLI binary.
- `crates/onethy-desktop` — Tauri v2 Desktop shell scaffold (native Windows WebView2, zero Electron).

## Commands

```powershell
# Run tests, clippy, and build release binary (works immediately with x86_64-pc-windows-gnu)
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --release -p onethy-cli

# Run CLI / TUI / HTTP Server
.\target\release\onethy.exe
.\target\release\onethy.exe doctor
.\target\release\onethy.exe serve --port 4096
```

## Tauri v2 Desktop (`onethy-desktop`)

`onethy-desktop` uses native WebView2 (`tauri = "2"`). Compiling Windows resource files (`tauri-build`) requires Microsoft Visual Studio C++ Build Tools (`Desktop development with C++`) and `rustup default stable-x86_64-pc-windows-msvc`:

```powershell
winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
rustup toolchain install stable-x86_64-pc-windows-msvc
rustup default stable-x86_64-pc-windows-msvc
cargo build --release --manifest-path crates\onethy-desktop\Cargo.toml
```
