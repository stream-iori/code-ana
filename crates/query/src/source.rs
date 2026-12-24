//! Query operation implementation over narrow read capabilities.
use super::{Selection, SourceOptions, resolve_scoped, select};
use anyhow::{Result, ensure};
use codeana_model::{
    DomainError, ErrorCode, Fact, FactFilter, FactKind, GraphAccess, MAX_FRAME, Record,
    SourceContext, SourceMode, SourcePositions, SourceRange, SourceSnippet, SourceUnit, Span,
    VerifiedSource, WorktreeSource, source_metrics,
};

use codeana_model::source_positions::SourceLineBreaks;
use std::path::PathBuf;

#[derive(PartialEq, Eq)]
pub enum SourceLocation {
    Worktree(PathBuf),
    Frozen,
}

#[derive(Clone, Copy)]
pub struct SourceReader<'a> {
    pub locate: &'a dyn Fn(SourceMode, &SourceUnit) -> Result<SourceLocation>,
    pub read: &'a dyn Fn(&SourceUnit, &SourceLocation) -> Result<VerifiedSource>,
}

impl SourceReader<'_> {
    pub fn bytes(&self, mode: SourceMode, unit: &SourceUnit) -> Result<Vec<u8>> {
        Ok((self.read)(unit, &(self.locate)(mode, unit)?)?.into_bytes())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Input<'a> {
    Raw(&'a dyn Fn(&SourceUnit) -> Result<Vec<u8>>),
    Verified(SourceReader<'a>),
}

impl Input<'_> {
    pub(super) fn bytes(&self, mode: SourceMode, unit: &SourceUnit) -> Result<Vec<u8>> {
        match self {
            Self::Raw(read) => read(unit),
            Self::Verified(reader) => reader.bytes(mode, unit),
        }
    }
    fn locate(&self, mode: SourceMode, unit: &SourceUnit) -> Result<SourceLocation> {
        match self {
            Self::Raw(_) => Ok(SourceLocation::Frozen),
            Self::Verified(reader) => (reader.locate)(mode, unit),
        }
    }
    fn verified(&self, unit: &SourceUnit, location: &SourceLocation) -> Result<VerifiedSource> {
        match self {
            Self::Raw(read) => {
                let bytes = read(unit)?;
                source_metrics::read(bytes.len());
                Ok(VerifiedSource::verify(
                    bytes,
                    &unit.hash,
                    DomainError::new(ErrorCode::SourceHashMismatch, ""),
                )?)
            }
            Self::Verified(reader) => (reader.read)(unit, location),
        }
    }
}

pub(super) enum Range {
    Whole,
    Bytes(Span),
    Coordinates([u64; 4]),
}

impl Range {
    fn for_fact(fact: &Fact) -> Self {
        if let Some(span) = &fact.span {
            return Self::Bytes(span.clone());
        }
        if let Some(range) = fact.attributes.source_range.as_ref() {
            let coordinates = [
                range.begin_line,
                range.begin_column,
                range.end_line,
                range.end_column,
            ]
            .map(|value| value.and_then(|v| u64::try_from(v).ok()));
            if let [Some(bl), Some(bc), Some(el), Some(ec)] = coordinates {
                return Self::Coordinates([bl, bc, el, ec]);
            }
        }
        Self::Whole
    }

    fn bytes(&self, r: &dyn SourceContext, file: &PreparedSource) -> Result<Span> {
        let Self::Coordinates([bl, bc, el, ec]) = *self else {
            return Ok(match self {
                Self::Bytes(span) => span.clone(),
                _ => Span {
                    start: 0,
                    end: file.text.len() as u64,
                },
            });
        };
        let offset = |line, column| -> Result<usize> {
            let line = u32::try_from(line)
                .map_err(|_| DomainError::new(ErrorCode::SourceRangeLine, ""))?;
            let column = u32::try_from(column)
                .map_err(|_| DomainError::new(ErrorCode::SourceRangeColumn, ""))?;
            Ok(file
                .positions
                .offset(&file.text, line, column, &|w, p| r.charge(w, p))?)
        };
        let start = offset(bl, bc)?;
        let mut end = offset(el, ec)?;
        // Legacy Java coordinates name the final character; output spans are half-open.
        if file.unit.language == "java" {
            end += file.text[end..].chars().next().map_or(0, char::len_utf8);
        }
        ensure!(
            start <= end,
            DomainError::new(ErrorCode::SourceRangeInvalid, "")
        );
        Ok(Span {
            start: start as u64,
            end: end as u64,
        })
    }
}

struct PreparedSource {
    unit: SourceUnit,
    location: SourceLocation,
    text: String,
    positions: SourcePositions,
}

pub(super) struct SourceSession<'a> {
    pub(super) input: Input<'a>,
    last: Option<PreparedSource>,
    pub(super) track: bool,
    pub(super) delivered: std::collections::BTreeSet<String>,
    pub(super) fragments: Vec<String>,
}

