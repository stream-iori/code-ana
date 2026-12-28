package dev.codeana.adapter;

import com.anatomist.core.*;
import com.anatomist.extract.JavaCommentEvidence;
import com.anatomist.model.*;
import com.anatomist.provider.FactDefaults;

import dev.codeana.common.GraphArchive;
import dev.codeana.common.Json;
import dev.codeana.graph.GraphRecords;

import java.io.*;
import java.util.*;

/** Anatomist dff2e395 staging bind order, transported without JDBC or Fact IR. */
public final class AnatomistRows {
    private final GraphArchive output;
    private final CapturedProject project;
    private final SourceIdentityResolver identities;
    private final ExtractionResult batch;
    private int files;
    private final List<IndexDiagnostic> diagnostics = new ArrayList<>();
    private final Map<String, Map<String, Object>> replacements = new LinkedHashMap<>();
    private Map<String, SourceIdentity> resourceIdentities = Map.of();

    public AnatomistRows(CapturedProject project, GraphArchive output) {
        this.project = project;
        this.batch = new ExtractionResult(project.analysisContext);
        this.output = output;
        List<SourceRoot> roots = new ArrayList<>(project.roots());
        for (var context : project.contexts)
            for (var resource : context.resources())
                roots.add(new SourceRoot(resource.file(), context.module(), context.scope()));
        identities = SourceIdentityResolver.fromRoots(project.root, roots);
    }

    private SourceIdentity identity(String source) {
        SourceIdentity resource = source == null ? null : resourceIdentities.get(source);
        return resource == null ? identities.resolve(source) : resource;
    }

    public void extraction(ExtractionResult result, CapturedProject.Context context) {
        Map<String, SourceIdentity> identities = new HashMap<>();
        for (var source : context.resources())
            identities.put(source.path(), new SourceIdentity(context.module(), context.scope()));
        resourceIdentities = identities;
        try {
            extraction(result);
        } finally {
            resourceIdentities = Map.of();
        }
    }

    // javac includes the last UTF-16 unit. XML resource spans already end after it.
    private static Integer exclusiveEnd(String file, Integer column) {
        if (column == null || column == Integer.MAX_VALUE) return null;
        return file != null && file.endsWith(".java") ? column + 1 : column;
    }

    private static int bindRange(
            Values statement, int i, String file, Integer bl, Integer bc, Integer el, Integer ec)
            throws IOException {
        Integer end = exclusiveEnd(file, ec);
        // FrameworkRegistration only supplies line numbers. Preserve its line hint in
        // sourceLocation, without publishing a fabricated column or a partial interval.
        boolean known = bl != null && bc != null && el != null && end != null;
        setNullableInt(statement, i++, known ? bl : null);
        setNullableInt(statement, i++, known ? bc : null);
        setNullableInt(statement, i++, known ? el : null);
        setNullableInt(statement, i++, known ? end : null);
        return i;
    }

    private final class Values {
        final GraphRecords.Row.Builder row;

        Values(GraphRecords.Table table) {
            project.analysisContext.charge(1, 1, 256);
            row = GraphRecords.Row.newBuilder().setTable(table);
        }

        void put(int i, GraphRecords.Cell value) {
            while (row.getCellsCount() < i) row.addCells(GraphRecords.Cell.getDefaultInstance());
            row.setCells(i - 1, value);
        }

        void setString(int i, String value) {
            project.analysisContext.charge(1, 1, value == null ? 32 : 32L + 3L * value.length());
            put(
                    i,
                    value == null
                            ? GraphRecords.Cell.getDefaultInstance()
                            : GraphRecords.Cell.newBuilder().setText(value).build());
        }

        void setInt(int i, int value) {
            setLong(i, value);
        }

        void setLong(int i, long value) {
            put(i, GraphRecords.Cell.newBuilder().setInteger(value).build());
        }

        void setNull(int i, int ignored) {
            put(i, GraphRecords.Cell.getDefaultInstance());
        }

        void addBatch() throws IOException {
            output.add(row.build());
        }

        void append() {
            try {
                addBatch();
            } catch (IOException e) {
                throw new UncheckedIOException(e);
            }
        }
    }

