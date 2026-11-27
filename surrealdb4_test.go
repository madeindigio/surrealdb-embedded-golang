package surrealdb_test

import (
	"strings"
	"testing"

	surrealdb "github.com/madeindigio/surrealdb-embedded-golang"
	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

// TestSurrealDB4Semantics pins the SurrealQL behaviours that differ from 2.3 (introduced in 3.x, kept in 4.x)
// and that callers of this wrapper (Remembrances) have to follow. See
// docs/development/decisions/001-surrealdb-3x-upgrade.md in the Alchemai suite.
func TestSurrealDB4Semantics(t *testing.T) {
	db, err := surrealdb.NewMemory()
	require.NoError(t, err)
	defer db.Close()
	require.NoError(t, db.Use("test", "test"))

	_, err = db.Query("DEFINE TABLE v SCHEMALESS", nil)
	require.NoError(t, err)

	t.Run("MTREE index is removed", func(t *testing.T) {
		_, err := db.Query("DEFINE INDEX mt ON v FIELDS emb MTREE DIMENSION 4 DIST COSINE", nil)
		require.Error(t, err)
		assert.Contains(t, err.Error(), "Parse error")
	})

	t.Run("HNSW index and knn search", func(t *testing.T) {
		_, err := db.Query("DEFINE INDEX hn ON v FIELDS emb HNSW DIMENSION 4 DIST COSINE", nil)
		require.NoError(t, err)

		_, err = db.Query("CREATE v:1 SET emb = [1.0,0.0,0.0,0.0], txt = 'the quick brown fox'", nil)
		require.NoError(t, err)
		_, err = db.Query("CREATE v:2 SET emb = [0.0,1.0,0.0,0.0], txt = 'lazy dog sleeps'", nil)
		require.NoError(t, err)

		rows, err := db.Query("SELECT id FROM v WHERE emb <|2,COSINE|> [1.0,0.0,0.0,0.0]", nil)
		require.NoError(t, err)
		assert.Len(t, rows, 2)

		rows, err = db.Query("SELECT id, vector::similarity::cosine(emb, [1.0,0.0,0.0,0.0]) AS score FROM v", nil)
		require.NoError(t, err)
		require.Len(t, rows, 2)
		first, ok := rows[0].(map[string]interface{})
		require.True(t, ok)
		// Record ids arrive as "table:id" strings since 3.x, not as {"tb":..,"id":..}.
		assert.Equal(t, "v:1", first["id"])
	})

	t.Run("SEARCH ANALYZER became FULLTEXT ANALYZER", func(t *testing.T) {
		_, err := db.Query("DEFINE ANALYZER az TOKENIZERS blank,class FILTERS lowercase", nil)
		require.NoError(t, err)

		_, err = db.Query("DEFINE INDEX ft_old ON v FIELDS txt SEARCH ANALYZER az BM25 HIGHLIGHTS", nil)
		require.Error(t, err)

		_, err = db.Query("DEFINE INDEX ft_new ON v FIELDS txt FULLTEXT ANALYZER az BM25 HIGHLIGHTS", nil)
		require.NoError(t, err)

		rows, err := db.Query("SELECT id, search::score(1) AS sc FROM v WHERE txt @1@ 'fox'", nil)
		require.NoError(t, err)
		assert.Len(t, rows, 1)
	})

	t.Run("missing table is an error", func(t *testing.T) {
		_, err := db.Query("SELECT * FROM missing_table", nil)
		require.Error(t, err)
		assert.Contains(t, err.Error(), "does not exist")
	})

	t.Run("SCHEMAFULL rejects unknown fields", func(t *testing.T) {
		_, err := db.Query("DEFINE TABLE sf SCHEMAFULL; DEFINE FIELD a ON sf TYPE string", nil)
		require.NoError(t, err)

		_, err = db.Query("CREATE sf SET a = 'x', extra = 'y'", nil)
		require.Error(t, err)
		assert.Contains(t, err.Error(), "no such field exists")
	})

	t.Run("statement errors reach the caller", func(t *testing.T) {
		// The 2.x port turned per-statement errors into an empty array.
		_, err := db.Query("CREATE v:1 SET emb = [0.0,0.0,0.0,1.0]", nil)
		require.Error(t, err)
		assert.True(t, strings.Contains(err.Error(), "already exists"), err.Error())
	})

	t.Run("graph relations and datetimes", func(t *testing.T) {
		rows, err := db.Query("RELATE v:1->knows->v:2 SET since = time::now()", nil)
		require.NoError(t, err)
		require.Len(t, rows, 1)
		edge, ok := rows[0].(map[string]interface{})
		require.True(t, ok)
		assert.Equal(t, "v:1", edge["in"])
		since, ok := edge["since"].(string)
		require.True(t, ok, "datetimes serialise as RFC 3339 strings")
		assert.Contains(t, since, "T")

		rows, err = db.Query("SELECT ->knows->v.* AS friends FROM v:1", nil)
		require.NoError(t, err)
		assert.Len(t, rows, 1)
	})
}
