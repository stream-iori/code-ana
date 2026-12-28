package engine

import (
	"slices"
	"sort"
	"strconv"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
	"github.com/microsoft/typescript-go/internal/ast"
	"github.com/microsoft/typescript-go/internal/checker"
	"github.com/microsoft/typescript-go/internal/scanner"
)

func languageName(language pb.SourceLanguage) string {
	if language == pb.SourceLanguage_JAVASCRIPT {
		return "javascript"
	}
	return "typescript"
}
func declarationKind(node *ast.Node) string {
	switch node.Kind {
	case ast.KindClassStaticBlockDeclaration, ast.KindDecorator:
		return "source_region"
	case ast.KindClassDeclaration, ast.KindClassExpression:
		return "class"
	case ast.KindInterfaceDeclaration:
		return "interface"
	case ast.KindFunctionDeclaration, ast.KindFunctionExpression, ast.KindArrowFunction:
		return "function"
	case ast.KindMethodDeclaration, ast.KindMethodSignature:
		return "method"
	case ast.KindConstructor:
		return "constructor"
	case ast.KindGetAccessor:
		return "get_accessor"
	case ast.KindSetAccessor:
		return "set_accessor"
	case ast.KindPropertyDeclaration, ast.KindPropertySignature, ast.KindPropertyAssignment, ast.KindShorthandPropertyAssignment:
		return "property"
	case ast.KindVariableDeclaration, ast.KindBindingElement:
		return "variable"
	case ast.KindParameter:
		return "parameter"
	case ast.KindTypeAliasDeclaration, ast.KindJSTypeAliasDeclaration:
		return "type_alias"
	case ast.KindTypeParameter:
		return "type_parameter"
	case ast.KindEnumDeclaration:
		return "enum"
	case ast.KindEnumMember:
		return "enum_member"
	case ast.KindModuleDeclaration:
		return "namespace"
	case ast.KindImportSpecifier, ast.KindImportClause, ast.KindNamespaceImport, ast.KindImportEqualsDeclaration:
		return "import"
	case ast.KindExportSpecifier:
		return "export"
	case ast.KindCallSignature, ast.KindFunctionType:
		return "call_signature"
	case ast.KindConstructSignature, ast.KindConstructorType:
		return "construct_signature"
	case ast.KindIndexSignature:
		return "index_signature"
	}
	return ""
}
func callable(node *ast.Node) bool { return node != nil && ast.IsFunctionLike(node) }
func implementation(node *ast.Node, file *ast.SourceFile) bool {
	return callable(node) && node.Body() != nil && !file.IsDeclarationFile && ast.GetCombinedModifierFlags(node)&ast.ModifierFlagsAmbient == 0 && node.Flags&ast.NodeFlagsAmbient == 0
}
func semanticVisibility(node *ast.Node, file *ast.SourceFile) string {
	flags := ast.GetCombinedModifierFlags(node)
	if flags&ast.ModifierFlagsPrivate != 0 || (node.Name() != nil && node.Name().Kind == ast.KindPrivateIdentifier) {
		return "private"
	}
	if flags&ast.ModifierFlagsProtected != 0 {
		return "protected"
	}
	if flags&(ast.ModifierFlagsPublic|ast.ModifierFlagsExport) != 0 {
		return "public"
	}
	if node.Kind == ast.KindExportSpecifier {
		return "public"
	}
	if node.Kind == ast.KindEnumMember {
		return "public"
	}
	if parent := node.Parent; parent != nil {
		switch parent.Kind {
		case ast.KindClassDeclaration, ast.KindClassExpression, ast.KindInterfaceDeclaration, ast.KindTypeLiteral, ast.KindObjectLiteralExpression:
			return "public"
		}
	}
	if node.Kind == ast.KindParameter || node.Kind == ast.KindTypeParameter {
		return "local"
	}
	for parent := node.Parent; parent != nil; parent = parent.Parent {
		if callable(parent) {
			return "local"
		}
		if parent.Kind == ast.KindModuleDeclaration {
			return "namespace"
		}
	}
	if ast.IsExternalOrCommonJSModule(file) {
		return "module"
	}
	return "public"
}
func (b *semanticBuilder) declaration(file *semanticFile, node *ast.Node, parent int) (int, error) {
	kind := declarationKind(node)
	if kind == "" {
		return parent, nil
	}
	nameNode := node.Name()
	// A shared initializer executes once. Its bindings still have separate declarations.
	pattern := nameNode != nil && ast.IsBindingPattern(nameNode)
	if pattern {
		if !moduleVariable(node, file) && node.Kind != ast.KindParameter {
			return parent, nil
		}
		kind, nameNode = "source_region", nil
	}
	start, end := scanner.SkipTrivia(file.source.Text(), node.Pos()), node.End()
	if err := b.program.execution.Check(); err != nil {
		return 0, err
	}
	span, err := file.index.span(start, end)
	if err != nil {
		return 0, err
	}
	name := ""
	nameSpan := SourceSpan{span.Start, span.Start}
	synthetic := false
	if nameNode != nil {
		a, z := scanner.SkipTrivia(file.source.Text(), nameNode.Pos()), nameNode.End()
		nameSpan, err = file.index.span(a, z)
		if err != nil {
			return 0, err
		}
		name = nameNode.Text()
		if name == "" {
			name = file.source.Text()[a:z]
		}
	} else {
		if kind == "import" {
			return parent, nil
		} // `import {x}` has no default binding.
		name = "<" + kind + ">"
		if kind == "source_region" {
			name = "<static-block>"
			if pattern {
				name = "<initializer>"
			}
			if node.Kind == ast.KindDecorator {
				name = "<decorator>"
			}
		}
		if ast.GetCombinedModifierFlags(node)&ast.ModifierFlagsDefault != 0 {
			name = "default"
		}
		if kind == "constructor" {
			name = "constructor"
		}

		synthetic = true
		if kind == "constructor" {
			at := start
			if modifiers := node.Modifiers(); modifiers != nil {
				at = scanner.SkipTrivia(file.source.Text(), modifiers.End())
			}
			token := scanner.GetScannerForSourceFile(file.source, at)
			if token.Token() == ast.KindConstructorKeyword || (token.Token() == ast.KindStringLiteral && token.TokenValue() == "constructor") {
				nameSpan, err = file.index.span(token.TokenStart(), token.TokenEnd())
				if err != nil {
					return 0, err
				}
				synthetic = false
			}
		}
	}
	parentDecl := &b.facts.Declarations[parent]
	qualified := parentDecl.QualifiedName + "::" + name
	visibility := semanticVisibility(node, file.source)
	if kind == "parameter" {
		visibility = "local"
	}
	role := "declaration"
	if callable(node) {
		role = "signature"
		if implementation(node, file.source) {
			role = "implementation"
		}
	}
	base := semanticKey("ts-declaration-scope", b.program.context.Unit, file.identity.World, file.logical, parentDecl.ID, kind, name, role)
	ordinal := b.identities[base]
	b.identities[base] = ordinal + 1
	id := semanticKey("ts-declaration", base, strconv.FormatUint(ordinal, 10))

	declaration := SemanticDeclaration{ID: id, Parent: parentDecl.ID, File: file.logical, Name: name, QualifiedName: qualified, Kind: kind, Module: file.identity.Module, Scope: file.identity.Scope, World: file.identity.World, Language: languageName(file.identity.Language), Visibility: visibility, Span: span, NameSpan: nameSpan, Implementation: implementation(node, file.source), DeclarationFile: file.source.IsDeclarationFile, Synthetic: synthetic, Depth: parentDecl.Depth + 1}
	index := len(b.facts.Declarations)
	b.facts.Declarations = append(b.facts.Declarations, declaration)
	b.byNode[node] = index
	if ast.IsParameterPropertyDeclaration(node, node.Parent) {
		if err := b.parameterProperty(node, index); err != nil {
			return 0, err
		}
	}
	return index, nil
}
func (b *semanticBuilder) collect(file *semanticFile) error {
	if err := b.program.execution.Check(); err != nil {
		return err
	}
	span, err := file.index.span(0, len(file.source.Text()))
	if err != nil {
		return err
	}
	id := semanticKey("ts-declaration", b.program.context.Unit, file.identity.World, file.logical, "module")
	module := SemanticDeclaration{ID: id, SymbolGroup: id, File: file.logical, Name: file.logical, QualifiedName: file.logical, Kind: "module", Module: file.identity.Module, Scope: file.identity.Scope, World: file.identity.World, Language: languageName(file.identity.Language), Visibility: "module", Span: span, NameSpan: SourceSpan{span.Start, span.Start}, Synthetic: true, Resolved: true}
	parent := len(b.facts.Declarations)
	b.modules[file.source] = parent
	b.byNode[file.source.AsNode()] = parent
	b.facts.Declarations = append(b.facts.Declarations, module)
	var visit func(*ast.Node, int, uint32) error
	visit = func(node *ast.Node, parent int, depth uint32) error {
		if err := b.program.execution.Depth(depth); err != nil {
			return err
		}
		if err := b.program.execution.Check(); err != nil {
			return err
		}
		owner, err := b.declaration(file, node, parent)
		if err != nil {
			return err
		}
		var failure error
		node.ForEachChild(func(child *ast.Node) bool { failure = visit(child, owner, depth+1); return failure != nil })
		return failure
	}
	return visit(file.source.AsNode(), parent, 1)
}
func (b *semanticBuilder) symbolGroup(c *checker.Checker, node *ast.Node) (string, ast.SymbolFlags, error) {
	if _, ok := b.properties[node]; ok {
		return b.groupForSymbol(c, c.ResolveName(node.Name().Text(), node, ast.SymbolFlagsFunctionScopedVariable, true))
	}
	var symbol *ast.Symbol
	if node.Name() != nil && !ast.IsBindingPattern(node.Name()) {
		symbol = c.GetSymbolAtLocation(node.Name())
	}
	if symbol == nil {
		symbol = node.Symbol()
	}
	if symbol == nil {
		return "", 0, nil
	}
	return b.groupForSymbol(c, symbol)
}
func (b *semanticBuilder) groupForSymbol(c *checker.Checker, symbol *ast.Symbol) (string, ast.SymbolFlags, error) {
	if symbol == nil {
		return "", 0, nil
	}
	symbol = c.GetMergedSymbol(symbol)
	if symbol == nil {
		return "", 0, nil
	}
	if err := b.program.execution.Check(); err != nil {
		return "", 0, err
	}
	ids := make([]string, 0, len(symbol.Declarations))
	for _, decl := range symbol.Declarations {
		if index, ok := b.declarationIndex(symbol, decl); ok {
			ids = append(ids, b.facts.Declarations[index].ID)
		}
	}
	sort.Strings(ids)
	ids = slices.Compact(ids)
	if len(ids) == 0 {
		return "", symbol.Flags, nil
	}
	return semanticKey("ts-symbol", append([]string{b.program.context.Unit}, ids...)...), symbol.Flags, nil
}
