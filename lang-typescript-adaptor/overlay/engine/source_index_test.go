package engine

import (
	"context"
	"testing"
)

func indexMeter(t *testing.T) *Execution {
	t.Helper()
	execution := &Execution{ctx: context.Background()}
	return execution
}
func TestSourceRangesUseRawUTF8(t *testing.T) {
	index := sourceIndex{text: "\ufeff中😀x\r\nβ\ry\nz\u2028q\u2029", execution: indexMeter(t)}
	for _, offset := range []int{0, 3, 6, 10, 13, 15, 16, 18, 22, 26} {
		span, err := index.span(offset, offset)
		if err != nil || span.Start.Byte != uint64(offset) {
			t.Fatal(offset, span, err)
		}
	}
	for _, offset := range []int{-1, 1, 2, 4, 7, 8, 9, 27} {
		if _, err := index.span(offset, offset); err == nil {
			t.Fatal("invalid byte boundary accepted", offset)
		}
	}
	if _, err := index.span(10, 3); err == nil {
		t.Fatal("reversed range accepted")
	}
}