    public void row(GraphRecords.Table table, Object... values) {
        try {
            Values row = new Values(table);
            for (int i = 0; i < values.length; i++) {
                Object value = values[i];
                if (value instanceof Number n) row.setLong(i + 1, n.longValue());
                else row.setString(i + 1, value == null ? null : value.toString());
            }
            row.addBatch();
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }

    public void unit(com.anatomist.extract.JavaModelExtractor.UnitFacts unit) {
        var source = project.source(unit.source());
        for (var diagnostic : unit.diagnostics()) diagnostic(diagnostic);
        var cache = new Values(GraphRecords.Table.FILE_CACHE);
        cache.setString(1, ProducerIds.JAVA_CORE);
        cache.setString(2, source.path());
        cache.setString(3, source.hash());
        cache.setInt(4, 35);
        cache.setInt(5, unit.facts().nodes.size());
        cache.setInt(6, unit.facts().edges.size());
        cache.setLong(7, source.file().toFile().length());
        cache.setString(8, unit.contractHash());
        cache.append();

        comments(source, unit.comments());
        var coverage = worldRow(GraphRecords.Table.COVERAGE, source);
        coverage.setString(1, source.path());
        coverage.setString(2, source.module());
        coverage.setString(3, source.scope());
        coverage.setString(4, "java");
        coverage.setString(5, ProducerIds.JAVA_CORE);
        coverage.setString(6, "COMMENTS");
        coverage.setString(7, "complete");
        coverage.setInt(8, 0);
        coverage.setInt(9, 0);
        coverage.setString(10, "[]");
        coverage.setString(11, "{}");
        coverage.setInt(12, 0);
        coverage.append();

        batch.addFacts(unit.facts());
        if (++files >= 32 || batch.factCount() >= 10000) flush();
    }

    private static final String COMMENT_RULE = "java-comments-v2";

    private void comments(CapturedProject.Source source, List<JavaCommentEvidence> comments) {
        for (var comment : comments) {
            var r = comment.range();
            project.analysisContext.charge(1, 1, 512L + 6L * comment.body().length() + 512L * comment.bodyMap().size());
            String id = "comment_" + Json.sha(Json.write(List.of(ProducerIds.JAVA_CORE, "java", source.module(),
                    source.scope(), source.world(), source.path(), source.hash(), Long.toString(r.byteStart()),
                    Long.toString(r.byteEnd()), comment.kind())).getBytes(java.nio.charset.StandardCharsets.UTF_8));
            var map = new ArrayList<Map<String, Object>>();
            for (var segment : comment.bodyMap()) {
                project.analysisContext.charge(1, 1, 512);
                map.add(Json.object("body_start", segment.bodyStart(), "body_end", segment.bodyEnd(),
                        "source_start", segment.sourceStart(), "source_end", segment.sourceEnd()));
            }
            var row = worldRow(GraphRecords.Table.COMMENT, source);
            row.setString(1, id);
            row.setString(2, source.path());
            row.setString(3, source.hash());
            row.setString(4, source.module());
            row.setString(5, source.scope());
            row.setString(6, "java");
            row.setString(7, ProducerIds.JAVA_CORE);
            row.setString(8, ProducerIds.JAVA_CORE);
            row.setString(9, comment.kind());
            bindRange(row, 10, r);
            row.setString(16, comment.body());
            row.setString(17, Json.write(map));
            row.setString(18, COMMENT_RULE);
            row.append();
            for (var link : comment.links()) {
                project.analysisContext.charge(1, 1, 512);
                var range = link.range();
                String declaration = link.declaration() == null ? null : NodeKeyFactory.key(
                        new SourceIdentity(source.module(), SourceScope.valueOf(source.scope())), link.declaration());
                var linkRow = worldRow(GraphRecords.Table.COMMENT_LINK, source);
                linkRow.setString(1, id);
                linkRow.setString(2, link.relation());
                linkRow.setString(3, declaration);
                linkRow.setString(4, source.path());
                linkRow.setString(5, source.module());
                linkRow.setString(6, source.scope());
                bindRange(linkRow, 7, range);
                linkRow.setString(13, link.basis());
                linkRow.setString(14, COMMENT_RULE);
                linkRow.append();
            }
        }
    }

    private Values worldRow(GraphRecords.Table table, CapturedProject.Source source) {
        var row = new Values(table);
        row.row.setWorld(source.world());
        return row;
    }

    private static void bindRange(Values row, int start, JavaCommentEvidence.Range range) {
        row.setLong(start, range.byteStart());
        row.setLong(start + 1, range.byteEnd());
        row.setInt(start + 2, range.beginLine());
        row.setInt(start + 3, range.beginColumn());
        row.setInt(start + 4, range.endLine());
        row.setInt(start + 5, range.endColumn());
    }

    public void flush() {
        if (batch.factCount() > 0) {
            extraction(batch);
            batch.clearFacts();
        }
        files = 0;
    }

    public void extraction(ExtractionResult result) {
        FactDefaults.normalize(result);
        Map<String, Declaration> ranges = new HashMap<>();
        for (Declaration d : result.declarations)
            if (d.symbolId != null && d.beginLine != null)
                ranges.putIfAbsent(d.symbolId + "\n" + d.sourceFile, d);
        for (Node n : result.nodes) {
            String symbol = symbolOf(n);
            Declaration d = ranges.get(symbol + "\n" + n.sourceFile);
            if (d != null && n.beginLine == null) {
                n.beginLine = d.beginLine;
                n.beginColumn = d.beginColumn;
                n.endLine = d.endLine;
                n.endColumn = d.endColumn;
                n.sourceOrdinal = 0;
            }
        }
        try {
            for (Node n : result.nodes) bindNode(new Values(GraphRecords.Table.NODE), n, false);
            for (Edge e : result.edges) bindEdge(new Values(GraphRecords.Table.EDGE), e, false);
            for (Declaration d : result.declarations)
                bindDeclaration(new Values(GraphRecords.Table.DECLARATION), d);
            for (Annotation a : result.annotations)
                bindAnnotation(new Values(GraphRecords.Table.ANNOTATION), a, false);
            for (AnnotationMetaRelation a : result.annotationMetaRelations)
                bindAnnotationMeta(new Values(GraphRecords.Table.ANNOTATION_META), a);
            for (UnresolvedCallSite site : result.unresolvedCallSites) {
                SourceIdentity identity = identity(site.sourceFile());
                row(
                        GraphRecords.Table.UNRESOLVED_CALL,
                        site.callerId(),
                        site.sourceFile(),
                        site.beginLine(),
                        site.beginColumn(),
                        site.endLine(),
                        exclusiveEnd(site.sourceFile(), site.endColumn()),
                        site.ordinal(),
                        site.syntaxTarget(),
                        site.receiverStaticType(),
                        site.dispatchKind(),
                        site.context(),
                        site.metadata(),
                        site.producerId(),
                        identity.module(),
                        identity.scope().name(),
                        NodeKeyFactory.isKey(site.callerId()) ? site.callerId() : null);
            }
        } catch (IOException e) {
            throw new UncheckedIOException(e);
        }
    }

    public void diagnostic(IndexDiagnostic d) {
        diagnostics.add(d);
    }

    private void storedDiagnostic(IndexDiagnostic d) {
        row(
                GraphRecords.Table.DIAGNOSTIC,
                d.severity(),
                d.code(),
                d.phase(),
                d.sourceFile(),
                d.module(),
                d.scope(),
                d.symbol(),
                d.language(),
                d.providerId(),
                d.providerReason(),
                d.reasonCode(),
                d.sampleDetails(),
                d.count(),
                d.sample());
    }

    public void finish() {
        long unresolved = 0;
        for (var c : AnalysisCoverage.summarize(diagnostics,project.analysisContext)) {
            row(
                    GraphRecords.Table.COVERAGE,
                    c.sourceFile(),
                    c.module(),
                    c.scope(),
                    c.language(),
                    c.providerId(),
                    c.capability(),
                    c.status(),
                    c.occurrences(),
                    c.groups(),
                    c.codes(),
                    c.codeCounts(),
                    c.detailsTruncated() ? 1 : 0);
            if (c.capability().equals("AGGREGATE"))
                for (var count :
                        Json.map(com.anatomist.json.Json.parseTree(c.codeCounts(), 512, project.analysisContext)).entrySet())
                    if (ResolutionDiagnostics.isReasonCode(count.getKey()))
                        unresolved += ((Number) count.getValue()).longValue();
        }
        IndexDiagnosticRetention.retain(diagnostics).forEach(this::storedDiagnostic);
        if (unresolved > 0)
            storedDiagnostic(
                    new IndexDiagnostic(
                            "info",
                            "UNRESOLVED_SYMBOLS",
                            "RESOLUTION",
                            null,
                            null,
                            null,
                            null,
                            unresolved,
                            "Aggregate of lossless file resolution coverage."));
        for (var provider :
                com.anatomist.provider.LanguageProviderRegistry.builtIns().providers()) {
            var d = provider.descriptor();
            var limitations = new TreeMap<String, List<String>>();
            d.limitations()
                    .forEach(
                            (key, value) -> limitations.put(key, value.stream().sorted().toList()));
            String operations =
                    com.anatomist.json.Json.writeCompact(d.operations().stream().sorted().toList(), project.analysisContext);
            String limits = com.anatomist.json.Json.writeCompact(limitations, project.analysisContext);
            String extensions =
                    com.anatomist.json.Json.writeCompact(
                            d.fileExtensions().stream().sorted().toList(), project.analysisContext);
            String hash =
                    "sha256:"
                            + Json.sha(
                                    String.join(
                                                    "\n",
                                                    d.providerId(),
                                                    d.language(),
                                                    d.version(),
                                                    extensions,
                                                    operations,
                                                    limits)
                                            .getBytes(java.nio.charset.StandardCharsets.UTF_8));
            row(
                    GraphRecords.Table.PROVIDER,
                    d.providerId(),
                    d.language(),
                    d.version(),
                    operations,
                    limits,
                    hash);
        }
    }

    public void provenance(String adapter) {
        row(GraphRecords.Table.PROJECT_META, "adapter", adapter);
    }

    public List<Map<String, Object>> owners() {
        return List.copyOf(replacements.values());
    }

    public void replace(CapturedProject.Source s) {
        replacements.put(
                s.world() + "\n" + s.path(),
                Json.object(
                        "world",
                        s.world(),
                        "producer",
                        "javac-v3",
                        "kind",
                        "source",
                        "id",
                        s.path()));
    }

    public void replaceDeleted(String path, String world) {
        replacements.put(
                world + "\n" + path,
                Json.object(
                        "world",
                        world,
                        "producer",
                        "javac-v3",
                        "kind",
                        "source",
                        "id",
                        path));
    }

    public Map<String, Object> statistics() {
        return Json.object("graph_records", output.size(), "graph_bytes", output.bytes());
    }

    private void bindNode(Values statement, Node node, boolean normalized) throws IOException {
        if (node.sourceFile != null && !node.sourceFile.isEmpty()) {
            var captured = project.sources.get(node.sourceFile);
            if (captured != null) statement.row.setWorld(captured.world());
        }
        String symbol = symbolOf(node);
        SourceIdentity identity =
                normalized ? NodeKeyFactory.identity(node.id) : identity(node.sourceFile);
        String id = normalized ? node.id : NodeKeyFactory.key(node.providerId, identity, symbol);
        int i = 1;
        statement.setString(i++, id);
        statement.setString(i++, symbol);
        statement.setString(i++, node.domain);
        statement.setString(i++, node.language);
        statement.setString(i++, node.providerId);
        statement.setString(i++, node.entityKind);
        statement.setString(i++, node.languageKind);
        statement.setString(i++, node.label);
        statement.setString(i++, node.kind);
        statement.setString(i++, node.qualifiedName);
        statement.setString(i++, node.pkg);
        statement.setString(i++, node.namespace);
        statement.setString(i++, node.sourceFile == null ? "" : node.sourceFile);
        statement.setString(i++, node.sourceLocation);
        i = bindRange(
                statement, i, node.sourceFile, node.beginLine, node.beginColumn,
                node.endLine, node.endColumn);
        setNullableInt(statement, i++, node.sourceOrdinal);
        statement.setString(i++, identity.module());
        statement.setString(i++, identity.scope().name());
        statement.setString(i++, node.metadata);
        statement.setString(i++, methodArityKey(symbol));
        statement.setString(i++, producer(node.producerId, ProducerIds.JAVA_CORE));
        statement.addBatch();
    }

    private void bindEdge(Values statement, Edge edge, boolean normalized) throws IOException {
        SourceIdentity identity = identity(edge.sourceFile);
        com.anatomist.model.EdgeTarget target = edge.target();
        String internalTarget =
                switch (target) {
                    case com.anatomist.model.EdgeTarget.Internal internal -> internal.nodeId();
                    case com.anatomist.model.EdgeTarget.External ignored -> null;
                };
        String externalTarget =
                switch (target) {
                    case com.anatomist.model.EdgeTarget.Internal ignored -> null;
                    case com.anatomist.model.EdgeTarget.External external -> external.fqn();
                };
        String resolution =
                switch (target) {
                    case com.anatomist.model.EdgeTarget.Internal ignored -> null;
                    case com.anatomist.model.EdgeTarget.External external -> external.resolution();
                };
        boolean external = target instanceof com.anatomist.model.EdgeTarget.External;
        boolean sourceKey = normalized || NodeKeyFactory.isKey(edge.sourceId);
        boolean targetKey = normalized || NodeKeyFactory.isKey(internalTarget);
        int i = 1;
        statement.setString(i++, edge.sourceId);
        statement.setString(i++, internalTarget);
        statement.setString(i++, externalTarget);
        statement.setString(i++, edge.externalTargetSymbol);
        statement.setString(i++, edge.externalTargetLanguage);
        statement.setString(i++, edge.externalTargetProviderId);
        statement.setString(i++, edge.relation);
        statement.setString(i++, edge.semantic);
        statement.setString(i++, edge.mechanism);
        statement.setString(i++, edge.language);
        statement.setString(i++, edge.providerId);
        statement.setString(i++, edge.callKind);
        statement.setString(
                i++,
                edge.confidence == null ? GraphConstants.Confidence.EXTRACTED : edge.confidence);
        statement.setString(i++, resolution);
        statement.setString(i++, edge.context);
        statement.setInt(i++, external ? 1 : 0);
        statement.setString(i++, edge.sourceFile);
        statement.setString(i++, edge.sourceLocation);
        i = bindRange(
                statement, i, edge.sourceFile, edge.beginLine, edge.beginColumn,
                edge.endLine, edge.endColumn);
        setNullableInt(statement, i++, edge.sourceOrdinal);
        statement.setString(i++, edge.syntaxTarget);
        statement.setString(i++, edge.receiverStaticType);
        statement.setString(i++, edge.metadata);
        statement.setString(i++, identity.module());
        statement.setString(i++, identity.scope().name());
        statement.setInt(i++, sourceKey ? 1 : 0);
        statement.setInt(i++, targetKey ? 1 : 0);
        statement.setString(i++, sourceKey ? edge.sourceId : null);
        statement.setString(i++, !external && targetKey ? internalTarget : null);
        statement.setString(i++, methodArityKey(externalTarget));
        statement.setString(i++, producer(edge.producerId, ProducerIds.JAVA_CORE));
        statement.addBatch();
    }

    private void bindAnnotation(Values statement, Annotation annotation, boolean normalized)
            throws IOException {
        SourceIdentity identity = identity(annotation.sourceFile);
        boolean key = normalized || NodeKeyFactory.isKey(annotation.nodeId);
        int i = 1;
        statement.setString(i++, annotation.nodeId);
        statement.setString(i++, annotation.annotationFqn);
        statement.setString(
                i++, annotation.rawName == null ? annotation.annotationFqn : annotation.rawName);
        statement.setString(i++, annotation.attributes);
        statement.setString(i++, annotation.targetKind == null ? "entity" : annotation.targetKind);
        statement.setString(i++, annotation.targetPath);
        statement.setString(i++, annotation.language == null ? "java" : annotation.language);
        statement.setString(
                i++, annotation.providerId == null ? "java-core" : annotation.providerId);
        statement.setString(
                i++, annotation.mechanism == null ? "java.annotation" : annotation.mechanism);
        statement.setString(
                i++, annotation.resolutionStatus == null ? "exact" : annotation.resolutionStatus);
        statement.setString(i++, annotation.sourceFile);
        statement.setString(i++, annotation.sourceLocation);
        i = bindRange(
                statement, i, annotation.sourceFile, annotation.beginLine, annotation.beginColumn,
                annotation.endLine, annotation.endColumn);
        statement.setString(i++, identity.module());
        statement.setString(i++, identity.scope().name());
        statement.setInt(i++, key ? 1 : 0);
        statement.setString(i++, key ? annotation.nodeId : null);
        statement.setString(i, producer(annotation.producerId, ProducerIds.JAVA_CORE));
        statement.addBatch();
    }

    private static void bindAnnotationMeta(Values statement, AnnotationMetaRelation relation)
            throws IOException {
        int i = 1;
        statement.setString(i++, relation.annotationFqn);
        statement.setString(i++, relation.metaAnnotationFqn);
        statement.setString(
                i++, relation.rawName == null ? relation.metaAnnotationFqn : relation.rawName);
        statement.setString(i++, relation.language == null ? "java" : relation.language);
        statement.setString(i++, relation.providerId == null ? "java-core" : relation.providerId);
        statement.setString(
                i++, relation.mechanism == null ? "java.annotation.meta" : relation.mechanism);
        statement.setString(
                i++, relation.resolutionStatus == null ? "exact" : relation.resolutionStatus);
        statement.setString(i++, relation.sourceFile);
        statement.setString(i++, relation.sourceLocation);
        statement.setString(i, producer(relation.producerId, ProducerIds.JAVA_CORE));
        statement.addBatch();
    }

    private void bindDeclaration(Values statement, Declaration declaration) throws IOException {
        SourceIdentity identity = identity(declaration.sourceFile);
        int i = 1;
        statement.setString(i++, declaration.symbolId);
        statement.setString(i++, declaration.domain);
        statement.setString(i++, declaration.language);
        statement.setString(i++, declaration.providerId);
        statement.setString(i++, declaration.entityKind);
        statement.setString(i++, declaration.languageKind);
        statement.setString(i++, declaration.qualifiedName);
        statement.setString(i++, declaration.label);
        statement.setString(i++, declaration.kind);
        statement.setString(i++, declaration.declarationKind);
        statement.setString(i++, declaration.typeKind);
        statement.setString(i++, declaration.visibility);
        statement.setString(i++, com.anatomist.json.Json.writeCompact(declaration.modifiers, project.analysisContext));
        statement.setString(
                i++, com.anatomist.json.Json.writeCompact(declaration.declaredModifiers, project.analysisContext));
        statement.setString(
                i++, com.anatomist.json.Json.writeCompact(declaration.implicitModifiers, project.analysisContext));
        statement.setString(i++, declaration.declaringType);
        statement.setString(i++, declaration.namespace);
        statement.setString(i++, declaration.sourceFile);
        statement.setString(i++, declaration.sourceLocation);
        i = bindRange(
                statement, i, declaration.sourceFile, declaration.beginLine, declaration.beginColumn,
                declaration.endLine, declaration.endColumn);
        statement.setString(i++, identity.module());
        statement.setString(i++, identity.scope().name());
        statement.setInt(i++, declaration.nestingDepth);
        statement.setInt(i++, declaration.directMember ? 1 : 0);
        statement.setInt(i++, declaration.synthetic ? 1 : 0);
        statement.setInt(i++, declaration.bindingResolved ? 1 : 0);
        statement.setString(i, producer(declaration.producerId, ProducerIds.JAVA_CORE));
        statement.addBatch();
    }

    private static String symbolOf(Node node) {
        if (node.symbolId != null) return node.symbolId;
        return NodeKeyFactory.isKey(node.id) ? NodeKeyFactory.symbolId(node.id) : node.id;
    }

    private static String producer(String value, String fallback) {
        return value == null || value.isBlank() ? fallback : value;
    }

    private static String methodArityKey(String methodId) {
        if (methodId == null) return null;
        int open = methodId.indexOf('(');
        int hash = methodId.lastIndexOf('#', open >= 0 ? open : methodId.length());
        int close = methodId.lastIndexOf(')');
        if (hash < 0 || open < hash || close < open) return null;
        String params = methodId.substring(open + 1, close).trim();
        int arity = params.isEmpty() ? 0 : params.split(",", -1).length;
        return methodId.substring(0, open) + "/" + arity;
    }

    private static void setNullableInt(Values statement, int index, Integer value)
            throws IOException {
        if (value == null) statement.setNull(index, 0);
        else statement.setInt(index, value);
    }
}
