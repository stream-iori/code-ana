package main

import (
	"strings"
	"testing"
	"unsafe"
)

func TestDeclarationBuffers(t *testing.T) {
	checkBuffers(t, codeana_ts_declarations)
}

// Infer the cgo typedefs without importing C from a test file.
func checkBuffers[B ~uint8, N ~uint32, S ~int32](t *testing.T, parse func(*B, N, *B, N, *B, N) S) {
	path := []byte("src.ts")
	body := []byte("export function Foo() {}")
	out := make([]byte, 4096)
	call := func(text []byte, size N) S {
		return parse((*B)(unsafe.Pointer(&path[0])), N(len(path)), (*B)(unsafe.Pointer(&text[0])), N(len(text)), (*B)(unsafe.Pointer(&out[0])), size)
	}
	if n := call(body, 4096); n <= 0 || !strings.Contains(string(out[:n]), "Foo") {
		t.Fatal(n)
	}
	if call(body, 1) != -2 || call([]byte("function ("), 4096) != -1 || parse(nil, 0, nil, 0, nil, 0) != -3 {
		t.Fatal("unexpected declaration status")
	}
}
