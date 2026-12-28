package engine

import (
	pb "codeana.local/go-adaptor/internal/wire"
	"fmt"
	"go/ast"
	"go/token"
	"go/types"
	"strings"
)

func callee(x ast.Expr) (*ast.Ident, *ast.SelectorExpr) {
	switch v := ast.Unparen(x).(type) {
	case *ast.Ident:
		return v, nil
	case *ast.SelectorExpr:
		return v.Sel, v
	case *ast.IndexExpr:
		return callee(v.X)
	case *ast.IndexListExpr:
		return callee(v.X)
	}
	return nil, nil
}
func (s *session) bind(u unit, id *ast.Ident, selector *ast.SelectorExpr, r *pb.Relation) {
	obj := u.info.Uses[id]
	if obj == nil {
		r.Reason = "unresolved"
		return
	}
	if inst, ok := u.info.Instances[id]; ok {
		var args []string
		for i := 0; i < inst.TypeArgs.Len(); i++ {
			args = append(args, types.TypeString(inst.TypeArgs.At(i), pathName))
		}
		r.Arguments = strings.Join(args, ",")
	}
	if sel := u.info.Selections[selector]; sel != nil {
		r.Receiver = types.TypeString(sel.Recv(), pathName)
		r.Selection = fmt.Sprint(sel.Index())
	}
	key := s.target(obj)
	if r.Relation == "CALLS" {
		fn, ok := obj.(*types.Func)
		if !ok {
			r.Reason = "function_value"
			return
		}
		if recv := fn.Signature().Recv(); recv != nil {
			if _, ok := recv.Type().Underlying().(*types.Interface); ok {
				r.Selected = key
				r.Reason = "interface_dispatch"
				return
			}
		}
	}
	if key != "" {
		r.Target = key
		return
	}
	if obj.Pkg() != nil && obj.Pos().IsValid() {
		r.External = types.ObjectString(obj, pathName)
		r.OriginHash = s.frozen.Hash
	} else {
		r.Reason = "unresolved"
	}
}

func (s *session) relations(u unit) error {
	type frame struct {
		owner string
		n     ast.Node
	}
	fileID := s.ids[u.file.Pos()]
	stack := []frame{{fileID, nil}}
	initializers := map[ast.Node]string{}
	calls := map[*ast.Ident]bool{}
	writes := map[*ast.Ident]string{}
	mark := func(x ast.Expr, role string) {
		switch x := ast.Unparen(x).(type) {
		case *ast.Ident:
			writes[x] = role
		case *ast.SelectorExpr:
			writes[x.Sel] = role
		}
	}
	docs := map[*ast.CommentGroup]string{}
	var functions []ast.Node
	ast.Inspect(u.file, func(n ast.Node) bool {
		if n == nil {
			stack = stack[:len(stack)-1]
			return false
		}
		if s.ctx.Err() != nil {
			return false
		}
		parent := stack[len(stack)-1]
		owner := parent.owner
		if key := initializers[n]; key != "" {
			owner = key
		}
		emit := func(r *pb.Relation) {
			if r.Owner == "" {
				r.Owner = owner
			}
			s.fact(u.path, n).Record = &pb.Fact_Relation{Relation: r}
		}
		switch v := n.(type) {
		case *ast.File:
			docs[v.Doc] = fileID
		case *ast.FuncDecl:
			owner = s.ids[v.Pos()]
			docs[v.Doc] = owner
			functions = append(functions, n)
			if v.Recv != nil && len(v.Recv.List) > 0 {
				if id, _ := callee(receiverBase(v.Recv.List[0].Type)); id != nil {
					if key := s.target(u.info.Uses[id]); key != "" {
						emit(&pb.Relation{Relation: "CONTAINS", Owner: key, Target: owner, Role: "method"})

					}
				}
			}
		case *ast.FuncLit:
			owner = s.ids[v.Pos()]
			functions = append(functions, n)
		case *ast.GenDecl:
			if len(v.Specs) == 1 {
				docs[v.Doc] = s.ids[v.Specs[0].Pos()]
			}
		case *ast.TypeSpec:
			owner = s.ids[v.Pos()]
			docs[v.Doc] = owner
		case *ast.ValueSpec:
			if key := s.ids[v.Pos()]; key != "" {
				docs[v.Doc] = key
				if owner == fileID {
					for i, expr := range v.Values {
						id, shared := initializerOwner(s, u, v, i)
						initializers[expr] = id
						if shared && len(v.Values) == 1 {
							for _, name := range v.Names {
								if name.Name != "_" {
									emit(&pb.Relation{Relation: "INITIALIZES", Owner: id, Target: s.ids[name.Pos()], Role: "initializer"})
								}
							}
						}
					}
				}
			}
		case *ast.Field:
			docs[v.Doc] = s.ids[v.Pos()]
		case *ast.AssignStmt:
			role := "write"
			if v.Tok != token.ASSIGN && v.Tok != token.DEFINE {
				role = "read_write"
			}
			for _, lhs := range v.Lhs {
				mark(lhs, role)
			}
		case *ast.IncDecStmt:
			mark(v.X, "read_write")
		case *ast.RangeStmt:
			if v.Tok == token.ASSIGN {
				mark(v.Key, "write")
				mark(v.Value, "write")
			}
		case *ast.CallExpr:
			id, sel := callee(v.Fun)
			if u.info.Types[v.Fun].IsType() {
				break
			}
			if id != nil {
				if _, ok := u.info.Uses[id].(*types.Builtin); ok {
					break
				}
				calls[id] = true
			}
			r := &pb.Relation{Relation: "CALLS", Role: "call"}
			switch parent.n.(type) {
			case *ast.GoStmt:
				r.Role = "go"
			case *ast.DeferStmt:
				r.Role = "defer"
			}
			if fn, ok := ast.Unparen(v.Fun).(*ast.FuncLit); ok {
				r.Target = s.ids[fn.Pos()]
			} else if id == nil {
				r.Reason = "function_value"
			} else {
				s.bind(u, id, sel, r)
			}
			emit(r)
		case *ast.Ident:
			obj := u.info.Uses[v]
			if obj == nil || calls[v] || obj.Pkg() == nil {
				break
			}
			r := &pb.Relation{Relation: "REFERENCES", Role: "read"}
			if _, ok := obj.(*types.TypeName); ok {
				r.Role = "type"
			}
			if role, ok := writes[v]; ok {
				r.Role = role
			}
			sel, _ := parent.n.(*ast.SelectorExpr)
			s.bind(u, v, sel, r)
			emit(r)
		}
		stack = append(stack, frame{owner, n})
		return true
	})
	for _, group := range u.file.Comments {
		owner := docs[group]
		doc := owner != ""
		if !doc {
			for _, fn := range functions {
				if fn.Pos() <= group.Pos() && fn.End() >= group.End() {
					owner = s.ids[fn.Pos()]
				}
			}
		}
		for _, c := range group.List {
			s.fact(u.path, c).Record = &pb.Fact_Comment{Comment: &pb.Comment{Owner: owner, Doc: doc}}
		}
	}
	return s.ctx.Err()
}
func receiverBase(expr ast.Expr) ast.Expr {
	if star, ok := expr.(*ast.StarExpr); ok {
		return star.X
	}
	return expr
}
