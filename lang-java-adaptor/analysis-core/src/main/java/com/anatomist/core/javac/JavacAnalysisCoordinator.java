package com.anatomist.core.javac;

import com.anatomist.core.IndexTimings;
import java.io.IOException;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/** Compilers work by lane. Only the caller consumes models and advances prerequisites. */
final class JavacAnalysisCoordinator {
    interface Analysis {
        boolean restore(JavacAnalysisPlanner.Task task) throws IOException;

        boolean canAdmit(JavacAnalysisPlanner.Task task);
        default long admissionWeight(JavacAnalysisPlanner.Task task) throws IOException { return 0; }

        Attempt prepare(JavacAnalysisPlanner.Task task, int lane, boolean fullSource)
                throws IOException;
    }

    interface Attempt extends AutoCloseable {
        void compile() throws IOException;

        boolean consume() throws IOException;

        @Override
        void close() throws IOException;
    }

    static final long CAPACITY = 1L << 20;
    private record Running(JavacAnalysisPlanner.Task task, Attempt attempt, boolean fullSource) {}

    private JavacAnalysisCoordinator() {}

    static void run(
            JavacAnalysisPlanner planner,
            JavacWorkerPool workers,
            Analysis analysis,
            IndexTimings timings)
            throws IOException {
        var lanes = new Running[workers.workers.size()];
        Map<Long, Long> readySince = new HashMap<>();
        int running = 0;
        Map<Long,Long> weights = new HashMap<>();
        long admitted = 0;
        try {
            while (!planner.finished()) {
                JavacCancellation.check();
                var ready = new ArrayList<>(restoreReady(planner, analysis));
                if (timings != null) {
                    long now = timings.start();
                    for (var task : ready) readySince.putIfAbsent(task.id(), now);
                }
                for (var task : ready)
                    if (!weights.containsKey(task.id()))
                        weights.put(task.id(), analysis.admissionWeight(task));
                for (int lane = 0; lane < lanes.length && !ready.isEmpty(); lane++) {
                    if (lanes[lane] != null) continue;
                    // As in serial analysis, a lone task may use the source path when
                    // its complete signature set cannot fit in the catalogue.
                    long free = CAPACITY - admitted;
                    var task = running == 0
                            ? ready.getFirst()
                            : ready.stream().filter(t -> weights.get(t.id()) <= free).filter(analysis::canAdmit).findFirst().orElse(null);
                    if (task == null) break;
                    ready.remove(task);
                    admitted += weights.get(task.id());
                    if (timings != null)
                        timings.stop(lanePhase(lane, "ready_wait"), readySince.remove(task.id()));
                    planner.started(task);
                    submit(lanes, lane, task, false, workers, analysis);
                    running++;
                }
                if (planner.finished()) return;
                if (running == 0) throw new IllegalStateException("javac planner has no ready tasks");

                var finished = workers.next();
                int lane = finished.lane();
                var current = lanes[lane];
                if (timings != null)
                    timings.addNanos(lanePhase(lane, "compiler_exchange"), finished.exchangeNanos());
                JavacCancellation.check();
                long consuming = timings == null ? 0 : timings.start();
                boolean accepted;
                try (var attempt = current.attempt()) {
                    accepted = attempt.consume();
                } finally {
                    lanes[lane] = null;
                    if (timings != null) timings.stop(lanePhase(lane, "model_consume"), consuming);
                }
                if (accepted) {
                    planner.completed(current.task());
                    admitted -= weights.remove(current.task().id());
                    running--;
                } else {
                    if (current.fullSource())
                        throw new IllegalStateException("source fallback still conflicts");
                    submit(lanes, lane, current.task(), true, workers, analysis);
                }
            }
        } catch (IOException | RuntimeException | Error failure) {
            // Stop and join compiler work before closing any in-flight input leases.
            try {
                workers.close();
            } catch (Throwable cleanup) {
                failure.addSuppressed(cleanup);
            }
            for (var current : lanes) {
                if (current == null) continue;
                try {
                    current.attempt().close();
                } catch (Throwable cleanup) {
                    failure.addSuppressed(cleanup);
                }
            }
            throw failure;
        }
    }

    private static List<JavacAnalysisPlanner.Task> restoreReady(
            JavacAnalysisPlanner planner, Analysis analysis) throws IOException {
        while (true) {
            var ready = planner.ready();
            boolean restored = false;
            for (var task : ready) {
                JavacCancellation.check();
                if (analysis.restore(task)) {
                    planner.completed(task);
                    restored = true;
                }
            }
            if (!restored) return ready;
        }
    }

    private static void submit(
            Running[] lanes,
            int lane,
            JavacAnalysisPlanner.Task task,
            boolean fullSource,
            JavacWorkerPool workers,
            Analysis analysis)
            throws IOException {
        var attempt = analysis.prepare(task, lane, fullSource);
        lanes[lane] = new Running(task, attempt, fullSource);
        workers.submit(
                lane,
                () -> {
                    attempt.compile();
                    return null;
                });
    }

    private static String lanePhase(int lane, String phase) {
        return "javac_lane_" + lane + "." + phase;
    }
}
