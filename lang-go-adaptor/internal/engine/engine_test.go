package engine

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"codeana.local/go-adaptor/internal/inputs"
)

func store(t *testing.T, path string, b []byte) string {
	t.Helper()
	if err := os.WriteFile(path, b, 0600); err != nil {
		t.Fatal(err)
	}
	return inputs.Hash(b)
}
func encode(t *testing.T, v any) []byte {
	t.Helper()
	b, e := json.Marshal(v)
	if e != nil {
		t.Fatal(e)
	}
	return b
}

func fixture(t *testing.T, src string) (inputs.Frozen, inputs.Graph) {
	t.Helper()
	dir := t.TempDir()
	blob := filepath.Join(dir, "source")
	h := store(t, blob, []byte(src))
	f := inputs.Frozen{Version: 1, Graph: filepath.Join(dir, "graph"), Files: map[string]inputs.File{"project.go": {Blob: blob, Hash: h, World: "main", Publish: true}}}
	g := inputs.Graph{Version: 1, Toolchain: runtime.Version(), GOARCH: "amd64", Inventory: map[string]string{"project.go": h}, Selected: map[string]string{"project.go": "main"},
		Packages: []inputs.Package{
			{ID: "project", Path: "project", Version: "go1.23", Project: true, Files: []string{"project.go"}, Imports: map[string]string{"aux": "aux"}},
			{ID: "aux", Path: "aux", Files: []string{"aux/api.go"}},
		}, Auxiliary: map[string]string{"aux/api.go": "package aux\nfunc External(v int) int { panic(v) }"}}
	f.Hash = store(t, f.Graph, encode(t, g))
	return f, g
}

func TestFrozenStaticBindings(t *testing.T) {
	src := `// Package demo.
package demo
import "aux"
import u "unsafe"
type Sender interface { Send() }
type Inner struct { Count int }
type Alias = Inner
type Amount int
const Max = 1
var N = Max
type Queue struct { *Inner }
func (*Inner) Send() {}
func init() {}
func init() {}
func Id[T,U any](v T, _ U) T { return v }
/* Run 中😀 */
func Run(s Sender,q Queue,f func(),xs []func()) {
    // indirect
    s.Send()
    f()
    xs[0]()
    go q.Send()
    defer q.Send()
    N=aux.External(Id[int,int](1,2))
    n:=Id[int](N,2)
    _=u.Sizeof(n)
    _=Amount(n)
    var l=func(){ N++ }
    l()
    func(){ q.Send() }()
}
`
	src = strings.ReplaceAll(src, "\n", "\r\n")
	f, _ := fixture(t, src)
	facts, err := Analyze(t.Context(), encode(t, f))
	if err != nil {
		t.Fatal(err)
	}
	kinds, keys, sites := map[string]bool{}, map[string]bool{}, map[string]bool{}
	for _, v := range facts {
		text := src[v.Start:v.End]
		if v.File != "project.go" {
			t.Fatal(v)
		}
		if d := v.GetDiagnostic(); d != nil {
			t.Fatal(d)
		}
		if d := v.GetDeclaration(); d != nil {
			if keys[d.Key] {
				t.Fatal(d)
			}
			keys[d.Key] = true
			kinds[d.Kind] = true
		}
		if c := v.GetComment(); c != nil {
			if strings.HasSuffix(text, "\r") || c.Owner == "" {
				t.Fatal(v)
			}
			sites[text] = true
		}
		if r := v.GetRelation(); r != nil {
			if !keys[r.Owner] || r.Target != "" && !keys[r.Target] {
				t.Fatal(v)
			}
			if r.Relation != "CALLS" {
				continue
			}
			sites[r.Role+" "+text] = true
			switch text {
			case "s.Send()":
				if r.Reason != "interface_dispatch" || r.Selected == "" || r.Target != "" {
					t.Fatal(r)
				}
			case "q.Send()":
				if r.Selection != "[0 0]" || r.Target != "project.Inner.Send" {
					t.Fatal(r)
				}
			case "f()", "l()", "xs[0]()":
				if r.Reason != "function_value" {
					t.Fatal(r)
				}
			case "Id[int,int](1,2)", "Id[int](N,2)":
				if r.Arguments != "int,int" || r.Target != "project.Id" {
					t.Fatal(r)
				}
			case "aux.External(Id[int,int](1,2))":
				if r.External == "" || r.OriginHash == "" {
					t.Fatal(r)
				}
			case "func(){ q.Send() }()":
				if r.Target == "" {
					t.Fatal(r)
				}
			default:
				t.Fatal(text, r)
			}
		}
	}
	for _, k := range strings.Fields("constant type type_alias struct interface parameter type_parameter method field function import variable package") {
		if !kinds[k] {
			t.Fatal(k)
		}
	}
	for _, v := range []string{"go q.Send()", "defer q.Send()", "call s.Send()", "call Id[int,int](1,2)", "// indirect", "/* Run 中😀 */"} {
		if !sites[v] {
			t.Fatal(v)
		}
	}
}
func TestRejectCorruptionAndCancellation(t *testing.T) {
	f, g := fixture(t, "package demo\nfunc Run(){ Missing() }")
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if _, e := Analyze(ctx, encode(t, f)); !errors.Is(e, context.Canceled) {
		t.Fatal(e)
	}
	facts, e := Analyze(t.Context(), encode(t, f))
	if e != nil || len(facts) == 0 || facts[0].GetDiagnostic().Reason != "GO_TYPE" {
		t.Fatal(e, facts)
	}
	reject := func(data []byte) {
		t.Helper()
		if _, e := Analyze(t.Context(), data); e == nil {
			t.Fatal("accepted invalid descriptor")
		}
	}
	reject([]byte("{"))
	reject([]byte("{}"))
	for _, mutate := range []func(*inputs.Graph){
		func(g *inputs.Graph) { g.GOARCH = "invalid" },
		func(g *inputs.Graph) { g.Packages = append(g.Packages, g.Packages[0]) },
		func(g *inputs.Graph) { g.Packages[0].Files = nil },
		func(g *inputs.Graph) { g.Packages[0].Files = []string{"missing"} },
		func(g *inputs.Graph) { g.Selected = nil },
	} {
		copy := g
		copy.Packages = append([]inputs.Package{}, g.Packages...)
		mutate(&copy)
		f.Hash = store(t, f.Graph, encode(t, copy))
		reject(encode(t, f))
	}
	f.Hash = store(t, f.Graph, encode(t, g))
	store(t, f.Files["project.go"].Blob, []byte("package other"))
	reject(encode(t, f))
}

