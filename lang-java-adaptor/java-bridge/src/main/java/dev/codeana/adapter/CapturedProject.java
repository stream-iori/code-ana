package dev.codeana.adapter;

import com.anatomist.core.*;
import com.anatomist.core.java.JavaDiagnostic;
import com.anatomist.core.javac.*;

import dev.codeana.common.Json;

import java.io.*;
import java.nio.charset.*;
import java.nio.file.*;
import java.nio.file.attribute.PosixFileAttributes;
import java.nio.file.attribute.PosixFilePermission;
import java.util.*;

/** The compiler can see only immutable inputs explicitly captured by Rust. */
public final class CapturedProject {
    public final com.anatomist.core.AnalysisContext analysisContext;
    public record Source(
            String path,
            String hash,
            String module,
            String world,
            String scope,
            Path file,
            boolean resource,
            boolean validEncoding,
            boolean auxiliary) {}

    public record Context(
            String id,
            String module,
            String world,
            SourceScope scope,
            String digest,
            List<Source> sources,
            Set<Path> publish,
            List<Source> resources,
            List<Path> classpath,
            Set<String> dependencies,
            ContextOptions options) {}

    public final int targetJava;
    public final Path root;
    public final Path diagnosticRoot;
    public final boolean deferFactDedup;
    public final String dependencyMode;
    public final List<AnalysisRequest.DependencyFailure> dependencyFailures;
    public final Map<String, Source> sources = new LinkedHashMap<>();
    private final Map<Path, Source> physicalSources = new HashMap<>();
    private final Set<Path> materializedFromCapture = new HashSet<>();
    public final List<Context> contexts;
    private final List<SourceRoot> sourceRoots;

    public CapturedProject(Map<String, Object> request) throws IOException {
        this(AnalysisRequest.capture(request));
    }

    CapturedProject(AnalysisRequest request) throws IOException { this(request, new com.anatomist.core.AnalysisContext(com.anatomist.core.AnalysisContext.Limits.defaults())); }
    CapturedProject(AnalysisRequest request, com.anatomist.core.AnalysisContext analysisContext) throws IOException {
        this.analysisContext = Objects.requireNonNull(analysisContext);
        targetJava = request.targetJava();
        dependencyMode = request.dependencyMode();
        if (!Set.of("resolved", "partial", "source_only_requested", "source_only_fallback")
                .contains(dependencyMode))
            throw new IllegalArgumentException("JAVA_DEPENDENCY_MODE");
        dependencyFailures = request.dependencyFailures();
        if (Set.of("partial","source_only_fallback").contains(dependencyMode) == dependencyFailures.isEmpty())
            throw new IllegalArgumentException("JAVA_DEPENDENCY_FAILURE");
        root = Files.createDirectory(request.scratch().resolve("anatomist-inputs"));
        diagnosticRoot = request.diagnosticScratch();
        deferFactDedup = request.deferFactDedup();
        List<Context> contexts = new ArrayList<>();
        Set<String> worlds = new HashSet<>(), ids = new HashSet<>();
        for (var c : request.contexts()) {
            analysisContext.charge(1, 1, 1024);
            String world = c.world(), id = c.id();
            if (!worlds.add(world) || !ids.add(id))
                throw new IllegalArgumentException("DUPLICATE_CONTEXT");
            List<Source> visible = new ArrayList<>(), resources = new ArrayList<>();
            Set<Path> publish = new LinkedHashSet<>();
            for (var row : c.sources()) {
                Source source = capture(row, false);
                analysisContext.charge(1, 1, 128);
                visible.add(source);
                if (row.publish()) {
                    if (source.auxiliary() || !source.world().equals(world))
                        throw new IllegalArgumentException("JAVA_PUBLICATION_IDENTITY");
                    publish.add(source.file());
                }
            }
            for (var row : c.resources()) {
                Source source = capture(row, true);
                if (source.auxiliary())
                    throw new IllegalArgumentException("RESOURCE_PUBLICATION_IDENTITY");
                analysisContext.charge(1, 1, 128);
                resources.add(source);
            }
            if (dependencyMode.startsWith("source_only") && !c.classpath().isEmpty())
                throw new IllegalArgumentException("JAVA_SOURCE_ONLY_CLASSPATH");
            Set<String> dependencies = new LinkedHashSet<>(c.dependencies());
            dependencies.remove(c.module());
            contexts.add(
                    new Context(
                            id,
                            c.module(),
                            world,
                            SourceScope.valueOf(c.scope()),
                            c.digest(),
                            List.copyOf(visible),
                            Set.copyOf(publish),
                            List.copyOf(resources),
                            c.classpath(),
                            Set.copyOf(dependencies),
                            c.options()));
        }
        this.contexts = List.copyOf(contexts);
        Set<SourceRoot> roots = new LinkedHashSet<>();
        Set<String> described = new HashSet<>();
        for (var context : contexts) {
            List<String> declared = context.options().sourceRoots();
            if (declared.isEmpty()) continue;
            described.add(context.module() + "\n" + context.scope());
            for (Object value : declared) {
                Path relative = Path.of((String) value);
                if (relative.isAbsolute() || relative.normalize().startsWith(".."))
                    throw new IllegalArgumentException("CAPTURE_SOURCE_ROOT");
                roots.add(
                        new SourceRoot(
                                root.resolve(relative).normalize(),
                                context.module(),
                                context.scope()));
            }
        }
        for (var source : sources.values()) {
            if (source.resource()) continue;
            var scope = SourceScope.valueOf(source.scope());
            if (!described.contains(source.module() + "\n" + scope))
                roots.add(new SourceRoot(source.file(), source.module(), scope));
            else if (roots.stream()
                    .noneMatch(
                            r ->
                                    r.module().equals(source.module())
                                            && r.scope() == scope
                                            && source.file().startsWith(r.path())))
                throw new IllegalArgumentException("CAPTURE_SOURCE_OUTSIDE_ROOT");
        }
        sourceRoots = List.copyOf(roots);
    }

