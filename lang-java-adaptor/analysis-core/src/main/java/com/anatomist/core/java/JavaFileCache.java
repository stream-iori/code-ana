package com.anatomist.core.java;

import java.nio.file.Path;
import java.util.*;
import java.util.function.Supplier;
import java.util.function.ToLongFunction;

/** One access order for decoded payloads and their derived views. Owned by the model thread. */
public final class JavaFileCache {
    private static final long LIMIT = 64L << 20;
    private final LinkedHashMap<Path, Entry> entries = new LinkedHashMap<>(32, .75f, true);
    private long bytes;
    private static final class Entry {
        final Map<Class<?>, Object> values = new HashMap<>();
        long weight;
    }

    public <T> T get(Path path, Class<T> kind, Supplier<T> loader, ToLongFunction<T> weight) {
        var previous = entries.get(path);
        if (previous != null && previous.values.containsKey(kind))
            return kind.cast(previous.values.get(kind));
        // Derived views may recursively load a different part of this file.
        T value = loader.get();
        long size = weight.applyAsLong(value);
        if (size < 0 || size > LIMIT) return value;
        var entry = entries.computeIfAbsent(path, ignored -> new Entry());
        if (entry.weight + size > LIMIT) return value;
        entry.values.put(kind, value);
        entry.weight += size;
        bytes += size;
        while (entries.size() > 32 || bytes > LIMIT)
            bytes -= entries.pollFirstEntry().getValue().weight;
        return value;
    }

    public void clear() {
        entries.clear();
        bytes = 0;
    }
}
