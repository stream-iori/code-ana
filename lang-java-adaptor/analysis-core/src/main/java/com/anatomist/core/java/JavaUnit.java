package com.anatomist.core.java;

import java.nio.file.Path;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** A detached syntax/semantic unit. No compiler, resolver or parser objects may escape into it. */
public record JavaUnit(
        Path path,
        JavaNode tree,
        JavaProcessingState processing,
        Map<Integer, JavaBinding> bindings,
        JavaTypes types,
        boolean declarations,
        List<JavaDeclaration> declarationInventory,
        String sourceHash,
        JavaExtensionData extensions,
        List<JavaComment> comments,
        Segment segment) {
    public JavaUnit(Path path, JavaNode tree, JavaProcessingState processing,
            Map<Integer, JavaBinding> bindings, JavaTypes types, boolean declarations,
            List<JavaDeclaration> inventory, String hash, JavaExtensionData extensions,
            List<JavaComment> comments) {
        this(path, tree, processing, bindings, types, declarations, inventory, hash, extensions, comments, null);
    }

    /** Only trees and bindings are evictable. Declaration ordinals remain stable. */
    public record Segment(JavaFileCache cache, long bytes, java.util.function.Supplier<JavaUnit> read) {}

    private JavaUnit materialize() {
        return segment.cache().get(path, JavaUnit.class, segment.read(), ignored -> segment.bytes());
    }
    public JavaNode tree() { return segment == null ? tree : materialize().tree; }
    public Map<Integer, JavaBinding> bindings() {
        return segment == null ? bindings : materialize().bindings;
    }
    public JavaUnit deferred(Segment view) {
        return new JavaUnit(path, null, processing, Map.of(), types, declarations,
                declarationInventory, sourceHash, extensions, comments, view);
    }

    public boolean hasProcessorEvidence() {
        return processing == JavaProcessingState.LOMBOK;
    }

    public JavaUnit {
        java.util.Objects.requireNonNull(sourceHash);
        java.util.Objects.requireNonNull(processing);
        java.util.Objects.requireNonNull(extensions);
        comments = List.copyOf(comments);
        bindings = Collections.unmodifiableMap(new LinkedHashMap<>(bindings));
        declarationInventory = List.copyOf(declarationInventory);
        declarationInventory.forEach(declaration -> declaration.validate(types));
        bindings.forEach(
                (id, binding) -> {
                    if (id != binding.id())
                        throw new IllegalArgumentException("binding identity mismatch");
                    types.validateReference(binding.expressionType());
                    types.validateReference(binding.declaredType());
                    types.validateReference(binding.selectedType());
                });
    }

    public JavaUnit(Path path, JavaNode tree, JavaProcessingState processing,
                    Map<Integer, JavaBinding> bindings, JavaTypes types, boolean declarations,
                    List<JavaDeclaration> declarationInventory, String sourceHash, JavaExtensionData extensions) {
        this(path, tree, processing, bindings, types, declarations, declarationInventory, sourceHash, extensions, List.of());
    }

    public JavaUnit(
            Path path,
            JavaNode tree,
            JavaProcessingState processing,
            Map<Integer, JavaBinding> bindings,
            JavaTypes types,
            boolean declarations,
            List<JavaDeclaration> declarationInventory,
            String sourceHash) {
        this(
                path,
                tree,
                processing,
                bindings,
                types,
                declarations,
                declarationInventory,
                sourceHash,
                JavaExtensionData.EMPTY);
    }

    public JavaUnit(
            Path path,
            JavaNode tree,
            JavaProcessingState processing,
            Map<Integer, JavaBinding> bindings,
            JavaTypes types,
            boolean declarations,
            List<JavaDeclaration> declarationInventory) {
        this(path, tree, processing, bindings, types, declarations, declarationInventory, "");
    }

    public JavaUnit(
            Path path,
            JavaNode tree,
            JavaProcessingState processing,
            Map<Integer, JavaBinding> bindings,
            JavaTypes types,
            boolean declarations) {
        this(path, tree, processing, bindings, types, declarations, List.of());
    }
}
