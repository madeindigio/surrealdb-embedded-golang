//! C ABI for an embedded SurrealDB instance, used by the Go wrapper.
//!
//! Built on the SurrealDB 4.x Rust SDK (crate `surrealdb` 4.0.x) with the
//! `kv-mem` and `kv-surrealkv` engines; SurrealDB 4 has no RocksDB engine.
//! The 3.x exported C surface is kept; 4.x adds `surreal_init_with_options`,
//! `surreal_last_error` and `surreal_engine_version`.
//!
//! Notes:
//!   - The value type lives in `surrealdb::types` and
//!     `Value::into_json_value()` performs the whole conversion to
//!     `serde_json::Value`. Record ids serialise as `table:id` strings and
//!     datetimes as RFC 3339 strings.
//!   - `Query::bind` takes anything implementing `IntoVariables`; a
//!     `serde_json::Value::Object` is accepted.
//!   - Opening a directory with SurrealKV runs SurrealKV's automatic
//!     migrations of RocksDB and SurrealKV v0.x stores. The init functions
//!     check the directory first, so such stores are refused untouched.

use std::ffi::{CStr, CString};
use std::io::Read;
use std::os::raw::c_char;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::HashMap;
use surrealdb::engine::local::{Db, Mem, SurrealKv};
use surrealdb::opt::Config;
use surrealdb::types::Value;
use surrealdb::Surreal;

// Global database instance storage - unified type
static DB_INSTANCES: OnceLock<Mutex<HashMap<i32, Arc<Surreal<Db>>>>> = OnceLock::new();
static NEXT_HANDLE: Mutex<i32> = Mutex::new(1);

// Global Tokio runtime - must be shared across all operations
static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

// Get or create the global runtime
fn get_runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().unwrap())
}

// Helper to get DB instances map
fn get_db_instances() -> &'static Mutex<HashMap<i32, Arc<Surreal<Db>>>> {
    DB_INSTANCES.get_or_init(|| Mutex::new(HashMap::new()))
}

// Error codes
pub const SURREAL_OK: i32 = 0;
pub const SURREAL_ERR_NULL_PTR: i32 = -1;
pub const SURREAL_ERR_INVALID_HANDLE: i32 = -2;
pub const SURREAL_ERR_INIT_FAILED: i32 = -3;
pub const SURREAL_ERR_QUERY_FAILED: i32 = -4;
pub const SURREAL_ERR_USE_FAILED: i32 = -5;
/// The path holds a RocksDB store (SurrealDB 4 has no RocksDB engine).
pub const SURREAL_ERR_ROCKSDB_STORE: i32 = -10;
/// The store was last written by SurrealDB 3.x and the upgrade is not enabled.
pub const SURREAL_ERR_OUTDATED_3X: i32 = -11;

/// Version of the `surrealdb` crate this library embeds (set by build.rs).
const SURREALDB_VERSION: &str = env!("SURREALDB_CRATE_VERSION");

// Message of the last failed init, for `surreal_last_error`.
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn set_last_error(message: Option<String>) {
    if let Ok(mut last) = LAST_ERROR.lock() {
        *last = message;
    }
}

/// Look up a database handle.
fn get_instance(handle: i32) -> Option<Arc<Surreal<Db>>> {
    let instances = get_db_instances().lock().ok()?;
    instances.get(&handle).cloned()
}

