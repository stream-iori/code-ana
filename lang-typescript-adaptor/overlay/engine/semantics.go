package engine

import (
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"sort"
	"strings"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
	"github.com/microsoft/typescript-go/internal/ast"
	"github.com/microsoft/typescript-go/internal/bundled"
	"github.com/microsoft/typescript-go/internal/checker"
	"github.com/microsoft/typescript-go/internal/scanner"
)

// These detached records contain neither compiler handles nor machine paths.
// Declaration identity and merged-symbol identity are separate: overload and
// declaration-merging provenance is never collapsed into a chosen first node.
type SemanticDeclaration struct {
	ID, SymbolGroup, Parent, File, Name, QualifiedName, Kind string
	Module, Scope, World, Language, Visibility               string
	Span, NameSpan                                           SourceSpan
	ValueSpace, TypeSpace, NamespaceSpace                    bool
	Implementation, DeclarationFile, Synthetic, Resolved     bool
	ParameterProperty                                        bool
	Depth                                                    int
}
type SemanticCall struct {
	ID, Caller, File, World, Language, SyntaxKind             string
	Span                                                      SourceSpan
	Target, SelectedDeclaration, TargetKind, Reason, External string
	Ordinal                                                   uint64
}
type SemanticFacts struct {
	Declarations     []SemanticDeclaration
	Calls            []SemanticCall
	References       []SemanticReference
	Comments         []SemanticComment
	Diagnostics      []SemanticDiagnostic
	externalEvidence map[string]*pb.ExternalSymbolFact
}

type semanticFile struct {
	source   *ast.SourceFile
	identity *pb.FileIdentity
	logical  string
	index    sourceIndex
}
type semanticBuilder struct {
	program    *Program
	facts      SemanticFacts
	files      []*semanticFile
	byNode     map[*ast.Node]int
	properties map[*ast.Node]int
	modules    map[*ast.SourceFile]int
	identities map[string]uint64
}

// Length-prefixed UTF-8 components give an unambiguous, language-independent
// identity encoding. No Go IDs, heap addresses, SDK path or scratch is included.
func semanticKey(namespace string, parts ...string) string {
	h := sha256.New()
	var size [8]byte
	for _, part := range parts {
		binary.BigEndian.PutUint64(size[:], uint64(len(part)))
		h.Write(size[:])
		h.Write([]byte(part))
	}
	return namespace + "_" + hex.EncodeToString(h.Sum(nil))
}
func (b *semanticBuilder) collectFiles(sources []*ast.SourceFile) error {
	p := b.program
	for _, source := range sources {
		if strings.HasPrefix(source.FileName(), bundled.LibPath()+"/") {
			continue
		}
		identity := p.files[p.frozen.resolve(source.FileName())]
		if identity == nil || identity.Role != pb.FileRole_PUBLISH {
			continue
		}
		root := p.publicationRoot
		if root == "" {
			root = p.context.Root
		}
		logical := strings.TrimPrefix(identity.Path, root+"/")
		if logical == identity.Path {
			return invalid("published source outside context root")
		}
		index := sourceIndex{text: source.Text(), execution: p.execution}
		b.files = append(b.files, &semanticFile{source, identity, logical, index})
	}
	if err := p.execution.Check(); err != nil {
		return err
	}
	sort.Slice(b.files, func(i, j int) bool { return b.files[i].logical < b.files[j].logical })
	return nil
}

func (b *semanticBuilder) bindFile(ctx context.Context, file *semanticFile) error {
	p := b.program
	syntax := p.program.GetSyntacticDiagnostics(ctx, file.source)
	if err := b.diagnostics(file, syntax, "syntax"); err != nil {
		return err
	}
	errors := p.program.GetSemanticDiagnostics(ctx, file.source)
	if err := b.diagnostics(file, errors, "check"); err != nil {
		return err
	}
	if err := p.execution.Check(); err != nil {
		return err
	}
	callErrors := append(append(make([]*ast.Diagnostic, 0, len(syntax)+len(errors)), syntax...), errors...)
	c, done := p.program.GetTypeCheckerForFile(ctx, file.source)
	defer done()
	if err := b.moduleExports(c, file); err != nil {
		return err
	}
	return b.bindTree(c, file, callErrors)
}

