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
