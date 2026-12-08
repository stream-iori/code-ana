package engine

import (
	"encoding/json"
	"errors"
	"fmt"
	"golang.org/x/sys/unix"
	"os"
	"time"
)

// These measurements are private to the worker and do not affect the ABI result.
type analysisTimings struct {
	metrics map[string]any
	points  []timingCheckpoint
}

type timingCheckpoint struct {
	Name   string `json:"name"`
	Time   int64  `json:"monotonic_ns"`
	Counts [2]int `json:"counts"`
}

func newAnalysisTimings() *analysisTimings {
	if _, enabled := os.LookupEnv("CODEANA_PERFORMANCE_TIMINGS_DIR"); enabled {
		return &analysisTimings{metrics: make(map[string]any, 4)}
	}
	return nil
}

func (t *analysisTimings) start() time.Time {
	if t != nil {
		return time.Now()
	}
	return time.Time{}
}

func (t *analysisTimings) finish(phase string, started time.Time) {
	if t != nil {
		t.metrics[phase] = time.Since(started).Nanoseconds()
	}
}

func (t *analysisTimings) checkpoint(name string, counts [2]int) {
	if t != nil {
		var now unix.Timespec
		if unix.ClockGettime(unix.CLOCK_MONOTONIC, &now) == nil {
			t.points = append(t.points, timingCheckpoint{Name: name, Time: now.Nano(), Counts: counts})
		}
	}
}

func (t *analysisTimings) save(scratch string) {
	if t != nil {
		if err := t.write(scratch); err != nil {
			fmt.Fprintln(os.Stderr, "CODEANA_TYPESCRIPT_TIMINGS_WRITE_FAILED")
		}
	}
}

func (t *analysisTimings) write(scratch string) error {
	root, err := os.OpenRoot(scratch)
	if err != nil {
		return err
	}
	defer root.Close()
	file, err := root.OpenFile("typescript-timings.json", os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
	if err != nil {
		return err
	}
	t.metrics["checkpoints"] = t.points
	return errors.Join(json.NewEncoder(file).Encode(t.metrics), file.Close())
}
