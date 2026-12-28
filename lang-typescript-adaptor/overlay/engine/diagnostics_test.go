package engine

import (
	"context"
	"strings"
	"testing"
)

func TestCompilerDiagnosticsKeepResolutionAndTypeErrorsWithoutPoisoningValidCalls(t *testing.T) {
	source := "import {valid} from './a'; import {missing} from './absent'; const wrong: number = 'bad'; valid(1); missing();"
	program, _ := semanticFixture(t, map[string]string{"a.ts": "export function valid(value: number) { return value; }", "entry.ts": source}, nil)
	facts, err := program.Semantics(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	seen := map[string]bool{}
	for _, d := range facts.Diagnostics {
		if d.Phase == "context" {
			continue
		}
		if d.File != "entry.ts" || d.Message == "" || strings.Contains(d.Message, program.context.Root) {
			t.Fatal(d)
		}
		seen[d.Code] = true
		if d.Code == "TS2307" && (d.Reason != "TYPESCRIPT_RESOLUTION_GAP" || source[d.Span.Start.Byte:d.Span.End.Byte] != "'./absent'") {
			t.Fatal(d)
		}
		if d.Code == "TS2322" && d.Reason != "TYPESCRIPT_TYPE_ERROR" {
			t.Fatal(d)
		}
	}
	if !seen["TS2307"] || !seen["TS2322"] {
		t.Fatal(facts.Diagnostics)
	}
	calls := callsIn(facts, "entry.ts")
	if len(calls) != 2 || calls[0].TargetKind != "implementation" || calls[1].TargetKind != "unknown" {
		t.Fatal(calls)
	}
}

func TestSyntaxRecoveryAtCallEndNeverBecomesAnExactImplementation(t *testing.T) {
	source := "function valid(value: number) { return value; }\nvalid(1"
	program, _ := semanticFixture(t, map[string]string{"entry.ts": source}, nil)
	facts, err := program.Semantics(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	syntax := false
	for _, d := range facts.Diagnostics {
		if d.Phase == "syntax" && d.Reason == "TYPESCRIPT_SYNTAX_ERROR" {
			syntax = true
		}
	}
	if !syntax || len(facts.Calls) != 1 || facts.Calls[0].TargetKind != "unknown" || facts.Calls[0].Target != "" {
		t.Fatal(facts.Diagnostics, facts.Calls)
	}
}

func TestCallsUseInnermostExecutionRegion(t *testing.T) {
	source := "function leaf(n: number){return [n]}; const [a,b] = leaf(1); class Box { static { leaf(2) } x = leaf(3); } function outer(x=leaf(4)){const y=leaf(5);return ()=>leaf(6)}"
	program, _ := semanticFixture(t, map[string]string{"entry.ts": source}, nil)
	facts, err := program.Semantics(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	owners := map[string]string{}
	for _, d := range facts.Declarations {
		owners[d.ID] = d.Name
	}
	calls := callsIn(facts, "entry.ts")
	want := []string{"<initializer>", "<static-block>", "x", "x", "outer", "<function>"}
	if len(calls) != len(want) {
		t.Fatal(calls)
	}
	seen := map[string]bool{}
	for i, call := range calls {
		if seen[call.Caller] || owners[call.Caller] != want[i] {
			t.Fatalf("call %d owner %q, expected %q", i, owners[call.Caller], want[i])
		}
		seen[call.Caller] = true
	}
}
