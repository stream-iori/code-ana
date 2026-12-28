//! Read-only files and cancellation-aware graph access.
use codeana_model::{
    AnnotationContext, AnnotationMetaEdge, AnnotationReader, BoundedRead, CommentFact,
    CommentFilter, CommentId, CommentLink, CommentOrderKey, CommentReader, DependencyReader,
    DomainError, ErrorCode, Fact, FactFilter, FileDependency, FileKey, GraphAccess, GraphReader,
    Manifest, OverviewGroup, OverviewReader, ResourceBudget, Revision, SourceContext,
    SourcePositions, SourceUnit, UnavailableCommentInput,
};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

pub(super) struct FilesReader(pub(super) Revision);
pub(super) struct CancelableReader<'a> {
    pub(super) inner: &'a dyn GraphReader,
    pub(super) cancel: &'a CancellationToken,
}
impl CancelableReader<'_> {
    fn checked<T>(
        &self,
        read: impl FnOnce() -> std::result::Result<T, DomainError>,
    ) -> std::result::Result<T, DomainError> {
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled.as_str().into());
        }
        let facts = read()?;
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled.as_str().into());
        }
        Ok(facts)
    }
}
impl SourceContext for CancelableReader<'_> {
    fn source_positions(
        &self,
        source: &SourceUnit,
        text: &str,
    ) -> std::result::Result<Option<SourcePositions>, DomainError> {
        self.checked(|| self.inner.source_positions(source, text))
    }
    fn charge(&self, work: u64, bytes: u64) -> std::result::Result<(), DomainError> {
        self.checked(|| self.inner.charge(work, bytes))
    }
    fn resource_budget(&self) -> Option<&ResourceBudget> {
        self.inner.resource_budget()
    }
    fn manifest(&self) -> &Manifest {
        self.inner.manifest()
    }
    fn revision(&self) -> &Revision {
        self.inner.revision()
    }
}
impl GraphAccess for CancelableReader<'_> {
    fn entity_names(&self, ids: &[&str]) -> Result<BTreeMap<String, String>, DomainError> {
        self.checked(|| self.inner.entity_names(ids))
    }
    fn reference_width(&self) -> std::result::Result<u8, DomainError> {
        self.checked(|| self.inner.reference_width())
    }
    fn reference_id(&self, prefix: &str) -> Result<String, DomainError> {
        self.checked(|| self.inner.reference_id(prefix))
    }
    fn comment_reader(&self) -> Option<&dyn CommentReader> {
        self.inner
            .comment_reader()
            .map(|_| self as &dyn CommentReader)
    }
    fn scan(
        &self,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.scan(filter, after, limit))
    }
    fn visit_symbol_ids(
        &self,
        text: &str,
        filter: &FactFilter,
        emit: &mut dyn FnMut(Vec<String>) -> bool,
    ) -> std::result::Result<(), DomainError> {
        self.checked(|| {
            self.inner.visit_symbol_ids(text, filter, &mut |ids| {
                !self.cancel.is_cancelled() && emit(ids)
            })
        })
    }
    fn visit_symbols(
        &self,
        text: &str,
        filter: &FactFilter,
        emit: &mut dyn FnMut(Vec<Fact>) -> bool,
    ) -> std::result::Result<(), DomainError> {
        self.checked(|| {
            self.inner.visit_symbols(text, filter, &mut |batch| {
                !self.cancel.is_cancelled() && emit(batch)
            })
        })
    }
    fn scan_symbols(
        &self,
        text: &str,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.scan_symbols(text, filter, after, limit))
    }
    fn select(&self, filter: &FactFilter) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.select(filter))
    }
    fn search_symbols(&self, text: &str) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.search_symbols(text))
    }
    fn search_symbols_filtered(
        &self,
        text: &str,
        filter: &FactFilter,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.search_symbols_filtered(text, filter))
    }
}
impl AnnotationReader for CancelableReader<'_> {
    fn annotation_context(
        &self,
        direct: &Fact,
    ) -> std::result::Result<AnnotationContext, DomainError> {
        self.checked(|| self.inner.annotation_context(direct))
    }
    fn annotation_meta_edges(
        &self,
        names: &[String],
        direct: &Fact,
    ) -> std::result::Result<Vec<AnnotationMetaEdge>, DomainError> {
        self.checked(|| self.inner.annotation_meta_edges(names, direct))
    }
}
impl OverviewReader for CancelableReader<'_> {
    fn overview_groups(
        &self,
        filter: &FactFilter,
        section: &str,
        direction: &str,
        relations: &[String],
    ) -> std::result::Result<Vec<OverviewGroup>, DomainError> {
        self.checked(|| {
            self.inner
                .overview_groups(filter, section, direction, relations)
        })
    }
    fn count_by_kind(
        &self,
        filter: &FactFilter,
    ) -> std::result::Result<BTreeMap<String, u64>, DomainError> {
        self.checked(|| self.inner.count_by_kind(filter))
    }
}
impl DependencyReader for CancelableReader<'_> {
    fn reverse_file_dependencies(
        &self,
        targets: &[FileKey],
        source_world: Option<&str>,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<FileDependency>, DomainError> {
        self.checked(|| {
            self.inner
                .reverse_file_dependencies(targets, source_world, after, limit)
        })
    }
    fn reverse_dependencies(
        &self,
        targets: &[String],
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| {
            self.inner
                .reverse_dependencies(targets, filter, after, limit)
        })
    }
    fn unresolved_consumers(
        &self,
        targets: &[String],
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| {
            self.inner
                .unresolved_consumers(targets, filter, after, limit)
        })
    }
}