/// Read a C string argument into an owned `String`.
///
/// # Safety
/// `ptr` must be a valid NUL terminated C string or null.
unsafe fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// Move a Rust string into a C string owned by the caller.
/// Interior NUL bytes are stripped so that this never fails.
fn into_c_string(s: String) -> *mut c_char {
    let sanitised = if s.as_bytes().contains(&0) {
        s.replace('\0', "")
    } else {
        s
    };
    match CString::new(sanitised) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Build the JSON error document returned to Go callers.
fn error_json(message: impl std::fmt::Display) -> String {
    JsonValue::Object({
        let mut map = JsonMap::new();
        map.insert("error".to_string(), JsonValue::String(message.to_string()));
        map
    })
    .to_string()
}

/// Pick the error to report from the failed statements of a query: the first
/// one that is not the "not executed due to a failed/cancelled transaction"
/// status every other statement of a failed transaction gets (that one says
/// why it failed, e.g. the THROW), or else the first one.
fn statement_error(errors: HashMap<usize, surrealdb::Error>) -> String {
    let mut errors: Vec<(usize, String)> =
        errors.into_iter().map(|(i, e)| (i, e.to_string())).collect();
    errors.sort_by_key(|(i, _)| *i);
    let cause = errors
        .iter()
        .find(|(_, e)| !e.contains("not executed due to a"))
        .unwrap_or(&errors[0]);
    format!("statement {}: {}", cause.0, cause.1)
}

/// Run a SurrealQL statement with optional variables and return the first
/// statement result as a JSON string.
fn run_query(handle: i32, query: &str, params: Option<JsonMap<String, JsonValue>>) -> *mut c_char {
    let db_instance = match get_instance(handle) {
        Some(db) => db,
        None => return std::ptr::null_mut(),
    };

    let rt = get_runtime();
    let result = rt.block_on(async {
        let mut request = db_instance.query(query);
        if let Some(params) = params {
            if !params.is_empty() {
                request = request.bind(JsonValue::Object(params));
            }
        }
        request.await
    });

    match result {
        Ok(mut response) => {
            // Any failed statement fails the whole call, not only the first
            // one: a THROW inside BEGIN ... COMMIT cancels the transaction
            // and must reach the caller even when statement 0 is a CREATE.
            let errors = response.take_errors();
            if !errors.is_empty() {
                return into_c_string(error_json(statement_error(errors)));
            }
            // `take::<Value>(0)` yields the raw value of the first statement.
            let json = match response.take::<Value>(0) {
                Ok(value) => value.into_json_value().to_string(),
                Err(e) => error_json(e),
            };
            into_c_string(json)
        }
        Err(e) => into_c_string(error_json(e)),
    }
}

/// Error string prefix for a directory that holds a RocksDB store. SurrealDB 4
/// has no RocksDB engine; the only way forward is an export with a 3.x binary
/// and an import into SurrealKV (remembrances-mcp `migrate-v4`).
pub const PREFIX_ROCKSDB: &str = "UNSUPPORTED_STORAGE_ROCKSDB:";
/// Error string prefix for a store last written by SurrealDB 3.x (or earlier)
/// that SurrealDB 4 refuses unless the experimental in-place upgrade is enabled.
pub const PREFIX_OUTDATED_3X: &str = "OUTDATED_STORAGE_3X:";

/// Options accepted by `surreal_init_with_options` as a JSON object.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InitOptions {
    /// Upgrade a store last written by SurrealDB 3.x in place. One way: the
    /// store cannot be opened by 3.x afterwards. Take a backup first.
    #[serde(default)]
    experimental_upgrade_from_3x: bool,
}

/// Where an init URL points.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    Memory,
    SurrealKv(String),
}

/// Error of a failed init: the negative code returned to C and the message
/// kept for `surreal_last_error`.
struct InitError {
    code: i32,
    message: String,
}

