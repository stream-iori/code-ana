package dev.codeana.runner;

import static org.junit.jupiter.api.Assertions.*;

import dev.codeana.adapter.AnalysisSession;
import dev.codeana.common.Json;
import java.nio.file.Files;
import java.nio.file.Path;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

class JvmRunnerTest {
    @Test
    void parsesIndependentBlobsWithoutResolvingMissingTypes(@TempDir Path directory) throws Exception {
        Path request = directory.resolve("request.json");
        Path result = directory.resolve("result.bin");
        Path bridge = directory.resolve("compiler-bridge25.jar");
        try (var stream = JvmRunner.class.getResourceAsStream("/META-INF/anatomist/javac-worker25.jar")) {
            assertNotNull(stream);
            Files.copy(stream, bridge);
        }
        var files = java.util.List.of(
                Json.object("id", 17, "text", "class Bad { void f( }"),
                Json.object("id", 31, "text", "package p; class A { Missing x, y; A() {} }"));
        Json.writeTo(request, Json.object(
                "operation", "declarations", "version", AnalysisSession.REQUEST_VERSION,
                "release", 25, "java_home", System.getProperty("java.home"),
                "bridge", bridge.toString(), "timeout_ms", 15000, "files", files), 1L << 20);
        JvmRunner.main(new String[] {request.toString(), result.toString()});
        try (var input = new java.io.DataInputStream(Files.newInputStream(result))) {
            assertEquals(17, input.readInt());
            assertEquals(-1, input.readInt());
            assertEquals(31, input.readInt());
            assertEquals(4, input.readInt());
        }
        assertFalse(Files.exists(directory.resolve("graph.rows")));
        assertFalse(Files.exists(directory.resolve("A.class")));
    }

    @Test
    void rejectsLegacyProtocolWithCurrentFailure(@TempDir Path directory) throws Exception {
        Path request = directory.resolve("request.json");
        Path result = directory.resolve("result.json");
        Json.writeTo(request, Json.object(
                "version", AnalysisSession.REQUEST_VERSION - 1,
                "target_java", 25,
                "scratch", directory.toString(),
                "deadline_ms", 0L), 1L << 20);

        var failure = assertThrows(IllegalArgumentException.class,
                () -> JvmRunner.main(new String[] {request.toString(), result.toString()}));
        assertEquals("ABI_REQUEST_VERSION", failure.getMessage());
        var receipt = Json.map(Json.parse(Files.readAllBytes(result)));
        assertEquals(AnalysisSession.REQUEST_VERSION, Json.number(receipt, "version"));
        assertTrue(Json.string(receipt, "error").contains(failure.getMessage()));
        assertFalse(Files.exists(directory.resolve("graph.rows")));
    }
}
