package engine

import (
	"context"
	"testing"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
)

func compilerFixture(t *testing.T) (*pb.FrozenProject, *Execution) {
	t.Helper()
	project := frozenFixture("/src")
	project.Files = []*pb.FrozenFile{
		frozenFile("/src/a.ts", "export function greet(value: number): number { return value + 1; }\r\n", pb.FileRole_PUBLISH),
		frozenFile("/src/b.ts", "import { greet as hello } from \"./a\";\r\n// 中文😀\r\n/*😀*/hello(1);\r\nhello(1);", pb.FileRole_PUBLISH),
		frozenFile("/src/tsconfig.json", `{"compilerOptions":{"skipLibCheck":true,"module":"ESNext","moduleResolution":"bundler"},"files":["a.ts","b.ts"]}`, pb.FileRole_CONTROL),
	}
	project.Context.ConfigPath = "/src/tsconfig.json"
	project.Context.RootFiles = []string{"/src/a.ts", "/src/b.ts"}
	project.Context.Directories = []*pb.Directory{{ListingComplete: true, Path: "/", Directories: []string{"src"}}, {ListingComplete: true, Path: "/src", Files: []string{"a.ts", "b.ts", "tsconfig.json"}}}
	execution := &Execution{ctx: context.Background()}
	return project, execution
}

func TestRealCheckerResolvesBothAliasCallsFromOnlyCapturedUTF8Bytes(t *testing.T) {
	project, execution := compilerFixture(t)
	program, err := OpenProgram(project, execution)
	if err != nil {
		t.Fatal(err)
	}
	var calls []CallBinding
	if err := program.WalkCallBindings(context.Background(), func(binding CallBinding) error { calls = append(calls, binding); return nil }); err != nil {
		t.Fatal(err)
	}
	if len(calls) != 2 {
		t.Fatal(calls)
	}
	for i, span := range [][2]uint64{{62, 70}, {73, 81}} {
		call := calls[i]
		if call.File != "/src/b.ts" || call.Start != span[0] || call.End != span[1] || !call.Resolved || call.TargetFile != "/src/a.ts" || call.TargetName != "greet" || call.TargetStart != 16 || call.TargetEnd != 21 {
			t.Fatal(call)
		}
	}
}

func TestCompilerCannotSilentlyRediscoverDifferentRootFiles(t *testing.T) {
	project, execution := compilerFixture(t)
	project.Context.RootFiles = []string{"/src/b.ts", "/src/a.ts"}
	if program, err := OpenProgram(project, execution); err == nil || program != nil {
		t.Fatal("changed root order accepted")
	}
}

func TestCheckerPathsMapToCapturedIdentityWithCaseInsensitiveRoots(t *testing.T) {
	project, execution := compilerFixture(t)
	project.Context.CaseSensitive = boolPointer(false)
	project.Files[0].File.Path = "/src/A.ts"
	project.Context.Directories[1].Files[0] = "A.ts"
	program, err := OpenProgram(project, execution)
	if err != nil {
		t.Fatal(err)
	}
	count := 0
	if err := program.WalkCallBindings(context.Background(), func(call CallBinding) error {
		if !call.Resolved || call.TargetFile != "/src/A.ts" || call.TargetName != "greet" {
			t.Fatal(call)
		}
		count++
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	if count != 2 {
		t.Fatal(count)
	}
}
