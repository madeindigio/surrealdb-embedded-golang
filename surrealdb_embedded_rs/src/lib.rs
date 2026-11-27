//! C ABI for an embedded SurrealDB instance, used by the Go wrapper.
//!
//! Ported to the SurrealDB 3.x Rust SDK (crate `surrealdb` 3.2.x).
//! The exported C surface is unchanged: 15 functions returning JSON strings.
//!
//! 3.x notes:
//!   - `surrealdb::Value` no longer exists at the crate root; the value type
//!     lives in `surrealdb::types` (crate `surrealdb-types`) and implements
//!     `SurrealValue`.
//!   - `Value::into_json_value()` performs the whole conversion to
//!     `serde_json::Value`, so the hand written "unwrap the tagged enum"
//!     helpers of the 2.x port are gone. Record ids serialise as
//!     `table:id` strings and datetimes as RFC 3339 strings.
//!   - `Query::bind` takes anything implementing `IntoVariables`; a
//!     `serde_json::Value::Object` is accepted because `serde_json::Value`
//!     implements `SurrealValue`.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::HashMap;
use surrealdb::engine::local::{Db, Mem, RocksDb, SurrealKv};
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

/// Initialize an embedded SurrealDB instance with the specified URL
/// The URL determines the backend type:
///   - "memory" -> In-memory database
///   - "rocksdb://path" or "rocksdb:path" -> RocksDB backend
///   - "surrealkv://path" or "surrealkv:path" -> SurrealKV backend
///   - "file://path" or "file:path" -> Deprecated, uses RocksDB
/// Returns a handle (positive integer) on success, or negative error code on failure
#[no_mangle]
pub extern "C" fn surreal_init(url_ptr: *const c_char) -> i32 {
    let url = match unsafe { cstr_to_string(url_ptr) } {
        Some(url) => url,
        None => return SURREAL_ERR_NULL_PTR,
    };
    let rt = get_runtime();

    // Parse the URL and determine backend type
    let result = if url == "memory" {
        rt.block_on(async { Surreal::new::<Mem>(()).await })
    } else if url.starts_with("rocksdb://") || url.starts_with("rocksdb:") {
        let path = url
            .trim_start_matches("rocksdb://")
            .trim_start_matches("rocksdb:");
        rt.block_on(async { Surreal::new::<RocksDb>(path).await })
    } else if url.starts_with("surrealkv://") || url.starts_with("surrealkv:") {
        let path = url
            .trim_start_matches("surrealkv://")
            .trim_start_matches("surrealkv:");
        rt.block_on(async { Surreal::new::<SurrealKv>(path).await })
    } else if url.starts_with("file://") || url.starts_with("file:") {
        // Deprecated: file:// maps to rocksdb://
        let path = url
            .trim_start_matches("file://")
            .trim_start_matches("file:");
        rt.block_on(async { Surreal::new::<RocksDb>(path).await })
    } else {
        return SURREAL_ERR_INIT_FAILED;
    };

    match result {
        Ok(db) => {
            let mut next_handle = NEXT_HANDLE.lock().unwrap();
            let handle = *next_handle;
            *next_handle += 1;

            let mut instances = get_db_instances().lock().unwrap();
            instances.insert(handle, Arc::new(db));
            handle
        }
        Err(_) => SURREAL_ERR_INIT_FAILED,
    }
}

/// Initialize an embedded SurrealDB instance with memory backend
/// Returns a handle (positive integer) on success, or negative error code on failure
/// DEPRECATED: Use surreal_init("memory") instead
#[no_mangle]
pub extern "C" fn surreal_init_mem() -> i32 {
    let url = CString::new("memory").unwrap();
    surreal_init(url.as_ptr())
}

/// Initialize an embedded SurrealDB instance with RocksDB backend
/// path: The file path where the RocksDB data will be stored
/// Returns a handle (positive integer) on success, or negative error code on failure
/// DEPRECATED: Use surreal_init("rocksdb://path") instead
#[no_mangle]
pub extern "C" fn surreal_init_rocksdb(path_ptr: *const c_char) -> i32 {
    let path = match unsafe { cstr_to_string(path_ptr) } {
        Some(path) => path,
        None => return SURREAL_ERR_NULL_PTR,
    };
    let url = match CString::new(format!("rocksdb://{}", path)) {
        Ok(url) => url,
        Err(_) => return SURREAL_ERR_INIT_FAILED,
    };
    surreal_init(url.as_ptr())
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
