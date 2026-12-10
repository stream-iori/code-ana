package engine

import (
	"context"
	"errors"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
)

func writeSemanticFacts(ctx context.Context, analyze *pb.Analyze, execution *Execution) (_ *pb.Archive, failure error) {
	if analyze.SemanticProfile == "" {
		return nil, invalid("semantic profile required")
	}

	timings := newAnalysisTimings()
	defer timings.save(analyze.Scratch)
	timings.checkpoint("typescript_go_program_start", [2]int{})
	started := timings.start()
	program, err := OpenProgram(analyze.Project, execution)
	timings.finish("program_ns", started)
	if err != nil {
		return nil, err
	}
	if !absolute(analyze.PublicationRoot) || !beneath(program.context.Root, analyze.PublicationRoot) {
		return nil, invalid("explicit publication root required")
	}
	program.publicationRoot = analyze.PublicationRoot
	if analyze.CheckpointSpool != "" {
		return writeCheckpointedFacts(ctx, analyze, program)
	}

	started = timings.start()
	timings.checkpoint("typescript_go_semantics_start", [2]int{})
	facts, err := program.Semantics(ctx)
	timings.finish("semantics_ns", started)
	if err != nil {
		return nil, err
	}

	started = timings.start()
	timings.checkpoint("typescript_go_archive_start", [2]int{len(facts.Declarations), len(facts.References) + len(facts.Calls)})
	defer timings.finish("archive_ns", started)
	defer timings.checkpoint("typescript_go_archive_end", [2]int{})
	writer, err := NewArchive(analyze.Scratch, execution)
	if err != nil {
		return nil, err
	}
	defer func() { failure = errors.Join(failure, writer.Close()) }()
	if err := writeFacts(facts, writer); err != nil {
		return nil, err
	}

	return writer.Seal()
}

func byteRange(span SourceSpan) *pb.ByteRange {
	return &pb.ByteRange{Start: span.Start.Byte, End: span.End.Byte}
}

func writeFacts(facts *SemanticFacts, writer *ArchiveWriter) error {
	for _, d := range facts.Declarations {
		record := &pb.DeclarationFact{
			File: d.File, Id: d.ID, SymbolGroup: d.SymbolGroup, Parent: d.Parent,
			Name: d.Name, QualifiedName: d.QualifiedName, Kind: d.Kind, Visibility: d.Visibility,
			Span: byteRange(d.Span), NameSpan: byteRange(d.NameSpan), ValueSpace: d.ValueSpace,
			TypeSpace: d.TypeSpace, NamespaceSpace: d.NamespaceSpace, Implementation: d.Implementation,
			DeclarationFile: d.DeclarationFile, Synthetic: d.Synthetic, Resolved: d.Resolved,
			ParameterProperty: d.ParameterProperty, Depth: uint32(d.Depth),
		}
		if err := writer.Write(&pb.Fact{Record: &pb.Fact_Declaration{Declaration: record}}); err != nil {
			return err
		}
	}
	for _, r := range facts.References {
		record := &pb.ReferenceFact{
			File: r.File, Id: r.ID, Source: r.Source, Caller: r.Caller, Role: r.Role,
			Resolution: r.Resolution, Span: byteRange(r.Span), Targets: r.Targets,
			External: r.External, Name: r.Name,
		}
		for _, id := range r.External {
			record.ExternalEvidence = append(record.ExternalEvidence, facts.externalEvidence[id])
		}
		if err := writer.Write(&pb.Fact{Record: &pb.Fact_Reference{Reference: record}}); err != nil {
			return err
		}
	}
	for _, c := range facts.Calls {
		record := &pb.CallFact{
			File: c.File, Id: c.ID, Caller: c.Caller, SyntaxKind: c.SyntaxKind,
			Span: byteRange(c.Span), Target: c.Target, SelectedDeclaration: c.SelectedDeclaration,
			TargetKind: c.TargetKind, Reason: c.Reason, External: c.External, Ordinal: c.Ordinal,
			ExternalEvidence: facts.externalEvidence[c.External],
		}
		if err := writer.Write(&pb.Fact{Record: &pb.Fact_Call{Call: record}}); err != nil {
			return err
		}
	}
	for _, c := range facts.Comments {
		if err := writer.execution.Check(); err != nil {
			return err
		}
		record := &pb.CommentFact{
			File: c.File, Kind: c.Kind, Body: c.Body, Span: byteRange(c.Span),
			BodyMap: make([]*pb.CommentSegment, 0, len(c.BodyMap)), Documents: c.Documents,
			EnclosingCallable: c.EnclosingCallable,
		}
		for _, item := range c.BodyMap {
			record.BodyMap = append(record.BodyMap, &pb.CommentSegment{
				BodyStart: uint64(item.BodyStart), BodyEnd: uint64(item.BodyEnd),
				SourceStart: uint64(item.SourceStart), SourceEnd: uint64(item.SourceEnd),
			})
		}
		if err := writer.Write(&pb.Fact{Record: &pb.Fact_Comment{Comment: record}}); err != nil {
			return err
		}
	}
	for _, d := range facts.Diagnostics {
		record := &pb.DiagnosticFact{
			File: d.File, Severity: d.Severity, Code: d.Code, Phase: d.Phase, Reason: d.Reason, Message: d.Message,
		}
		if d.File != "" {
			record.Span = byteRange(d.Span)
		}
		if err := writer.Write(&pb.Fact{Record: &pb.Fact_Diagnostic{Diagnostic: record}}); err != nil {
			return err
		}
	}
	return nil
}
