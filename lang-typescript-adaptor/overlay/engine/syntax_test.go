package engine

import (
	"bytes"
	"strings"
	"testing"
)

func TestSyntaxDeclarations(t *testing.T) {
	for path, source := range map[string]string{
		"index.ts":   "export function f(x: string): string {return 'body'}",
		"index.js":   "export function f(x) {return 'body'}",
		"index.tsx":  "export const f = (x: string) => <p>body</p>",
		"index.jsx":  "export const f = x => <p>body</p>",
		"types.d.ts": "interface Box { f(x: string): number; f(x: number): number }",
	} {
		data, status := SyntaxDeclarations(path, source)
		if status != 0 || !bytes.Contains(data, []byte(`"name":"f"`)) || bytes.Contains(data, []byte("body")) {
			t.Fatalf("%s status %v: %s", path, status, data)
		}
	}
	for _, source := range []string{
		"namespace M { export class A { private n = 1; constructor() {} f() {return 1} } }",
		"export default function(x:number){}",
		"export enum Letter { A, B }; var x=1; let y=(t: number)=>t",
		"import { A } from './a'; export interface I { readonly x: number }",
	} {
		data, status := SyntaxDeclarations("example.ts", source)
		if status != 0 || len(data) < 3 {
			t.Fatalf("%d: %s", status, data)
		}
	}
	if _, status := SyntaxDeclarations("big.ts", strings.Repeat("function f() {}\n", 8193)); status != -2 {
		t.Fatal(status)
	}
	if _, status := SyntaxDeclarations("broken.ts", "function ("); status != -1 {
		t.Fatalf("parse error: %v", status)
	}
}
