// Command fixture3x writes small stores with a SurrealDB 3.x build of this
// wrapper, used by the 4.x tests (SURREALDB_3X_FIXTURES) to check that 3.x
// stores are refused untouched and that the experimental upgrade works.
//
// It must be built against a 3.x checkout (see go.mod and `make fixtures-3x`)
// and writes <out>/rocksdb and <out>/surrealkv. It refuses to write into a
// directory that already exists.
package main

import (
	"fmt"
	"os"
	"path/filepath"

	surrealdb "github.com/madeindigio/surrealdb-embedded-golang"
)

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "usage: fixture3x <out-dir>")
		os.Exit(2)
	}
	out := os.Args[1]
	for _, engine := range []string{"rocksdb", "surrealkv"} {
		dir := filepath.Join(out, engine)
		if _, err := os.Stat(dir); err == nil {
			fail(fmt.Errorf("%s already exists", dir))
		}
		db, err := surrealdb.NewFromURL(engine + "://" + dir)
		if err != nil {
			fail(err)
		}
		if err := db.Use("fx", "fx"); err != nil {
			fail(err)
		}
		if _, err := db.Query("CREATE person:alice SET name = 'Alice', age = 30; CREATE person:bob SET name = 'Bob';", nil); err != nil {
			fail(err)
		}
		v, _ := db.Version()
		fmt.Printf("%s: written with %v\n", dir, v)
		db.Close()
	}
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "fixture3x:", err)
	os.Exit(1)
}