func (b *semanticBuilder) bindTree(c *checker.Checker, file *semanticFile, callErrors []*ast.Diagnostic) error {
	p := b.program
	var ordinal uint64
	var visit func(*ast.Node, uint32) error
	visit = func(node *ast.Node, depth uint32) error {
		if err := p.execution.Depth(depth); err != nil {
			return err
		}
		if err := p.execution.Check(); err != nil {
			return err
		}
		if index, ok := b.byNode[node]; ok && node.Kind != ast.KindSourceFile && b.facts.Declarations[index].Kind != "source_region" {
			group, flags, err := b.symbolGroup(c, node)
			if err != nil {
				return err
			}
			decl := &b.facts.Declarations[index]
			decl.SymbolGroup = group
			decl.Resolved = group != ""
			decl.ValueSpace = flags&ast.SymbolFlagsValue != 0
			decl.TypeSpace = flags&ast.SymbolFlagsType != 0
			decl.NamespaceSpace = flags&ast.SymbolFlagsNamespace != 0
			if property, ok := b.properties[node]; ok {
				if err := b.bindParameterProperty(c, node, property); err != nil {
					return err
				}
			}
		}
		gap := ""
		if node.Kind == ast.KindTaggedTemplateExpression {
			gap = "TYPESCRIPT_TAGGED_TEMPLATE_UNSUPPORTED"
		}
		if gap != "" {
			if err := p.execution.Check(); err != nil {
				return err
			}
			span, err := file.index.span(scanner.SkipTrivia(file.source.Text(), node.Pos()), node.End())
			if err != nil {
				return err
			}
			d := file.identity
			b.facts.Diagnostics = append(b.facts.Diagnostics, SemanticDiagnostic{File: file.logical, Module: d.Module, Scope: d.Scope, World: d.World, Language: languageName(d.Language), Severity: "warning", Code: gap, Phase: "extract", Reason: gap, Message: "Source construct is retained with incomplete semantic extraction", Span: span})
		}
		reference, err := b.reference(c, file, node)
		if err != nil {
			return err
		}
		if reference != nil {
			b.facts.References = append(b.facts.References, *reference)
		}
		if node.Kind == ast.KindCallExpression || node.Kind == ast.KindNewExpression {
			if err := p.execution.Check(); err != nil {
				return err
			}
			call, err := b.call(c, file, node, callErrors, ordinal)
			if err != nil {
				return err
			}
			ordinal++
			b.facts.Calls = append(b.facts.Calls, call)
		}
		var failure error
		node.ForEachChild(func(child *ast.Node) bool { failure = visit(child, depth+1); return failure != nil })
		return failure
	}
	return visit(file.source.AsNode(), 1)
}

func (p *Program) collectDeclarations() (*semanticBuilder, error) {
	sources := p.program.SourceFiles()
	if err := p.execution.Check(); err != nil {
		return nil, err
	}
	b := &semanticBuilder{
		program:    p,
		byNode:     make(map[*ast.Node]int),
		properties: make(map[*ast.Node]int),
		modules:    make(map[*ast.SourceFile]int),
		identities: make(map[string]uint64),
	}
	if err := b.collectFiles(sources); err != nil {
		return nil, err
	}
	for _, file := range b.files {
		if err := b.collect(file); err != nil {
			return nil, err
		}
	}
	return b, nil
}

func (p *Program) Semantics(ctx context.Context) (*SemanticFacts, error) {
	b, err := p.collectDeclarations()
	if err != nil {
		return nil, err
	}
	for _, file := range b.files {
		if err := b.comments(file); err != nil {
			return nil, err
		}
	}
	for _, file := range b.files {
		if err := b.bindFile(ctx, file); err != nil {
			return nil, err
		}
		if err := p.frozen.Check(); err != nil {
			return nil, err
		}
	}
	if err := b.contextDiagnostics(ctx); err != nil {
		return nil, err
	}
	return &b.facts, nil
}

func (b *semanticBuilder) contextDiagnostics(ctx context.Context) error {
	p := b.program
	if len(b.files) > 0 {
		if err := b.diagnostics(nil, p.program.GetGlobalDiagnostics(ctx), "context"); err != nil {
			return err
		}
		if err := b.diagnostics(nil, p.program.GetProgramDiagnostics(), "context"); err != nil {
			return err
		}
	}
	if err := p.frozen.Check(); err != nil {
		return err
	}
	if err := p.execution.Check(); err != nil {
		return err
	}
	return nil
}
