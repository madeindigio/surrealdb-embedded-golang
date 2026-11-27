package surrealdb

/*
#cgo CFLAGS: -I${SRCDIR}/surrealdb_embedded_rs/include
#cgo linux LDFLAGS: -L${SRCDIR}/surrealdb_embedded_rs/target/release -lsurrealdb_embedded_rs -lpthread -ldl -lm
#cgo darwin LDFLAGS: -L${SRCDIR}/surrealdb_embedded_rs/target/release -lsurrealdb_embedded_rs -framework Security -framework CoreFoundation
#cgo windows LDFLAGS: -L${SRCDIR}/surrealdb_embedded_rs/target/release -lsurrealdb_embedded_rs -lws2_32 -luserenv -lbcrypt

#include <stdlib.h>

// Error codes
#define SURREAL_OK 0
#define SURREAL_ERR_NULL_PTR -1
#define SURREAL_ERR_INVALID_HANDLE -2
#define SURREAL_ERR_INIT_FAILED -3
#define SURREAL_ERR_QUERY_FAILED -4
#define SURREAL_ERR_USE_FAILED -5
#define SURREAL_ERR_ROCKSDB_STORE -10
#define SURREAL_ERR_OUTDATED_3X -11

// Function declarations
extern int surreal_init(const char* url);
extern int surreal_init_with_options(const char* url, const char* options);
extern char* surreal_last_error();
extern char* surreal_engine_version();
extern int surreal_init_mem();
extern int surreal_init_rocksdb(const char* path);
extern int surreal_use(int handle, const char* ns, const char* db);
extern char* surreal_query(int handle, const char* query);
extern char* surreal_query_with_params(int handle, const char* query, const char* params);
extern char* surreal_select(int handle, const char* resource);
extern char* surreal_create(int handle, const char* resource, const char* data);
extern char* surreal_update(int handle, const char* resource, const char* data);
extern char* surreal_merge(int handle, const char* resource, const char* data);
extern char* surreal_delete(int handle, const char* resource);
extern char* surreal_insert(int handle, const char* table, const char* data);
extern char* surreal_upsert(int handle, const char* resource, const char* data);
extern char* surreal_version(int handle);
extern int surreal_close(int handle);
extern void surreal_free_string(char* s);
*/
import "C"
import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"
	"unsafe"
)

// Error definitions
var (
	ErrNullPtr       = errors.New("null pointer error")
	ErrInvalidHandle = errors.New("invalid database handle")
	ErrInitFailed    = errors.New("database initialization failed")
	ErrQueryFailed   = errors.New("query execution failed")
	ErrUseFailed     = errors.New("use namespace/database failed")
	// ErrRocksDBStore is returned when the path holds a RocksDB store.
	// SurrealDB 4 has no RocksDB engine: export the data with SurrealDB 3.x
	// and import it into SurrealKV. The files are not modified.
	ErrRocksDBStore = errors.New("UNSUPPORTED_STORAGE_ROCKSDB")
	// ErrOutdatedStorage3x is returned when the store was last written by
	// SurrealDB 3.x and InitOptions.ExperimentalUpgradeFrom3x is not set.
	// The files are not modified.
	ErrOutdatedStorage3x = errors.New("OUTDATED_STORAGE_3X")
)

// InitOptions are the options of NewFromURLWithOptions.
type InitOptions struct {
	// ExperimentalUpgradeFrom3x upgrades a store last written by SurrealDB 3.x
	// in place. The upgrade is experimental and one way: SurrealDB 3.x cannot
	// open the store afterwards. Take a backup first. RocksDB stores are
	// refused either way.
	ExperimentalUpgradeFrom3x bool `json:"experimental_upgrade_from_3x,omitempty"`
}

// DB represents an embedded SurrealDB instance
type DB struct {
	handle int
}

// BackendType represents the storage backend type
type BackendType int

const (
	// Memory backend stores data in memory only
	Memory BackendType = iota
	// RocksDB is kept for compatibility. Deprecated: SurrealDB 4 has no
	// RocksDB engine; this backend opens SurrealKV at the path, and a path
	// that holds a RocksDB store fails with ErrRocksDBStore.
	RocksDB
	// SurrealKV backend persists data using SurrealKV engine
	SurrealKV
)

// Config holds database configuration
type Config struct {
	Backend BackendType
	Path    string // Path for file-based backends (SurrealKV)
}

