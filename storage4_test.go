package surrealdb_test

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"

	surrealdb "github.com/madeindigio/surrealdb-embedded-golang"
	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

// TestEngineVersion checks that the library embeds SurrealDB 4.
func TestEngineVersion(t *testing.T) {
	v := surrealdb.EngineVersion()
	require.NotEmpty(t, v)
	assert.True(t, strings.HasPrefix(v, "4."), "engine version %q", v)
	t.Logf("engine version: %s", v)
}

// TestURLMapping checks that every supported URL form opens a working store.
// SurrealDB 4 has no RocksDB engine: rocksdb:// and file:// open SurrealKV.
func TestURLMapping(t *testing.T) {
	for _, url := range []string{"memory", "memory://", "mem://"} {
		t.Run(url, func(t *testing.T) {
			db, err := surrealdb.NewFromURL(url)
			require.NoError(t, err)
			defer db.Close()
			roundTrip(t, db)
		})
	}
	for _, scheme := range []string{"surrealkv://", "file://", "rocksdb://", ""} {
		name := scheme
		if name == "" {
			name = "plain path"
		}
		t.Run(name, func(t *testing.T) {
			dir := filepath.Join(t.TempDir(), "db")
			db, err := surrealdb.NewFromURL(scheme + dir)
			require.NoError(t, err)
			roundTrip(t, db)
			require.NoError(t, db.Close())
			// The store is SurrealKV: it has a manifest directory and no RocksDB CURRENT file.
			assert.DirExists(t, filepath.Join(dir, "manifest"))
			assert.NoFileExists(t, filepath.Join(dir, "CURRENT"))
		})
	}
	t.Run("unsupported scheme", func(t *testing.T) {
		_, err := surrealdb.NewFromURL("ws://localhost:8000")
		require.Error(t, err)
		assert.ErrorIs(t, err, surrealdb.ErrInitFailed)
		assert.Contains(t, err.Error(), "unsupported URL scheme")
	})
}

// TestFunctionFamilies checks that the SurrealQL function families
// remembrances-mcp uses are compiled in with default-features = false.
func TestFunctionFamilies(t *testing.T) {
	db, err := surrealdb.NewMemory()
	require.NoError(t, err)
	defer db.Close()
	require.NoError(t, db.Use("test", "test"))

	for _, q := range []string{
		"RETURN [vector::similarity::cosine([1.0,0.0],[1.0,0.0])]",
		"RETURN [string::lowercase('ABC')]",
		"RETURN [crypto::sha256('abc')]",
		"RETURN [crypto::argon2::generate('pw')]",
		"RETURN [time::now()]",
		"RETURN [rand::uuid()]",
		"RETURN [array::len([1,2,3])]",
		"RETURN [math::sum([1,2,3])]",
	} {
		// RETURN [expr]: the wrapper returns the first statement's value as an array.
		rows, err := db.Query(q, nil)
		if assert.NoError(t, err, q) {
			assert.Len(t, rows, 1, q)
		}
	}
}

// TestRocksDBStoreRefused checks that a directory holding a RocksDB store is
// refused before SurrealKV opens it (SurrealKV would migrate it in place).
func TestRocksDBStoreRefused(t *testing.T) {
	dir := t.TempDir()
	require.NoError(t, os.WriteFile(filepath.Join(dir, "CURRENT"), []byte("MANIFEST-000005\n"), 0o644))
	require.NoError(t, os.WriteFile(filepath.Join(dir, "MANIFEST-000005"), []byte("not a real manifest"), 0o644))
	before := snapshot(t, dir)

	for _, url := range []string{dir, "rocksdb://" + dir, "surrealkv://" + dir, "file://" + dir} {
		_, err := surrealdb.NewFromURL(url)
		require.Error(t, err, url)
		assert.ErrorIs(t, err, surrealdb.ErrRocksDBStore)
		assert.Contains(t, err.Error(), "UNSUPPORTED_STORAGE_ROCKSDB:")
	}
	_, err := surrealdb.NewFromURLWithOptions(dir, surrealdb.InitOptions{ExperimentalUpgradeFrom3x: true})
	assert.ErrorIs(t, err, surrealdb.ErrRocksDBStore, "the 3.x upgrade never applies to RocksDB")

	assert.Equal(t, before, snapshot(t, dir), "a refused store must not be modified")
}

