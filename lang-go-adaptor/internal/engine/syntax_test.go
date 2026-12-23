package engine

import (
	"bytes"
	"strings"
	"testing"
)

func TestDeclarationsByReceiverAndField(t *testing.T) {
	source := "package p\ntype T[X any] struct { Other; A, B X }\ntype I interface { F() }\ntype U = int\nvar Count int\nconst Flag=true\nfunc Top(){}\nfunc (t *T[X]) F() { panic(42) }\nfunc (t Pair[K,V]) F() {}"
	data, status := SyntaxDeclarations("test.go", source)
	if status != 0 || bytes.Contains(data, []byte("panic")) {
		t.Fatalf("%d: %s", status, data)
	}
	for _, want := range []string{`"scope":["p","T"]`, `"scope":["p","Pair"]`, `"name":"A"`, `"name":"B"`, `"name":"Other"`, `"name":"Count"`, `"name":"Flag"`, `"name":"U"`} {
		if !bytes.Contains(data, []byte(want)) {
			t.Fatalf("missing %s in %s", want, data)
		}
	}
	if _, status := SyntaxDeclarations("bad.go", "package"); status != -1 {
		t.Fatal(status)
	}
	if _, status := SyntaxDeclarations("big.go", "package p\n"+strings.Repeat("var a int\n", 8193)); status != -2 {
		t.Fatal(status)
	}
}
