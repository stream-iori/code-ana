package engine

import "unicode/utf8"

// Compiler locations are byte offsets in the original UTF-8 source.
type SourcePoint struct{ Byte uint64 }
type SourceSpan struct{ Start, End SourcePoint }

type sourceIndex struct {
	text      string
	execution *Execution
}

func (s sourceIndex) span(start, end int) (SourceSpan, error) {
	if err := s.execution.Check(); err != nil {
		return SourceSpan{}, err
	}
	if start < 0 || end < start || end > len(s.text) ||
		(start < len(s.text) && !utf8.RuneStart(s.text[start])) ||
		(end < len(s.text) && !utf8.RuneStart(s.text[end])) {
		return SourceSpan{}, invalid("source range is not on UTF-8 boundaries")
	}
	return SourceSpan{SourcePoint{uint64(start)}, SourcePoint{uint64(end)}}, nil
}