impl InitError {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Map an init URL to a target.
///
///   - "memory", "mem://", "mem:"                        -> in-memory
///   - "surrealkv://p", "file://p", "rocksdb://p", "p"   -> SurrealKV at p
///     (the single-colon forms "surrealkv:p", "file:p", "rocksdb:p" too)
///
/// `rocksdb` and `file` are kept so that existing callers keep working; both
/// open SurrealKV because SurrealDB 4 has no RocksDB engine.
fn parse_target(url: &str) -> Result<Target, InitError> {
    if url == "memory" || url == "mem://" || url == "mem:" {
        return Ok(Target::Memory);
    }
    let mut path = url;
    for scheme in ["surrealkv", "file", "rocksdb"] {
        if let Some(rest) = url.strip_prefix(scheme).and_then(|r| r.strip_prefix(':')) {
            path = rest.strip_prefix("//").unwrap_or(rest);
            break;
        }
    }
    if path == url && url.contains("://") {
        return Err(InitError::new(
            SURREAL_ERR_INIT_FAILED,
            format!("unsupported URL scheme in {url:?}: use memory, mem://, surrealkv://PATH or a plain path"),
        ));
    }
    if path.is_empty() {
        return Err(InitError::new(SURREAL_ERR_INIT_FAILED, format!("missing path in {url:?}")));
    }
    Ok(Target::SurrealKv(path.to_string()))
}

/// True when `dir` holds a RocksDB store: `CURRENT` names a `MANIFEST-*` file
/// that exists (the same rule SurrealKV uses before it migrates one).
fn is_rocksdb_store(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("CURRENT"))
        .ok()
        .map(|s| s.trim_end_matches(['\n', '\r']).to_string())
        .filter(|name| name.starts_with("MANIFEST-"))
        .is_some_and(|name| dir.join(name).is_file())
}

/// True when `dir` holds a SurrealKV store in the v0.x on-disk format
/// (manifest format version 1), which every SurrealDB 3.x release wrote.
fn is_surrealkv_v0_store(dir: &Path) -> bool {
    let manifest = dir.join("manifest").join(format!("{:020}.manifest", 0));
    match std::fs::File::open(manifest) {
        Ok(mut f) => {
            let mut version = [0u8; 2];
            f.read_exact(&mut version).is_ok() && u16::from_be_bytes(version) == 1
        }
        Err(_) => false,
    }
}

/// Checks a path before it is opened. Opening runs SurrealKV's automatic
/// migrations, which rewrite RocksDB and SurrealKV v0.x stores, so a store
/// that must be refused is refused here, with nothing read but a few bytes.
fn check_store(path: &str, opts: &InitOptions) -> Result<(), InitError> {
    let dir = Path::new(path);
    if is_rocksdb_store(dir) {
        return Err(InitError::new(
            SURREAL_ERR_ROCKSDB_STORE,
            format!(
                "{PREFIX_ROCKSDB} {path} holds a RocksDB store, which SurrealDB 4 cannot open. \
                 Export it with SurrealDB 3.x and import it into SurrealKV \
                 (remembrances-mcp migrate-v4). The files were not touched"
            ),
        ));
    }
    if !opts.experimental_upgrade_from_3x && is_surrealkv_v0_store(dir) {
        return Err(InitError::new(
            SURREAL_ERR_OUTDATED_3X,
            format!(
                "{PREFIX_OUTDATED_3X} {path} holds a SurrealKV store written by SurrealDB 3.x \
                 or earlier. Migrate it (remembrances-mcp migrate-v4), or take a backup and \
                 open it with experimental_upgrade_from_3x (one way). The files were not touched"
            ),
        ));
    }
    Ok(())
}

/// Turn an error of `Surreal::new` into an init error, recognising SurrealDB's
/// refusal of a store last written by 3.x.
fn open_error(path: &str, e: surrealdb::Error) -> InitError {
    let text = e.to_string();
    if text.contains("SURREAL_EXPERIMENTAL_UPGRADE_FROM_3X") {
        InitError::new(
            SURREAL_ERR_OUTDATED_3X,
            format!("{PREFIX_OUTDATED_3X} {path}: {text}"),
        )
    } else {
        InitError::new(SURREAL_ERR_INIT_FAILED, text)
    }
}

