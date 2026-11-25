package engine

import (
	"context"
	"testing"
	"time"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
	"google.golang.org/protobuf/encoding/protowire"
	"google.golang.org/protobuf/proto"
)

func wireFixture() *pb.Request {
	zero := uint64(0)
	return &pb.Request{Version: RequestVersion, RequestId: "task/typescript/unit-a", ExpectedRuntime: RuntimeIdentity(), DeadlineMs: &zero,

		Operation: &pb.Request_Analyze{Analyze: &pb.Analyze{}}}
}

func TestDecodeRequiresExplicitIdentityBudgetDeadlineAndOperation(t *testing.T) {
	request := wireFixture()
	encoded, _ := proto.Marshal(request)
	decoded, err := DecodeRequest(encoded)
	if err != nil || !proto.Equal(request, decoded) {
		t.Fatal(decoded, err)
	}
	for _, edit := range []func(*pb.Request){
		func(r *pb.Request) { r.Version = 0 },
		func(r *pb.Request) { r.RequestId = "" },
		func(r *pb.Request) { r.DeadlineMs = nil },
		func(r *pb.Request) { r.Operation = nil },
		func(r *pb.Request) { r.ExpectedRuntime.Abi++ },
	} {
		bad := proto.Clone(request).(*pb.Request)
		edit(bad)
		data, _ := proto.Marshal(bad)
		if _, err := DecodeRequest(data); err == nil {
			t.Fatal("missing or foreign identity accepted", bad)
		}
	}
}

func TestWireRejectsDuplicateOperationsAndMergedSeedsBeforeDecode(t *testing.T) {
	encoded, _ := proto.Marshal(wireFixture())
	for _, suffix := range [][]byte{
		protowire.AppendBytes(protowire.AppendTag(nil, 10, protowire.BytesType), nil),
		protowire.AppendBytes(protowire.AppendTag(nil, 11, protowire.BytesType), nil),
		protowire.AppendBytes(protowire.AppendTag(nil, 5, protowire.BytesType), nil),
		protowire.AppendVarint(protowire.AppendTag(nil, 20, protowire.VarintType), 1),
		{0x80},
	} {
		data := append(append([]byte(nil), encoded...), suffix...)
		if _, err := DecodeRequest(data); err == nil {
			t.Fatal("ambiguous or malformed wire accepted", suffix)
		}
	}
	remaining := uint64(2)
	if err := admitWire(encoded, (&pb.Request{}).ProtoReflect().Descriptor(), 1, &remaining); err == nil {
		t.Fatal("wire values admitted past the predecode limit")
	}
}

func TestCancellationAndDeadlineHaveDifferentWireFailures(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	now := time.Now()
	for _, tc := range []struct {
		name    string
		ctx     context.Context
		created time.Time
		code    pb.FailureCode
		state   uint32
	}{
		{"cancelled", ctx, now, pb.FailureCode_CANCELLED, CancelledState},
		{"deadline", context.Background(), now.Add(-time.Second), pb.FailureCode_TIMEOUT, FailedState},
	} {
		t.Run(tc.name, func(t *testing.T) {
			request := wireFixture()
			*request.DeadlineMs = 1
			encoded, err := proto.Marshal(request)
			if err != nil {
				t.Fatal(err)
			}
			completion := Execute(tc.ctx, tc.created, encoded, MaxResultBytes)
			var result pb.Result
			if err := proto.Unmarshal(completion.Bytes, &result); err != nil {
				t.Fatal(err)
			}
			if completion.State != tc.state || result.RequestId != request.RequestId || result.GetFailure().GetCode() != tc.code {
				t.Fatal(completion.State, result.String())
			}
		})
	}
}