// NewFromURL creates a new embedded SurrealDB instance from a URL string.
// Supported URLs:
//   - "memory", "memory://", "mem://" - in-memory database
//   - "surrealkv://path", "path"      - SurrealKV
//   - "file://path", "rocksdb://path" - SurrealKV (kept for compatibility;
//     SurrealDB 4 has no RocksDB engine)
//
// A leading "~" in the path is expanded to the home directory. A path that
// holds a RocksDB store fails with ErrRocksDBStore, and a store last written
// by SurrealDB 3.x with ErrOutdatedStorage3x; neither is modified.
func NewFromURL(url string) (*DB, error) {
	return NewFromURLWithOptions(url, InitOptions{})
}

// NewFromURLWithOptions is NewFromURL with options, such as the experimental
// in-place upgrade of a store last written by SurrealDB 3.x.
func NewFromURLWithOptions(url string, opts InitOptions) (*DB, error) {
	options, err := json.Marshal(opts)
	if err != nil {
		return nil, fmt.Errorf("failed to marshal options: %w", err)
	}
	cURL := C.CString(normalizeURL(url))
	defer C.free(unsafe.Pointer(cURL))
	cOptions := C.CString(string(options))
	defer C.free(unsafe.Pointer(cOptions))

	handle := int(C.surreal_init_with_options(cURL, cOptions))
	if handle < 0 {
		return nil, initError(handle)
	}
	return &DB{handle: handle}, nil
}

// NewMemory creates a new in-memory embedded SurrealDB instance
func NewMemory() (*DB, error) {
	return NewFromURL("memory")
}

// NewRocksDB is kept for compatibility. Deprecated: SurrealDB 4 has no
// RocksDB engine; this opens SurrealKV at path, and a path that holds a
// RocksDB store fails with ErrRocksDBStore. Use NewSurrealKV.
func NewRocksDB(path string) (*DB, error) {
	return NewFromURL("surrealkv://" + path)
}

// NewSurrealKV creates a new embedded SurrealDB instance with SurrealKV backend
func NewSurrealKV(path string) (*DB, error) {
	return NewFromURL("surrealkv://" + path)
}

// EngineVersion returns the version of the embedded SurrealDB engine, such as
// "4.0.1". It needs no open database.
func EngineVersion() string {
	result := C.surreal_engine_version()
	if result == nil {
		return ""
	}
	defer C.surreal_free_string(result)
	var v struct {
		Version string `json:"version"`
	}
	if err := json.Unmarshal([]byte(C.GoString(result)), &v); err != nil {
		return ""
	}
	return v.Version
}

// New creates a new embedded SurrealDB instance with the specified configuration
func New(config Config) (*DB, error) {
	switch config.Backend {
	case Memory:
		return NewMemory()
	case RocksDB:
		if config.Path == "" {
			return nil, errors.New("path is required for RocksDB backend")
		}
		return NewRocksDB(config.Path) //nolint:staticcheck // kept for compatibility
	case SurrealKV:
		if config.Path == "" {
			return nil, errors.New("path is required for SurrealKV backend")
		}
		return NewSurrealKV(config.Path)
	default:
		return nil, errors.New("unknown backend type")
	}
}

// Use selects a namespace and database to use
func (db *DB) Use(namespace, database string) error {
	cNs := C.CString(namespace)
	cDb := C.CString(database)
	defer C.free(unsafe.Pointer(cNs))
	defer C.free(unsafe.Pointer(cDb))

	result := int(C.surreal_use(C.int(db.handle), cNs, cDb))
	if result != 0 {
		return handleError(result)
	}
	return nil
}

