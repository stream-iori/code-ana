package com.anatomist.core.javac;

import static org.junit.jupiter.api.Assertions.*;

import java.io.InputStream;
import java.security.MessageDigest;
import java.util.HexFormat;
import java.util.List;
import org.junit.jupiter.api.Test;

class JavacBridgeIdentityTest {
    @Test
    void workerFingerprintIncludesAllTargetBridgesInReleaseOrder() throws Exception {
        var digest = MessageDigest.getInstance("SHA-256");
        for (String file : List.of("javac-worker.jar", "javac-worker17.jar", "javac-worker25.jar")) {
            try (InputStream input = JavacBackend.class.getResourceAsStream("/META-INF/anatomist/" + file)) {
                assertNotNull(input, file);
                digest.update(input.readAllBytes());
            }
        }
        assertEquals(HexFormat.of().formatHex(digest.digest()), JavacBackend.workerFingerprint());
    }
}
