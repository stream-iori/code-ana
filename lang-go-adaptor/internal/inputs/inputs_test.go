package inputs

import (
	"os"
	"path/filepath"
	"testing"
)

func TestBoundedRead(t *testing.T) {
	dir := t.TempDir()
	p := filepath.Join(dir, "p")
	for _, s := range []string{"abc", "too long", "\xff"} {
		if e := os.WriteFile(p, []byte(s), 0600); e != nil {
			t.Fatal(e)
		}
		if b, e := Read(p, 3); (e == nil) != (s == "abc") || e == nil && Hash(b) != Hash([]byte(s)) {
			t.Fatal(b, e)
		}
	}
	for _, p := range []string{dir, filepath.Join(dir, "absent")} {
		if _, e := Read(p, 100); e == nil {
			t.Fatal(p)
		}
	}
}
