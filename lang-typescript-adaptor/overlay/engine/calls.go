package engine

import (
	"path"
	"slices"
	"strconv"
	"strings"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
	"github.com/microsoft/typescript-go/internal/ast"
	"github.com/microsoft/typescript-go/internal/bundled"
	"github.com/microsoft/typescript-go/internal/checker"
	"github.com/microsoft/typescript-go/internal/diagnostics"
	"github.com/microsoft/typescript-go/internal/scanner"
)

func moduleVariable(node *ast.Node, file *semanticFile) bool {
	if node.Kind != ast.KindVariableDeclaration || node.Parent == nil || node.Parent.Parent == nil {
		return false
	}
	statement := node.Parent.Parent
	return statement.Kind == ast.KindVariableStatement && (statement.Parent == file.source.AsNode() ||
		statement.Parent != nil && statement.Parent.Kind == ast.KindModuleBlock)
}

func (b *semanticBuilder) caller(node *ast.Node, file *semanticFile) string {
	for owner := node.Parent; owner != nil; owner = owner.Parent {
		index, ok := b.byNode[owner]
		if !ok {
			continue
		}
		d := &b.facts.Declarations[index]
		switch d.Kind {
		case "function", "method", "constructor", "get_accessor", "set_accessor", "source_region", "namespace", "enum_member":
			return d.ID
		case "property":
			if owner.Kind == ast.KindPropertyDeclaration {
				return d.ID
			}
		case "parameter":
			if owner.Kind == ast.KindParameter && owner.AsParameterDeclaration().Initializer != nil {
				return d.ID
			}
		case "variable":
			// Local assignments stay with the enclosing executable.
			if moduleVariable(owner, file) {
				return d.ID
			}
		}
	}
	return b.facts.Declarations[b.modules[file.source]].ID
}
func (b *semanticBuilder) external(node *ast.Node) string {
	file := ast.GetSourceFileOfNode(node)
	if file == nil {
		return ""
	}
	name := "<anonymous>"
	if node.Name() != nil {
		name = node.Name().Text()
	}
	logical := ""
	evidence := &pb.ExternalSymbolFact{Kind: externalKind(node)}
	if strings.HasPrefix(file.FileName(), bundled.LibPath()+"/") {
		logical = "typescript-lib/" + path.Base(file.FileName()) + "@" + RuntimeIdentity().StandardLibraryDigest
		evidence.OriginKind = "standard_library"
		evidence.OriginIdentity = path.Base(file.FileName())
		evidence.Sha256 = RuntimeIdentity().StandardLibraryDigest
	} else if identity := b.program.files[b.program.frozen.resolve(file.FileName())]; identity != nil {
		logical = strings.TrimPrefix(identity.Path, b.program.context.Root+"/")
		evidence.OriginKind = "js_declaration"
		evidence.Sha256 = identity.Sha256
		if logical == identity.Path {
			logical = "dependency/" + identity.Sha256
		} else {
			evidence.OriginIdentity = logical
			logical += "@" + identity.Sha256
		}
		if pkg := externalPackage(identity.Path); pkg != "" {
			evidence.OriginKind = "js_package"
			evidence.OriginIdentity = pkg
		}
	}
	if logical == "" {
		return ""
	}
	evidence.Id = logical + "#" + name + ":" + strconv.Itoa(scanner.SkipTrivia(file.Text(), node.Pos()))
	if b.facts.externalEvidence == nil {
		b.facts.externalEvidence = make(map[string]*pb.ExternalSymbolFact)
	}
	b.facts.externalEvidence[evidence.Id] = evidence
	return evidence.Id
}

func externalKind(node *ast.Node) string {
	switch kind := declarationKind(node); kind {
	case "class", "interface", "function", "method", "constructor", "property", "variable", "enum":
		return kind
	case "get_accessor", "set_accessor", "index_signature":
		return "property"
	case "type_alias", "type_parameter":
		return "type"
	case "call_signature", "function_type":
		return "function"
	case "construct_signature":
		return "constructor"
	case "namespace":
		return "module"
	case "enum_member":
		return "field"
	default:
		return "unknown"
	}
}

func externalPackage(file string) string {
	parts := strings.Split(file, "/")
	for i := len(parts) - 3; i >= 0; i-- {
		if parts[i] != "node_modules" || parts[i+1] == "" {
			continue
		}
		name := parts[i+1]
		if strings.HasPrefix(name, "@") && i+2 < len(parts)-1 {
			return name + "/" + parts[i+2]
		} else if !strings.HasPrefix(name, "@") {
			return name
		}
	}
	return ""
}
func (b *semanticBuilder) call(c *checker.Checker, file *semanticFile, node *ast.Node, errors []*ast.Diagnostic, ordinal uint64) (SemanticCall, error) {
	start, end := scanner.SkipTrivia(file.source.Text(), node.Pos()), node.End()
	span, err := file.index.span(start, end)
	if err != nil {
		return SemanticCall{}, err
	}
	call := SemanticCall{ID: semanticKey("ts-call", b.program.context.Unit, file.identity.World, file.logical, strconv.Itoa(start), strconv.Itoa(end), strconv.FormatUint(ordinal, 10)), Caller: b.caller(node, file), File: file.logical, World: file.identity.World, Language: languageName(file.identity.Language), Span: span, TargetKind: "unknown", Reason: "unresolved_signature", Ordinal: ordinal}
	call.SyntaxKind = "call"
	if node.Kind == ast.KindNewExpression {
		call.SyntaxKind = "new"
	}
	t, reason := callableType(c, node, errors, start, end)
	if reason != "" {
		call.Reason = reason
		return call, nil
	}
	return b.selectSignature(c, node, t, call)
}