/// Open a database and register it under a new handle.
fn init_with(url: &str, opts: &InitOptions) -> Result<i32, InitError> {
    let target = parse_target(url)?;
    let mut config = Config::new();
    if opts.experimental_upgrade_from_3x {
        config = config.datastore_option("experimental_upgrade_from_3x", true);
    }
    let rt = get_runtime();
    let db = match &target {
        Target::Memory => rt
            .block_on(async { Surreal::new::<Mem>(config).await })
            .map_err(|e| InitError::new(SURREAL_ERR_INIT_FAILED, e.to_string()))?,
        Target::SurrealKv(path) => {
            check_store(path, opts)?;
            rt.block_on(async { Surreal::new::<SurrealKv>((path.as_str(), config)).await })
                .map_err(|e| open_error(path, e))?
        }
    };

    let mut next_handle = NEXT_HANDLE.lock().unwrap();
    let handle = *next_handle;
    *next_handle += 1;
    get_db_instances().lock().unwrap().insert(handle, Arc::new(db));
    Ok(handle)
}

/// Record the outcome of an init call for `surreal_last_error`.
fn finish_init(result: Result<i32, InitError>) -> i32 {
    match result {
        Ok(handle) => {
            set_last_error(None);
            handle
        }
        Err(e) => {
            set_last_error(Some(e.message));
            e.code
        }
    }
}

/// Initialize an embedded SurrealDB instance with the specified URL.
///
///   - "memory", "mem://"                       -> in-memory database
///   - "surrealkv://path", plain "path"         -> SurrealKV
///   - "file://path", "rocksdb://path"          -> SurrealKV (kept for
///     compatibility: SurrealDB 4 has no RocksDB engine)
///
/// A path that holds a RocksDB store fails with SURREAL_ERR_ROCKSDB_STORE, and
/// a store written by SurrealDB 3.x with SURREAL_ERR_OUTDATED_3X; neither is
/// modified. `surreal_last_error` returns the message of a failed init.
/// Returns a handle (positive integer) on success, or a negative error code.
#[no_mangle]
pub extern "C" fn surreal_init(url_ptr: *const c_char) -> i32 {
    let Some(url) = (unsafe { cstr_to_string(url_ptr) }) else {
        set_last_error(Some("url is NULL".to_string()));
        return SURREAL_ERR_NULL_PTR;
    };
    finish_init(init_with(&url, &InitOptions::default()))
}

/// Like `surreal_init`, with options given as a JSON object (NULL or "" means
/// none). Supported: {"experimental_upgrade_from_3x": true} upgrades a store
/// last written by SurrealDB 3.x in place. The upgrade is experimental and one
/// way; take a backup first. RocksDB stores are refused either way.
#[no_mangle]
pub extern "C" fn surreal_init_with_options(
    url_ptr: *const c_char,
    options_ptr: *const c_char,
) -> i32 {
    let Some(url) = (unsafe { cstr_to_string(url_ptr) }) else {
        set_last_error(Some("url is NULL".to_string()));
        return SURREAL_ERR_NULL_PTR;
    };
    let options = unsafe { cstr_to_string(options_ptr) }.unwrap_or_default();
    let opts = if options.trim().is_empty() {
        InitOptions::default()
    } else {
        match serde_json::from_str::<InitOptions>(&options) {
            Ok(opts) => opts,
            Err(e) => {
                set_last_error(Some(format!("invalid options JSON: {e}")));
                return SURREAL_ERR_INIT_FAILED;
            }
        }
    };
    finish_init(init_with(&url, &opts))
}

/// Initialize an embedded SurrealDB instance with memory backend
/// Returns a handle (positive integer) on success, or negative error code on failure
/// DEPRECATED: Use surreal_init("memory") instead
#[no_mangle]
pub extern "C" fn surreal_init_mem() -> i32 {
    finish_init(init_with("memory", &InitOptions::default()))
}

/// DEPRECATED, kept for ABI compatibility: SurrealDB 4 has no RocksDB engine,
/// so this opens SurrealKV at `path`, with the same checks as `surreal_init`
/// (a path holding a RocksDB store is refused with SURREAL_ERR_ROCKSDB_STORE).
#[no_mangle]
pub extern "C" fn surreal_init_rocksdb(path_ptr: *const c_char) -> i32 {
    let Some(path) = (unsafe { cstr_to_string(path_ptr) }) else {
        set_last_error(Some("path is NULL".to_string()));
        return SURREAL_ERR_NULL_PTR;
    };
    eprintln!(
        "surrealdb_embedded: surreal_init_rocksdb is deprecated; SurrealDB 4 has no RocksDB \
         engine, opening SurrealKV at {path}"
    );
    finish_init(init_with(&format!("surrealkv://{path}"), &InitOptions::default()))
}