// Query executes a SurrealQL query and returns the result
func (db *DB) Query(query string, vars map[string]interface{}) ([]interface{}, error) {
	cQuery := C.CString(query)
	defer C.free(unsafe.Pointer(cQuery))

	var result *C.char
	if vars != nil && len(vars) > 0 {
		varsJSON, err := json.Marshal(vars)
		if err != nil {
			return nil, fmt.Errorf("failed to marshal query variables: %w", err)
		}
		cVars := C.CString(string(varsJSON))
		defer C.free(unsafe.Pointer(cVars))
		result = C.surreal_query_with_params(C.int(db.handle), cQuery, cVars)
	} else {
		result = C.surreal_query(C.int(db.handle), cQuery)
	}

	if result == nil {
		return nil, ErrQueryFailed
	}
	defer C.surreal_free_string(result)

	jsonStr := C.GoString(result)

	// Check for error in response
	var errorResp map[string]interface{}
	if err := json.Unmarshal([]byte(jsonStr), &errorResp); err == nil {
		if errMsg, ok := errorResp["error"]; ok {
			return nil, fmt.Errorf("query error: %v", errMsg)
		}
	}

	// Handle null result (e.g., from DEFINE statements)
	if jsonStr == "null" {
		return []interface{}{}, nil
	}

	var data []interface{}
	if err := json.Unmarshal([]byte(jsonStr), &data); err != nil {
		return nil, fmt.Errorf("failed to unmarshal result: %w", err)
	}

	return data, nil
}

// Select retrieves all records from a table or a specific record
func (db *DB) Select(resource string) (interface{}, error) {
	cResource := C.CString(resource)
	defer C.free(unsafe.Pointer(cResource))

	result := C.surreal_select(C.int(db.handle), cResource)
	if result == nil {
		return nil, ErrQueryFailed
	}
	defer C.surreal_free_string(result)

	parsed, err := parseResult(C.GoString(result))
	if err != nil {
		return nil, err
	}

	// If resource contains ":", it's querying a specific record (e.g., "person:123")
	// In this case, unwrap the array and return the first element
	if strings.Contains(resource, ":") {
		if arr, ok := parsed.([]interface{}); ok && len(arr) > 0 {
			return arr[0], nil
		}
		// If it's already a single object or empty, return as is
		return parsed, nil
	}

	return parsed, nil
}

// Create creates a new record in the database
func (db *DB) Create(resource string, data interface{}) (interface{}, error) {
	dataJSON, err := json.Marshal(data)
	if err != nil {
		return nil, fmt.Errorf("failed to marshal data: %w", err)
	}

	cResource := C.CString(resource)
	cData := C.CString(string(dataJSON))
	defer C.free(unsafe.Pointer(cResource))
	defer C.free(unsafe.Pointer(cData))

	result := C.surreal_create(C.int(db.handle), cResource, cData)
	if result == nil {
		return nil, ErrQueryFailed
	}
	defer C.surreal_free_string(result)

	parsed, err := parseResult(C.GoString(result))
	if err != nil {
		return nil, err
	}

	// Create always returns a single record, unwrap from array
	if arr, ok := parsed.([]interface{}); ok && len(arr) > 0 {
		return arr[0], nil
	}

	return parsed, nil
}

// Update replaces a record in the database
func (db *DB) Update(resource string, data interface{}) (interface{}, error) {
	dataJSON, err := json.Marshal(data)
	if err != nil {
		return nil, fmt.Errorf("failed to marshal data: %w", err)
	}

	cResource := C.CString(resource)
	cData := C.CString(string(dataJSON))
	defer C.free(unsafe.Pointer(cResource))
	defer C.free(unsafe.Pointer(cData))

	result := C.surreal_update(C.int(db.handle), cResource, cData)
	if result == nil {
		return nil, ErrQueryFailed
	}
	defer C.surreal_free_string(result)

	return parseResult(C.GoString(result))
}

// Merge partially updates a record in the database
func (db *DB) Merge(resource string, data interface{}) (interface{}, error) {
	dataJSON, err := json.Marshal(data)
	if err != nil {
		return nil, fmt.Errorf("failed to marshal data: %w", err)
	}

	cResource := C.CString(resource)
	cData := C.CString(string(dataJSON))
	defer C.free(unsafe.Pointer(cResource))
	defer C.free(unsafe.Pointer(cData))

	result := C.surreal_merge(C.int(db.handle), cResource, cData)
	if result == nil {
		return nil, ErrQueryFailed
	}
	defer C.surreal_free_string(result)

	return parseResult(C.GoString(result))
}

// Delete removes records from the database
func (db *DB) Delete(resource string) (interface{}, error) {
	cResource := C.CString(resource)
	defer C.free(unsafe.Pointer(cResource))

	result := C.surreal_delete(C.int(db.handle), cResource)
	if result == nil {
		return nil, ErrQueryFailed
	}
	defer C.surreal_free_string(result)

	return parseResult(C.GoString(result))
}

