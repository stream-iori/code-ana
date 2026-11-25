package engine

import (
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"os"
	"path/filepath"
	"testing"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
	"google.golang.org/protobuf/proto"
)

func archiveFixture(t *testing.T) (*ArchiveWriter, string) {
	t.Helper()
	execution := &Execution{ctx: context.Background()}
	root := t.TempDir()
	writer, err := NewArchive(root, execution)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := writer.Close(); err != nil {
			t.Error(err)
		}
	})
	return writer, root
}

func TestSealedArchiveMatchesOriginalFramedProtobufBytes(t *testing.T) {
	writer, root := archiveFixture(t)
	row := &pb.Fact{Record: &pb.Fact_Call{Call: &pb.CallFact{File: "entry.ts", Caller: "main"}}}
	if err := writer.Write(row); err != nil {
		t.Fatal(err)
	}
	descriptor, err := writer.Seal()
	if err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(filepath.Join(root, descriptor.Path))
	if err != nil {
		t.Fatal(err)
	}
	digest := sha256.Sum256(data)
	if string(data[:4]) != factMagic || uint64(len(data)) != descriptor.Bytes || descriptor.Count != 1 || hex.EncodeToString(digest[:]) != descriptor.Sha256 {
		t.Fatal(descriptor)
	}
	size := int(binary.BigEndian.Uint32(data[4:8]))
	decoded := &pb.Fact{}
	if size != len(data)-8 || proto.Unmarshal(data[8:], decoded) != nil || !proto.Equal(row, decoded) {
		t.Fatal("original framing or protobuf columns changed")
	}
	if _, err := writer.Seal(); err == nil {
		t.Fatal("duplicate seal accepted")
	}
}

func TestInvalidRecordPreventsSealingPartialFacts(t *testing.T) {
	writer, _ := archiveFixture(t)
	row := &pb.Fact{Record: &pb.Fact_Diagnostic{Diagnostic: &pb.DiagnosticFact{Code: "TS0000"}}}
	if err := writer.Write(row); err != nil {
		t.Fatal(err)
	}
	first := writer.Write(nil)
	if first == nil {
		t.Fatal("invalid row accepted")
	}
	if writer.Write(row) != first {
		t.Fatal("first output error replaced")
	}
	if descriptor, err := writer.Seal(); descriptor != nil || err != first {
		t.Fatal("partial graph acquired a descriptor", descriptor, err)
	}
}
