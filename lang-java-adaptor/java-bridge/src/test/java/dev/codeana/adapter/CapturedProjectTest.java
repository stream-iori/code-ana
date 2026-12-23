package dev.codeana.adapter;

import static org.junit.jupiter.api.Assertions.*;

import dev.codeana.common.Json;

import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

import java.nio.file.*;
import java.util.*;

class CapturedProjectTest {
    @TempDir Path temporary;

    private Map<String, Object> request(String root) throws Exception {
        Path input = temporary.resolve("A.java");
        Files.writeString(input, "class A {}");
        Map<String, Object> source =
                Json.object(
                        "path",
                        "module/src/main/java/A.java",
                        "input",
                        input.toString(),
                        "hash",
                        Json.sha(input),
                        "module",
                        "module",
                        "world",
                        "main",
                        "scope",
                        "MAIN",
                        "publish",
                        true);
        return Json.object(
                "scratch",
                Files.createTempDirectory(temporary, "capture-").toString(),
                "contexts",
                List.of(
                        Json.object(
                                "context",
                                "module@MAIN",
                                "module",
                                "module",
                                "world",
                                "main",
                                "scope",
                                "MAIN",
                                "digest",
                                "test",
                                "sources",
                                List.of(source),
                                "resources",
                                List.of(),
                                "classpath",
                                List.of(),
                                "dependency_modules",
                                List.of(),
                                "source_roots",
                                List.of(root))));
    }

    @Test
    void actualRootsPreserveSealedFilePlan() throws Exception {
        var project = new CapturedProject(request("module/src/main/java"));
        assertEquals(1, project.roots().size());
        assertTrue(Files.isDirectory(project.roots().getFirst().path()));
        assertEquals(
                project.roots().getFirst().path(),
                project.moduleInputs().modules().getFirst().mainRoots().getFirst());
        assertEquals(1, project.sourcePlan(Set.of("main")).visibleFiles().size());
        Files.writeString(
                project.roots().getFirst().path().resolve("Hidden.java"), "class Hidden {}");
        assertEquals(1, project.sourcePlan(Set.of("main")).visibleFiles().size());
    }

    @Test
    void dependencyModesSeparateSignatureIdentityWithoutChangingTopologyAvailability()
            throws Exception {
        Set<String> fingerprints = new HashSet<>();
        for (String mode : List.of("resolved", "source_only_requested", "source_only_fallback")) {
            var req = request("module/src/main/java");
            req.put("dependency_mode", mode);
            if (mode.equals("source_only_fallback"))
                req.put(
                        "dependency_failures",
                        java.util.List.of(Json.object("scope","MAIN",
                                "module",
                                "module",
                                "pom",
                                "module/pom.xml",
                                "coordinate",
                                "fixture:missing:1",
                                "reason",
                                "offline",
                                "round",
                                0)));
            var project = new CapturedProject(req);
            assertTrue(
                    project.moduleInputs().resolvedClasspath(),
                    "captured module topology remains usable");
            fingerprints.add(project.moduleInputs().fingerprint());
        }
        assertEquals(3, fingerprints.size());
    }

    @Test
    void compilerErrorsMustBelongToCapturedSources() throws Exception {
        var project = new CapturedProject(request("module/src/main/java"));
        Path captured = project.sourcePlan(Set.of("main")).visibleFiles().getFirst();
        project.verifyDiagnostics(
                List.of(
                        new com.anatomist.core.java.JavaDiagnostic(
                                captured, "ERROR", "fixture", 1, 1, "captured")));
        var outside =
                new com.anatomist.core.java.JavaDiagnostic(
                        temporary.resolve("Other.java"), "ERROR", "fixture", 1, 1, "uncaptured");
        assertThrows(NullPointerException.class, () -> project.verifyDiagnostics(List.of(outside)));
        project.verifyDiagnostics(
                List.of(
                        new com.anatomist.core.java.JavaDiagnostic(
                                temporary.resolve("Other.java"),
                                "INFO",
                                "fixture",
                                1,
                                1,
                                "informational")));
    }

    @Test
    void escapedAndIncorrectRootsAreRejected() throws Exception {
        assertThrows(
                IllegalArgumentException.class, () -> new CapturedProject(request("../escape")));
        assertThrows(
                IllegalArgumentException.class,
                () -> new CapturedProject(request("module/src/test/java")));
    }
}
