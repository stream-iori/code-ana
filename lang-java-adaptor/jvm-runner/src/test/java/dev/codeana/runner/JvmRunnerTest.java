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
    void rejectsLegacyProtocolWithCurrentFailureReceipt(@TempDir Path directory) throws Exception {
        Path request = directory.resolve("request.json");
        Path result = directory.resolve("result.json");
        var limits = Json.object(
                "max_work", 10_000L,
                "max_nodes", 1_000L,
                "max_payload_bytes", 1_000_000L,
                "max_depth", 32);
        Json.writeTo(request, Json.object(
                "version", AnalysisSession.REQUEST_VERSION - 1,
                "target_java", 25,
                "scratch", directory.toString(),
                "analysis_grant", Json.object("id", "fixture/java/worker", "language", "java", "limits", limits),
                "analysis_usage", Json.object("work", 7L, "nodes", 2L, "payload_bytes", 9L, "max_depth", 0),
                "deadline_ms", 0L), 1L << 20);

        var failure = assertThrows(IllegalArgumentException.class,
                () -> JvmRunner.main(new String[] {request.toString(), result.toString()}));
        assertEquals("ABI_REQUEST_VERSION", failure.getMessage());
        var receipt = Json.map(Json.parse(Files.readAllBytes(result)));
        assertEquals(AnalysisSession.REQUEST_VERSION, Json.number(receipt, "version"));
        assertEquals(true, receipt.get("usage_known"));
        assertTrue(Json.string(receipt, "error").contains(failure.getMessage()));
        var usage = Json.map(Json.map(receipt.get("analysis_usage")).get("usage"));
        assertEquals(7L, Json.number(usage, "work"));
        assertFalse(Files.exists(directory.resolve("graph.rows")));
    }
}
