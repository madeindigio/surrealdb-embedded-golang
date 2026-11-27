package surrealdb_test

import (
	"testing"

	surrealdb "github.com/madeindigio/surrealdb-embedded-golang"
	"github.com/stretchr/testify/assert"
	"github.com/stretchr/testify/require"
)

// TestStatementErrorsSurface checks that a failure in any statement of a
// multi-statement query reaches the caller, not only a failure in the first
// one. A THROW inside BEGIN ... COMMIT cancels the transaction; remembrances
// relies on it as a double-spend guard.
func TestStatementErrorsSurface(t *testing.T) {
	db, err := surrealdb.NewMemory()
	require.NoError(t, err)
	defer db.Close()
	require.NoError(t, db.Use("test", "test"))
	_, err = db.Query("DEFINE TABLE t SCHEMALESS", nil)
	require.NoError(t, err)

	t.Run("THROW in a transaction", func(t *testing.T) {
		_, err := db.Query("BEGIN; CREATE t:1; THROW 'boom-1506'; COMMIT;", nil)
		require.Error(t, err)
		assert.Contains(t, err.Error(), "boom-1506", "the cause, not the failed-transaction status")

		rows, err := db.Query("SELECT * FROM t:1", nil)
		require.NoError(t, err)
		assert.Empty(t, rows, "the cancelled transaction must not create the row")
	})

	t.Run("THROW in a transaction with params", func(t *testing.T) {
		_, err := db.Query("BEGIN; CREATE t:2 SET v = $v; IF $v > 0 { THROW 'guard-1506' }; COMMIT;",
			map[string]interface{}{"v": 1})
		require.Error(t, err)
		assert.Contains(t, err.Error(), "guard-1506")
	})

	t.Run("failure in a later statement", func(t *testing.T) {
		_, err := db.Query("CREATE t:3; CREATE t:3;", nil)
		require.Error(t, err)
		assert.Contains(t, err.Error(), "already exists")
	})

	t.Run("committed transaction succeeds", func(t *testing.T) {
		_, err := db.Query("BEGIN; CREATE t:4; COMMIT;", nil)
		require.NoError(t, err)
		rows, err := db.Query("SELECT * FROM t:4", nil)
		require.NoError(t, err)
		assert.Len(t, rows, 1)
	})
}