// Stores written by SurrealDB 3.2.4, made with `make fixtures-3x`. The tests
// work on copies and skip when the fixtures are not there.
func fixture3x(t *testing.T, name string) string {
	root := os.Getenv("SURREALDB_3X_FIXTURES")
	if root == "" {
		t.Skip("SURREALDB_3X_FIXTURES not set (run make fixtures-3x)")
	}
	src := filepath.Join(root, name)
	if _, err := os.Stat(src); err != nil {
		t.Skipf("fixture %s missing: %v", src, err)
	}
	dst := filepath.Join(t.TempDir(), name)
	copyDir(t, src, dst)
	return dst
}

// TestRocksDB3xFixtureRefused opens a real RocksDB store written by 3.2.4.
func TestRocksDB3xFixtureRefused(t *testing.T) {
	dir := fixture3x(t, "rocksdb")
	before := snapshot(t, dir)
	_, err := surrealdb.NewFromURL(dir)
	require.Error(t, err)
	assert.ErrorIs(t, err, surrealdb.ErrRocksDBStore)
	assert.True(t, strings.HasPrefix(err.Error(), "UNSUPPORTED_STORAGE_ROCKSDB: "), err.Error())
	assert.Equal(t, 1, strings.Count(err.Error(), "UNSUPPORTED_STORAGE_ROCKSDB"))
	t.Logf("refused: %v", err)
	assert.Equal(t, before, snapshot(t, dir), "a refused store must not be modified")
}

// TestSurrealKV3xFixture opens a real SurrealKV store written by 3.2.4: it is
// refused untouched by default and upgraded in place when asked to.
func TestSurrealKV3xFixture(t *testing.T) {
	dir := fixture3x(t, "surrealkv")
	before := snapshot(t, dir)
	_, err := surrealdb.NewFromURL("surrealkv://" + dir)
	require.Error(t, err)
	assert.ErrorIs(t, err, surrealdb.ErrOutdatedStorage3x)
	assert.True(t, strings.HasPrefix(err.Error(), "OUTDATED_STORAGE_3X: "), err.Error())
	assert.Equal(t, 1, strings.Count(err.Error(), "OUTDATED_STORAGE_3X"))
	t.Logf("refused: %v", err)
	assert.Equal(t, before, snapshot(t, dir), "a refused store must not be modified")

	db, err := surrealdb.NewFromURLWithOptions("surrealkv://"+dir, surrealdb.InitOptions{ExperimentalUpgradeFrom3x: true})
	require.NoError(t, err)
	defer db.Close()
	require.NoError(t, db.Use("fx", "fx"))
	rows, err := db.Query("SELECT name FROM person ORDER BY name", nil)
	require.NoError(t, err)
	require.Len(t, rows, 2)
	assert.Equal(t, "Alice", rows[0].(map[string]interface{})["name"])
	assert.Equal(t, "Bob", rows[1].(map[string]interface{})["name"])
}

func roundTrip(t *testing.T, db *surrealdb.DB) {
	t.Helper()
	require.NoError(t, db.Use("test", "test"))
	_, err := db.Query("CREATE thing:one SET n = 1", nil)
	require.NoError(t, err)
	rows, err := db.Query("SELECT n FROM thing:one", nil)
	require.NoError(t, err)
	require.Len(t, rows, 1)
}

// snapshot maps every file under dir to its SHA-256.
func snapshot(t *testing.T, dir string) map[string]string {
	t.Helper()
	out := map[string]string{}
	err := filepath.WalkDir(dir, func(p string, d fs.DirEntry, err error) error {
		if err != nil || d.IsDir() {
			return err
		}
		b, err := os.ReadFile(p)
		if err != nil {
			return err
		}
		sum := sha256.Sum256(b)
		rel, _ := filepath.Rel(dir, p)
		out[rel] = hex.EncodeToString(sum[:])
		return nil
	})
	require.NoError(t, err)
	return out
}

func copyDir(t *testing.T, src, dst string) {
	t.Helper()
	err := filepath.WalkDir(src, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(src, p)
		target := filepath.Join(dst, rel)
		if d.IsDir() {
			return os.MkdirAll(target, 0o755)
		}
		if !d.Type().IsRegular() {
			return errors.New("unexpected non-regular file " + p)
		}
		b, err := os.ReadFile(p)
		if err != nil {
			return err
		}
		return os.WriteFile(target, b, 0o644)
	})
	require.NoError(t, err)
}
