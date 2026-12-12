package com.anatomist.extract;

import static com.anatomist.extract.JavaModeledCallRecovery.Match.*;
import static org.junit.jupiter.api.Assertions.*;

import com.anatomist.core.SourceScope;
import com.anatomist.core.asmsolver.InMemoryClassFileSource;
import com.anatomist.core.asmsolver.JavaBinaryRepository;
import com.anatomist.core.java.JavaAnalysisContext;
import com.anatomist.core.java.JavaModel;
import com.anatomist.core.java.JavaNode;
import com.anatomist.core.java.JavaProcessingState;
import com.anatomist.core.java.JavaType;
import com.anatomist.core.java.JavaTypes;
import com.anatomist.core.java.JavaUnit;
import java.io.IOException;
import java.nio.file.Path;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.Set;
import java.util.function.IntConsumer;
import org.junit.jupiter.api.Test;

class ModeledPolyArgumentTest {
    @Test
    void lambdaUsesTheTargetArityAndRejectsNonFunctionalTypes() throws IOException {
        var body = new JavaNode(1, "ASSIGNMENT", 5, 10, Map.of());
        var parameter = new JavaNode(2, "VARIABLE", 0, 1, Map.of());
        var lambda = new JavaNode(3, "LAMBDA_EXPRESSION", 0, 10,
                Map.of("getParameters", List.of(parameter), "getBody", body));
        var zeroArg = new JavaNode(4, "LAMBDA_EXPRESSION", 0, 10,
                Map.of("getParameters", List.of(), "getBody", body));
        var writtenType = new JavaNode(5, "PRIMITIVE_TYPE", 0, 3, Map.of());
        var typedParam = new JavaNode(6, "VARIABLE", 0, 5, Map.of("getType", writtenType));
        var explicitlyTyped = new JavaNode(7, "LAMBDA_EXPRESSION", 0, 10,
                Map.of("getParameters", List.of(typedParam), "getBody", body));
        var unit = new JavaUnit(Path.of("Fixture.java"), lambda, JavaProcessingState.NONE,
                Map.of(), JavaTypes.EMPTY, false, List.of(), "");
        var context = new JavaAnalysisContext("fixture", SourceScope.MAIN,
                List.of(unit), Set.of(), List.of(), "");
        var classfiles = new InMemoryClassFileSource(Map.of(
                IntConsumer.class.getName(), classBytes(IntConsumer.class),
                String.class.getName(), classBytes(String.class)));
        try (var model = new JavaModel(context);
                var binaries = new JavaBinaryRepository(classfiles, 1L << 20)) {
            var recovery = new JavaModeledCallRecovery(model, unit, binaries);
            var target = ModeledTypeOps.namedType(IntConsumer.class.getName());
            var types = recovery.modeledTypeOps;
            var argument = recovery.expression(lambda);
            assertEquals(YES, types.assignable(argument, target, 0));
            assertEquals(NO, types.assignable(recovery.expression(zeroArg), target, 0));
            assertEquals(UNKNOWN, types.assignable(recovery.expression(explicitlyTyped), target, 0));
            assertEquals(NO, types.assignable(argument, ModeledTypeOps.scalarType(JavaType.Kind.INT), 0));
            assertEquals(NO, types.assignable(argument, ModeledTypeOps.namedType("java.lang.String"), 0));
            assertEquals(UNKNOWN, types.assignable(argument, ModeledTypeOps.namedType("fixture.Missing"), 0));
        }
    }

    @Test
    void formalLookupTraversesCyclicOwnersOnceAndStillFindsAReachableFormal() {
        var graph = new JavaTypes(List.of(
                new JavaType(JavaType.Kind.DECLARED, "First", "First", 1, List.of(),
                        List.of(), -1, -1, List.of(), -1, List.of()),
                new JavaType(JavaType.Kind.DECLARED, "Second", "Second", 0, List.of(2),
                        List.of(), -1, -1, List.of(), -1, List.of()),
                new JavaType(JavaType.Kind.TYPEVAR, "T", "", -1, List.of(),
                        List.of(), -1, -1, List.of(), -1, List.of()),
                new JavaType(JavaType.Kind.TYPEVAR, "U", "", -1, List.of(),
                        List.of(), -1, -1, List.of(), -1, List.of())));
        var context = new JavaAnalysisContext("fixture", SourceScope.MAIN,
                List.of(), Set.of(), List.of(), "");
        try (var model = new JavaModel(context)) {
            var inference = new JavaModeledCallRecovery(model, null).modeledInference;
            var type = new JavaModeledCallRecovery.Use(graph, 0);
            assertFalse(inference.containsFormal(type,
                    List.of(new JavaModeledCallRecovery.Formal(graph, 3)), 0));
            assertTrue(inference.containsFormal(type,
                    List.of(new JavaModeledCallRecovery.Formal(graph, 2)), 0));
        }
    }