func TestGraphDependencyErrors(t *testing.T) {
	for _, body := range []string{"import _ \"missing\"", "import _ \"aux\"", "import _ \"self\""} {
		f, g := fixture(t, "package p\n"+body)
		g.Packages[0].Imports["self"] = "project"
		delete(g.Auxiliary, "aux/api.go")
		f.Hash = store(t, f.Graph, encode(t, g))
		if _, e := Analyze(t.Context(), encode(t, f)); e == nil {
			t.Fatal(body)
		}
	}
	f, _ := fixture(t, "not a package")
	if _, e := Analyze(t.Context(), encode(t, f)); e == nil {
		t.Fatal("no package")
	}
	f.Hash = store(t, f.Graph, []byte("{"))
	if _, e := Analyze(t.Context(), encode(t, f)); e == nil {
		t.Fatal("invalid graph")
	}
}
func TestPartialAndClosures(t *testing.T) {
	f, _ := fixture(t, "package p\ntype T int\nfunc (T) F() {}\nvar G = func(){}\nfunc F(){ (func() func(){return G})()(); var i = ")
	facts, e := Analyze(t.Context(), encode(t, f))
	if e != nil {
		t.Fatal(e)
	}
	if len(facts) == 0 || facts[0].GetDiagnostic().Reason != "GO_PARSE" {
		t.Fatal(facts)
	}
}

func TestAssignmentRoles(t *testing.T) {
	src := `package demo
type Point struct { Value int }
var P Point
var Index int
var Values []int
func Change() {
 P.Value += 2
 (P.Value)--
 Values[Index] = 5
 for Index, P.Value = range Values {}
}
`
	f, _ := fixture(t, src)
	facts, err := Analyze(t.Context(), encode(t, f))
	if err != nil {
		t.Fatal(err)
	}
	counts := map[string]int{}
	for _, fact := range facts {
		if d := fact.GetDiagnostic(); d != nil {
			t.Fatal(d)
		}
		if r := fact.GetRelation(); r != nil && r.Relation == "REFERENCES" {
			counts[src[fact.Start:fact.End]+" "+r.Role]++
		}
	}
	for key, expected := range map[string]int{"Value read_write": 2, "P read": 3, "Value write": 1, "Index read": 1, "Index write": 1, "Values read": 2, "Values write": 0, "P write": 0} {
		if counts[key] != expected {
			t.Errorf("%s expected %d, got %v", key, expected, counts)
		}
	}
}

func TestInitializerOwnership(t *testing.T) {
	src := `package demo
func f() int { return 1 }
func g() int { return 2 }
func pair() (int, int) { return 1, 2 }
var a,b = f(),g()
var c,d = pair()
var _ = g()
var e,h = f(),f()
func init() { f() }
func init() { g() }
var run = func(){ f() }
`
	frozen, _ := fixture(t, src)
	facts, err := Analyze(t.Context(), encode(t, frozen))
	if err != nil {
		t.Fatal(err)
	}
	var owners []string
	for _, v := range facts {
		if d := v.GetDiagnostic(); d != nil {
			t.Fatal(d)
		}
		if r := v.GetRelation(); r != nil && r.Relation == "CALLS" {
			owners = append(owners, r.Owner)
			t.Logf("%s -> %s", src[v.Start:v.End], r.Owner)
		}
	}
	if len(owners) != 9 || owners[0] != "project.a" || owners[1] != "project.b" ||
		!strings.HasPrefix(owners[2], "project.#initializer@") ||
		!strings.HasPrefix(owners[3], "project.#initializer@") || owners[2] == owners[3] ||
		owners[4] != "project.e" || owners[5] != "project.h" || owners[6] == owners[7] ||
		!strings.HasPrefix(owners[8], "project.func@") {
		t.Fatalf("wrong owners: %v", owners)
	}
}
