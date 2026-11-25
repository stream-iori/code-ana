package com.anatomist.core.javac;

import com.anatomist.core.IndexTimings;

import java.io.IOException;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ExecutorCompletionService;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/** Owns compiler lanes and joins all work before releasing its processes. */
final class JavacWorkerPool implements AutoCloseable {
    record Completion(int lane, long exchangeNanos) {}

    final List<JavacWorkerSession> workers = new ArrayList<>();
    private final ExecutorService executor = Executors.newVirtualThreadPerTaskExecutor();
    private final ExecutorCompletionService<Completion> completed =
            new ExecutorCompletionService<>(executor);
    private final IndexTimings timings;
    private boolean closed;

    JavacWorkerPool(
            List<String> command, Path root, Duration timeout, int threads, IndexTimings timings) {
        this.timings = timings;
        for (int i = 0; i < threads; i++)
            workers.add(new JavacWorkerSession(command, root, timeout));
    }

    void submit(int lane, Callable<Void> compile) {
        completed.submit(
                () -> {
                    long started = System.nanoTime();
                    compile.call();
                    return new Completion(lane, System.nanoTime() - started);
                });
    }

    void compile(int lane, JavacAnalysisAttempt attempt) throws IOException {
        if (!attempt.cached())
            attempt.received(workers.get(lane).executeBatch(List.of(attempt.request())).getFirst());
    }

    Completion next() throws IOException {
        long started = System.nanoTime();
        try {
            return completed.take().get();
        } catch (InterruptedException failure) {
            Thread.currentThread().interrupt();
            throw new IOException("javac worker wait interrupted", failure);
        } catch (ExecutionException failure) {
            if (failure.getCause() instanceof IOException io) throw io;
            if (failure.getCause() instanceof RuntimeException runtime) throw runtime;
            if (failure.getCause() instanceof Error error) throw error;
            throw new IOException("javac worker failed", failure.getCause());
        } finally {
            if (timings != null) timings.stop("javac_worker_wait", started);
        }
    }

    @Override
    public void close() {
        if (closed) return;
        closed = true;
        Throwable failure = null;
        executor.shutdownNow();
        for (var worker : workers)
            try {
                worker.close();
            } catch (Throwable error) {
                if (failure == null) failure = error;
                else failure.addSuppressed(error);
            }
        executor.close();
        if (failure != null)
            throw new IllegalStateException("failed to close javac workers", failure);
    }
}