// Insert creates one or more records with specified IDs
func (db *DB) Insert(table string, data interface{}) (interface{}, error) {
	dataJSON, err := json.Marshal(data)
	if err != nil {
		return nil, fmt.Errorf("failed to marshal data: %w", err)
	}

	cTable := C.CString(table)
	cData := C.CString(string(dataJSON))
	defer C.free(unsafe.Pointer(cTable))
	defer C.free(unsafe.Pointer(cData))

	result := C.surreal_insert(C.int(db.handle), cTable, cData)
	if result == nil {
		return nil, ErrQueryFailed
	}
	defer C.surreal_free_string(result)

	return parseResult(C.GoString(result))
}

// Upsert creates or updates a record
func (db *DB) Upsert(resource string, data interface{}) (interface{}, error) {
	dataJSON, err := json.Marshal(data)
	if err != nil {
		return nil, fmt.Errorf("failed to marshal data: %w", err)
	}

	cResource := C.CString(resource)
	cData := C.CString(string(dataJSON))
	defer C.free(unsafe.Pointer(cResource))
	defer C.free(unsafe.Pointer(cData))

	result := C.surreal_upsert(C.int(db.handle), cResource, cData)
	if result == nil {
		return nil, ErrQueryFailed
	}
	defer C.surreal_free_string(result)

	return parseResult(C.GoString(result))
}

// Version returns the SurrealDB version information
func (db *DB) Version() (map[string]interface{}, error) {
	result := C.surreal_version(C.int(db.handle))
	if result == nil {
		return nil, errors.New("failed to get version")
	}
	defer C.surreal_free_string(result)

	var version map[string]interface{}
	if err := json.Unmarshal([]byte(C.GoString(result)), &version); err != nil {
		return nil, fmt.Errorf("failed to unmarshal version: %w", err)
	}

	return version, nil
}

// Close closes the database connection and frees resources
func (db *DB) Close() error {
	result := int(C.surreal_close(C.int(db.handle)))
	if result != 0 {
		return handleError(result)
	}
	return nil
}

// Helper functions

// initError builds the error of a failed init call from its code and the
// message the library kept for it.
func initError(code int) error {
	var message string
	if msg := C.surreal_last_error(); msg != nil {
		message = C.GoString(msg)
		C.surreal_free_string(msg)
	}
	base := handleError(code)
	if message == "" {
		return base
	}
	// The storage errors carry their prefix ("OUTDATED_STORAGE_3X:"), which is
	// the text of the sentinel: keep it once, at the start of the message.
	if rest, ok := strings.CutPrefix(message, base.Error()); ok {
		return fmt.Errorf("%w%s", base, rest)
	}
	return fmt.Errorf("%w: %s", base, message)
}

func handleError(code int) error {
	switch code {
	case -1:
		return ErrNullPtr
	case -2:
		return ErrInvalidHandle
	case -3:
		return ErrInitFailed
	case -4:
		return ErrQueryFailed
	case -5:
		return ErrUseFailed
	case -10:
		return ErrRocksDBStore
	case -11:
		return ErrOutdatedStorage3x
	default:
		return fmt.Errorf("unknown error code: %d", code)
	}
}

func parseResult(jsonStr string) (interface{}, error) {
	// Check for error in response
	var errorResp map[string]interface{}
	if err := json.Unmarshal([]byte(jsonStr), &errorResp); err == nil {
		if errMsg, ok := errorResp["error"]; ok {
			return nil, fmt.Errorf("database error: %v", errMsg)
		}
	}

	var result interface{}
	if err := json.Unmarshal([]byte(jsonStr), &result); err != nil {
		return nil, fmt.Errorf("failed to unmarshal result: %w", err)
	}

	return result, nil
}

// normalizeURL maps "memory://" to "memory" and expands a leading "~" in the
// path of a URL ("~/db", "surrealkv://~/db") to the home directory.
func normalizeURL(url string) string {
	if url == "memory://" || url == "memory:" {
		return "memory"
	}
	scheme, path := "", url
	if i := strings.Index(url, "://"); i >= 0 {
		scheme, path = url[:i+3], url[i+3:]
	}
	if path == "~" || strings.HasPrefix(path, "~/") {
		if home, err := os.UserHomeDir(); err == nil && home != "" {
			path = home + path[1:]
		}
	}
	return scheme + path
}
