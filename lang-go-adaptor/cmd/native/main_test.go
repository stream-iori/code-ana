package main

import (
	"codeana.local/go-adaptor/internal/inputs"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"unsafe"
)

func TestSealedStream(t *testing.T) {
	if CodeanaGoABI() != 1 {
		t.Fatal("abi")
	}
	h := CodeanaGoStart(100)
	CodeanaGoCancel(h)
	if CodeanaGoAnalyze(h, nil, 0, nil, nil, 0) != -1 {
		t.Fatal("invalid request")
	}
	CodeanaGoRelease(h)
	dir := t.TempDir()
	path := filepath.Join(dir, "go.rows")
	if _, e := write(t.Context(), nil, path); e == nil {
		t.Fatal("invalid descriptor")
	}
	src := []byte("package sample\nfunc Run(){}\n")
	hash := inputs.Hash(src)
	blob := filepath.Join(dir, "blob")
	graph := filepath.Join(dir, "graph")
	g := inputs.Graph{Version: 1, Toolchain: runtime.Version(), GOARCH: "amd64", Inventory: map[string]string{"p.go": hash}, Selected: map[string]string{"p.go": "main"}, Packages: []inputs.Package{{ID: "p", Path: "p", Project: true, Files: []string{"p.go"}}}}
	b, _ := json.Marshal(g)
	f := inputs.Frozen{Version: 1, Graph: graph, Hash: inputs.Hash(b), Files: map[string]inputs.File{"p.go": {Blob: blob, Hash: hash, Publish: true, World: "main"}}}
	data, _ := json.Marshal(f)
	for p, v := range map[string][]byte{blob: src, graph: b} {
		if e := os.WriteFile(p, v, 0600); e != nil {
			t.Fatal(e)
		}
	}
	job := CodeanaGoStart(5000)
	defer CodeanaGoRelease(job)
	invoke := func(data []byte) string {
		file := append([]byte(path+".ffi"), 0)
		var result [512]byte
		n := CodeanaGoAnalyze(job, (*char)(unsafe.Pointer(&data[0])), size(len(data)), (*char)(unsafe.Pointer(&file[0])), (*char)(unsafe.Pointer(&result[0])), 512)
		if n <= 0 {
			t.Fatal(n)
		}
		return string(result[:n])
	}
	if !strings.HasPrefix(invoke([]byte("{}")), "error ") {
		t.Fatal("bad request")
	}
	native := invoke(data)
	descriptor, e := write(t.Context(), data, path)
	if native != descriptor {
		t.Fatal(native, descriptor)
	}
	if e != nil {
		t.Fatal(e)
	}
	b, e = os.ReadFile(path)
	if e != nil || !strings.HasPrefix(string(b), "GOF1") || descriptor != fmt.Sprintf("2 %d %s", len(b), inputs.Hash(b)) {
		t.Fatal(descriptor, e)
	}
	if _, e := write(t.Context(), data, path); e == nil {
		t.Fatal("overwrote sealed stream")
	}
}