/// Message of the last failed init call (`surreal_init*`), or NULL if the last
/// init succeeded or none failed yet. Process wide, not per thread, because Go
/// may run consecutive cgo calls of one goroutine on different threads. The
/// caller frees the string with `surreal_free_string`.
#[no_mangle]
pub extern "C" fn surreal_last_error() -> *mut c_char {
    match LAST_ERROR.lock().ok().and_then(|e| e.clone()) {
        Some(message) => into_c_string(message),
        None => std::ptr::null_mut(),
    }
}

/// Version of the embedded SurrealDB engine, as JSON {"version":"4.0.1"}.
/// Needs no open database. Free with `surreal_free_string`.
#[no_mangle]
pub extern "C" fn surreal_engine_version() -> *mut c_char {
    into_c_string(serde_json::json!({ "version": SURREALDB_VERSION }).to_string())
}

/// Select namespace and database to use
/// handle: Database handle from init functions
/// ns: Namespace name
/// db: Database name
/// Returns SURREAL_OK on success, or negative error code on failure
#[no_mangle]
pub extern "C" fn surreal_use(handle: i32, ns_ptr: *const c_char, db_ptr: *const c_char) -> i32 {
    let (ns, db_name) = match (unsafe { cstr_to_string(ns_ptr) }, unsafe {
        cstr_to_string(db_ptr)
    }) {
        (Some(ns), Some(db)) => (ns, db),
        _ => return SURREAL_ERR_NULL_PTR,
    };

    let db_instance = match get_instance(handle) {
        Some(db) => db,
        None => return SURREAL_ERR_INVALID_HANDLE,
    };

    let rt = get_runtime();
    let result = rt.block_on(async {
        db_instance.use_ns(&ns).await?;
        db_instance.use_db(&db_name).await
    });

    match result {
        Ok(_) => SURREAL_OK,
        Err(_) => SURREAL_ERR_USE_FAILED,
    }
}

/// Execute a SurrealQL query and return result as JSON string
/// handle: Database handle from init functions
/// query: SurrealQL query string
/// Returns JSON result string on success, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_query(handle: i32, query_ptr: *const c_char) -> *mut c_char {
    let query = match unsafe { cstr_to_string(query_ptr) } {
        Some(query) => query,
        None => return std::ptr::null_mut(),
    };

    run_query(handle, &query, None)
}

/// Execute a SurrealQL query with parameters and return result as JSON string
/// handle: Database handle from init functions
/// query: SurrealQL query string
/// params: JSON object string containing query parameters
/// Returns JSON result string on success, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_query_with_params(
    handle: i32,
    query_ptr: *const c_char,
    params_ptr: *const c_char,
) -> *mut c_char {
    let query = match unsafe { cstr_to_string(query_ptr) } {
        Some(query) => query,
        None => return std::ptr::null_mut(),
    };

    let params: JsonMap<String, JsonValue> = match unsafe { cstr_to_string(params_ptr) } {
        Some(raw) => match serde_json::from_str::<JsonValue>(&raw) {
            Ok(JsonValue::Object(map)) => map,
            _ => JsonMap::new(),
        },
        None => JsonMap::new(),
    };

    run_query(handle, &query, Some(params))
}

/// Select all records from a table or a specific record
/// handle: Database handle from init functions
/// resource: Table name or record ID (e.g., "person" or "person:123")
/// Returns JSON result string on success, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_select(handle: i32, resource_ptr: *const c_char) -> *mut c_char {
    let resource = match unsafe { cstr_to_string(resource_ptr) } {
        Some(resource) => resource,
        None => return std::ptr::null_mut(),
    };

    run_query(handle, &format!("SELECT * FROM {}", resource), None)
}