    private Source capture(AnalysisRequest.SourceInput row, boolean resource) throws IOException {
        String name = row.path();
        Path relative = Path.of(name);
        if (relative.isAbsolute()
                || name.isBlank()
                || !relative.normalize().equals(relative)
                || relative.startsWith("..")) throw new IllegalArgumentException("CAPTURE_PATH");
        String hash = row.hash();
        Source old = sources.get(name);
        if (old != null) {
            if (!old.hash().equals(hash)
                    || !old.world().equals(row.world())
                    || old.resource() != resource)
                throw new IllegalArgumentException("CAPTURE_IDENTITY");
            return old;
        }
        analysisContext.check();
        Path file = root.resolve(relative);
        Files.createDirectories(file.getParent());
        boolean trusted = isPrivateFrozenInput(row.input(), relative);
        byte[] bytes = Json.read(row.input());
        if (trusted) {
            try {
                Files.createLink(file, row.input());
            } catch (IOException unavailable) {
                Files.write(file, bytes, StandardOpenOption.CREATE_NEW);
                Files.setPosixFilePermissions(file, Set.of(PosixFilePermission.OWNER_READ));
            }
            materializedFromCapture.add(file);
        } else {
            if (!Json.sha(bytes).equals(hash)) throw new IOException("CAPTURE_HASH_MISMATCH");
            Files.write(file, bytes, StandardOpenOption.CREATE_NEW);
        }
        boolean valid = true;
        try {
            StandardCharsets.UTF_8.newDecoder().decode(java.nio.ByteBuffer.wrap(bytes));
        } catch (CharacterCodingException failure) {
            valid = false;
        }
        Source s =
                new Source(
                        name,
                        hash,
                        row.module(),
                        row.world(),
                        row.scope(),
                        file,
                        resource,
                        valid,
                        row.auxiliary());
        sources.put(name, s);
        physicalSources.put(s.file(), s);
        return s;
    }

    private boolean isPrivateFrozenInput(Path input, Path relative) throws IOException {
        Path expected = diagnosticRoot.resolve("input").resolve(relative);
        if (!input.equals(expected) || !input.toRealPath().equals(diagnosticRoot.toRealPath().resolve("input").resolve(relative))) return false;
        var attributes = Files.readAttributes(input, PosixFileAttributes.class, LinkOption.NOFOLLOW_LINKS);
        return attributes.isRegularFile()
                && !attributes.permissions().contains(PosixFilePermission.OWNER_WRITE)
                && !attributes.permissions().contains(PosixFilePermission.GROUP_WRITE)
                && !attributes.permissions().contains(PosixFilePermission.OTHERS_WRITE);
    }

    public Source source(Path file) {
        return Objects.requireNonNull(physicalSources.get(file), "uncaptured source");
    }

    /** Preserve the compiler error ownership check even though coverage is diagnostic-driven. */
    void verifyDiagnostics(List<JavaDiagnostic> diagnostics) {
        for (var diagnostic : diagnostics)
            if (diagnostic.path() != null && diagnostic.kind().equals("ERROR"))
                source(diagnostic.path());
    }

    public List<SourceRoot> roots() {
        return sourceRoots;
    }

    private Set<String> publishFilter;

    public void publishedSources(Set<String> sources) {
        publishFilter = Set.copyOf(sources);
    }