impl<'a> SourceSession<'a> {
    pub(super) fn new(input: Input<'a>) -> Self {
        Self {
            input,
            last: None,
            track: false,
            delivered: Default::default(),
            fragments: Vec::new(),
        }
    }

    fn prepare(
        &mut self,
        r: &dyn SourceContext,
        unit: &SourceUnit,
        range: &Range,
        mode: SourceMode,
    ) -> Result<&PreparedSource> {
        r.charge(1, 0)?;
        let location = self.input.locate(mode, unit)?;
        if self
            .last
            .as_ref()
            .is_some_and(|file| file.unit == *unit && file.location == location)
        {
            source_metrics::hit();
            return Ok(self.last.as_ref().unwrap());
        }
        self.last = None;
        r.charge(0, unit.size)?;
        let verified = self.input.verified(unit, &location).map_err(|error| {
            if matches!(range, Range::Coordinates(_))
                && location == SourceLocation::Frozen
                && error
                    .downcast_ref::<DomainError>()
                    .is_some_and(|e| e.code == ErrorCode::CorruptBlob)
            {
                DomainError::new(ErrorCode::BlobHashMismatch, "").into()
            } else {
                error
            }
        })?;
        let text = String::from_utf8(verified.into_bytes()).map_err(|error| error.utf8_error())?;
        source_metrics::positions();
        let positions = match r.source_positions(unit, &text)? {
            Some(positions) => positions,
            None => SourcePositions::new(
                &text,
                SourceLineBreaks::for_language(&unit.language),
                &|w, p| r.charge(w, p),
            )?,
        };
        Ok(self.last.insert(PreparedSource {
            unit: unit.clone(),
            location,
            text,
            positions,
        }))
    }

    fn release_large(&mut self) {
        if self
            .last
            .as_ref()
            .is_some_and(|file| file.text.len() > MAX_FRAME)
        {
            self.last = None;
        }
    }
}

