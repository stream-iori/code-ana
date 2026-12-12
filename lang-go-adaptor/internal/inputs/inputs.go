// Package inputs contains the data exchanged at the preparation boundary.
// No types in this package resolve modules or execute the target.
package inputs

import (
	"crypto/sha256"
	"fmt"
	"io"
	"os"
	"unicode/utf8"
)

const MaxGraph = 32 << 20
const MaxSource = 8 << 20

type Package struct {
	ID, Path, ForTest, Version, Module, ModuleVersion string
	Project                                           bool
	Imports                                           map[string]string
	Files                                             []string
}
type Graph struct {
	Version                       int
	GOOS, GOARCH, Tags, Toolchain string
	Packages                      []Package
	Auxiliary                     map[string]string
	Inventory                     map[string]string `json:"inventory"`
	Selected                      map[string]string `json:"selected"`
}
type File struct {
	Blob, Hash, World string
	Publish           bool
}
type Frozen struct {
	Version                      int
	Module, Graph, Hash, Adapter string
	Files                        map[string]File
}

func Hash(data []byte) string { return fmt.Sprintf("%x", sha256.Sum256(data)) }
func Read(path string, max int64) ([]byte, error) {
	st, e := os.Lstat(path)
	if e != nil {
		return nil, e
	}
	if !st.Mode().IsRegular() || st.Size() > max {
		return nil, fmt.Errorf("GO_INPUT_FILE: %s", path)
	}
	f, e := os.Open(path)
	if e != nil {
		return nil, e
	}
	defer f.Close()
	b, e := io.ReadAll(io.LimitReader(f, max+1))
	if e != nil {
		return nil, e
	}
	if int64(len(b)) != st.Size() || !utf8.Valid(b) {
		return nil, fmt.Errorf("GO_INPUT_CHANGED: %s", path)
	}
	return b, nil
}