/// Create a record in the database
/// handle: Database handle from init functions
/// resource: Table name or record ID (e.g., "person" or "person:123")
/// data: JSON string containing record data
/// Returns JSON result string on success, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_create(
    handle: i32,
    resource_ptr: *const c_char,
    data_ptr: *const c_char,
) -> *mut c_char {
    let (resource, data) = match (unsafe { cstr_to_string(resource_ptr) }, unsafe {
        cstr_to_string(data_ptr)
    }) {
        (Some(resource), Some(data)) => (resource, data),
        _ => return std::ptr::null_mut(),
    };

    run_query(
        handle,
        &format!("CREATE {} CONTENT {}", resource, data),
        None,
    )
}

/// Update a record in the database (replaces entire content)
/// handle: Database handle from init functions
/// resource: Table name or record ID
/// data: JSON string containing new record data
/// Returns JSON result string on success, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_update(
    handle: i32,
    resource_ptr: *const c_char,
    data_ptr: *const c_char,
) -> *mut c_char {
    let (resource, data) = match (unsafe { cstr_to_string(resource_ptr) }, unsafe {
        cstr_to_string(data_ptr)
    }) {
        (Some(resource), Some(data)) => (resource, data),
        _ => return std::ptr::null_mut(),
    };

    run_query(
        handle,
        &format!("UPDATE {} CONTENT {}", resource, data),
        None,
    )
}

/// Merge data into a record (partial update)
/// handle: Database handle from init functions
/// resource: Table name or record ID
/// data: JSON string containing fields to merge
/// Returns JSON result string on success, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_merge(
    handle: i32,
    resource_ptr: *const c_char,
    data_ptr: *const c_char,
) -> *mut c_char {
    let (resource, data) = match (unsafe { cstr_to_string(resource_ptr) }, unsafe {
        cstr_to_string(data_ptr)
    }) {
        (Some(resource), Some(data)) => (resource, data),
        _ => return std::ptr::null_mut(),
    };

    run_query(handle, &format!("UPDATE {} MERGE {}", resource, data), None)
}

/// Delete records from database
/// handle: Database handle from init functions
/// resource: Table name or record ID
/// Returns JSON result string on success, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_delete(handle: i32, resource_ptr: *const c_char) -> *mut c_char {
    let resource = match unsafe { cstr_to_string(resource_ptr) } {
        Some(resource) => resource,
        None => return std::ptr::null_mut(),
    };

    run_query(handle, &format!("DELETE FROM {}", resource), None)
}

/// Insert one or more records with specified IDs
/// handle: Database handle from init functions
/// table: Table name
/// data: JSON string or array of records to insert
/// Returns JSON result string on success, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_insert(
    handle: i32,
    table_ptr: *const c_char,
    data_ptr: *const c_char,
) -> *mut c_char {
    let (table, data) = match (unsafe { cstr_to_string(table_ptr) }, unsafe {
        cstr_to_string(data_ptr)
    }) {
        (Some(table), Some(data)) => (table, data),
        _ => return std::ptr::null_mut(),
    };

    run_query(handle, &format!("INSERT INTO {} {}", table, data), None)
}

/// Upsert a record (create or update)
/// handle: Database handle from init functions
/// resource: Table name or record ID
/// data: JSON string containing record data
/// Returns JSON result string on success, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_upsert(
    handle: i32,
    resource_ptr: *const c_char,
    data_ptr: *const c_char,
) -> *mut c_char {
    let (resource, data) = match (unsafe { cstr_to_string(resource_ptr) }, unsafe {
        cstr_to_string(data_ptr)
    }) {
        (Some(resource), Some(data)) => (resource, data),
        _ => return std::ptr::null_mut(),
    };

    run_query(
        handle,
        &format!("UPSERT {} CONTENT {}", resource, data),
        None,
    )
}