    public boolean publishes(Path path) {
        return publishFilter == null || publishFilter.contains(source(path).path());
    }

    public JavaSourcePlan sourcePlan(Set<String> dirty) {
        List<Path> publish =
                contexts.stream()
                        .filter(c -> dirty.contains(c.world()))
                        .flatMap(c -> c.publish().stream())
                        .filter(p -> source(p).validEncoding() && publishes(p))
                        .toList();
        List<Path> visible =
                sources.values().stream()
                        .filter(s -> !s.resource() && s.validEncoding())
                        .map(Source::file)
                        .toList();
        Map<Path, SourceIdentity> identities = new HashMap<>();
        sources.values().stream()
                .filter(s -> !s.resource())
                .forEach(
                        s ->
                                identities.put(
                                        s.file(),
                                        new SourceIdentity(
                                                s.module(), SourceScope.valueOf(s.scope()))));
        return new JavaSourcePlan(publish, visible, roots(), identities);
    }

    public List<JavacBackend.CapturedContext> compilerContexts(Set<String> dirty) {
        return contexts.stream()
                // An empty TEST scope can still see MAIN sources for XML/type
                // queries. That visibility does not require another javac task.
                // MAIN prerequisites with their own declarations remain tasks.
                .filter(
                        c ->
                                c.sources().stream()
                                        .anyMatch(
                                                s ->
                                                        s.validEncoding()
                                                                && s.world().equals(c.world())
                                                                && s.scope()
                                                                        .equals(c.scope().name())))
                .map(
                        c ->
                                new JavacBackend.CapturedContext(
                                        c.module(),
                                        c.scope(),
                                        c.sources().stream()
                                                .filter(Source::validEncoding)
                                                .map(Source::file)
                                                .toList(),
                                        dirty.contains(c.world())
                                                ? c.publish().stream()
                                                        .filter(
                                                                p ->
                                                                        source(p).validEncoding()
                                                                                && publishes(p))
                                                        .collect(
                                                                java.util.stream.Collectors.toSet())
                                                : Set.of(),
                                        c.dependencies()))
                .toList();
    }

    public JavacMavenInputs moduleInputs() {
        Map<String, List<Context>> modules = new LinkedHashMap<>();
        contexts.forEach(
                c -> modules.computeIfAbsent(c.module(), ignored -> new ArrayList<>()).add(c));
        sources.values().stream()
                .filter(s -> !s.resource())
                .forEach(s -> modules.computeIfAbsent(s.module(), ignored -> new ArrayList<>()));
        List<JavacMavenInputs.Module> out = new ArrayList<>();
        for (var entry : modules.entrySet()) {
            String module = entry.getKey();
            List<Path> main = new ArrayList<>(), test = new ArrayList<>();
            roots().stream()
                    .filter(r -> r.module().equals(module))
                    .forEach(r -> (r.scope() == SourceScope.TEST ? test : main).add(r.path()));
            Context m =
                    entry.getValue().stream()
                            .filter(c -> c.scope() != SourceScope.TEST)
                            .findFirst()
                            .orElse(null);
            Context t =
                    entry.getValue().stream()
                            .filter(c -> c.scope() == SourceScope.TEST)
                            .findFirst()
                            .orElse(null);
            out.add(
                    new JavacMavenInputs.Module(
                            module,
                            root.resolve(module).normalize(),
                            module,
                            targetJava,
                            main,
                            test,
                            dependencies(m),
                            dependencies(t),
                            m == null ? "" : m.digest()));
        }
        return new JavacMavenInputs(
                out,
                Map.of(),
                Json.key(
                        "captured-modules-" + dependencyMode,
                        contexts.stream().map(Context::digest).toArray(String[]::new)),
                // The captured topology and ordered context inputs are complete. This flag
                // selects module-aware planning; external availability is dependencyMode.
                true);
    }

    private List<JavacMavenInputs.Dependency> dependencies(Context c) {
        if (c == null) return List.of();
        List<JavacMavenInputs.Dependency> out = new ArrayList<>();
        c.dependencies().stream()
                .sorted()
                .forEach(m -> out.add(new JavacMavenInputs.ReactorDependency(m, m)));
        for (Path jar : c.classpath())
            out.add(new JavacMavenInputs.ExternalDependency("", "", "jar", jar));
        return out;
    }

    static List<Object> list(Object v) {
        return v instanceof List<?> ? Json.list(v) : List.of();
    }

    public void verify() throws IOException {
        for (Source source : sources.values()) {
            analysisContext.check();
            if (!materializedFromCapture.contains(source.file())
                    && !Json.sha(source.file()).equals(source.hash()))
                throw new IOException("CAPTURE_CHANGED");
        }
    }
}
