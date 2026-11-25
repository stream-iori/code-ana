package engine

import (
	"context"
	"errors"
	"math"
	"strings"
	"time"
	"unicode/utf8"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
	"google.golang.org/protobuf/proto"
)

const CompleteState uint32 = 5
const FailedState uint32 = 6
const CancelledState uint32 = 7
const MaxResultBytes = 1 << 20

type Completion struct {
	Bytes []byte
	State uint32
}

func UntrustedFailure(code pb.FailureCode, message string) Completion {
	return failureResult(nil, code, message)
}

func boundedMessage(message string) string {
	message = strings.ToValidUTF8(message, "?")
	if len(message) > 1024 {
		message = message[:1024]
		for !utf8.ValidString(message) {
			message = message[:len(message)-1]
		}
	}
	return message
}

func failureResult(request *pb.Request, code pb.FailureCode, message string) Completion {
	result := &pb.Result{Version: RequestVersion, Runtime: RuntimeIdentity(), Outcome: &pb.Result_Failure{Failure: &pb.Failure{Code: code, Message: boundedMessage(message)}}}
	if request != nil {
		result.RequestId = request.RequestId
	}
	data, err := proto.Marshal(result)
	if err != nil {
		panic(err)
	}
	state := FailedState
	if code == pb.FailureCode_CANCELLED {
		state = CancelledState
	}
	return Completion{Bytes: data, State: state}
}

// Execute never returns compiler objects. The session's creation time accounts
// for feeding/decoding when constructing the Go monotonic task deadline.
func Execute(parent context.Context, created time.Time, input []byte, resultLimit uint64) (completion Completion) {
	var request *pb.Request
	defer func() {
		if recovered := recover(); recovered != nil {
			completion = failureResult(request, pb.FailureCode_INTERNAL_PANIC, "recoverable engine panic")
		}
	}()
	if resultLimit < 4096 || resultLimit > MaxResultBytes {
		return failureResult(nil, pb.FailureCode_INVALID_REQUEST, "result descriptor byte limit")
	}
	decoded, err := DecodeRequest(input)
	if err != nil {
		return failureResult(nil, pb.FailureCode_INVALID_REQUEST, err.Error())
	}
	request = decoded
	ctx := parent
	if *request.DeadlineMs > 0 {
		if *request.DeadlineMs > uint64(math.MaxInt64/int64(time.Millisecond)) {
			return failureResult(request, pb.FailureCode_INVALID_REQUEST, "deadline overflow")
		}
		var cancel context.CancelFunc
		ctx, cancel = context.WithDeadline(parent, created.Add(time.Duration(*request.DeadlineMs)*time.Millisecond))
		defer cancel()
	}
	execution := &Execution{ctx: ctx}
	result := &pb.Result{
		Version:   RequestVersion,
		RequestId: request.RequestId,
		Runtime:   RuntimeIdentity(),
	}
	if err = execution.Check(); err == nil {
		switch operation := request.Operation.(type) {
		case *pb.Request_Analyze:
			var facts *pb.Archive
			facts, err = writeSemanticFacts(ctx, operation.Analyze, execution)
			result.Outcome = &pb.Result_Analysis{Analysis: &pb.AnalysisResult{Facts: facts}}
		case *pb.Request_Prepare:
			var inventory *pb.Archive
			inventory, err = prepareInventory(ctx, operation.Prepare, execution)
			result.Outcome = &pb.Result_Prepared{Prepared: &pb.PreparedResult{Inventory: inventory}}
		}
		if err == nil {
			var data []byte
			data, err = proto.Marshal(result)
			if err == nil {
				if uint64(len(data)) <= resultLimit {
					return Completion{Bytes: data, State: CompleteState}
				}
				err = &Fault{Code: pb.FailureCode_OUTPUT_LIMIT, Message: "result descriptor byte limit"}
			}
		}
	}
	code := pb.FailureCode_IO_FAILURE
	var fault *Fault
	if errors.As(err, &fault) {
		code = fault.Code
	}
	return failureResult(request, code, err.Error())
}
