// Package main exposes a synchronous, cancellable C ABI to the isolated worker.
package main

/*
#include <stdint.h>
*/
import "C"
import (
	"codeana.local/go-adaptor/internal/engine"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"google.golang.org/protobuf/proto"
	"io"
	"os"
	"runtime/cgo"
	"time"
	"unsafe"
)

type char = C.char
type size = C.int

type task struct {
	ctx    context.Context
	cancel context.CancelFunc
}

//export CodeanaGoABI
func CodeanaGoABI() C.uint32_t { return 1 }

//export CodeanaGoStart
func CodeanaGoStart(ms C.uint64_t) C.uintptr_t {
	ctx, cancel := context.WithTimeout(context.Background(), time.Duration(ms)*time.Millisecond)
	return C.uintptr_t(cgo.NewHandle(task{ctx, cancel}))
}

//export CodeanaGoCancel
func CodeanaGoCancel(h C.uintptr_t) { cgo.Handle(h).Value().(task).cancel() }

//export CodeanaGoRelease
func CodeanaGoRelease(h C.uintptr_t) { CodeanaGoCancel(h); cgo.Handle(h).Delete() }

//export CodeanaGoAnalyze
func CodeanaGoAnalyze(h C.uintptr_t, ptr *C.char, size C.int, path *C.char, out *C.char, cap C.int) (ret C.int) {
	defer func() {
		if recover() != nil {
			ret = -1
		}
	}()
	ctx := cgo.Handle(h).Value().(task).ctx
	if size <= 0 || size > 32<<20 || cap < 128 {
		return -1
	}
	result, err := write(ctx, C.GoBytes(unsafe.Pointer(ptr), size), C.GoString(path))
	if err != nil {
		result = "error " + err.Error()
	}
	dst := unsafe.Slice((*byte)(unsafe.Pointer(out)), int(cap))
	return C.int(copy(dst, result))
}
func write(ctx context.Context, data []byte, path string) (string, error) {
	records, e := engine.Analyze(ctx, data)
	if e != nil {
		return "", e
	}
	f, e := os.OpenFile(path, os.O_CREATE|os.O_WRONLY|os.O_EXCL, 0600)
	if e != nil {
		return "", e
	}
	defer f.Close()
	hash := sha256.New()
	w := io.MultiWriter(f, hash)
	if _, e := w.Write([]byte("GOF1")); e != nil {
		return "", e
	}
	total := 4
	for _, fact := range records {
		if err := ctx.Err(); err != nil {
			return "", err
		}
		n := proto.Size(fact)
		if n < 1 || n > 8<<20 || total+4+n > 512<<20 {
			return "", fmt.Errorf("GO_FACT_SIZE")
		}
		b, e := proto.Marshal(fact)
		if e != nil {
			return "", e
		}
		if e = binary.Write(w, binary.BigEndian, uint32(n)); e != nil {
			return "", e
		}
		if _, e = w.Write(b); e != nil {
			return "", e
		}
		total += n + 4
	}
	if err := f.Close(); err != nil {
		return "", err
	}
	return fmt.Sprintf("%d %d %x", len(records), total, hash.Sum(nil)), nil
}
func main() {}

// Inputs and output are borrowed only for the duration of this synchronous call.
//
//export CodeanaGoDeclarations
func CodeanaGoDeclarations(path *C.uint8_t, pathLen C.uint32_t, text *C.uint8_t, textLen C.uint32_t, output *C.uint8_t, capacity C.uint32_t) (written C.int32_t) {
	defer func() {
		if recover() != nil {
			written = -3
		}
	}()
	if path == nil || text == nil || output == nil || pathLen > 65536 || textLen > 524288 || capacity > 8388608 {
		return -3
	}
	data, status := engine.SyntaxDeclarations(string(unsafe.Slice((*byte)(unsafe.Pointer(path)), int(pathLen))), string(unsafe.Slice((*byte)(unsafe.Pointer(text)), int(textLen))))
	if status != 0 {
		return C.int32_t(status)
	}
	if len(data) > int(capacity) {
		return -2
	}
	return C.int32_t(copy(unsafe.Slice((*byte)(unsafe.Pointer(output)), int(capacity)), data))
}