pub(super) fn run(
    r: &dyn GraphAccess,
    req: &Selection,
    options: SourceOptions,
    session: &mut SourceSession<'_>,
) -> Result<Vec<Record>> {
    let files = || r.manifest().files.iter().filter(|s| s.path == req.selector);
    let sources = if files().next().is_some() {
        ensure!(
            options.window.is_none() && !options.owner,
            DomainError::new(ErrorCode::InvalidArgument, "context requires a call site")
        );
        let selected = || {
            files().filter(|s| {
                (req.world.is_empty() || req.world == s.world)
                    && (req.module.is_empty() || req.module == s.module)
                    && (req.scope.is_empty() || req.scope == "ALL" || req.scope == s.scope)
            })
        };
        let unit = selected()
            .find(|s| r.revision().archive.contains(s))
            .or_else(|| selected().next())
            .ok_or_else(|| DomainError::new(ErrorCode::SourceUnavailable, ""))?;
        vec![(unit.clone(), Range::Whole)]
    } else {
        resolve_scoped(r, req, false)?
            .into_iter()
            .map(|f| {
                ensure!(
                    (options.window.is_none() && !options.owner) || f.kind == FactKind::CallSite,
                    DomainError::new(ErrorCode::InvalidArgument, "context requires a call site")
                );
                let (unit, range) = if options.owner {
                    ensure!(
                        !f.parent.is_empty(),
                        DomainError::new(ErrorCode::SourceUnavailable, "missing caller")
                    );
                    let owners = select(
                        r,
                        FactFilter {
                            kinds: vec![FactKind::Declaration],
                            ids: vec![f.parent.clone()],
                            ..Default::default()
                        },
                    )?;
                    let [owner] = owners.as_slice() else {
                        return Err(DomainError::new(
                            ErrorCode::SourceUnavailable,
                            "no unique caller",
                        )
                        .into());
                    };
                    ensure!(
                        owner.source == f.source && owner.owner.world == f.owner.world,
                        DomainError::new(ErrorCode::SourceUnavailable, "caller source mismatch")
                    );
                    fact_source(r, owner)?
                } else {
                    fact_source(r, &f)?
                };
                ensure!(
                    !matches!(range, Range::Whole),
                    DomainError::new(
                        ErrorCode::SourceUnavailable,
                        format!("missing exact range for {}", f.id)
                    )
                );
                Ok((unit, range))
            })
            .collect::<Result<Vec<_>>>()?
    };
    snippets(r, options, sources, session)
}

fn fact_source(r: &dyn GraphAccess, f: &Fact) -> Result<(SourceUnit, Range)> {
    if f.attributes.source_available.as_ref() != Some(&false) {
        return r
            .manifest()
            .files
            .iter()
            .filter(|s| s.path == f.source)
            .min_by_key(|s| s.world != f.owner.world)
            .cloned()
            .map(|s| (s, Range::for_fact(f)))
            .ok_or_else(|| {
                anyhow::anyhow!(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::SourceUnavailable,
                    format!("{} origin={}", f.id, f.origin)
                ))
            });
    }
    ensure!(
        f.kind == FactKind::ExternalSymbol && f.source.is_empty(),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::SourceUnavailable,
            f.id.to_string()
        )
    );
    let origin = f.attributes.source_origin.as_ref().ok_or_else(|| {
        anyhow::anyhow!(DomainError::new(
            ErrorCode::SourceUnavailable,
            f.id.to_string()
        ))
    })?;
    let source = r
        .manifest()
        .files
        .iter()
        .find(|s| {
            s.path == origin.path
                && s.hash == origin.hash
                && s.world == origin.world
                && s.module == origin.module
                && s.scope == origin.scope
        })
        .cloned()
        .ok_or_else(|| {
            anyhow::anyhow!(codeana_model::DomainError::new(
                codeana_model::ErrorCode::SourceOriginMismatch,
                f.id.to_string()
            ))
        })?;
    ensure!(
        !f.signature.is_empty(),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::SourceUnavailable,
            f.id.to_string()
        )
    );
    // Navigate a captured SOURCE declaration; never substitute its binding world or target ID.
    let candidates = select(
        r,
        FactFilter {
            kinds: vec![FactKind::Declaration],
            source: Some(source.path.clone()),
            world: Some(source.world.clone()),
            ..Default::default()
        },
    )?
    .into_iter()
    .filter(|d| {
        d.signature == f.signature
            && d.origin == "javac"
            && d.span.is_some()
            && d.attributes.source_available.as_ref() != Some(&false)
    })
    .collect::<Vec<_>>();
    ensure!(
        candidates.len() == 1,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::SourceUnavailable,
            format!("{} candidates={}", f.id, candidates.len())
        )
    );
    Ok((source, Range::for_fact(&candidates[0])))
}