func callableType(c *checker.Checker, node *ast.Node, errors []*ast.Diagnostic, start, end int) (*checker.Type, string) {
	for _, diagnostic := range errors {
		if diagnostic.Category() == diagnostics.CategoryError && diagnostic.Pos() <= end && diagnostic.End() >= start {
			return nil, "call_type_error"
		}
	}
	expression := node.Expression()
	if expression == nil {
		return nil, "unresolved_signature"
	}
	if ast.IsElementAccessExpression(expression) {
		argument := expression.AsElementAccessExpression().ArgumentExpression
		if argument == nil || (argument.Kind != ast.KindStringLiteral && argument.Kind != ast.KindNumericLiteral) {
			return nil, "dynamic_property"
		}
	}
	t := c.GetTypeAtLocation(expression)
	if t == nil || t.Flags()&(checker.TypeFlagsAnyOrUnknown|checker.TypeFlagsUnionOrIntersection) != 0 {
		return nil, "dynamic_callee_type"
	}
	return t, ""
}

func (b *semanticBuilder) selectSignature(c *checker.Checker, node *ast.Node, t *checker.Type, call SemanticCall) (SemanticCall, error) {
	signature := c.GetResolvedSignature(node)
	if signature == nil {
		return call, nil
	}
	if signature.Declaration() == nil {
		if node.Kind == ast.KindNewExpression {
			return b.implicitConstructor(c, t, call)
		}
		return call, nil
	}
	selected := signature.Declaration()
	if index, ok := b.byNode[selected]; ok {
		call.Target = b.facts.Declarations[index].ID
		call.SelectedDeclaration = call.Target
		call.TargetKind = "declaration"
		call.Reason = "selected_signature"
		if node.Kind == ast.KindNewExpression && selected.Kind == ast.KindClassDeclaration {
			call.Reason = "implicit_constructor_declaration"
		}
	} else {
		call.External = b.external(selected)
		if call.External != "" {
			call.TargetKind = "external"
			call.Reason = "captured_external_declaration"
		}
		return call, nil
	}
	return b.uniqueBody(c, node, selected, call)
}

func (b *semanticBuilder) uniqueBody(c *checker.Checker, node, selected *ast.Node, call SemanticCall) (SemanticCall, error) {
	expression := node.Expression()
	// The compiler may select a body for an inline or immutable local callable.
	// An arbitrary parameter, mutable variable or structural signature remains
	// declaration evidence; selecting its signature is not a runtime proof.
	if index, ok := b.byNode[selected]; ok && b.facts.Declarations[index].Implementation {
		if selected.Kind == ast.KindConstructor && node.Kind == ast.KindNewExpression {
			call.TargetKind, call.Reason = "implementation", "selected_constructor_body"
			return call, nil
		}
		if ast.SkipParentheses(expression) == selected {
			call.TargetKind, call.Reason = "implementation", "inline_callable_body"
			return call, nil
		}
	}
	symbol := c.GetSymbolAtLocation(expression)
	if ast.IsElementAccessExpression(expression) {
		symbol = c.GetSymbolAtLocation(expression.AsElementAccessExpression().ArgumentExpression)
	}
	if symbol != nil && symbol.Flags&ast.SymbolFlagsAlias != 0 {
		symbol = c.GetAliasedSymbol(symbol)
	}
	if symbol != nil && symbol.ValueDeclaration != nil {
		declaration := symbol.ValueDeclaration
		if declaration.Kind == ast.KindVariableDeclaration && ast.GetCombinedNodeFlags(declaration)&ast.NodeFlagsConst != 0 && declaration.Initializer() != nil && ast.SkipParentheses(declaration.Initializer()) == selected {
			if index, ok := b.byNode[selected]; ok && b.facts.Declarations[index].Implementation {
				call.TargetKind, call.Reason = "implementation", "immutable_callable_initializer"
				return call, nil
			}
		}
	}
	if symbol == nil || symbol.Flags&(ast.SymbolFlagsFunction|ast.SymbolFlagsMethod) == 0 {
		return call, nil
	}
	symbol = c.GetMergedSymbol(symbol)
	if symbol == nil || !slices.Contains(symbol.Declarations, selected) {
		return call, nil
	}
	implementationID := ""
	if err := b.program.execution.Check(); err != nil {
		return SemanticCall{}, err
	}
	for _, decl := range symbol.Declarations {
		if index, ok := b.byNode[decl]; ok && b.facts.Declarations[index].Implementation {
			if implementationID != "" {
				call.Reason = "multiple_implementations"
				return call, nil
			}
			implementationID = b.facts.Declarations[index].ID
		}
	}
	if implementationID != "" {
		call.Target = implementationID
		call.TargetKind = "implementation"
		call.Reason = "function_symbol_unique_body"
		if symbol.Flags&ast.SymbolFlagsMethod != 0 {
			call.Reason = "method_symbol_unique_body"
		}
	}
	return call, nil
}

// Semantics completes the declaration table before any endpoint is selected.
// A Checker and all of its Types live in one file callback and are released
// before acquiring the next Checker; detached facts retain only owned values.
