package engine

import (
	"bufio"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
	"google.golang.org/protobuf/proto"
)

const maxBatchBytes = 2 << 30

type factRange struct {
	start, bytes int64
	count        uint64
}

type batchArchive struct {
	path   string
	ranges [5]factRange
}

func writeCheckpointedFacts(ctx context.Context, analyze *pb.Analyze, program *Program) (_ *pb.Archive, failure error) {
	spoolPath := analyze.CheckpointSpool
	if !filepath.IsAbs(spoolPath) || !beneath(spoolPath, filepath.Dir(filepath.Dir(analyze.Scratch))) {
		return nil, invalid("invalid TypeScript checkpoint spool")
	}
	info, err := os.Lstat(spoolPath)
	if err != nil {
		return nil, err
	}
	if !info.IsDir() {
		return nil, invalid("checkpoint spool must be a directory")
	}
	spool, err := os.OpenRoot(spoolPath)
	if err != nil {
		return nil, err
	}
	defer spool.Close()
	b, err := program.collectDeclarations()
	if err != nil {
		return nil, err
	}

	writer, err := NewArchive(analyze.Scratch, program.execution)
	if err != nil {
		return nil, err
	}
	defer func() { failure = errors.Join(failure, writer.Close()) }()
	staging, err := os.MkdirTemp(analyze.Scratch, "batches-")
	if err != nil {
		return nil, err
	}
	defer os.RemoveAll(staging)
	declarationIDs := make([]string, len(b.facts.Declarations))
	for i, declaration := range b.facts.Declarations {
		declarationIDs[i] = declaration.ID
	}
	catalogue := semanticKey("typescript-checkpoint-catalogue", declarationIDs...)
	var batches []batchArchive
	declStart := 0
	size := 64
	if len(b.files) <= size {
		size = max(1, (len(b.files)+1)/2)
	}
	for group := range slices.Chunk(b.files, size) {
		if err := program.execution.Check(); err != nil {
			return nil, err
		}
		members := []string{analyze.SemanticProfile, catalogue}
		files := make(map[string]bool, len(group))
		for _, file := range group {
			members = append(members, file.logical, file.identity.Sha256, file.identity.World)
			files[file.logical] = true
		}
		id := strings.TrimPrefix(semanticKey("typescript-file-facts-v1", members...), "typescript-file-facts-v1_")
		declEnd := declStart
		for declEnd < len(b.facts.Declarations) && files[b.facts.Declarations[declEnd].File] {
			declEnd++
		}
		declarations := b.facts.Declarations[declStart:declEnd]
		declStart = declEnd
		restore := id + ".restore"
		file, err := spool.Open(restore)
		if err != nil && !errors.Is(err, os.ErrNotExist) {
			return nil, err
		}
		if file != nil {
			batch, scanErr := scanFactBatch(file, files, declarations, program.execution)
			file.Close()
			if scanErr != nil {
				return nil, scanErr
			}
			batch.path = filepath.Join(spoolPath, restore)
			marker, err := spool.OpenFile(id+".hit", os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
			if err != nil {
				return nil, err
			}
			if err := marker.Close(); err != nil {
				return nil, err
			}
			if err := waitCheckpoint(spool, id+".hit", program.execution); err != nil {
				return nil, err
			}
			batches = append(batches, batch)
			continue
		}
		fmt.Fprintln(os.Stderr, "codeana-typescript-batch=bind", id)
		for _, source := range group {
			if err := b.comments(source); err != nil {
				return nil, err
			}
			if err := b.bindFile(ctx, source); err != nil {
				return nil, err
			}
			if err := program.frozen.Check(); err != nil {
				return nil, err
			}
		}
		dir := filepath.Join(staging, id)
		if err := os.Mkdir(dir, 0700); err != nil {
			return nil, err
		}
		groupFacts := b.facts
		groupFacts.Declarations = declarations
		b.facts = SemanticFacts{Declarations: b.facts.Declarations}
		batch, err := saveFactBatch(dir, id, spool, groupFacts, files, program.execution)
		if err != nil {
			return nil, err
		}
		batches = append(batches, batch)
	}
	if declStart != len(b.facts.Declarations) {
		return nil, invalid("unassigned checkpoint declarations")
	}
	if err := b.contextDiagnostics(ctx); err != nil {
		return nil, err
	}
	for phase := range 5 {
		for _, batch := range batches {
			if err := writer.appendFactRange(batch.path, batch.ranges[phase]); err != nil {
				return nil, err
			}
		}
	}
	if err := writeFacts(&SemanticFacts{Diagnostics: b.facts.Diagnostics}, writer); err != nil {
		return nil, err
	}
	return writer.Seal()
}

func saveFactBatch(dir, id string, spool *os.Root, facts SemanticFacts, files map[string]bool, execution *Execution) (_ batchArchive, failure error) {
	writer, err := NewArchive(dir, execution)
	if err != nil {
		return batchArchive{}, err
	}
	defer func() { failure = errors.Join(failure, writer.Close()) }()
	if err := writeFacts(&facts, writer); err != nil {
		return batchArchive{}, err
	}
	descriptor, err := writer.Seal()
	if err != nil {
		return batchArchive{}, err
	}
	path := filepath.Join(dir, descriptor.Path)
	file, err := os.Open(path)
	if err != nil {
		return batchArchive{}, err
	}
	defer file.Close()
	batch, err := scanFactBatch(file, files, facts.Declarations, execution)
	if err != nil {
		return batchArchive{}, err
	}
	batch.path = path
	// Scratch and the exchange are owned by the same daemon and reside in its home.
	pending, offer := id+".pending", id+".offer"
	if err := os.Link(path, filepath.Join(spool.Name(), pending)); err != nil {
		return batchArchive{}, err
	}
	if err := spool.Rename(pending, offer); err != nil {
		return batchArchive{}, err
	}
	return batch, waitCheckpoint(spool, offer, execution)
}

func waitCheckpoint(spool *os.Root, name string, execution *Execution) error {
	for {
		if err := execution.Check(); err != nil {
			return err
		}
		_, err := spool.Lstat(name)
		if errors.Is(err, os.ErrNotExist) {
			return nil
		}
		if err != nil {
			return err
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func scanFactBatch(file *os.File, files map[string]bool, declarations []SemanticDeclaration, execution *Execution) (batchArchive, error) {
	var batch batchArchive
	info, err := file.Stat()
	if err != nil {
		return batch, err
	}
	if !info.Mode().IsRegular() || info.Size() < 4 || info.Size() > maxBatchBytes {
		return batch, invalid("TypeScript checkpoint file size")
	}
	reader := bufio.NewReaderSize(file, 64<<10)
	var prefix [4]byte
	if _, err := io.ReadFull(reader, prefix[:]); err != nil || string(prefix[:]) != factMagic {
		return batch, invalid("TypeScript checkpoint archive magic")
	}
	var frame []byte
	phase, declaration := 0, 0
	for at := int64(4); at < info.Size(); {
		if err := execution.Check(); err != nil {
			return batch, err
		}
		if _, err := io.ReadFull(reader, prefix[:]); err != nil {
			return batch, err
		}
		length := int64(binary.BigEndian.Uint32(prefix[:]))
		if length <= 0 || length > 8<<20 || length > info.Size()-at-4 {
			return batch, invalid("TypeScript checkpoint frame size")
		}
		if int(length) > cap(frame) {
			frame = make([]byte, length)
		}
		frame = frame[:length]
		if _, err := io.ReadFull(reader, frame); err != nil {
			return batch, err
		}
		var fact pb.Fact
		if err := proto.Unmarshal(frame, &fact); err != nil {
			return batch, err
		}
		kind, source := 0, ""
		switch row := fact.Record.(type) {
		case *pb.Fact_Declaration:
			kind, source = 0, row.Declaration.File
			if declaration >= len(declarations) || declarations[declaration].ID != row.Declaration.Id ||
				declarations[declaration].File != source {
				return batch, invalid("TypeScript checkpoint declaration identity")
			}
			d := &declarations[declaration]
			d.SymbolGroup, d.Resolved = row.Declaration.SymbolGroup, row.Declaration.Resolved
			d.ValueSpace, d.TypeSpace, d.NamespaceSpace = row.Declaration.ValueSpace, row.Declaration.TypeSpace, row.Declaration.NamespaceSpace
			declaration++
		case *pb.Fact_Reference:
			kind, source = 1, row.Reference.File
		case *pb.Fact_Call:
			kind, source = 2, row.Call.File
		case *pb.Fact_Comment:
			kind, source = 3, row.Comment.File
		case *pb.Fact_Diagnostic:
			kind, source = 4, row.Diagnostic.File
		default:
			return batch, invalid("TypeScript checkpoint record kind")
		}
		if kind < phase || !files[source] {
			return batch, invalid("TypeScript checkpoint record owner")
		}
		phase = kind
		range_ := &batch.ranges[kind]
		if range_.count == 0 {
			range_.start = at
		}
		range_.count++
		range_.bytes += length + 4
		at += length + 4
	}
	if declaration != len(declarations) {
		return batch, invalid("missing TypeScript checkpoint declarations")
	}
	return batch, nil
}

func (w *ArchiveWriter) appendFactRange(path string, part factRange) error {
	if part.count == 0 {
		return nil
	}
	file, err := os.Open(path)
	if err != nil {
		return err
	}
	defer file.Close()
	reader := io.NewSectionReader(file, part.start, part.bytes)
	buffer := make([]byte, 64<<10)
	for remaining := part.bytes; remaining > 0; {
		if err := w.execution.Check(); err != nil {
			return err
		}
		chunk := buffer[:min(int64(len(buffer)), remaining)]
		if _, err := io.ReadFull(reader, chunk); err != nil {
			return err
		}
		if _, err := w.buffer.Write(chunk); err != nil {
			return err
		}
		w.digest.Write(chunk)
		remaining -= int64(len(chunk))
	}
	w.bytes += uint64(part.bytes)
	w.count += part.count
	return nil
}
