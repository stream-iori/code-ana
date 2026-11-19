package engine

import (
	"context"
	"testing"

	w "github.com/microsoft/typescript-go/codeana/workerpb"
	"google.golang.org/protobuf/proto"
)

func indexMeter(t *testing.T) *Meter {
	t.Helper()
	meter, err := NewMeter(context.Background(), &w.AnalysisBudgetGrant{Id: "coordinates", Language: "typescript", Limits: &w.AnalysisBudgetLimits{MaxWork: 100000, MaxNodes: 10000, MaxPayloadBytes: 1 << 20, MaxDepth: 64}}, &w.AnalysisBudgetUsage{})
	if err != nil {
		t.Fatal(err)
	}
	return meter
}
func TestSourceRangesUseRawUTF8(t *testing.T) {
	index := sourceIndex{text: "\ufeff中😀x\r\nβ\ry\nz\u2028q\u2029", meter: indexMeter(t)}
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

func TestByteRangeCannotRunAfterItsWorkAllowanceIsConsumed(t *testing.T) {
	meter := indexMeter(t)
	index := sourceIndex{text: "中😀\r\nx", meter: meter}
	if _, err := index.span(0, 0); err != nil {
		t.Fatal(err)
	}
	seed := meter.Receipt("extract", true).Usage
	grant := proto.Clone(meter.grant).(*w.AnalysisBudgetGrant)
	grant.Limits.MaxWork = seed.Work
	tight, err := NewMeter(context.Background(), grant, seed)
	if err != nil {
		t.Fatal(err)
	}
	index.meter = tight
	if _, err := index.span(0, 0); err == nil || err != tight.Check() {
		t.Fatal("unfunded coordinate lookup accepted", err)
	}
}
