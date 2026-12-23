package com.anatomist.worker;

import com.sun.source.tree.*;
import com.sun.source.util.JavacTask;
import com.sun.source.util.SourcePositions;
import com.sun.source.util.Trees;
import com.sun.tools.javac.api.BasicJavacTask;
import com.sun.tools.javac.parser.ScannerFactory;
import com.sun.tools.javac.parser.Tokens;
import java.io.*;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.*;
import javax.tools.*;

/** Parse-only bridge. Sources never become file paths or enter a shared symbol table. */
public final class DeclarationParser {
    private static final int MAX_FILES = 128;
    private static final int MAX_ROWS = 8192;
    private final CompilationUnitTree unit;
    private final SourcePositions positions;
    private final List<String> scope = new ArrayList<String>();
    private final NavigableMap<Integer, String> tokens = new TreeMap<Integer, String>();
    private final ByteArrayOutputStream bytes = new ByteArrayOutputStream();
    private final DataOutputStream rows = new DataOutputStream(bytes);
    private int count;

    public static void main(String[] args) throws Exception {
        DataInputStream input = new DataInputStream(new BufferedInputStream(System.in));
        DataOutputStream output = new DataOutputStream(new BufferedOutputStream(System.out));
        if (input.readInt() != WorkerBatch.VERSION) throw new IOException("declaration protocol");
        int files = input.readInt();
        if (files < 1 || files > MAX_FILES) throw new IOException("file limit");
        JavaCompiler compiler = ToolProvider.getSystemJavaCompiler();
        try (StandardJavaFileManager manager =
                compiler.getStandardFileManager(null, Locale.ROOT, StandardCharsets.UTF_8)) {
            manager.setLocation(StandardLocation.CLASS_PATH, Collections.<File>emptyList());
            manager.setLocation(StandardLocation.SOURCE_PATH, Collections.<File>emptyList());
            for (int i = 0; i < files; i++) {
                int id = input.readInt();
                int length = input.readInt();
                if (length < 0 || length > 524288) throw new IOException("source limit");
                byte[] data = new byte[length];
                input.readFully(data);
                String text = new String(data, StandardCharsets.UTF_8);
                JavaFileObject file = new SimpleJavaFileObject(
                        URI.create("mem:///Input" + id + ".java"), JavaFileObject.Kind.SOURCE) {
                    @Override public CharSequence getCharContent(boolean ignore) { return text; }
                };
                final boolean[] invalid = {false};
                JavacTask task = (JavacTask) compiler.getTask(
                        null, manager, d -> { if (d.getKind() == Diagnostic.Kind.ERROR) invalid[0] = true; },
                        Arrays.asList("-proc:none", "-implicit:none"), null, Collections.singletonList(file));
                CompilationUnitTree tree = task.parse().iterator().next();
                output.writeInt(id);
                if (invalid[0]) {
                    output.writeInt(-1);
                    continue;
                }
                try {
                    DeclarationParser parser = new DeclarationParser(task, tree, text);
                    for (Tree item : tree.getTypeDecls()) parser.visit(item);
                    output.writeInt(parser.count);
                    parser.bytes.writeTo(output);
                } catch (Limit exceeded) {
                    output.writeInt(-2);
                }
            }
        }
        output.flush();
    }

    private DeclarationParser(JavacTask task, CompilationUnitTree tree, String source) {
        unit = tree;
        positions = Trees.instance(task).getSourcePositions();
        if (unit.getPackageName() != null) scope.add(unit.getPackageName().toString());
        com.sun.tools.javac.parser.Scanner scanner =
                ScannerFactory.instance(((BasicJavacTask) task).getContext()).newScanner(source, false);
        for (scanner.nextToken(); scanner.token().kind != Tokens.TokenKind.EOF; scanner.nextToken()) {
            Tokens.Token token = scanner.token();
            tokens.put(token.pos, source.substring(token.pos, token.endPos));
        }
    }

    private static final class Limit extends Exception {}

    private int start(Tree tree) { return (int) positions.getStartPosition(unit, tree); }

    private void visit(Tree tree) throws IOException, Limit {
        int begin = start(tree);
        int end = (int) positions.getEndPosition(unit, tree);
        if (tree instanceof ClassTree) {
            ClassTree type = (ClassTree) tree;
            String name = type.getSimpleName().toString();
            String kind = type.getKind().name().toLowerCase(Locale.ROOT) + "_declaration";
            emit(kind, name, header(begin, end, true), begin, end);
            scope.add(name);
            for (Tree member : type.getMembers()) visit(member);
            scope.remove(scope.size() - 1);
        } else if (tree instanceof MethodTree) {
            MethodTree method = (MethodTree) tree;
            boolean constructor = method.getReturnType() == null;
            String name = constructor ? scope.get(scope.size()-1) : method.getName().toString();
            int stop = method.getBody() == null ? end : start(method.getBody());
            emit(constructor ? "constructor_declaration" : "method_declaration",
                    name, header(begin, stop, false), begin, end);
        } else if (tree instanceof VariableTree) {
            VariableTree field = (VariableTree) tree;
            // javac expands a multi-declarator field into separate trees sharing a start.
            String name = field.getName().toString();
            String header = (field.getModifiers().toString().trim() + " " + field.getType()
                    + " " + name).trim();
            emit("field_declaration", name, header, begin, end);
        }
    }

    private String header(int begin, int end, boolean type) {
        StringJoiner result = new StringJoiner(" ");
        int depth = 0;
        for (String token : tokens.subMap(begin, true, end, false).values()) {
            if (type && depth == 0 && token.equals("{")) break;
            if (token.equals("(")) depth++;
            if (token.equals(")")) depth--;
            result.add(token);
        }
        return result.toString();
    }

    private void emit(String kind, String name, String header, int begin, int end)
            throws IOException, Limit {
        if (++count > MAX_ROWS || scope.size() > 128 || begin < 0 || end < begin) throw new Limit();
        rows.writeInt(scope.size());
        for (String owner : scope) write(owner);
        write(kind);
        write(name);
        write(header);
        rows.writeInt(begin);
        rows.writeInt(end);
        rows.writeInt((int) unit.getLineMap().getLineNumber(begin));
        if (bytes.size() > 4 * 1024 * 1024) throw new Limit();
    }

    private void write(String value) throws IOException {
        byte[] data = value.getBytes(StandardCharsets.UTF_8);
        rows.writeInt(data.length);
        rows.write(data);
    }
}
