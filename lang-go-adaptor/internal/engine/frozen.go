package engine

import (
	"codeana.local/go-adaptor/internal/inputs"
	"context"
	"encoding/json"
	"fmt"
	"go/token"
	"go/types"
	"runtime"
)

func loadFrozenSession(ctx context.Context, descriptor []byte) (*session, error) {
	s := &session{ctx: ctx, fs: token.NewFileSet(), packages: map[string]*inputs.Package{}, loaded: map[string]*types.Package{}, visiting: map[string]bool{}, sources: map[string][]byte{}, ids: map[token.Pos]string{}, canonical: map[string]string{}}
	if err := json.Unmarshal(descriptor, &s.frozen); err != nil {
		return nil, err
	}
	graphBytes, err := inputs.Read(s.frozen.Graph, inputs.MaxGraph)
	if err != nil || inputs.Hash(graphBytes) != s.frozen.Hash || s.frozen.Version != 1 {
		return nil, fmt.Errorf("GO_FROZEN_GRAPH")
	}
	if err = json.Unmarshal(graphBytes, &s.graph); err != nil {
		return nil, err
	}
	if s.graph.Version != 1 || s.graph.Toolchain != runtime.Version() || types.SizesFor("gc", s.graph.GOARCH) == nil {
		return nil, fmt.Errorf("GO_TOOLCHAIN")
	}
	for path, ref := range s.frozen.Files {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		sourceBytes, err := inputs.Read(ref.Blob, inputs.MaxSource)
		if err != nil || inputs.Hash(sourceBytes) != ref.Hash || ref.Hash != s.graph.Inventory[path] || s.graph.Selected[path] != ref.World {
			return nil, fmt.Errorf("GO_FROZEN_SOURCE %s", path)
		}
		s.sources[path] = sourceBytes
	}
	for i := range s.graph.Packages {
		pkg := &s.graph.Packages[i]
		if pkg.ID == "" || s.packages[pkg.ID] != nil {
			return nil, fmt.Errorf("GO_DUPLICATE_PACKAGE")
		}
		s.packages[pkg.ID] = pkg
	}
	return s, nil
}
