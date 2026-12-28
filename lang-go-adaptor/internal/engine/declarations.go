package engine

import (
	pb "codeana.local/go-adaptor/internal/wire"
	"fmt"
	"go/ast"
	"go/types"
	"strings"
)

func kind(obj types.Object) string {
	switch o := obj.(type) {
	case *types.Func:
		if o.Signature().Recv() != nil {
			return "method"
		}
		return "function"
	case *types.Var:
		if o.IsField() {
			return "field"
		}
		return "variable"
	case *types.Const:
		return "constant"
	case *types.PkgName:
		return "import"
	case *types.TypeName:
		if o.IsAlias() {
			return "type_alias"
		}
		if _, ok := o.Type().(*types.TypeParam); ok {
			return "type_parameter"
		}
		switch o.Type().Underlying().(type) {
		case *types.Struct:
			return "struct"
		case *types.Interface:
			return "interface"
		}
		return "type"
	}
	return ""
}

// Only package initializers introduce a new execution owner. A tuple result
// has one evaluation site even when several bindings consume it.
func initializerOwner(s *session, u unit, v *ast.ValueSpec, i int) (string, bool) {
	if len(v.Names) == len(v.Values) && v.Names[i].Name != "_" {
		return s.ids[v.Names[i].Pos()], false
	}
	return u.pkg.Path + ".#initializer@" + s.key(v.Values[i].Pos()), true
}

func (s *session) declarations(u unit) error {
	fileID := u.pkg.Path + "#" + u.path
	s.ids[u.file.Pos()] = fileID
	s.fact(u.path, u.file.Name).Record = &pb.Fact_Declaration{Declaration: &pb.Declaration{Key: fileID, Name: u.file.Name.Name, Qualified: u.pkg.Path, Package: u.pkg.Path, Kind: "package", Visibility: "package"}}
	stack := []string{fileID}
	ast.Inspect(u.file, func(n ast.Node) bool {
		if n == nil {
			stack = stack[:len(stack)-1]
			return false
		}
		if s.ctx.Err() != nil {
			return false
		}
		parent := stack[len(stack)-1]
		owner := parent
		declare := func(id *ast.Ident, obj types.Object, node ast.Node, typ string, local bool) string {
			if id == nil || id.Name == "_" || typ == "" {
				return owner
			}
			name := id.Name
			qualified := u.pkg.Path + "." + name
			signature := ""
			if obj != nil {
				signature = types.ObjectString(obj, pathName)
				if fn, ok := obj.(*types.Func); ok && fn.Signature().Recv() != nil {
					recv := types.TypeString(fn.Signature().Recv().Type(), pathName)
					qualified = strings.TrimPrefix(recv, "*") + "." + name
				}
			}
			if typ == "field" || typ == "method" && owner != fileID {
				qualified = owner + "." + name
			}
			key := qualified
			visibility := "package"
			if ast.IsExported(name) {
				visibility = "public"
			}
			if local || typ == "import" || name == "init" || obj == nil {
				key = qualified + "#" + s.key(id.Pos())
				if local || typ == "import" {
					visibility = "local"
				}
			}
			if _, ok := s.canonical[s.key(id.Pos())]; ok {
				return owner
			}
			s.ids[id.Pos()] = key
			s.canonical[s.key(id.Pos())] = key
			d := &pb.Declaration{Key: key, Name: name, Qualified: qualified, Package: u.pkg.Path, Kind: typ, Visibility: visibility, Parent: owner, Signature: signature}
			imp, isImport := node.(*ast.ImportSpec)
			_, literal := node.(*ast.FuncLit)
			if !literal && (!isImport || imp.Name != nil) {
				d.NameStart = uint32(s.fs.PositionFor(id.Pos(), false).Offset)
				d.NameEnd = uint32(s.fs.PositionFor(id.End(), false).Offset)
			}
			s.fact(u.path, node).Record = &pb.Fact_Declaration{Declaration: d}
			return key
		}
		switch v := n.(type) {
		case *ast.FuncDecl:
			obj := u.info.Defs[v.Name]
			typ := "function"
			if v.Recv != nil {
				typ = "method"
			}
			owner = declare(v.Name, obj, n, typ, false)
			s.ids[v.Pos()] = owner
		case *ast.FuncLit:
			name := fmt.Sprintf("func@%d", s.fs.PositionFor(v.Pos(), false).Offset)
			owner = declare(&ast.Ident{Name: name, NamePos: v.Pos()}, nil, n, "function", true)
			s.ids[v.Pos()] = owner
		case *ast.TypeSpec:
			obj := u.info.Defs[v.Name]
			typ := kind(obj)
			if typ == "" {
				typ = "type"
			}
			owner = declare(v.Name, obj, n, typ, parent != fileID)
			s.ids[v.Pos()] = owner
		case *ast.ValueSpec:
			for _, id := range v.Names {
				obj := u.info.Defs[id]
				k := declare(id, obj, n, kind(obj), parent != fileID)
				if id == v.Names[0] {
					s.ids[v.Pos()] = k
				}
			}
			if parent == fileID {
				for i, expr := range v.Values {
					if key, shared := initializerOwner(s, u, v, i); shared {
						s.fact(u.path, expr).Record = &pb.Fact_Declaration{Declaration: &pb.Declaration{
							Key: key, Name: "<initializer>", Qualified: key, Package: u.pkg.Path, Kind: "source_region", Visibility: "local", Parent: fileID,
						}}
					}
				}
			}
		case *ast.ImportSpec:
			if v.Name != nil {
				declare(v.Name, u.info.Defs[v.Name], n, "import", true)
			} else if obj := u.info.Implicits[v]; obj != nil {
				declare(&ast.Ident{Name: obj.Name(), NamePos: obj.Pos()}, obj, v, "import", true)
			}
		case *ast.Field:
			for _, id := range v.Names {
				obj := u.info.Defs[id]
				t := kind(obj)
				if t == "variable" {
					t = "parameter"
				}
				k := declare(id, obj, n, t, t == "parameter" || t == "type_parameter")
				if id == v.Names[0] {
					s.ids[v.Pos()] = k
				}
			}
		case *ast.Ident:
			if o := u.info.Defs[v]; o != nil && s.ids[v.Pos()] == "" {
				declare(v, o, n, kind(o), true)
			}
		}
		stack = append(stack, owner)
		return true
	})
	return s.ctx.Err()
}
