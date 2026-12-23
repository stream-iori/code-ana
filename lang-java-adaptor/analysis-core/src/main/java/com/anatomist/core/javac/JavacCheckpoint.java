package com.anatomist.core.javac;

import com.anatomist.core.AnalysisContext;
import com.anatomist.core.ContentHash;
import com.anatomist.core.java.JavaUnit;
import java.io.*;
import java.nio.file.*;
import java.util.HexFormat;
import java.util.function.Consumer;

/** Exchanges detached compiler results with the daemon's checkpoint store. */
final class JavacCheckpoint {
    private static final int MAGIC = 0x4a435031;
    private final Path spool;
    private final Path root;

    JavacCheckpoint(Path spool, Path root) {
        this.spool = spool;
        this.root = root;
    }

    String identity(JavacSignaturePlan.Input input, boolean fullSource) throws IOException {
        var bytes = new ByteArrayOutputStream();
        try (var key = new DataOutputStream(bytes)) {
            key.writeInt(MAGIC);
            key.writeUTF(input.context().module());
            key.writeUTF(input.context().scope().name());
            key.writeBoolean(fullSource);
            key.writeInt(input.context().sources().size());
            for (Path source : input.context().sources()) key.writeUTF(root.relativize(source).toString());
            key.writeInt(input.archivedModules());
            for (int i = 0; i < input.archivedModules(); i++) {
                JavacCancellation.check();
                key.writeUTF(ContentHash.sha256(input.classpath().get(i)));
            }
        }
        // The daemon already binds this key's namespace to the exact frozen inputs,
        // compiler/bridge identity, and baseline. The archive hashes bind derived signatures.
        return ContentHash.sha256(HexFormat.of().formatHex(bytes.toByteArray()));
    }

    boolean restore(String id, JavacAnalysisAttempt attempt) {
        Path archived = spool.resolve(id + ".restore");
        if (!Files.isRegularFile(archived, LinkOption.NOFOLLOW_LINKS)) return false;
        attempt.replay(archived);
        return true;
    }

    void complete(String id, JavacAnalysisAttempt attempt) throws IOException {
        if (attempt.replay() != null) {
            Path hit = Files.createFile(spool.resolve(id + ".hit"));
            awaitDaemon(hit);
            return;
        }
        Path pending = Files.createTempFile(spool, ".batch-", ".tmp");
        try {
            try (var out = new DataOutputStream(new BufferedOutputStream(Files.newOutputStream(pending)));
                    var model = Files.newInputStream(attempt.request().result())) {
                out.writeInt(MAGIC);
                out.writeUTF(root.toString());
                byte[] block = new byte[65536];
                for (int read; (read = model.read(block)) >= 0; ) {
                    JavacCancellation.check();
                    out.write(block, 0, read);
                }
            }
            Path offered = Files.move(pending, spool.resolve(id + ".offer"), StandardCopyOption.ATOMIC_MOVE);
            awaitDaemon(offered);
        } finally {
            Files.deleteIfExists(pending);
        }
    }

    private static void awaitDaemon(Path signal) throws IOException {
        while (Files.exists(signal, LinkOption.NOFOLLOW_LINKS)) {
            JavacCancellation.check();
            try {
                Thread.sleep(10);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
                throw new InterruptedIOException("javac checkpoint interrupted");
            }
        }
    }

    static JavacProtocol.Result read(Path archive, Path root, Consumer<JavaUnit> consumer,
            JavacDeclarationCache.Lease declarations, long budget, AnalysisContext resources) throws IOException {
        try (var channel = java.nio.channels.FileChannel.open(archive);
                var in = new DataInputStream(java.nio.channels.Channels.newInputStream(channel))) {
            if (in.readInt() != MAGIC) throw new IOException("invalid javac checkpoint version");
            Path previous = Path.of(in.readUTF());
            if (!previous.isAbsolute() || !Path.of("anatomist-inputs").equals(previous.getFileName()))
                throw new IOException("invalid javac checkpoint source root");
            String prefix = previous + "/";
            return JavacProtocol.response(in, consumer, declarations, 0, true, budget, resources,
                    value -> value.replace(prefix, root + "/"),
                    channel.size() > JavacProtocol.SEGMENT_THRESHOLD ? archive : null, channel.position());
        }
    }
}
