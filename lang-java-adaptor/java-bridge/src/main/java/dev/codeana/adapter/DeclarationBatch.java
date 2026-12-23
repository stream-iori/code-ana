package dev.codeana.adapter;

import com.anatomist.core.javac.JavacToolchain;
import com.anatomist.core.process.ProcessRunner;
import dev.codeana.common.Json;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.time.Duration;
import java.util.*;

/** Independent parse-only transport. No project capture, model, cache or graph archive. */
public final class DeclarationBatch {
    private DeclarationBatch() {}

    public static void run(Map<String, Object> input, Path output) throws Exception {
        if (Json.number(input, "version") != AnalysisSession.REQUEST_VERSION)
            throw new IOException("ABI_REQUEST_VERSION");
        int release = Math.toIntExact(Json.number(input, "release"));
        if (!JavacToolchain.supportsRelease(release)) throw new IOException("JAVA_TARGET");
        var command = JavacToolchain.bridgeCommand(Path.of(Json.string(input, "java_home")),
                release, 256, Json.string(input, "bridge"), "com.anatomist.worker.DeclarationParser");
        var files = Json.list(input.get("files"));
        if (files.isEmpty() || files.size() > 128) throw new IOException("declaration file limit");
        var spec = new ProcessRunner.Spec(command, output.getParent(),
                Duration.ofMillis(Json.number(input, "timeout_ms")));
        var result = ProcessRunner.run(spec, stream -> {
            var out = new DataOutputStream(new BufferedOutputStream(stream));
            out.writeInt(JavacToolchain.batchVersion());
            out.writeInt(files.size());
            for (Object item : files) {
                var source = Json.map(item);
                byte[] text = Json.string(source, "text").getBytes(StandardCharsets.UTF_8);
                out.writeInt(Math.toIntExact(Json.number(source, "id")));
                out.writeInt(text.length);
                out.write(text);
            }
            out.flush();
        }, stream -> {
            try (var out = Files.newOutputStream(output, StandardOpenOption.CREATE_NEW)) {
                byte[] buf = new byte[65536];
                long bytes = 0;
                for (int n; (n = stream.read(buf)) != -1; ) {
                    if ((bytes += n) > Json.MAX_BYTES) throw new IOException("declaration result limit");
                    out.write(buf, 0, n);
                }
                return ProcessRunner.Read.complete(bytes);
            }
        });
        result.requireValue();
        if (result.exitCode() != 0)
            throw new IOException(ProcessRunner.exitMessage(result, "parse declarations"));
    }
}