    @Test
    void arrayComponentsAndWildcardBoundsUseStructuralMatching() {
        var context = new JavaAnalysisContext("fixture", SourceScope.MAIN,
                List.of(), Set.of(), List.of(), "");
        try (var model = new JavaModel(context)) {
            var types = new JavaModeledCallRecovery(model, null).modeledTypeOps;
            var strings = withComponent(JavaType.Kind.ARRAY, "java.lang.String", -1, 0);
            var objects = withComponent(JavaType.Kind.ARRAY, "java.lang.Object", -1, 0);
            assertEquals(YES, types.assignable(strings, objects, 0));
            var lowerBound = withComponent(JavaType.Kind.WILDCARD, "java.lang.String", 0, -1);
            assertEquals(YES, types.same(lowerBound, lowerBound, 0));
            assertEquals(NO, types.contained(strings, objects, 0));
        }
    }

    @Test
    void typeComparisonStopsAtTheSharedBudget() {
        var context = new JavaAnalysisContext("fixture", SourceScope.MAIN,
                List.of(), Set.of(), List.of(), "");
        try (var model = new JavaModel(context)) {
            var remaining = new java.util.concurrent.atomic.AtomicInteger(1);
            var types = new ModeledTypeOps(model, null, () -> remaining.getAndDecrement() > 0,
                    (argument, parameter, depth) -> Optional.empty(),
                    (declaration, receiver, depth) -> fail("primitive has no owner bindings"));
            var integer = ModeledTypeOps.scalarType(JavaType.Kind.INT);
            var wider = ModeledTypeOps.scalarType(JavaType.Kind.LONG);
            assertEquals(YES, types.assignable(integer, wider, 0));
            assertEquals(UNKNOWN, types.assignable(integer, wider, 0));
        }
    }

    @Test
    void binaryParentCacheEvictsOldEntriesAndKeepsRecentEvidence() {
        var context = new JavaAnalysisContext("fixture", SourceScope.MAIN,
                List.of(), Set.of(), List.of(), "");
        try (var model = new JavaModel(context)) {
            var recovery = new JavaModeledCallRecovery(model, null);
            var candidates = recovery.modeledCandidates;
            for (int i = 0; i <= 4096; i++) {
                assertFalse(candidates.binaryHasSourceParent("fixture.Parent" + i));
            }
            while (recovery.state.tryConsumeStep()) {
                // Exhaust work so an uncached parent lookup returns the conservative answer.
            }
            assertFalse(candidates.binaryHasSourceParent("fixture.Parent1"));
            assertTrue(candidates.binaryHasSourceParent("fixture.Parent0"));
        }
    }

    @Test
    void nestedInferenceRestoresExpectedTypeAndCacheEvenOnFailure() {
        var context = new JavaAnalysisContext("fixture", SourceScope.MAIN, List.of(), Set.of(), List.of(), "");
        try (var model = new JavaModel(context)) {
            var recovery = new JavaModeledCallRecovery(model, null);
            var base = recovery.state.resultCache();
            var first = ModeledTypeOps.namedType("java.lang.String");
            var second = ModeledTypeOps.namedType("java.lang.Integer");
            try (var outer = recovery.state.expect(1, first)) {
                var outerCache = recovery.state.resultCache();
                assertNotSame(base, outerCache);
                assertThrows(IllegalStateException.class, () -> {
                    try (var inner = recovery.state.expect(1, second)) {
                        assertSame(second, recovery.state.expectedOverride(1));
                        assertNotSame(outerCache, recovery.state.resultCache());
                        throw new IllegalStateException();
                    }
                });
                assertSame(first, recovery.state.expectedOverride(1));
                assertSame(outerCache, recovery.state.resultCache());
            }
            assertNull(recovery.state.expectedOverride(1));
            assertSame(base, recovery.state.resultCache());
        }
    }

    private static JavaModeledCallRecovery.Use withComponent(
            JavaType.Kind kind, String elementName, int lowerBound, int component) {
        var element = ModeledTypeOps.namedType(elementName).type();
        var compound = new JavaType(kind, "", "", -1, List.of(), List.of(), lowerBound, component,
                List.of(), -1, List.of());
        return new JavaModeledCallRecovery.Use(new JavaTypes(List.of(element, compound)), 1);
    }

    private static byte[] classBytes(Class<?> type) throws IOException {
        try (var input = type.getResourceAsStream("/" + type.getName().replace('.', '/') + ".class")) {
            assertNotNull(input, type.getName());
            return input.readAllBytes();
        }
    }
}