impl SourceContext for FilesReader {
    fn manifest(&self) -> &Manifest {
        &self.0.manifest
    }
    fn revision(&self) -> &Revision {
        &self.0
    }
}

impl CommentReader for CancelableReader<'_> {
    fn unavailable_comment_inputs(
        &self,
    ) -> std::result::Result<Vec<UnavailableCommentInput>, DomainError> {
        self.checked(|| {
            self.inner
                .comment_reader()
                .ok_or_else(|| DomainError::new(ErrorCode::UnsupportedCapability, "comments"))?
                .unavailable_comment_inputs()
        })
    }
    fn scan_comments(
        &self,
        terms: &[String],
        filter: &CommentFilter,
        after: Option<&CommentOrderKey>,
        limit: usize,
    ) -> std::result::Result<BoundedRead<CommentFact>, DomainError> {
        self.checked(|| {
            self.inner
                .comment_reader()
                .ok_or_else(|| DomainError::new(ErrorCode::UnsupportedCapability, "comments"))?
                .scan_comments(terms, filter, after, limit)
        })
    }
    fn comment_links(
        &self,
        ids: &[CommentId],
    ) -> std::result::Result<Vec<CommentLink>, DomainError> {
        self.checked(|| {
            self.inner
                .comment_reader()
                .ok_or_else(|| DomainError::new(ErrorCode::UnsupportedCapability, "comments"))?
                .comment_links(ids)
        })
    }
}

#[cfg(test)]
mod reader_tests {
    use super::*;
    struct IndexedReader;
    impl SourceContext for IndexedReader {
        fn manifest(&self) -> &Manifest {
            panic!("not needed for aggregate transport")
        }
        fn revision(&self) -> &Revision {
            panic!("not needed for aggregate transport")
        }
    }
    impl GraphAccess for IndexedReader {
        fn scan(
            &self,
            filter: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            let _ = (filter, after, limit);
            Err(ErrorCode::UnsupportedCapability.as_str().into())
        }

