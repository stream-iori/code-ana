package com.anatomist.worker;

import java.io.File;
import java.io.IOException;
import java.util.*;
import javax.tools.*;

/** Never delegate SOURCE_PATH enumeration to the host filesystem. Java 8 only. */
final class FrozenSources extends ForwardingJavaFileManager<StandardJavaFileManager> {
    private final Map<String,JavaFileObject> byName = new LinkedHashMap<String,JavaFileObject>();
    private final Map<String,List<JavaFileObject>> packages = new LinkedHashMap<String,List<JavaFileObject>>();
    private final Map<JavaFileObject,String> names = new IdentityHashMap<JavaFileObject,String>();
    private long remaining = 1000000;

    FrozenSources(StandardJavaFileManager manager, Map<String,File> inputs) {
        super(manager);
        for (Map.Entry<String,File> item : inputs.entrySet()) {
            String binary = item.getKey();
            int dot = binary.lastIndexOf('.');
            String pkg = dot < 0 ? "" : binary.substring(0,dot);
            JavaFileObject file = manager.getJavaFileObjects(item.getValue()).iterator().next();
            byName.put(binary,file);
            names.put(file,binary);
            packages.computeIfAbsent(pkg, unused -> new ArrayList<JavaFileObject>()).add(file);
        }
    }

    private void charge(long count) throws IOException {
        remaining -= 1 + count;
        if (remaining < 0 || Thread.currentThread().isInterrupted())
            throw new IOException("frozen source lookup budget");
    }

    public boolean hasLocation(Location where) {
        return where == StandardLocation.SOURCE_PATH || super.hasLocation(where);
    }

    public String inferBinaryName(Location where, JavaFileObject file) {
        return where == StandardLocation.SOURCE_PATH ? names.get(file) : super.inferBinaryName(where,file);
    }

    public FileObject getFileForInput(Location where, String pkg, String relative) throws IOException {
        if (where != StandardLocation.SOURCE_PATH) return super.getFileForInput(where,pkg,relative);
        charge(1);
        if (!relative.endsWith(".java") || relative.indexOf('/') >= 0) return null;
        return byName.get((pkg.isEmpty() ? "" : pkg + ".") + relative.substring(0,relative.length()-5));
    }

    public JavaFileObject getJavaFileForInput(Location where, String binary, JavaFileObject.Kind kind)
            throws IOException {
        if (where != StandardLocation.SOURCE_PATH) return super.getJavaFileForInput(where,binary,kind);
        charge(1);
        return kind == JavaFileObject.Kind.SOURCE ? byName.get(binary) : null;
    }

    public Iterable<JavaFileObject> list(Location where, String pkg, Set<JavaFileObject.Kind> kinds,
            boolean recurse) throws IOException {
        if (where != StandardLocation.SOURCE_PATH) return super.list(where,pkg,kinds,recurse);
        charge(0);
        if (!kinds.contains(JavaFileObject.Kind.SOURCE)) return Collections.emptyList();
        if (!recurse) {
            List<JavaFileObject> selected = packages.getOrDefault(pkg,Collections.<JavaFileObject>emptyList());
            charge(selected.size());
            return Collections.unmodifiableList(selected);
        }
        charge(byName.size());
        List<JavaFileObject> result = new ArrayList<JavaFileObject>();
        for (Map.Entry<String,List<JavaFileObject>> item : packages.entrySet())
            if (pkg.isEmpty() || item.getKey().equals(pkg) || item.getKey().startsWith(pkg + "."))
                result.addAll(item.getValue());
        return result;
    }
}
