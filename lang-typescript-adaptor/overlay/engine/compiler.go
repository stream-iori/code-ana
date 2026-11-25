package engine

import (
	"slices"

	pb "github.com/microsoft/typescript-go/codeana/typescriptpb"
	"github.com/microsoft/typescript-go/internal/bundled"
	"github.com/microsoft/typescript-go/internal/compiler"
	"github.com/microsoft/typescript-go/internal/core"
	"github.com/microsoft/typescript-go/internal/tsoptions"
	"github.com/microsoft/typescript-go/internal/tspath"
	"github.com/microsoft/typescript-go/internal/vfs"
)

type configHost struct {
	filesystem vfs.FS
	root       string
}

func (h configHost) FS() vfs.FS                  { return h.filesystem }
func (h configHost) GetCurrentDirectory() string { return h.root }

// Compiler objects remain in Go and in the lifetime of this one task.
type Program struct {
	program         *compiler.Program
	config          *tsoptions.ParsedCommandLine
	frozen          *FrozenFS
	execution       *Execution
	files           map[string]*pb.FileIdentity
	context         *pb.ProjectContext
	publicationRoot string
}

func OpenProgram(project *pb.FrozenProject, execution *Execution) (*Program, error) {
	frozen, err := NewFrozenFS(project, execution)
	if err != nil {
		return nil, err
	}
	if !bundled.Embedded {
		return nil, &Fault{Code: pb.FailureCode_UNSUPPORTED_CONTEXT, Message: "embedded standard library required"}
	}
	filesystem := bundled.WrapFS(frozen)
	context := project.Context
	if !absolute(context.ConfigPath) {
		return nil, invalid("explicit captured compiler configuration required")
	}
	// Verify that the frozen view contains the compiler configuration.
	_, ok := frozen.ReadFile(context.ConfigPath)
	if !ok {
		if err := frozen.Check(); err != nil {
			return nil, err
		}
		return nil, invalid("missing captured compiler configuration")
	}
	if err := execution.Check(); err != nil {
		return nil, err
	}
	config, diagnostics := tsoptions.GetParsedCommandLineOfConfigFile(context.ConfigPath, nil, nil, configHost{filesystem: filesystem, root: context.Root}, nil)
	if err := frozen.Check(); err != nil {
		return nil, err
	}
	if config == nil || len(diagnostics) != 0 || len(config.Errors) != 0 || config.ParsedConfig == nil || config.ParsedConfig.CompilerOptions == nil {
		return nil, invalid("invalid captured compiler configuration")
	}
	if len(config.ParsedConfig.ContentMappers) != 0 {
		return nil, &Fault{Code: pb.FailureCode_UNSUPPORTED_CONTEXT, Message: "configuration content mappers are disabled"}
	}
	if !slices.Equal(context.References, config.ResolvedProjectReferencePaths()) {
		return nil, invalid("captured project reference order changed")
	}
	if len(config.ParsedConfig.FileNames) == 0 && len(config.ProjectReferences()) == 0 {
		return nil, invalid("compiler context has no root files")
	}
	if len(context.RootFiles) != len(config.ParsedConfig.FileNames) {
		return nil, invalid("captured root files changed")
	}
	for i, name := range config.ParsedConfig.FileNames {
		if context.RootFiles[i] != name {
			return nil, invalid("captured root file order changed")
		}
	}
	if err := execution.Check(); err != nil {
		return nil, err
	}
	filesystem = &compilerReadFS{FS: filesystem, execution: execution}
	program := compiler.NewProgram(compiler.ProgramOptions{Config: config, Host: compiler.NewCompilerHost(context.Root, filesystem, bundled.LibPath(), nil, nil, nil), SingleThreaded: core.TSTrue})
	if err := frozen.Check(); err != nil {
		return nil, err
	}
	if err := execution.Check(); err != nil {
		return nil, err
	}
	dependencies, err := referenceInputs(program, execution, frozen.key)
	if err != nil {
		return nil, err
	}
	files := make(map[string]*pb.FileIdentity, len(project.Files))
	for _, file := range project.Files {
		if dependencies[frozen.key(file.File.Path)] && file.File.Role == pb.FileRole_PUBLISH {
			return nil, invalid("referenced project input cannot be published by the consumer")
		}
		files[frozen.resolve(file.File.Path)] = file.File
	}
	return &Program{program: program, config: config, frozen: frozen, execution: execution, files: files, context: context}, nil
}

// Compiler-owned reference mapping distinguishes consumer sources from another
// project's source/declaration output. Missing outputs remain negative lookups;
// no source redirect, target build or synthetic declaration is enabled.
func referenceInputs(program *compiler.Program, execution *Execution, canonical func(string) string) (map[string]bool, error) {
	result := make(map[string]bool)
	var failure error
	program.RangeResolvedProjectReference(func(_ tspath.Path, config *tsoptions.ParsedCommandLine, _ *tsoptions.ParsedCommandLine, _ int) bool {
		if failure = execution.Check(); failure != nil {
			return false
		}
		if config == nil {
			return true
		}
		if len(config.Errors) != 0 || config.ParsedConfig == nil || config.ParsedConfig.CompilerOptions == nil {
			failure = invalid("invalid referenced project configuration")
			return false
		}
		if len(config.ParsedConfig.ContentMappers) != 0 {
			failure = &Fault{Code: pb.FailureCode_UNSUPPORTED_CONTEXT, Message: "referenced project content mappers are disabled"}
			return false
		}
		for _, mapping := range config.SourceToProjectReference() {
			if failure = execution.Check(); failure != nil {
				return false
			}
			result[canonical(mapping.Source)] = true
			if mapping.OutputDts != "" {
				result[canonical(mapping.OutputDts)] = true
			}
		}
		return true
	})
	return result, failure
}

// Embedding preserves the frozen/bundled filesystem's exact lookup semantics.
// The embedded standard-library wrapper can satisfy reads without consulting the
// frozen filesystem, so check cancellation also at the compiler boundary.
type compilerReadFS struct {
	vfs.FS
	execution *Execution
}

func (f *compilerReadFS) ReadFile(name string) (string, bool) {
	if f.execution.Check() != nil {
		return "", false
	}
	return f.FS.ReadFile(name)
}
