use crate::{DomainError, ErrorCode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceLineBreaks {
    Standard,
    EcmaScript,
    Lf,
}
impl SourceLineBreaks {
    pub fn for_language(language: &str) -> Self {
        match language {
            "javascript" | "typescript" => Self::EcmaScript,
            "go" => Self::Lf,
            _ => Self::Standard,
        }
    }

    pub fn checkpoint_key(self) -> &'static str {
        match self {
            Self::Standard => "utf16-standard-v1",
            Self::EcmaScript => "utf16-ecmascript-v1",
            Self::Lf => "utf16-lf-v1",
        }
    }
}

/// Sparse original-source checkpoints; resolving a position scans at most 256 scalars.
pub struct SourcePositions {
    points: Vec<(usize, u32, u32)>,
    line_breaks: SourceLineBreaks,
}
impl SourcePositions {
    const POINT_BYTES: usize = 16;

    pub fn new(
        source: &str,
        line_breaks: SourceLineBreaks,
        admit: &dyn Fn(u64, u64) -> Result<(), DomainError>,
    ) -> Result<Self, DomainError> {
        admit(1, ((source.len() / 256 + 2) as u64).saturating_mul(64))?;
        let mut points = vec![(0, 1, 1)];
        let (mut line, mut column) = (1u32, 1u32);
        for (n, (offset, ch)) in source.char_indices().enumerate() {
            admit(1, 0)?;
            if n > 0 && n % 256 == 0 {
                points.push((offset, line, column));
            }
            advance(source, offset, ch, line_breaks, &mut line, &mut column)?;
        }
        Ok(Self {
            points,
            line_breaks,
        })
    }

