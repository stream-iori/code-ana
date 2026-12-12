package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"codeana.local/go-adaptor/internal/inputs"
)

func TestPrepare(t *testing.T) {
	t.Chdir(t.TempDir())
	write := func(file, body string) {
		t.Helper()
		if e := os.MkdirAll(filepath.Dir(file), 0700); e != nil {
			t.Fatal(e)
		}
		if e := os.WriteFile(file, []byte(body), 0600); e != nil {
			t.Fatal(e)
		}
	}
	args := []string{".", "out", "", "", "extra", "test"}
	reject := func(args []string, reason string) {
		t.Helper()
		if err := prepare(args, runtime.GOROOT(), nil); err == nil || !strings.Contains(err.Error(), reason) {
			t.Fatal(args, reason, err)
		}
	}
	reject(nil, "expected")
	reject(append([]string{"../other"}, args[1:]...), "GO_ROOT")
	reject(args, "GO_MODULE_REQUIRED")
	write("go.mod", "module example.org/lib\ngo 1.23\nreplace example.org/dep => ../other\n")
	reject(args, "GO_REPLACE_UNSUPPORTED")
	write("go.mod", "module example.org/lib\ngo 1.23\n")
	write("nested/go.mod", "")
	reject(args, "GO_MULTIMODULE_UNSUPPORTED")
	os.Remove("nested/go.mod")
	write("go.work", "")
	reject(args, "GO_UNSUPPORTED_LAYOUT")
	os.Remove("go.work")
	write("_hidden.go", "invalid")
	write("testdata/excluded.go", "invalid")
	write("x.go", "//go:generate touch unexpected\npackage lib\nfunc X() {}")
	write("a.go", "//go:build extra\n\npackage lib\n")
	write("b.go", "//go:build other\n\npackage lib\n")
	write("x_test.go", "package lib\nfunc ExampleX(){X()}\n")
	write("outer_test.go", "package lib_test\nimport \"example.org/lib\"\nfunc ExampleOuter(){lib.X()}\n")
	sdk := t.TempDir()
	if e := run(args, sdk); e == nil {
		t.Fatal("missing SDK")
	}
	write(filepath.Join(sdk, "stdlib.json"), "null")
	if e := run(args, sdk); e == nil {
		t.Fatal("empty stdlib")
	}
	write(filepath.Join(sdk, "stdlib.json"), "{"+"\"x\":\"bad\"}")
	if e := os.Symlink(runtime.GOROOT(), filepath.Join(sdk, "toolchain")); e != nil {
		t.Fatal(e)
	}
	if e := run(args, sdk); e == nil || !strings.Contains(e.Error(), "GO_STDLIB_DIGEST") {
		t.Fatal(e)
	}
	t.Setenv("GOFLAGS", "-bad-flag")
	t.Setenv("GOPATH", t.TempDir())
	if err := prepare(args, runtime.GOROOT(), nil); err != nil {
		t.Fatal(err)
	}
	b, e := os.ReadFile("out")
	if e != nil {
		t.Fatal(e)
	}
	var g inputs.Graph
	if e = json.Unmarshal(b, &g); e != nil {
		t.Fatal(e)
	}
	if len(g.Inventory) != 6 || len(g.Selected) != 4 || g.Selected["b.go"] != "" || g.Selected["a.go"] == "" || !strings.Contains(g.Selected["outer_test.go"], "-test-") || len(g.Auxiliary) == 0 {
		t.Fatal(g.Inventory, g.Selected)
	}
	if _, e := os.Stat("unexpected"); !os.IsNotExist(e) {
		t.Fatal("ran generate")
	}
	args[5] = "main"
	args[2] = "linux"
	args[3] = "amd64"
	args[4] = ""
	t.Setenv("GOPATH", "")
	if err := prepare(args, runtime.GOROOT(), nil); err != nil {
		t.Fatal(err)
	}
	b, _ = os.ReadFile("out")
	g = inputs.Graph{}
	if err := json.Unmarshal(b, &g); err != nil || len(g.Selected) != 1 || g.Selected["x.go"] != "go-linux-amd64" {
		t.Fatal(err, g.Selected)
	}
	write("x.go", "package lib\nimport _ \"example.org/unavailable\"\n")
	reject(args, "exit status")
	if err := prepare(args, t.TempDir(), nil); err == nil {
		t.Fatal("missing toolchain accepted")
	}
}
