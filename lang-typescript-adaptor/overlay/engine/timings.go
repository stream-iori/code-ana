package engine

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"time"
)

// These measurements are private to the worker and do not affect the ABI result.
type analysisTimings map[string]int64

func newAnalysisTimings() analysisTimings {
	if _, enabled := os.LookupEnv("CODEANA_PERFORMANCE_TIMINGS_DIR"); enabled {
		return make(analysisTimings, 3)
	}
	return nil
}

func (t analysisTimings) start() time.Time {
	if t != nil {
		return time.Now()
	}
	return time.Time{}
}

func (t analysisTimings) finish(phase string, started time.Time) {
	if t != nil {
		t[phase] = time.Since(started).Nanoseconds()
	}
}

func (t analysisTimings) save(scratch string) {
	if t != nil {
		if err := t.write(scratch); err != nil {
			fmt.Fprintln(os.Stderr, "CODEANA_TYPESCRIPT_TIMINGS_WRITE_FAILED")
		}
	}
}

func (t analysisTimings) write(scratch string) error {
	root, err := os.OpenRoot(scratch)
	if err != nil {
		return err
	}
	defer root.Close()
	file, err := root.OpenFile("typescript-timings.json", os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
	if err != nil {
		return err
	}
	return errors.Join(json.NewEncoder(file).Encode(t), file.Close())
}
