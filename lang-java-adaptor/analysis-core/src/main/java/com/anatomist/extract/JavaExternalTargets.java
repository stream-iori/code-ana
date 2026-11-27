package com.anatomist.extract;

import com.anatomist.core.AnalysisContext;
import com.anatomist.core.asmsolver.JavaBinaryRepository;
import com.anatomist.core.java.JavaAnalysisContext;
import com.anatomist.core.java.JavaClasspathEntry;
import com.anatomist.json.Json;
import com.anatomist.model.Edge;
import java.io.UncheckedIOException;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.Map;
import org.objectweb.asm.Opcodes;

/** Records evidence only for binaries referenced by this context's published facts. */
final class JavaExternalTargets {
    private final JavaBinaryRepository binaries;
    private final AnalysisContext budget;
    private final int release;
    private final Map<Path, JavaClasspathEntry> classpath = new HashMap<>();
    private final Map<String, Map<String, String>> origins = new HashMap<>();
    private final Map<String, String> typeKinds = new HashMap<>();

    JavaExternalTargets(JavaAnalysisContext context, JavaBinaryRepository binaries, AnalysisContext budget) {
        this.binaries = binaries;
        this.budget = budget;
        this.release = context.targetRelease();
        for (var entry : context.classpathEntries()) classpath.putIfAbsent(entry.path(), entry);
    }

    void attach(Iterable<Edge> edges) {
        for (var edge : edges) {
            if (!edge.isExternal || edge.externalBinaryOwner == null) continue;
            String owner = edge.externalBinaryOwner;
            budget.charge(1, 0, 64);
            var origin = origins.computeIfAbsent(owner, this::origin);
            var kind = edge.externalKind;
            if (kind == null) kind = typeKinds.computeIfAbsent(owner, this::typeKind);
            if (kind.equals("unknown") && origin.get("kind").equals("unknown")) continue;
            var metadata = new LinkedHashMap<String, Object>();
            if (edge.metadata != null
                    && Json.parseTree(edge.metadata, 512, budget) instanceof Map<?, ?> existing)
                existing.forEach((key, value) -> metadata.put(key.toString(), value));
            metadata.put("external_target_evidence", Map.of("target_kind", kind, "target_origin", origin));
            edge.metadata = Json.writeCompact(metadata, budget);
        }
    }

    private Map<String, String> origin(String owner) {
        if (binaries != null) {
            var located = binaries.binaryOrigin(owner);
            if (located.isPresent()) {
                var location = located.get();
                if (location.platform()) return Map.of("kind", "jdk", "identity", Integer.toString(release));
                var jar = classpath.get(location.archive().toAbsolutePath().normalize());
                if (jar != null && jar.path().getFileName().toString().endsWith(".jar")) {
                    var result = new LinkedHashMap<String, String>();
                    result.put("kind", "jar");
                    if (!jar.coordinate().isEmpty()) result.put("identity", jar.coordinate());
                    result.put("sha256", jar.sha256());
                    return result;
                }
            }
        }
        return Map.of("kind", "unknown");
    }

    private String typeKind(String owner) {
        if (binaries == null) return "unknown";
        try {
            var binary = binaries.find(owner);
            if (binary.isEmpty()) return "unknown";
            int access = binary.get().access();
            if ((access & Opcodes.ACC_ANNOTATION) != 0) return "annotation";
            if ((access & Opcodes.ACC_INTERFACE) != 0) return "interface";
            if ((access & Opcodes.ACC_ENUM) != 0) return "enum";
            if ((access & Opcodes.ACC_RECORD) != 0) return "record";
            return "class";
        } catch (UncheckedIOException | IllegalArgumentException unavailable) {
            return "unknown";
        }
    }
}
