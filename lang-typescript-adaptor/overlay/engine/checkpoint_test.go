package engine

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
)

func TestProgramCheckpointsResumeWithOriginalFactOrder(t *testing.T) {
	sources := map[string]string{
		"a.ts":       "export interface A { x: number }; export interface A { y?: string }; /** get */ export function get(a: A) { return a.x }",
		"b.ts":       "export {get as value} from './a'; export {also} from './types'",
		"c.js":       "import {value, also} from './b'; export const result = also(value({x:1}));",
		"types.d.ts": "export declare function also(n: number): number",
	}
	base, _ := semanticFixture(t, sources, nil)
	facts, err := base.Semantics(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	writer, root := archiveFixture(t)
	if err := writeFacts(facts, writer); err != nil {
		t.Fatal(err)
	}
	expected, err := writer.Seal()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(root, expected.Path)); err != nil {
		t.Fatal(err)
	}

	home := t.TempDir()
	spool := filepath.Join(home, "spool")
	if err := os.Mkdir(spool, 0700); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	progress := make(chan string, 8)
	failures := make(chan error, 1)
	done := make(chan struct{})
	go func() {
		defer close(done)
		keep := true
		for ctx.Err() == nil {
			entries, err := os.ReadDir(spool)
			if err != nil {
				failures <- err
				return
			}
			for _, entry := range entries {
				name := entry.Name()
				path := filepath.Join(spool, name)
				switch {
				case strings.HasSuffix(name, ".offer") && keep:
					err = os.Rename(path, strings.TrimSuffix(path, ".offer")+".restore")
					keep = false
				case strings.HasSuffix(name, ".offer"), strings.HasSuffix(name, ".hit"):
					err = os.Remove(path)
				default:
					continue
				}
				if err != nil {
					failures <- err
					return
				}
				progress <- filepath.Ext(name)
			}
			time.Sleep(time.Millisecond)
		}
	}()

	attempt := func(ctx context.Context, name string) (*pb.Archive, error) {
		project, _ := semanticProjectFixture(t, sources, nil)
		scratch := filepath.Join(home, name, "engine")
		if err := os.MkdirAll(scratch, 0700); err != nil {
			t.Fatal(err)
		}
		return writeSemanticFacts(ctx, &pb.Analyze{
			Project: project, PublicationRoot: project.Context.Root,
			Scratch: scratch, CheckpointSpool: spool, SemanticProfile: "profile",
		}, &Execution{ctx: ctx})
	}
	for i := range 2 {
		got, err := attempt(ctx, fmt.Sprint(i))
		if err != nil {
			t.Fatal(err)
		}
		if expected.Count != got.Count || expected.Sha256 != got.Sha256 {
			t.Fatalf("ordered facts differ after attempt %d: got %v, want %v", i, got, expected)
		}
	}
	for _, want := range []string{".offer", ".offer", ".hit", ".offer"} {
		select {
		case got := <-progress:
			if got != want {
				t.Fatalf("got %s, want %s", got, want)
			}
		case err := <-failures:
			t.Fatal(err)
		case <-ctx.Done():
			t.Fatal(ctx.Err())
		}
	}
	if len(progress) != 0 {
		t.Fatal("unexpected checkpoint exchange")
	}
	cancel()
	<-done
	saved, err := filepath.Glob(filepath.Join(spool, "*.restore"))
	if err != nil || len(saved) != 1 {
		t.Fatal("expected one persisted batch", err)
	}
	hit := strings.TrimSuffix(saved[0], ".restore") + ".hit"
	if err := os.WriteFile(hit, nil, 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := attempt(context.Background(), "duplicate-hit"); err == nil {
		t.Fatal("duplicate restore marker accepted")
	}
	if err := os.Remove(hit); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(saved[0], []byte("BAD!"), 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := attempt(context.Background(), "truncated"); err == nil {
		t.Fatal("invalid restore accepted")
	}
	if err := os.Remove(saved[0]); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join(t.TempDir(), "outside"), saved[0]); err != nil {
		t.Fatal(err)
	}
	if _, err := attempt(context.Background(), "foreign"); err == nil {
		t.Fatal("foreign restore symlink accepted")
	}

	if err := waitCheckpoint(nil, "unreachable", &Execution{ctx: alreadyCancelled()}); err == nil {
		t.Fatal("checkpoint wait ignored cancellation")
	}
}

func alreadyCancelled() context.Context {
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	return ctx
}

func TestFactBatchRejectsWrongOwnerAndDamagedFrames(t *testing.T) {
	execution := &Execution{ctx: context.Background()}
	files := map[string]bool{"a.ts": true}
	decl := SemanticDeclaration{ID: "a", File: "a.ts"}
	writer, root := archiveFixture(t)
	if err := writeFacts(&SemanticFacts{Declarations: []SemanticDeclaration{decl}}, writer); err != nil {
		t.Fatal(err)
	}
	descriptor, err := writer.Seal()
	if err != nil {
		t.Fatal(err)
	}
	sealed, err := os.ReadFile(filepath.Join(root, descriptor.Path))
	if err != nil {
		t.Fatal(err)
	}
	tests := []struct {
		name  string
		data  []byte
		decls []SemanticDeclaration
	}{
		{"bad-magic", []byte("BAD!"), nil},
		{"empty", nil, nil},
		{"truncated-prefix", append([]byte(factMagic), 0), nil},
		{"truncated-frame", sealed[:len(sealed)-1], []SemanticDeclaration{decl}},
		{"bad-protobuf", append(append([]byte(factMagic), 0, 0, 0, 1), 0xff), nil},
		{"missing-fact", append([]byte(factMagic), 0, 0, 0, 2, 0x38, 0), nil},
		{"wrong-identity", sealed, []SemanticDeclaration{{ID: "b", File: "a.ts"}}},
		{"missing-declaration", []byte(factMagic), []SemanticDeclaration{decl}},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "batch")
			if err := os.WriteFile(path, test.data, 0600); err != nil {
				t.Fatal(err)
			}
			file, err := os.Open(path)
			if err != nil {
				t.Fatal(err)
			}
			defer file.Close()
			if _, err := scanFactBatch(file, files, test.decls, execution); err == nil {
				t.Fatal("accepted invalid batch")
			}
		})
	}
	writer, root = archiveFixture(t)
	if err := writer.Write(&pb.Fact{Record: &pb.Fact_Diagnostic{Diagnostic: &pb.DiagnosticFact{File: "b.ts"}}}); err != nil {
		t.Fatal(err)
	}
	descriptor, err = writer.Seal()
	if err != nil {
		t.Fatal(err)
	}
	file, err := os.Open(filepath.Join(root, descriptor.Path))
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	if _, err := scanFactBatch(file, files, nil, &Execution{ctx: alreadyCancelled()}); err == nil {
		t.Fatal("accepted cancelled scan")
	}
	if _, err := file.Seek(0, 0); err != nil {
		t.Fatal(err)
	}
	if _, err := scanFactBatch(file, files, nil, execution); err == nil {
		t.Fatal("accepted foreign source")
	}
}

