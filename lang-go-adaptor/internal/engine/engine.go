// Package engine checks only captured bytes. All imports resolve inside one session.
package engine

import (
	"bytes"
	"codeana.local/go-adaptor/internal/inputs"
	pb "codeana.local/go-adaptor/internal/wire"
	"context"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"go/types"
	"runtime"
	"sort"
	"strings"
)

type session struct {
	ctx       context.Context
	graph     inputs.Graph
	frozen    inputs.Frozen
	fs        *token.FileSet
	packages  map[string]*inputs.Package
	loaded    map[string]*types.Package
	visiting  map[string]bool
	importErr error
	sources   map[string][]byte
	ids       map[token.Pos]string
	canonical map[string]string
	facts     []*pb.Fact
	units     []unit
}
type unit struct {
	pkg  *inputs.Package
	info *types.Info
	file *ast.File
	path string
}
type importer struct {
	s *session
	p *inputs.Package
}

func (i importer) Import(path string) (*types.Package, error) {
	if path == "unsafe" {
		return types.Unsafe, nil
	}
	id := i.p.Imports[path]
	if id == "" {
		i.s.importErr = fmt.Errorf("GO_UNFROZEN_IMPORT %s", path)
		return nil, i.s.importErr
	}
	pkg, err := i.s.check(id)
	if err != nil {
		i.s.importErr = err
	}
	return pkg, err
}
func Analyze(ctx context.Context, descriptor []byte) ([]*pb.Fact, error) {
	s := &session{ctx: ctx, fs: token.NewFileSet(), packages: map[string]*inputs.Package{}, loaded: map[string]*types.Package{}, visiting: map[string]bool{}, sources: map[string][]byte{}, ids: map[token.Pos]string{}, canonical: map[string]string{}}
	if err := json.Unmarshal(descriptor, &s.frozen); err != nil {
		return nil, err
	}
	g, e := inputs.Read(s.frozen.Graph, inputs.MaxGraph)
	if e != nil || inputs.Hash(g) != s.frozen.Hash || s.frozen.Version != 1 {
		return nil, fmt.Errorf("GO_FROZEN_GRAPH")
	}
	if e = json.Unmarshal(g, &s.graph); e != nil {
		return nil, e
	}
	if s.graph.Version != 1 || s.graph.Toolchain != runtime.Version() || types.SizesFor("gc", s.graph.GOARCH) == nil {
		return nil, fmt.Errorf("GO_TOOLCHAIN")
	}
	for path, ref := range s.frozen.Files {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		b, e := inputs.Read(ref.Blob, inputs.MaxSource)
		if e != nil || inputs.Hash(b) != ref.Hash || ref.Hash != s.graph.Inventory[path] || s.graph.Selected[path] != ref.World {
			return nil, fmt.Errorf("GO_FROZEN_SOURCE %s", path)
		}
		s.sources[path] = b
	}
	for i := range s.graph.Packages {
		p := &s.graph.Packages[i]
		if p.ID == "" || s.packages[p.ID] != nil {
			return nil, fmt.Errorf("GO_DUPLICATE_PACKAGE")
		}
		s.packages[p.ID] = p
	}
	for _, p := range s.graph.Packages {
		if p.Project {
			if _, e := s.check(p.ID); e != nil {
				return nil, e
			}
		}
	}
	sort.Slice(s.units, func(i, j int) bool { return s.units[i].path < s.units[j].path })
	for _, u := range s.units {
		if e := s.declarations(u); e != nil {
			return nil, e
		}
	}
	for _, u := range s.units {
		if e := s.relations(u); e != nil {
			return nil, e
		}
	}
	return s.facts, ctx.Err()
}
func (s *session) check(id string) (*types.Package, error) {
	if p := s.loaded[id]; p != nil {
		return p, nil
	}
	if e := s.ctx.Err(); e != nil {
		return nil, e
	}
	p := s.packages[id]
	if p == nil || s.visiting[id] || len(s.visiting) >= 512 {
		return nil, fmt.Errorf("GO_PACKAGE_GRAPH: %s", id)
	}
	s.visiting[id] = true
	defer delete(s.visiting, id)
	var files []*ast.File
	published := map[string]bool{}
	info := &types.Info{}
	if p.Project {
		info = &types.Info{Defs: map[*ast.Ident]types.Object{}, Uses: map[*ast.Ident]types.Object{}, Selections: map[*ast.SelectorExpr]*types.Selection{}, Types: map[ast.Expr]types.TypeAndValue{}, Instances: map[*ast.Ident]types.Instance{}, Implicits: map[ast.Node]types.Object{}}
	}
	for _, path := range p.Files {
		if e := s.ctx.Err(); e != nil {
			return nil, e
		}
		mode := parser.SkipObjectResolution
		data := s.sources[path]
		if !p.Project {
			data = []byte(s.graph.Auxiliary[path])
		} else {
			mode |= parser.ParseComments
		}
		if len(data) == 0 {
			return nil, fmt.Errorf("GO_PACKAGE_FILE: %s", path)
		}
		f, err := parser.ParseFile(s.fs, path, data, mode)
		if f == nil || f.Name == nil || f.Name.Name == "" {
			return nil, fmt.Errorf("GO_PARSE %s: %w", path, err)
		}
		files = append(files, f)
		if !p.Project || !s.frozen.Files[path].Publish || (p.ForTest != "") != strings.HasSuffix(path, "_test.go") {
			continue
		}
		published[path] = true
		s.units = append(s.units, unit{p, info, f, path})
		if err != nil {
			s.diagnostic(path, "GO_PARSE", err.Error())
		}
	}
	if len(files) == 0 {
		return nil, fmt.Errorf("GO_EMPTY_PACKAGE: %s", id)
	}
	config := types.Config{Sizes: types.SizesFor("gc", s.graph.GOARCH), GoVersion: p.Version, Importer: importer{s, p}, IgnoreFuncBodies: !p.Project}
	config.Error = func(err error) {
		if t, ok := err.(types.Error); ok {
			path := s.fs.PositionFor(t.Pos, false).Filename
			if published[path] {
				s.diagnostic(path, "GO_TYPE", t.Msg)
			}
		}
	}
	checked, err := config.Check(p.Path, s.fs, files, info)
	if s.importErr != nil {
		return nil, s.importErr
	}
	if checked == nil || (!p.Project && err != nil) {
		return nil, fmt.Errorf("GO_CHECK %s: %w", id, err)
	}
	s.loaded[id] = checked
	return checked, nil
}
func (s *session) diagnostic(path, code, msg string) {
	if len(msg) > 2048 {
		msg = strings.ToValidUTF8(msg[:2048], "?")
	}
	s.facts = append(s.facts, &pb.Fact{File: path, Record: &pb.Fact_Diagnostic{Diagnostic: &pb.Diagnostic{Reason: code, Message: msg}}})
}
func (s *session) fact(path string, n ast.Node) *pb.Fact {
	f := s.fs.File(n.Pos())
	a, b := f.Offset(n.Pos()), f.Offset(n.End())
	if c, ok := n.(*ast.Comment); ok {
		src := s.sources[path][a:]
		if strings.HasPrefix(c.Text, "//") {
			end := bytes.IndexByte(src, '\n')
			if end < 0 {
				end = len(src)
			}
			b = a + len(bytes.TrimSuffix(src[:end], []byte("\r")))
		} else if end := bytes.Index(src, []byte("*/")); end >= 0 {
			b = a + end + 2
		}
	}
	out := &pb.Fact{File: path, Start: uint32(a), End: uint32(b)}
	s.facts = append(s.facts, out)
	return out
}
func (s *session) key(pos token.Pos) string {
	p := s.fs.PositionFor(pos, false)
	return fmt.Sprintf("%s@%d", p.Filename, p.Offset)
}
func (s *session) target(obj types.Object) string {
	if obj == nil {
		return ""
	}
	if fn, ok := obj.(*types.Func); ok {
		obj = fn.Origin()
	}
	return s.canonical[s.key(obj.Pos())]
}
func pathName(p *types.Package) string { return p.Path() }