pub(super) fn snippets(
    r: &dyn SourceContext,
    options: SourceOptions,
    sources: Vec<(SourceUnit, Range)>,
    session: &mut SourceSession<'_>,
) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    for (s, selected) in sources {
        let track = session.track;
        let file = match session.prepare(r, &s, &selected, options.mode) {
            Ok(file) => file,
            Err(error)
                if r.resource_exhausted()
                    && error
                        .downcast_ref::<DomainError>()
                        .is_some_and(|error| error.code == ErrorCode::ComputationLimit) =>
            {
                break;
            }
            Err(error) => return Err(error),
        };
        let mut range = selected.bytes(r, file)?;
        if let Some((before, after)) = options.window {
            let admit = |w, p| r.charge(w, p);
            let start = usize::try_from(range.start)?;
            let end = usize::try_from(range.end)?;
            let last = file
                .text
                .get(start..end)
                .and_then(|s| s.char_indices().next_back())
                .map(|(i, _)| start + i)
                .ok_or_else(|| DomainError::new(ErrorCode::InvalidSourceSpan, "empty call"))?;
            let first_line = file.positions.position(&file.text, start, &admit)?.0;
            let last_line = file.positions.position(&file.text, last, &admit)?.0;
            range.start = file.positions.offset(
                &file.text,
                first_line.saturating_sub(before).max(1),
                1,
                &admit,
            )? as u64;
            range.end = match file.positions.offset(
                &file.text,
                last_line.saturating_add(after + 1),
                1,
                &admit,
            ) {
                Ok(at) => at as u64,
                Err(e) if e.code == ErrorCode::SourceRangeLine => file.text.len() as u64,
                Err(e) => return Err(e.into()),
            };
        }
        let fragment = if track {
            r.charge(1, 128)?;
            Some(codeana_model::digest(&(
                r.revision().id.as_str(),
                &s,
                &range,
                options.mode,
            )))
        } else {
            None
        };
        if let Some(id) = &fragment {
            session.fragments.push(id.clone());
            if !session.delivered.insert(id.clone()) {
                session.release_large();
                continue;
            }
        }
        let file = session
            .last
            .as_ref()
            .expect("prepared source is held until release");
        let text = file
            .text
            .get(range.start as usize..range.end as usize)
            .ok_or_else(|| DomainError::new(ErrorCode::InvalidSourceSpan, ""))?;
        let admit = &|w, p| r.charge(w, p);
        let start = records.len();
        append_snippets(
            &mut records,
            &s,
            text,
            range.start,
            options.page.max_output_bytes,
            &|offset| {
                file.positions
                    .position(&file.text, range.start as usize + offset, admit)
            },
            admit,
        )?;
        if let Some(id) = fragment {
            for record in &mut records[start..] {
                if let Record::Source(s) = record {
                    s.fragment = Some(id.clone());
                }
            }
        }
        session.release_large();
        if r.resource_exhausted() {
            break;
        }
    }
    Ok(records)
}

fn append_snippets(
    records: &mut Vec<Record>,
    unit: &SourceUnit,
    text: &str,
    start: u64,
    max_output_bytes: u64,
    position: &dyn Fn(usize) -> Result<(u32, u32), DomainError>,
    admit: &dyn Fn(u64, u64) -> Result<(), DomainError>,
) -> Result<()> {
    let chunk_limit = if max_output_bytes == 0 {
        4096
    } else {
        (max_output_bytes as usize)
            .saturating_sub(1800)
            .saturating_div(6)
            .clamp(16, 4096)
    };
    let mut offset = 0;
    loop {
        let mut end = (offset + chunk_limit).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if !text.is_empty()
            && admit(1, (end - offset + unit.path.len() + unit.hash.len()) as u64).is_err()
        {
            break;
        }
        let (begin_line, begin_column) = position(offset)?;
        let (end_line, end_column) = position(end)?;
        records.push(Record::Source(SourceSnippet {
            fragment: None,
            range: Some(SourceRange {
                begin_line: Some(begin_line.into()),
                begin_column: Some(begin_column.into()),
                end_line: Some(end_line.into()),
                end_column: Some(end_column.into()),
            }),
            language: unit.language.clone(),
            path: unit.path.clone(),
            hash: unit.hash.clone(),
            span: Span {
                start: start + offset as u64,
                end: start + end as u64,
            },
            text: text[offset..end].to_owned(),
        }));
        if end == text.len() {
            break;
        }
        offset = end;
    }
    Ok(())
}

