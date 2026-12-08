package engine

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
	"google.golang.org/protobuf/proto"
)

func readFactRows(t *testing.T, root string, archive *pb.Archive) []*pb.Fact {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(root, archive.Path))
	if err != nil {
		t.Fatal(err)
	}
	if len(data) < 4 || string(data[:4]) != factMagic {
		t.Fatal("graph magic")
	}
	data = data[4:]
	var rows []*pb.Fact
	for len(data) > 0 {
		if len(data) < 4 {
			t.Fatal("short frame")
		}
		n := int(binary.BigEndian.Uint32(data))
		data = data[4:]
		if n > len(data) {
			t.Fatal("truncated row")
		}
		row := &pb.Fact{}
		if err := proto.Unmarshal(data[:n], row); err != nil {
			t.Fatal(err)
		}
		data = data[n:]
		rows = append(rows, row)
	}
	if uint64(len(rows)) != archive.Count {
		t.Fatal("row count", archive.Count, len(rows))
	}
	return rows
}
func TestSealedExternalReferencesAndCallsCarryTheSameDeclarationEvidence(t *testing.T) {
	program, _ := semanticFixture(t, map[string]string{
		"entry.ts":     "const saved = fetchValue; fetchValue();",
		"library.d.ts": "declare function fetchValue(): number;",
	}, map[string]bool{"library.d.ts": true})
	facts, err := program.Semantics(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	writer, root := archiveFixture(t)
	if err := writeFacts(facts, writer); err != nil {
		t.Fatal(err)
	}
	archive, err := writer.Seal()
	if err != nil {
		t.Fatal(err)
	}
	var reference, call *pb.ExternalSymbolFact
	for _, row := range readFactRows(t, root, archive) {
		if r := row.GetReference(); r != nil && len(r.External) == 1 && len(r.ExternalEvidence) == 1 {
			reference = r.ExternalEvidence[0]
			if reference.Id != r.External[0] {
				t.Fatal("reference identity", r)
			}
		}
		if c := row.GetCall(); c != nil && c.External != "" {
			call = c.ExternalEvidence
			if call == nil || call.Id != c.External {
				t.Fatal("call identity", c)
			}
		}
	}
	if call == nil || !proto.Equal(call, reference) || call.Kind != "function" ||
		call.OriginKind != "js_declaration" || call.OriginIdentity != "library.d.ts" || len(call.Sha256) != 64 {
		t.Fatal("sealed external declaration evidence", call, reference)
	}
}

func TestFactArchiveContainsDeclarationsAndExactCrossTagCallEndpoints(t *testing.T) {
	program, execution := semanticFixture(t, map[string]string{"a.ts": "export function greet(value: number) { return value + 1; }", "b.js": "import {greet} from './a'; greet(1); greet(2);"}, nil)
	facts, err := program.Semantics(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	root := t.TempDir()
	writer, err := NewArchive(root, execution)
	if err != nil {
		t.Fatal(err)
	}
	if err := writeFacts(facts, writer); err != nil {
		t.Fatal(err)
	}
	archive, err := writer.Seal()
	if err != nil {
		t.Fatal(err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	rows := readFactRows(t, root, archive)
	nodes := map[string]*pb.DeclarationFact{}
	greet := ""
	for _, row := range rows {
		if d := row.GetDeclaration(); d != nil {
			nodes[d.Id] = d
			if d.Name == "greet" && d.Kind == "function" {
				greet = d.Id
			}
		}
	}
	calls := 0
	for _, row := range rows {
		if c := row.GetCall(); c != nil {
			calls++
			if c.Target != greet || c.File != "b.js" || c.TargetKind != "implementation" || nodes[c.Caller] == nil {
				t.Fatal("call binding fact", c)
			}
		}
	}
	if greet == "" || calls != 2 || len(nodes) < 4 {
		t.Fatal(greet, calls, len(nodes))
	}
}

func TestFactTimingsAreOptInAndCannotReplaceAnExistingReport(t *testing.T) {
	const env = "CODEANA_PERFORMANCE_TIMINGS_DIR"
	t.Setenv(env, "enabled")
	project, execution := compilerFixture(t)
	request := &pb.Analyze{
		Project: project, Scratch: t.TempDir(), PublicationRoot: "/src", SemanticProfile: "fixture",
	}
	archive, err := writeSemanticFacts(context.Background(), request, execution)
	if err != nil || archive.Count == 0 {
		t.Fatal(archive, err)
	}
	path := filepath.Join(request.Scratch, "typescript-timings.json")
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var report struct {
		Program     int64              `json:"program_ns"`
		Semantics   int64              `json:"semantics_ns"`
		Archive     int64              `json:"archive_ns"`
		Checkpoints []timingCheckpoint `json:"checkpoints"`
	}
	if err := json.Unmarshal(data, &report); err != nil {
		t.Fatal(err)
	}
	if len(report.Checkpoints) != 4 || report.Program <= 0 || report.Semantics <= 0 || report.Archive <= 0 {
		t.Fatal(report)
	}
	if point := report.Checkpoints[2]; point.Name != "typescript_go_archive_start" || point.Time <= 0 || point.Counts[0] == 0 || point.Counts[1] == 0 {
		t.Fatal(point)
	}
	newAnalysisTimings().save(request.Scratch)
	after, err := os.ReadFile(path)
	if err != nil || string(after) != string(data) {
		t.Fatal("existing timings were changed", err)
	}

	if err := os.Unsetenv(env); err != nil {
		t.Fatal(err)
	}
	request.Scratch = t.TempDir()
	archive, err = writeSemanticFacts(context.Background(), request, execution)
	if err != nil || archive.Count == 0 {
		t.Fatal(archive, err)
	}
	if _, err := os.Stat(filepath.Join(request.Scratch, "typescript-timings.json")); !os.IsNotExist(err) {
		t.Fatal("unexpected timings with diagnostics disabled", err)
	}
}