        fn scan_symbols(
            &self,
            _: &str,
            _: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            if after != "last" || limit != 512 {
                return Err("SCAN_ARGUMENTS_LOST".into());
            }
            Ok(Vec::new())
        }
        fn select(&self, _: &FactFilter) -> std::result::Result<Vec<Fact>, DomainError> {
            Err("BODY_SCAN_NOT_ALLOWED".into())
        }
        fn search_symbols_filtered(
            &self,
            _: &str,
            _: &FactFilter,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            Ok(Vec::new())
        }
    }
    impl AnnotationReader for IndexedReader {}
    impl OverviewReader for IndexedReader {
        fn count_by_kind(
            &self,
            _: &FactFilter,
        ) -> std::result::Result<BTreeMap<String, u64>, DomainError> {
            Ok(BTreeMap::from([("declaration".into(), 100001)]))
        }
    }
    impl DependencyReader for IndexedReader {
        fn reverse_file_dependencies(
            &self,
            targets: &[FileKey],
            source_world: Option<&str>,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<FileDependency>, DomainError> {
            if targets
                != [FileKey {
                    world: "main".into(),
                    path: "Target.java".into(),
                }]
                || source_world != Some("test")
                || after != "last"
                || limit != 512
            {
                return Err("FILE_DEPENDENCY_ARGUMENTS_LOST".into());
            }
            Ok(Vec::new())
        }
        fn reverse_dependencies(
            &self,
            targets: &[String],
            _: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            if targets != ["target"] || after != "last" || limit != 512 {
                return Err("DEPENDENCY_ARGUMENTS_LOST".into());
            }
            Ok(Vec::new())
        }
        fn unresolved_consumers(
            &self,
            targets: &[String],
            _: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            if targets != ["missing()"] || after != "last" || limit != 512 {
                return Err("DEPENDENCY_ARGUMENTS_LOST".into());
            }
            Ok(Vec::new())
        }
    }
    #[test]
    fn cancelled_reads_reject_annotations_groups_and_inflight_results() {
        let cancel = CancellationToken::new();
        let reader = CancelableReader {
            inner: &IndexedReader,
            cancel: &cancel,
        };
        let fact: Fact = serde_json::from_value(serde_json::json!({
            "id":"f","kind":"declaration",
            "owner":{"world":"main","producer":"test","kind":"file","id":"source"}
        }))
        .unwrap();
        let interrupted = reader.checked(|| {
            cancel.cancel();
            Ok(42)
        });
        assert_eq!(interrupted.unwrap_err(), "CANCELLED");
        let filter = FactFilter::default();
        assert_eq!(reader.scan(&filter, "", 1).unwrap_err(), "CANCELLED");
        assert_eq!(reader.search_symbols("name").unwrap_err(), "CANCELLED");
        assert_eq!(reader.annotation_context(&fact).unwrap_err(), "CANCELLED");
        assert_eq!(
            reader.annotation_meta_edges(&[], &fact).unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader.overview_groups(&filter, "", "", &[]).unwrap_err(),
            "CANCELLED"
        );
    }

    #[test]
    fn cancellation_wrapper_preserves_sql_aggregate_and_filtered_search() {
        let cancel = CancellationToken::new();
        let reader = CancelableReader {
            inner: &IndexedReader,
            cancel: &cancel,
        };
        let files = [FileKey {
            world: "main".into(),
            path: "Target.java".into(),
        }];
        assert!(
            reader
                .reverse_file_dependencies(&files, Some("test"), "last", 512)
                .unwrap()
                .is_empty()
        );
        assert!(
            reader
                .reverse_dependencies(&["target".into()], &FactFilter::default(), "last", 512)
                .unwrap()
                .is_empty()
        );
        assert!(
            reader
                .unresolved_consumers(&["missing()".into()], &FactFilter::default(), "last", 512)
                .unwrap()
                .is_empty()
        );
        assert!(
            reader
                .scan_symbols("same", &FactFilter::default(), "last", 512)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reader.count_by_kind(&FactFilter::default()).unwrap()["declaration"],
            100001
        );
        assert!(
            reader
                .search_symbols_filtered("Api", &FactFilter::default())
                .unwrap()
                .is_empty()
        );
        cancel.cancel();
        assert_eq!(
            reader
                .reverse_file_dependencies(&files, Some("test"), "last", 512)
                .unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader
                .reverse_dependencies(&["target".into()], &FactFilter::default(), "last", 512)
                .unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader
                .unresolved_consumers(&["missing()".into()], &FactFilter::default(), "last", 512)
                .unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader
                .scan_symbols("same", &FactFilter::default(), "last", 512)
                .unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader.count_by_kind(&FactFilter::default()).unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader
                .search_symbols_filtered("Api", &FactFilter::default())
                .unwrap_err(),
            "CANCELLED"
        );
    }
}