/// Get version information
/// handle: Database handle from init functions
/// Returns JSON string with version info, or NULL on failure
#[no_mangle]
pub extern "C" fn surreal_version(handle: i32) -> *mut c_char {
    let db_instance = match get_instance(handle) {
        Some(db) => db,
        None => return std::ptr::null_mut(),
    };

    let rt = get_runtime();
    let result = rt.block_on(async { db_instance.version().await });

    match result {
        Ok(version) => {
            let version_json = serde_json::json!({
                "version": version.to_string()
            });
            into_c_string(version_json.to_string())
        }
        Err(_) => std::ptr::null_mut(),
    }
}

/// Close and cleanup a database instance
/// handle: Database handle to close
/// Returns SURREAL_OK on success
#[no_mangle]
pub extern "C" fn surreal_close(handle: i32) -> i32 {
    if let Ok(mut instances) = get_db_instances().lock() {
        instances.remove(&handle);
    }
    SURREAL_OK
}

/// Free a string returned by the library
/// This must be called for every string returned by surreal_* functions
/// s: Pointer to string to free
#[no_mangle]
pub extern "C" fn surreal_free_string(s: *mut c_char) {
    if !s.is_null() {
        unsafe {
            let _ = CString::from_raw(s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(p: &str) -> Target {
        Target::SurrealKv(p.to_string())
    }

    #[test]
    fn parse_target_maps_every_scheme() {
        for url in ["memory", "mem://", "mem:"] {
            assert_eq!(parse_target(url).ok(), Some(Target::Memory), "{url}");
        }
        for (url, path) in [
            ("surrealkv:///data/db", "/data/db"),
            ("surrealkv:rel/db", "rel/db"),
            ("file:///data/db", "/data/db"),
            ("rocksdb:///data/db", "/data/db"),
            ("rocksdb:rel", "rel"),
            ("/data/db", "/data/db"),
            ("rel/db", "rel/db"),
        ] {
            assert_eq!(parse_target(url).ok(), Some(kv(path)), "{url}");
        }
        assert!(parse_target("ws://localhost:8000").is_err());
        assert!(parse_target("surrealkv://").is_err());
    }

    #[test]
    fn rocksdb_store_detection() {
        let dir = std::env::temp_dir().join(format!("sdb-rocks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_rocksdb_store(&dir));
        std::fs::write(dir.join("CURRENT"), "MANIFEST-000005\n").unwrap();
        assert!(!is_rocksdb_store(&dir), "CURRENT alone is not enough");
        std::fs::write(dir.join("MANIFEST-000005"), "x").unwrap();
        assert!(is_rocksdb_store(&dir));
        let err = check_store(dir.to_str().unwrap(), &InitOptions::default()).unwrap_err();
        assert_eq!(err.code, SURREAL_ERR_ROCKSDB_STORE);
        assert!(err.message.starts_with(PREFIX_ROCKSDB));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn surrealkv_v0_detection() {
        let dir = std::env::temp_dir().join(format!("sdb-skv0-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("manifest")).unwrap();
        let manifest = dir.join("manifest").join(format!("{:020}.manifest", 0));
        std::fs::write(&manifest, [0u8, 1, 0, 0]).unwrap();
        let err = check_store(dir.to_str().unwrap(), &InitOptions::default()).unwrap_err();
        assert_eq!(err.code, SURREAL_ERR_OUTDATED_3X);
        assert!(err.message.starts_with(PREFIX_OUTDATED_3X));
        let upgrade = InitOptions { experimental_upgrade_from_3x: true };
        assert!(check_store(dir.to_str().unwrap(), &upgrade).is_ok());
        std::fs::write(&manifest, [0u8, 3, 0, 0]).unwrap();
        assert!(check_store(dir.to_str().unwrap(), &InitOptions::default()).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn engine_version_is_4() {
        assert!(SURREALDB_VERSION.starts_with("4."), "{SURREALDB_VERSION}");
    }
}
