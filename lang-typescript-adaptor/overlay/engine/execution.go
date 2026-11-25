package engine

import (
	"context"
	"errors"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
)

type Fault struct {
	Code    pb.FailureCode
	Message string
}

func (f *Fault) Error() string { return f.Message }

func invalid(message string) error {
	return &Fault{Code: pb.FailureCode_INVALID_REQUEST, Message: message}
}

// Execution checks cancellation and structural nesting within the compiler pipeline.
type Execution struct {
	ctx context.Context
}

func (e *Execution) Check() error {
	err := e.ctx.Err()
	if err == nil {
		return nil
	}
	code := pb.FailureCode_CANCELLED
	if errors.Is(err, context.DeadlineExceeded) {
		code = pb.FailureCode_TIMEOUT
	}
	return &Fault{Code: code, Message: err.Error()}
}

func (e *Execution) Depth(depth uint32) error {
	if depth > 512 {
		return invalid("compiler nesting limit")
	}
	return e.Check()
}
