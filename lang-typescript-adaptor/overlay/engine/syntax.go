package engine

import (
	"encoding/json"
	"strings"

	"github.com/microsoft/typescript-go/internal/ast"
	"github.com/microsoft/typescript-go/internal/core"
	"github.com/microsoft/typescript-go/internal/parser"
	"github.com/microsoft/typescript-go/internal/scanner"
	"github.com/microsoft/typescript-go/internal/tspath"
)

// SyntaxDeclarations is independent of Program, Checker and module resolution.
func SyntaxDeclarations(path, text string) ([]byte, int) {
	// The parser requires a normalized absolute name. This path is never read.
	path = tspath.NormalizePath("/__git__/" + path)
	file := parser.ParseSourceFile(ast.SourceFileParseOptions{FileName: path, Path: tspath.Path(path)}, text, core.GetScriptKindFromFileName(path))
	if len(file.Diagnostics()) != 0 {
		return nil, -1
	}
	rows := make([]map[string]any, 0)
	limited := false
	var visit func(*ast.Node, []string)
	visit = func(node *ast.Node, scope []string) {
		if node == nil || limited {
			return
		}
		if len(scope) > 128 || len(rows) >= 8192 {
			limited = true
			return
		}
		if node.Kind == ast.KindVariableStatement || node.Kind == ast.KindVariableDeclarationList || node.Kind == ast.KindModuleBlock {
			node.ForEachChild(func(n *ast.Node) bool { visit(n, scope); return false })
			return
		}
		kind := declarationKind(node)
		if kind == "" || kind == "import" || kind == "export" {
			return
		}
		start := scanner.SkipTrivia(text, node.Pos())
		stop := node.End()
		name := ""
		if n := node.Name(); n != nil {
			name = text[scanner.SkipTrivia(text, n.Pos()):n.End()]
		} else if kind == "constructor" {
			name = "constructor"
		} else if callable(node) {
			name = "default"
		} else {
			return
		}
		var children []*ast.Node
		switch kind {
		case "class", "interface", "enum":
			children = node.Members()
			stop = node.MemberList().Pos()
		case "namespace":
			body := node.AsModuleDeclaration().Body
			if body != nil {
				stop = body.Pos()
				children = []*ast.Node{body}
			}
		case "variable", "property":
			if v := node.Initializer(); v != nil {
				if callable(v) && v.Body() != nil {
					stop = v.Body().Pos()
				} else {
					stop = v.Pos()
				}
			}
		default:
			if callable(node) && node.Body() != nil {
				stop = node.Body().Pos()
			}
		}
		scan := scanner.NewScanner()
		scan.SetText(text[start:stop])
		scan.SetSkipTrivia(true)
		tokens := []string{}
		if node.Kind == ast.KindVariableDeclaration {
			if ast.GetCombinedModifierFlags(node)&ast.ModifierFlagsExport != 0 {
				tokens = append(tokens, "export")
			}
			flags := ast.GetCombinedNodeFlags(node)
			switch {
			case flags&ast.NodeFlagsConst != 0:
				tokens = append(tokens, "const")
			case flags&ast.NodeFlagsLet != 0:
				tokens = append(tokens, "let")
			default:
				tokens = append(tokens, "var")
			}
		}
		for scan.Scan() != ast.KindEndOfFile {
			tokens = append(tokens, text[start+scan.TokenStart():start+scan.TokenEnd()])
		}
		if len(tokens) > 0 && tokens[len(tokens)-1] == ";" {
			tokens = tokens[:len(tokens)-1]
		}
		rows = append(rows, map[string]any{"scope": append([]string{}, scope...), "kind": kind, "name": name, "header": strings.Join(tokens, " "),
			"start_byte": start, "end_byte": node.End(), "digest": "", "line": 0})
		for _, member := range children {
			visit(member, append(scope, name))
		}
	}
	for _, node := range file.Statements.Nodes {
		visit(node, nil)
	}
	if limited {
		return nil, -2
	}
	data, err := json.Marshal(rows)
	if err != nil {
		return nil, -3
	}
	return data, 0
}