    pub fn checkpoint_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.points.len() * Self::POINT_BYTES);
        for &(offset, line, column) in &self.points {
            bytes.extend((offset as u64).to_le_bytes());
            bytes.extend(line.to_le_bytes());
            bytes.extend(column.to_le_bytes());
        }
        bytes
    }

    pub fn checkpoint_capacity(source_bytes: usize) -> usize {
        (source_bytes / 256 + 1).saturating_mul(Self::POINT_BYTES)
    }

    pub fn from_checkpoints(
        bytes: &[u8],
        source: &str,
        line_breaks: SourceLineBreaks,
    ) -> Option<Self> {
        if bytes.is_empty()
            || !bytes.len().is_multiple_of(Self::POINT_BYTES)
            || bytes.len() > Self::checkpoint_capacity(source.len())
        {
            return None;
        }
        let mut points = Vec::with_capacity(bytes.len() / Self::POINT_BYTES);
        for chunk in bytes.as_chunks::<{ Self::POINT_BYTES }>().0 {
            let offset = usize::try_from(u64::from_le_bytes(chunk[..8].try_into().ok()?)).ok()?;
            let line = u32::from_le_bytes(chunk[8..12].try_into().ok()?);
            let column = u32::from_le_bytes(chunk[12..].try_into().ok()?);
            if !source.is_char_boundary(offset) || line == 0 || column == 0 {
                return None;
            }
            if let Some(&(previous, left, right)) = points.last() {
                if offset <= previous || offset - previous > 1024 || (line, column) <= (left, right)
                {
                    return None;
                }
            } else if (offset, line, column) != (0, 1, 1) {
                return None;
            }
            points.push((offset, line, column));
        }
        if source.len() - points.last()?.0 > 1024 {
            return None;
        }
        Some(Self {
            points,
            line_breaks,
        })
    }
    pub fn position(
        &self,
        source: &str,
        offset: usize,
        admit: &dyn Fn(u64, u64) -> Result<(), DomainError>,
    ) -> Result<(u32, u32), DomainError> {
        if offset > source.len() || !source.is_char_boundary(offset) {
            return Err(invalid());
        }
        admit(self.points.len().checked_ilog2().unwrap_or(0) as u64 + 1, 0)?;
        let index = self.points.partition_point(|(byte, _, _)| *byte <= offset) - 1;
        let (begin, mut line, mut column) = self.points[index];
        for (at, ch) in source[begin..offset].char_indices() {
            admit(1, 0)?;
            advance(
                source,
                begin + at,
                ch,
                self.line_breaks,
                &mut line,
                &mut column,
            )?;
        }
        Ok((line, column))
    }

    pub fn offset(
        &self,
        source: &str,
        line: u32,
        column: u32,
        admit: &dyn Fn(u64, u64) -> Result<(), DomainError>,
    ) -> Result<usize, DomainError> {
        if line == 0 || column == 0 {
            return Err(DomainError::new(ErrorCode::SourceRangeInvalid, ""));
        }
        admit(self.points.len().checked_ilog2().unwrap_or(0) as u64 + 1, 0)?;
        let index = self
            .points
            .partition_point(|(_, l, c)| (*l, *c) <= (line, column))
            - 1;
        let (begin, mut current_line, mut current_column) = self.points[index];
        for (at, ch) in source[begin..].char_indices() {
            admit(1, 0)?;
            if (current_line, current_column) == (line, column) {
                return Ok(begin + at);
            }
            if (current_line, current_column) > (line, column) {
                return Err(DomainError::new(ErrorCode::SourceRangeColumn, ""));
            }
            advance(
                source,
                begin + at,
                ch,
                self.line_breaks,
                &mut current_line,
                &mut current_column,
            )?;
        }
        if (current_line, current_column) == (line, column) {
            return Ok(source.len());
        }
        Err(DomainError::new(
            if current_line < line {
                ErrorCode::SourceRangeLine
            } else {
                ErrorCode::SourceRangeColumn
            },
            "",
        ))
    }
}
fn invalid() -> DomainError {
    DomainError::new(ErrorCode::CommentSourceMapInvalid, "")
}
pub fn advance(
    source: &str,
    offset: usize,
    ch: char,
    line_breaks: SourceLineBreaks,
    line: &mut u32,
    column: &mut u32,
) -> Result<(), DomainError> {
    if ch == '\n'
        || line_breaks != SourceLineBreaks::Lf
            && ch == '\r'
            && source.as_bytes().get(offset + 1) != Some(&b'\n')
        || line_breaks == SourceLineBreaks::EcmaScript && matches!(ch, '\u{2028}' | '\u{2029}')
    {
        *line = line.checked_add(1).ok_or_else(invalid)?;
        *column = 1;
    } else {
        *column = column
            .checked_add(ch.len_utf16() as u32)
            .ok_or_else(invalid)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restored_checkpoints_match_utf16_and_reject_malformed_entries() {
        let source = format!("{}😀\r\nX\u{2028}Z", "a".repeat(256));
        let rules = SourceLineBreaks::EcmaScript;
        let admit = |_, _| Ok(());
        let expected = SourcePositions::new(&source, rules, &admit).unwrap();
        let mut bytes = expected.checkpoint_bytes();
        let loaded = SourcePositions::from_checkpoints(&bytes, &source, rules).unwrap();
        for offset in [0, 256, 260, 262, source.len()] {
            assert_eq!(
                loaded.position(&source, offset, &admit).unwrap(),
                expected.position(&source, offset, &admit).unwrap()
            );
        }
        bytes[16..24].copy_from_slice(&257u64.to_le_bytes());
        assert!(SourcePositions::from_checkpoints(&bytes, &source, rules).is_none());
    }
    #[test]
    fn sparse_positions_preserve_utf16_and_all_line_endings() {
        let source = format!("{}😀中\r\nX\rY\nZ", "a".repeat(257));
        let admit = |_, _| Ok(());
        let positions = SourcePositions::new(&source, SourceLineBreaks::Standard, &admit).unwrap();
        let mut line = 1;
        let mut column = 1;
        for (offset, ch) in source.char_indices() {
            assert_eq!(
                positions.position(&source, offset, &admit).unwrap(),
                (line, column)
            );
            advance(
                &source,
                offset,
                ch,
                SourceLineBreaks::Standard,
                &mut line,
                &mut column,
            )
            .unwrap();
        }
        assert_eq!(
            positions.position(&source, source.len(), &admit).unwrap(),
            (4, 2)
        );
        assert!(positions.position(&source, 258, &admit).is_err());
        assert!(
            SourcePositions::new(&source, SourceLineBreaks::Standard, &|_, _| Err(invalid()))
                .is_err()
        );
    }

    #[test]
    fn ecma_unicode_separators_preserve_other_languages_and_sparse_boundaries() {
        let source = format!("{}\u{2028}needle\u{2029}😀\r\nend", "a".repeat(257));
        let offset = source.find("needle").unwrap();
        for language in ["javascript", "typescript", "java", "rust", "python", ""] {
            let policy = SourceLineBreaks::for_language(language);
            let positions = SourcePositions::new(&source, policy, &|_, _| Ok(())).unwrap();
            let expected = if policy == SourceLineBreaks::EcmaScript {
                (2, 1)
            } else {
                (1, 259)
            };
            assert_eq!(
                positions.position(&source, offset, &|_, _| Ok(())).unwrap(),
                expected,
                "{language}"
            );
            assert_eq!(
                positions
                    .offset(&source, expected.0, expected.1, &|_, _| Ok(()))
                    .unwrap(),
                offset,
                "{language}"
            );
            assert_eq!(
                positions
                    .position(&source, source.len(), &|_, _| Ok(()))
                    .unwrap(),
                if policy == SourceLineBreaks::EcmaScript {
                    (4, 4)
                } else {
                    (2, 4)
                }
            );
        }
    }
}
