# Surrealdb embedded library in Rust for Golang — Project Instructions

This is a shared and static library of surrealdb embedding features build in rust for Golang library

## 🛠️ Work Methodology

### Essential First Steps

1. **Check Serena onboarding**: Use `mcp_serena_check_onboarding_performed`
2. **Read memories**: Use `mcp_serena_list_memories` and read relevant ones for context
3. **Search knowledge base**: Use remembrances tools for recovering related information for the task and before context
4. **Check the plan**: Review `.serena/memories/plan.md` for current tasks

### Development Workflow

- Use always english as language for all code, comments, and documentation although the user may write in other languages
- **Knowledge storage**: Save findings using remembrances tools for future reference

### External Research

- Use web search (google/perplexity/brave) for additional information when needed
- Use Context7 for API documentation and library usage patterns

### Structure of the project

- The folder `surrealdb_embedded_rs` contains the Rust code for the surrealdb embedded library, must to implement the same surrealdb golang library features only for embedding surrealdb on golang projects without external surrealdb server dependencies.

### Layout

- `surrealdb_embedded_rs/src/lib.rs`: the C ABI (all `surreal_*` exports). `build.rs` generates
  `include/surrealdb_embedded_rs.h` with cbindgen and exposes the embedded `surrealdb` crate
  version as `SURREALDB_CRATE_VERSION`.
- `surrealdb.go`: the cgo wrapper. Its C declarations are written by hand: keep them in sync
  with `lib.rs`.
- `storage4_test.go`, `surrealdb4_test.go`, `backend_test.go`: main tests.
- `tools/fixture3x/`: separate Go module that writes SurrealDB 3.x stores; it must be built
  against a 3.x checkout (`make fixtures-3x`), never against this one.

### Commands

- `make build-rust` (or `cd surrealdb_embedded_rs && cargo build --release`): stable toolchain,
  pinned by `rust-toolchain.toml` (nightly 1.101 cannot build SurrealDB 4.0.1).
- `go test ./` with `LD_LIBRARY_PATH=surrealdb_embedded_rs/target/release`.
- `make fixtures-3x SURREALDB_3X_DIR=<3.x checkout>` then `make test-3x`.

### Conventions and what not to touch

- SurrealDB 4 line (`surrealdb` 4.0.x), engines `kv-mem` and `kv-surrealkv` only.
- Never remove or change the signature of an exported `surreal_*` symbol: remembrances-mcp binds
  them with purego `RegisterLibFunc`, which panics on a missing symbol. Add new symbols instead.
- The error prefixes `UNSUPPORTED_STORAGE_ROCKSDB:` and `OUTDATED_STORAGE_3X:` and the codes
  `-10`/`-11` are a contract with remembrances-mcp.
- Never open a user store to "check" it: SurrealKV migrates RocksDB and v0.x directories on open.
  The pre-open checks in `check_store` exist for that reason.
- Do not commit built libraries (`*.so`, `*.a`) or test stores. Test stores live in temp dirs.
- The checkout at `/www/MCP/Remembrances/surrealdb-embedded` stays on the 3.x revision while
  remembrances-mcp builds its 3.x release from it; SurrealDB 4 work happens in a worktree on
  `feat/surrealdb-4`.