pub fn worktree_snippets(
    selection: &WorktreeSource,
    bytes: &[u8],
    hash: String,
    max_output_bytes: u64,
    admit: &dyn Fn(u64, u64) -> Result<(), DomainError>,
) -> Result<Vec<Record>> {
    let text = std::str::from_utf8(bytes).map_err(|error| {
        DomainError::new(
            ErrorCode::SourceUnavailable,
            format!("invalid UTF-8: {error}"),
        )
    })?;
    // Match the line numbering used by search-text and preserve line endings.
    let mut start = None;
    let mut end = 0;
    for (index, line) in text
        .split_inclusive('\n')
        .take(selection.end_line as usize)
        .enumerate()
    {
        admit(1, 0)?;
        if index + 1 == selection.start_line as usize {
            start = Some(end);
        }
        end += line.len();
    }
    let start = start.ok_or_else(|| {
        DomainError::new(
            ErrorCode::SourceRangeLine,
            "starting line is past end of file",
        )
    })?;
    let text = &text[start..end];
    let positions = SourcePositions::new(text, SourceLineBreaks::Lf, admit)?;
    let unit = SourceUnit {
        path: selection.path.clone(),
        hash,
        size: bytes.len() as u64,
        module: String::new(),
        world: String::new(),
        scope: String::new(),
        language: String::new(),
        auxiliary: false,
    };
    let mut records = Vec::new();
    append_snippets(
        &mut records,
        &unit,
        text,
        start as u64,
        max_output_bytes,
        &|offset| {
            let (line, column) = positions.position(text, offset, admit)?;
            Ok((line + selection.start_line - 1, column))
        },
        admit,
    )?;
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::{
        Manifest, OperationArgs, QueryPageLimits, ResourceBudget, ResourceLimits, Revision, hash,
    };

    struct Budget(ResourceBudget);
    impl SourceContext for Budget {
        fn resource_budget(&self) -> Option<&ResourceBudget> {
            Some(&self.0)
        }
        fn manifest(&self) -> &Manifest {
            unreachable!("the test supplies selected files")
        }
        fn revision(&self) -> &Revision {
            unreachable!("the test supplies selected files")
        }
    }

    fn unit(path: &str, language: &str, text: &str) -> SourceUnit {
        SourceUnit {
            path: path.into(),
            language: language.into(),
            hash: hash(text),
            size: text.len() as u64,
            module: "test".into(),
            world: "test".into(),
            scope: "MAIN".into(),
            auxiliary: false,
        }
    }

    #[test]
    fn repeated_coordinates_reuse_the_verified_read_and_fallback_positions() -> Result<()> {
        let text = "😀\r\nfirst\u{2028}last";
        let unit = unit("a.ts", "typescript", text);
        let reader = Budget(ResourceBudget::new(ResourceLimits::default()));
        let load = |_: &SourceUnit| Ok(text.as_bytes().to_vec());
        let mut session = SourceSession::new(Input::Raw(&load));
        let request = OperationArgs::default();
        let (result, stats) = source_metrics::measure(|| {
            let first = snippets(
                &reader,
                SourceOptions {
                    window: None,
                    owner: false,
                    mode: request.source_mode.unwrap_or_default(),
                    page: QueryPageLimits::from(&request),
                },
                vec![(unit.clone(), Range::Coordinates([2, 1, 2, 6]))],
                &mut session,
            )?;
            let last = snippets(
                &reader,
                SourceOptions {
                    window: None,
                    owner: false,
                    mode: request.source_mode.unwrap_or_default(),
                    page: QueryPageLimits::from(&request),
                },
                vec![(unit, Range::Coordinates([3, 1, 3, 5]))],
                &mut session,
            )?;
            Ok::<_, anyhow::Error>((first, last))
        });
        let (first, last) = result?;
        assert!(matches!(&first[..], [Record::Source(snippet)] if snippet.text == "first"));
        assert!(matches!(&last[..], [Record::Source(snippet)] if snippet.text == "last"));
        assert_eq!(
            (stats.reads, stats.hashes, stats.positions, stats.cache_hits),
            (1, 1, 1, 1)
        );
        Ok(())
    }

    #[test]
    fn multiline_call_window_clips_at_file_boundaries() -> Result<()> {
        let text = "\u{feff}// 中文😀\r\n  greet(\r\n     1); // 😀\u{2028}next();";
        let file = unit("call.ts", "typescript", text);
        let reader = Budget(ResourceBudget::new(ResourceLimits::default()));
        let load = |_: &SourceUnit| Ok(text.as_bytes().to_vec());
        let mut session = SourceSession::new(Input::Raw(&load));
        for (window, expected) in [
            ((0, 0), "  greet(\r\n     1); // 😀\u{2028}"),
            ((100, 100), text),
            ((0, 1), "  greet(\r\n     1); // 😀\u{2028}next();"),
        ] {
            let rows = snippets(
                &reader,
                SourceOptions {
                    mode: SourceMode::Worktree,
                    owner: false,
                    window: Some(window),
                    page: QueryPageLimits::from(&OperationArgs::default()),
                },
                vec![(file.clone(), Range::Coordinates([2, 3, 3, 8]))],
                &mut session,
            )?;
            assert!(
                matches!(&rows[..],[Record::Source(value)] if value.text==expected),
                "{rows:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn source_authorization_and_bounds_apply_before_reading() -> Result<()> {
        let text = "😀\r\nsource";
        let first = unit("a.ts", "typescript", text);
        let other = unit("b.ts", "typescript", text);
        let java = unit("a.ts", "java", text);
        let reader = Budget(ResourceBudget::new(ResourceLimits::default()));
        let allowed = std::cell::Cell::new(true);
        let locate = |_, _: &SourceUnit| {
            ensure!(allowed.get(), DomainError::new(ErrorCode::Cancelled, ""));
            Ok(SourceLocation::Frozen)
        };
        let read = |unit: &SourceUnit, _: &SourceLocation| {
            source_metrics::read(text.len());
            Ok(VerifiedSource::verify(
                text.as_bytes().to_vec(),
                &unit.hash,
                DomainError::new(ErrorCode::CorruptBlob, ""),
            )?)
        };
        let mut session = SourceSession::new(Input::Verified(SourceReader {
            locate: &locate,
            read: &read,
        }));
        let (result, stats) = source_metrics::measure(|| {
            session.prepare(&reader, &first, &Range::Whole, SourceMode::Archive)?;
            session.prepare(&reader, &other, &Range::Whole, SourceMode::Archive)?;
            let file = session.prepare(
                &reader,
                &java,
                &Range::Coordinates([1, 1, 1, 1]),
                SourceMode::Archive,
            )?;
            assert_eq!(
                Range::Coordinates([1, 1, 1, 1]).bytes(&reader, file)?.end,
                4
            );
            allowed.set(false);
            assert_eq!(
                session
                    .prepare(&reader, &java, &Range::Whole, SourceMode::Archive)
                    .err()
                    .unwrap()
                    .downcast_ref::<DomainError>()
                    .unwrap()
                    .code,
                ErrorCode::Cancelled,
            );
            Ok::<_, anyhow::Error>(())
        });
        result?;
        assert_eq!(
            (stats.reads, stats.hashes, stats.positions, stats.cache_hits),
            (3, 3, 3, 0)
        );
        allowed.set(true);
        let small = Budget(ResourceBudget::new(ResourceLimits {
            max_work: 100,
            max_payload_bytes: 1,
        }));
        let (result, stats) = source_metrics::measure(|| {
            session
                .prepare(&small, &first, &Range::Whole, SourceMode::Archive)
                .map(|_| ())
        });
        assert!(result.is_err());
        assert!(small.resource_exhausted());
        assert_eq!(stats.reads, 0);
        Ok(())
    }
}