func TestCheckpointRejectsInvalidDirectoriesAndCancelledAnalysis(t *testing.T) {
	execution := &Execution{ctx: context.Background()}
	root := t.TempDir()
	scratch := filepath.Join(root, "worker", "engine")
	if err := os.MkdirAll(scratch, 0700); err != nil {
		t.Fatal(err)
	}
	spool := filepath.Join(root, "spool")
	if err := os.Mkdir(spool, 0700); err != nil {
		t.Fatal(err)
	}
	file := filepath.Join(root, "file")
	if err := os.WriteFile(file, nil, 0600); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{"relative", t.TempDir(), filepath.Join(root, "missing"), file} {
		if _, err := writeCheckpointedFacts(execution.ctx, &pb.Analyze{Scratch: scratch, CheckpointSpool: path}, nil); err == nil {
			t.Fatalf("invalid checkpoint directory accepted: %s", path)
		}
	}
	request := &pb.Analyze{Scratch: scratch, CheckpointSpool: spool}
	program, _ := semanticFixture(t, map[string]string{"a.ts": "export const value = 1"}, nil)
	program.execution = &Execution{ctx: alreadyCancelled()}
	if _, err := writeCheckpointedFacts(execution.ctx, request, program); err == nil {
		t.Fatal("cancellation must stop before sealing")
	}
	program.execution = execution
	if err := os.WriteFile(filepath.Join(scratch, "busy"), nil, 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := writeCheckpointedFacts(execution.ctx, request, program); err == nil {
		t.Fatal("non-empty scratch accepted")
	}
	builder, err := program.collectDeclarations()
	if err != nil {
		t.Fatal(err)
	}
	program.execution = &Execution{ctx: alreadyCancelled()}
	if err := builder.contextDiagnostics(execution.ctx); err == nil {
		t.Fatal("global diagnostics ignored cancellation")
	}
}

func TestCheckpointOfferRejectsConflictsAndAppendRejectsTruncatedFiles(t *testing.T) {
	execution := &Execution{ctx: context.Background()}
	spoolPath := t.TempDir()
	spool, err := os.OpenRoot(spoolPath)
	if err != nil {
		t.Fatal(err)
	}
	defer spool.Close()
	files := map[string]bool{"a.ts": true}
	facts := SemanticFacts{Declarations: []SemanticDeclaration{{ID: "a", File: "a.ts"}}}
	if err := os.Mkdir(filepath.Join(spoolPath, "rename.offer"), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(spoolPath, "link.pending"), nil, 0600); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"link", "rename"} {
		if _, err := saveFactBatch(t.TempDir(), id, spool, facts, files, execution); err == nil {
			t.Fatalf("unexpected overwrite of %s checkpoint", id)
		}
	}
	malformed := SemanticFacts{Declarations: []SemanticDeclaration{{ID: string([]byte{0xff}), File: "a.ts"}}}
	if _, err := saveFactBatch(t.TempDir(), "malformed", spool, malformed, files, execution); err == nil {
		t.Fatal("invalid fact encoded into a batch")
	}
	nonempty := t.TempDir()
	if err := os.WriteFile(filepath.Join(nonempty, "busy"), nil, 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := saveFactBatch(nonempty, "busy", spool, facts, files, execution); err == nil {
		t.Fatal("invalid scratch accepted")
	}
	writer, root := archiveFixture(t)
	missing := filepath.Join(root, "missing")
	r := factRange{start: 4, bytes: 32, count: 1}
	if err := writer.appendFactRange(missing, r); err == nil {
		t.Fatal("missing fragment accepted")
	}
	file := filepath.Join(root, "short")
	if err := os.WriteFile(file, []byte(factMagic), 0600); err != nil {
		t.Fatal(err)
	}
	if err := writer.appendFactRange(file, r); err == nil {
		t.Fatal("truncated fragment accepted")
	}
	writer.execution = &Execution{ctx: alreadyCancelled()}
	if err := writer.appendFactRange(file, r); err == nil {
		t.Fatal("cancelled append accepted")
	}
	if err := spool.Close(); err != nil {
		t.Fatal(err)
	}
	if err := waitCheckpoint(spool, "not-found", execution); err == nil {
		t.Fatal("closed spool accepted")
	}
}
