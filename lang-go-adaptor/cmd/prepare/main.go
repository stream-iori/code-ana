// Explicit offline metadata preparation. Only this executable invokes go list.
package main

import (
	"bytes"
	"codeana.local/go-adaptor/internal/inputs"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"runtime"
	"sort"
	"strings"
)

type listed struct {
	Dir, Name, ImportPath, ForTest string
	GoFiles, Imports, CgoFiles     []string
	ImportMap                      map[string]string
	Standard, Incomplete           bool
	Module                         *struct {
		Main                     bool
		Path, Version, GoVersion string
		Replace                  *json.RawMessage
	}
	Error *struct{ Err string }
}

func inventory(root string) (map[string]string, error) {
	result := map[string]string{}
	err := filepath.WalkDir(root, func(path string, d os.DirEntry, e error) error {
		if e != nil {
			return e
		}
		name := d.Name()
		if path != root && (strings.HasPrefix(name, ".") || strings.HasPrefix(name, "_") || name == "testdata" || name == "vendor") {
			if d.IsDir() {
				return filepath.SkipDir
			}
			return nil
		}
		if d.IsDir() {
			return nil
		}
		if name == "go.work" || name == "go.mod" && path != filepath.Join(root, "go.mod") {
			return fmt.Errorf("GO_MULTIMODULE_UNSUPPORTED: %s", path)
		}
		if !strings.HasSuffix(name, ".go") && name != "go.mod" && name != "go.sum" && name != "go.work.sum" {
			return nil
		}
		if len(result) >= 100000 {
			return fmt.Errorf("GO_INPUT_COUNT")
		}
		b, e := inputs.Read(path, inputs.MaxSource)
		if e != nil {
			return e
		}
		if name == "go.mod" {
			for _, line := range strings.Split(string(b), "\n") {
				fields := strings.Fields(line)
				if len(fields) > 0 && fields[0] == "replace" {
					return fmt.Errorf("GO_REPLACE_UNSUPPORTED")
				}
			}
		}
		result[path] = inputs.Hash(b)
		return nil
	})
	return result, err
}
func prepare(args []string, toolchain string, stdlib map[string]string) error {
	if len(args) != 6 {
		return fmt.Errorf("expected root, output, goos, goarch, tags, scope")
	}
	root, out, osName, arch, tags := filepath.Clean(args[0]), args[1], args[2], args[3], args[4]
	if osName == "" {
		osName = runtime.GOOS
	}
	if arch == "" {
		arch = runtime.GOARCH
	}
	if !filepath.IsLocal(root) {
		return fmt.Errorf("GO_ROOT")
	}
	for _, file := range []string{"go.work", "vendor/modules.txt"} {
		if _, err := os.Lstat(filepath.Join(root, file)); !os.IsNotExist(err) {
			return fmt.Errorf("GO_UNSUPPORTED_LAYOUT: %s", file)
		}
	}
	inv, err := inventory(root)
	if err != nil {
		return err
	}
	if inv[filepath.Join(root, "go.mod")] == "" {
		return fmt.Errorf("GO_MODULE_REQUIRED")
	}
	cache, err := os.MkdirTemp("", "codeana-go-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(cache)
	flags := []string{"list", "-mod=readonly", "-buildvcs=false", "-deps", "-json=Dir,Name,ImportPath,ForTest,ImportMap,Imports,GoFiles,CgoFiles,Module,Standard,Error,Incomplete", "-tags=" + tags}
	if args[5] == "test" {
		flags = append(flags, "-test")
	}
	cmd := exec.Command(filepath.Join(toolchain, "bin/go"), append(flags, "./...")...)
	cmd.Dir = root
	cmd.Env = []string{"GOROOT=" + toolchain, "GOTOOLCHAIN=local", "GOENV=off", "GOWORK=off", "GOPROXY=off", "GOSUMDB=off", "GOVCS=*:off", "CGO_ENABLED=0", "GOCACHE=" + cache, "GOPATH=" + cache, "HOME=" + cache, "GOOS=" + osName, "GOARCH=" + arch, "GOTELEMETRY=off"}
	modcache := os.Getenv("GOMODCACHE")
	if modcache == "" {
		if gp := os.Getenv("GOPATH"); gp != "" {
			modcache = filepath.Join(filepath.SplitList(gp)[0], "pkg/mod")
		} else if home, e := os.UserHomeDir(); e == nil {
			modcache = filepath.Join(home, "go/pkg/mod")
		}
	}
	if filepath.IsAbs(modcache) {
		cmd.Env = append(cmd.Env, "GOMODCACHE="+modcache)
	}
	cmd.Stderr = os.Stderr
	pipe, err := cmd.StdoutPipe()
	if err != nil {
		return err
	}
	if err = cmd.Start(); err != nil {
		return err
	}
	data, err := io.ReadAll(io.LimitReader(pipe, inputs.MaxGraph+1))
	pipe.Close()
	if e := cmd.Wait(); e != nil {
		return e
	}
	if err != nil || len(data) > inputs.MaxGraph {
		return fmt.Errorf("GO_LIST_LIMIT")
	}
	graph := inputs.Graph{Version: 1, GOOS: osName, GOARCH: arch, Tags: tags, Toolchain: runtime.Version(), Inventory: inv, Selected: map[string]string{}, Auxiliary: map[string]string{}}
	dec := json.NewDecoder(bytes.NewReader(data))
	cwd, e := filepath.Abs(".")
	if e == nil {
		cwd, e = filepath.EvalSymlinks(cwd)
	}
	if e != nil {
		return e
	}
	total := 0
	for dec.More() {
		var p listed
		if err := dec.Decode(&p); err != nil {
			return err
		}
		if p.Error != nil || p.Incomplete || len(p.CgoFiles) > 0 {
			return fmt.Errorf("GO_INCOMPLETE: %s", p.ImportPath)
		}
		if p.Name == "main" && strings.HasSuffix(p.ImportPath, ".test") && len(p.GoFiles) == 1 && filepath.IsAbs(p.GoFiles[0]) {
			continue
		}
		base, _, _ := strings.Cut(p.ImportPath, " [")
		pkg := inputs.Package{ID: p.ImportPath, Path: base, ForTest: p.ForTest, Imports: map[string]string{}}
		if m := p.Module; m != nil {
			if m.Replace != nil {
				return fmt.Errorf("GO_REPLACE_UNSUPPORTED")
			}
			pkg.Project = m.Main
			pkg.Module = m.Path
			pkg.ModuleVersion = m.Version
			if m.GoVersion != "" {
				pkg.Version = "go" + m.GoVersion
			}
		}
		for _, id := range p.Imports {
			pkg.Imports[id] = id
		}
		for alias, id := range p.ImportMap {
			pkg.Imports[alias] = id
		}
		for _, file := range p.GoFiles {
			path := filepath.Join(p.Dir, file)
			if filepath.Base(file) != file {
				return fmt.Errorf("GO_NON_SOURCE_INPUT")
			}
			if pkg.Project {
				rel, e := filepath.Rel(cwd, path)
				if e != nil || inv[rel] == "" {
					return fmt.Errorf("GO_INPUT_OUTSIDE_ROOT: %s", file)
				}
				pkg.Files = append(pkg.Files, rel)
				if p.ForTest == "" || strings.HasSuffix(file, "_test.go") {
					world := "go-" + osName + "-" + arch
					if tags != "" {
						world += "-" + inputs.Hash([]byte(tags))[:12]
					}
					if p.ForTest != "" {
						world += "-test-" + inputs.Hash([]byte(p.ForTest))[:12]
					}
					graph.Selected[rel] = world
				}
			} else {
				key := base + "/" + file
				if _, ok := graph.Auxiliary[key]; !ok {
					b, e := inputs.Read(path, inputs.MaxSource)
					if e != nil {
						return e
					}
					if p.Standard && stdlib != nil && inputs.Hash(b) != stdlib[key] {
						return fmt.Errorf("GO_STDLIB_DIGEST: %s", key)
					}
					total += len(b)
					if total > inputs.MaxGraph {
						return fmt.Errorf("GO_AUXILIARY_LIMIT")
					}
					graph.Auxiliary[key] = string(b)
				}
				pkg.Files = append(pkg.Files, key)
			}
		}
		graph.Packages = append(graph.Packages, pkg)
	}
	after, e := inventory(root)
	if e != nil || !reflect.DeepEqual(inv, after) {
		return fmt.Errorf("GO_INPUTS_CHANGED")
	}
	sort.Slice(graph.Packages, func(i, j int) bool { return graph.Packages[i].ID < graph.Packages[j].ID })
	b, e := json.Marshal(graph)
	if e != nil {
		return e
	}
	if len(b) > inputs.MaxGraph {
		return fmt.Errorf("GO_GRAPH_LIMIT")
	}
	return os.WriteFile(out, b, 0600)
}
func run(args []string, sdk string) error {
	data, err := inputs.Read(filepath.Join(sdk, "stdlib.json"), inputs.MaxGraph)
	if err != nil {
		return err
	}
	var stdlib map[string]string
	if err = json.Unmarshal(data, &stdlib); err != nil || len(stdlib) == 0 {
		return fmt.Errorf("GO_STDLIB_MANIFEST")
	}
	return prepare(args, filepath.Join(sdk, "toolchain"), stdlib)
}
func main() {
	exe, err := os.Executable()
	if err == nil {
		err = run(os.Args[1:], filepath.Dir(exe))
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
