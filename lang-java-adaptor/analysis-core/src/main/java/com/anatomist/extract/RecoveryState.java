package com.anatomist.extract;

import static com.anatomist.extract.JavaModeledCallRecovery.*;

import com.anatomist.core.asmsolver.JavaBinaryRepository;
import com.anatomist.core.java.*;

import java.util.*;

/** One unit's memoized results and provisional inference scopes. */
final class RecoveryState {
    final JavaModel model;
    final JavaUnit unit;
    final JavaBinaryRepository binaries;

    RecoveryState(JavaModel model, JavaUnit unit, JavaBinaryRepository binaries) {
        this.model = model;
        this.unit = unit;
        this.binaries = binaries;
    }

    final Map<Integer, Result> results = new HashMap<>();
    private final Deque<Map<Integer, Result>> provisionalResults = new ArrayDeque<>();
    final Set<Integer> active = new HashSet<>();
    private static final int MAX_STEPS = 100_000;
    private int remainingSteps = MAX_STEPS;
    final Map<Use, JavaNode> polyNodes = new IdentityHashMap<>();
    private final Map<Integer, Use> expectedOverrides = new HashMap<>();
    final Set<Integer> probingReferences = new HashSet<>();

    void resetBudget() {
        remainingSteps = MAX_STEPS;
    }

    boolean tryConsumeStep() {
        if (remainingSteps == 0) return false;
        remainingSteps--;
        return true;
    }

    interface InferenceScope extends AutoCloseable {
        @Override
        void close();
    }

    Use expectedOverride(int site) {
        return expectedOverrides.get(site);
    }

    boolean probingCandidate() {
        return !provisionalResults.isEmpty();
    }

    InferenceScope provisionalScope() {
        provisionalResults.push(new HashMap<>());
        return provisionalResults::pop;
    }

    InferenceScope expect(int site, Use parameter) {
        Use previous = expectedOverrides.put(site, parameter);
        var cache = provisionalScope();
        return () -> {
            cache.close();
            if (previous == null) expectedOverrides.remove(site);
            else expectedOverrides.put(site, previous);
        };
    }

    Map<Integer, Result> resultCache() {
        return provisionalResults.isEmpty() ? results : provisionalResults.peek();
    }
}
