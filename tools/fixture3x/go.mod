module fixture3x

go 1.21

require github.com/madeindigio/surrealdb-embedded-golang v0.0.0

// Points at a checkout of this repository on a SurrealDB 3.x revision
// (branch surrealdb-3x) with its Rust library built. Overridden by
// `make fixtures-3x SURREALDB_3X_DIR=...`.
replace github.com/madeindigio/surrealdb-embedded-golang => ../../../surrealdb-embedded
