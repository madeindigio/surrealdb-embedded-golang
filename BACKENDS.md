# SurrealDB Embedded - Storage Backends

The library embeds SurrealDB 4 (`surrealdb` crate 4.0.1) with two storage
engines: in-memory and SurrealKV. SurrealDB 4 removed the RocksDB engine.

## URLs

| URL | Engine | Notes |
|-----|--------|-------|
| `memory`, `memory://`, `mem://` | Memory | Data is lost when the instance is closed |
| `surrealkv://PATH`, `surrealkv:PATH` | SurrealKV | Persistent |
| `PATH` (no scheme) | SurrealKV | Persistent |
| `file://PATH`, `rocksdb://PATH` | SurrealKV | Kept so existing callers keep working |

A leading `~` in the path is expanded to the home directory by the Go wrapper.
Any other scheme (for example `ws://`) fails with `ErrInitFailed`.

## Stores written by older releases

Before a path is opened, the library looks at what it holds. This check
matters because SurrealKV 1.x migrates RocksDB and SurrealKV v0.x directories
in place as soon as it opens them; the check refuses them first, so a refused
store is never modified.

| The path holds | Default result | With `ExperimentalUpgradeFrom3x` |
|----------------|----------------|----------------------------------|
| A RocksDB store (`CURRENT` names an existing `MANIFEST-*`) | `ErrRocksDBStore`, code `-10`, message prefix `UNSUPPORTED_STORAGE_ROCKSDB:` | Same: refused |
| A SurrealKV store written by SurrealDB 3.x or earlier | `ErrOutdatedStorage3x`, code `-11`, message prefix `OUTDATED_STORAGE_3X:` | Upgraded in place (one way) |
| A SurrealDB 4 store, or nothing | Opened | Opened |

To move a RocksDB store to SurrealDB 4, export it with a SurrealDB 3.x binary
and import it into a SurrealKV store (remembrances-mcp: `migrate-v4`).

The in-place upgrade of a 3.x SurrealKV store is experimental in SurrealDB 4.0
and one way: SurrealDB 3.x cannot open the store afterwards. Take a backup
first.

```go
db, err := surrealdb.NewFromURL("surrealkv:///var/data/mydb")
switch {
case errors.Is(err, surrealdb.ErrRocksDBStore):
    // export with 3.x, import into SurrealKV
case errors.Is(err, surrealdb.ErrOutdatedStorage3x):
    // back up, then:
    db, err = surrealdb.NewFromURLWithOptions("surrealkv:///var/data/mydb",
        surrealdb.InitOptions{ExperimentalUpgradeFrom3x: true})
}
```

## Go API

```go
surrealdb.NewFromURL(url)                    // see the URL table
surrealdb.NewFromURLWithOptions(url, opts)   // opts: InitOptions{ExperimentalUpgradeFrom3x}
surrealdb.NewMemory()
surrealdb.NewSurrealKV(path)
surrealdb.New(surrealdb.Config{Backend: surrealdb.SurrealKV, Path: path})
surrealdb.EngineVersion()                    // "4.0.1", no open database needed

// Deprecated, kept for compatibility: open SurrealKV at path.
surrealdb.NewRocksDB(path)
surrealdb.New(surrealdb.Config{Backend: surrealdb.RocksDB, Path: path})
```

## C ABI

The 3.x exports are kept with the same signatures. `surreal_init_rocksdb`
opens SurrealKV at the path (with the same checks) and prints a deprecation
notice to stderr.

New in 4.x:

```c
// Like surreal_init; options is a JSON object or NULL/"":
// {"experimental_upgrade_from_3x": true}
int   surreal_init_with_options(const char* url, const char* options);
// Message of the last failed surreal_init* call, or NULL. Process wide.
// Free with surreal_free_string.
char* surreal_last_error(void);
// {"version":"4.0.1"}; needs no handle. Free with surreal_free_string.
char* surreal_engine_version(void);
```

Error codes: `-1` null pointer, `-2` invalid handle, `-3` init failed,
`-4` query failed, `-5` use failed, `-10` RocksDB store, `-11` store written by
SurrealDB 3.x.

## Testing

```bash
make test                     # all tests; the 3.x fixture tests skip
make fixtures-3x              # write 3.x stores with a 3.x checkout (SURREALDB_3X_DIR)
make test-3x                  # refusal and upgrade tests on copies of those stores
```

`storage4_test.go` covers the URL table, the function families, the RocksDB
check and the 3.x fixtures; `backend_test.go` covers CRUD on each URL form.
