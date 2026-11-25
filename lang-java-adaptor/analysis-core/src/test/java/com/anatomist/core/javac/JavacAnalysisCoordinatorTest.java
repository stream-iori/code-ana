package com.anatomist.core.javac;

import static org.junit.jupiter.api.Assertions.*;

import com.anatomist.core.IndexTimings;
import com.anatomist.core.SourceScope;
import java.io.IOException;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.BooleanSupplier;
import java.util.function.Predicate;
import org.junit.jupiter.api.Test;

class JavacAnalysisCoordinatorTest {
    @Test
    void dependentStartsWhileTheOtherLaneIsStillCompiling() throws IOException {
        var planner = new JavacAnalysisPlanner(List.of(context("a"), context("b"), context("c", "a")));
        var bStarted = new CountDownLatch(1);
        var cStarted = new CountDownLatch(1);
        var accepted = new ArrayList<String>();
        var timings = new IndexTimings();
        try (var workers = pool(timings)) {
            JavacAnalysisCoordinator.run(planner, workers, analysis(task -> false, (task, lane, full) -> {
                assertFalse(full);
                String module = task.context().module();
                Compile compile = switch (module) {
                    case "a" -> () -> await(bStarted);
                    case "b" -> () -> {
                        bStarted.countDown();
                        await(cStarted);
                    };
                    case "c" -> {
                        assertEquals(List.of("a"), accepted);
                        assertEquals(0, lane);
                        yield cStarted::countDown;
                    }
                    default -> throw new AssertionError(module);
                };
                return new Attempt(compile, () -> accepted.add(module), () -> {});
            }), timings);
        }
        assertEquals(Set.of("a", "b", "c"), Set.copyOf(accepted));
        assertEquals(3, accepted.size());
        assertTrue(timings.millis().containsKey("javac_lane_0.ready_wait"));
        assertTrue(timings.millis().containsKey("javac_lane_1.compiler_exchange"));
        assertTrue(timings.millis().containsKey("javac_lane_0.model_consume"));
    }

    @Test
    void restoresSignaturesAndRetainsTheLaneAcrossSourceRetry() throws IOException {
        var planner = new JavacAnalysisPlanner(List.of(context("a"), context("b", "a"), context("c", "b")));
        var attempts = new ArrayList<String>();
        try (var workers = pool(null)) {
            JavacAnalysisCoordinator.run(planner, workers, analysis(task -> task.context().module().equals("a"), (task, lane, full) -> {
                String module = task.context().module();
                attempts.add(module + ":" + lane + ":" + full);
                return new Attempt(() -> {}, () -> full || module.equals("c"), () -> {});
            }), null);
        }
        assertEquals(List.of("b:0:false", "b:0:true", "c:0:false"), attempts);
    }

    @Test
    void joinsFailedCompilationBeforeReleasingTheOtherLanesInputs() {
        var planner = new JavacAnalysisPlanner(List.of(context("a"), context("b")));
        var bStarted = new CountDownLatch(1);
        var bExited = new AtomicBoolean();
        var bReleased = new AtomicBoolean();
        try (var workers = pool(null)) {
            var failure = assertThrows(IOException.class, () -> JavacAnalysisCoordinator.run(
                    planner, workers, analysis(task -> false, (task, lane, full) -> {
                        if (task.context().module().equals("a")) {
                            return new Attempt(() -> {
                                await(bStarted);
                                throw new IOException("fixture compiler failed");
                            }, () -> fail("failed compilation cannot be consumed"), () -> {});
                        }
                        return new Attempt(() -> {
                            bStarted.countDown();
                            try {
                                await(new CountDownLatch(1));
                            } finally {
                                bExited.set(true);
                            }
                        }, () -> fail("cancelled compilation cannot be consumed"), () -> {
                            assertTrue(bExited.get());
                            bReleased.set(true);
                        });
                    }), null));
            assertEquals("fixture compiler failed", failure.getMessage());
            assertEquals(0, failure.getSuppressed().length);
        }
        assertTrue(bReleased.get());
    }

    private static JavacContexts.Context context(String module, String... dependencies) {
        return new JavacContexts.Context(module, SourceScope.MAIN, List.of(), Set.of(), Set.of(dependencies));
    }

    private static JavacWorkerPool pool(IndexTimings timings) {
        return new JavacWorkerPool(List.of("/unused-compiler"), Path.of("."), Duration.ofSeconds(5), 2, timings);
    }

    private static void await(CountDownLatch latch) throws IOException {
        try {
            if (!latch.await(5, TimeUnit.SECONDS)) throw new IOException("fixture compiler timed out");
        } catch (InterruptedException error) {
            Thread.currentThread().interrupt();
            throw new IOException("fixture compiler interrupted", error);
        }
    }

    private static JavacAnalysisCoordinator.Analysis analysis(
            Predicate<JavacAnalysisPlanner.Task> restore, Prepare prepare) {
        return new JavacAnalysisCoordinator.Analysis() {
            @Override
            public boolean restore(JavacAnalysisPlanner.Task task) {
                return restore.test(task);
            }

            @Override
            public boolean canAdmit(JavacAnalysisPlanner.Task task) {
                return true;
            }

            @Override
            public Attempt prepare(JavacAnalysisPlanner.Task task, int lane, boolean fullSource) {
                return prepare.apply(task, lane, fullSource);
            }
        };
    }

    @FunctionalInterface
    private interface Prepare {
        Attempt apply(JavacAnalysisPlanner.Task task, int lane, boolean fullSource);
    }

    @FunctionalInterface
    private interface Compile {
        void run() throws IOException;
    }

    private record Attempt(Compile compiler, BooleanSupplier accepted, Runnable release)
            implements JavacAnalysisCoordinator.Attempt {
        @Override
        public void compile() throws IOException {
            compiler.run();
        }

        @Override
        public boolean consume() {
            return accepted.getAsBoolean();
        }

        @Override
        public void close() {
            release.run();
        }
    }
}
