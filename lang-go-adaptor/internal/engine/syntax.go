package engine

import (
	"bytes"
	"encoding/json"
	"go/ast"
	"go/format"
	"go/parser"
	"go/token"
)

// SyntaxDeclarations works entirely on one blob. It does not import, resolve or load packages.
func SyntaxDeclarations(path, source string) ([]byte, int) {
	fset := token.NewFileSet()
	file, err := parser.ParseFile(fset, path, source, parser.SkipObjectResolution)
	if err != nil {
		return nil, -1
	}
	rows := make([]map[string]any, 0)
	render := func(node any) string {
		var out bytes.Buffer
		if err := format.Node(&out, token.NewFileSet(), node); err != nil {
			panic(err)
		}
		return out.String()
	}
	emit := func(owner, kind, name, header string, node ast.Node) {
		if name == "_" || len(rows) > 8192 {
			return
		}
		scope := []string{file.Name.Name}
		if owner != "" {
			scope = append(scope, owner)
		}
		rows = append(rows, map[string]any{"scope": scope, "kind": kind, "name": name, "header": header,
			"start_byte": fset.PositionFor(node.Pos(), false).Offset, "end_byte": fset.PositionFor(node.End(), false).Offset,
			"digest": "", "line": 0})
	}
	for _, decl := range file.Decls {
		switch item := decl.(type) {
		case *ast.FuncDecl:
			owner := ""
			if item.Recv != nil {
				t := item.Recv.List[0].Type
				if p, ok := t.(*ast.StarExpr); ok {
					t = p.X
				}
				switch x := t.(type) {
				case *ast.IndexExpr:
					t = x.X
				case *ast.IndexListExpr:
					t = x.X
				}
				owner = render(t)
			}
			head := *item
			head.Body = nil
			emit(owner, "function_declaration", item.Name.Name, render(&head), item)
		case *ast.GenDecl:
			for _, spec := range item.Specs {
				switch s := spec.(type) {
				case *ast.TypeSpec:
					var fields *ast.FieldList
					head := *s
					switch typ := s.Type.(type) {
					case *ast.StructType:
						fields = typ.Fields
						head.Type = &ast.StructType{Fields: &ast.FieldList{}}
					case *ast.InterfaceType:
						fields = typ.Methods
						head.Type = &ast.InterfaceType{Methods: &ast.FieldList{}}
					}
					emit("", "type", s.Name.Name, "type "+render(&head), s)
					if fields != nil {
						for _, f := range fields.List {
							tag := ""
							if f.Tag != nil {
								tag = " " + f.Tag.Value
							}
							if len(f.Names) == 0 {
								emit(s.Name.Name, "embedded", render(f.Type), render(f.Type)+tag, f)
							}
							for _, n := range f.Names {
								emit(s.Name.Name, "field", n.Name, n.Name+" "+render(f.Type)+tag, f)
							}
						}
					}
				case *ast.ValueSpec:
					typ := ""
					if s.Type != nil {
						typ = " " + render(s.Type)
					}
					for _, n := range s.Names {
						emit("", item.Tok.String(), n.Name, item.Tok.String()+" "+n.Name+typ, s)
					}
				}
			}
		}
	}
	if len(rows) > 8192 {
		return nil, -2
	}
	data, err := json.Marshal(rows)
	if err != nil {
		return nil, -3
	}
	return data, 0
}
