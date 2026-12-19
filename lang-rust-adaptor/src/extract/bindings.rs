use super::{
    Adt, AnalyzerFacade, Anchor, AsAssocItem, AstNode, BTreeMap, BTreeSet, Extraction,
    ExtractionState, ModuleDef, OwnerRef, PathResolution, Relation, Result, RustRelation,
    RustResolution, Semantics, SyntaxNode, anchor, ast, external_evidence, selected_owner,
    source_node,
};

impl Extraction<'_> {
    pub(super) fn collect_bindings(
        &mut self,
        owners: Option<&BTreeSet<OwnerRef<'_>>>,
    ) -> Result<()> {
        let Self {
            config,
            cancelled,
            analyzer,
            budget,
            sema,
            ..
        } = self;
        let ExtractionState {
            output,
            trees,
            anchors,
            syntax_ids,
            published,
            source_cache,
            path_cache,
            ..
        } = &mut self.state;
        let mut catalog = BindingCatalog {
            anchors,
            syntax_ids,
            published,
            source_cache,
            path_cache,
        };
        for (_file, ci, fi, tree, synthetic) in trees.iter() {
            let input = &config.inputs.crates[*ci];
            let source = &config.files[*fi];
            let Some(owner) = selected_owner(config, *ci, *fi, owners, output) else {
                continue;
            };
            for node in tree.descendants() {
                cancelled()?;
                if !(ast::MethodCallExpr::can_cast(node.kind())
                    || ast::CallExpr::can_cast(node.kind())
                    || ast::Path::can_cast(node.kind()))
                {
                    continue;
                }
                budget.charge(
                    0,
                    1,
                    (u32::from(node.text_range().len()) as u64)
                        .saturating_mul(32)
                        .saturating_add((source.path.len() + input.world.len()) as u64 * 16)
                        .saturating_add(4096),
                )?;
                let caller = node
                    .ancestors()
                    .skip(1)
                    .find_map(|n| syntax_ids.get(&n).cloned());
                let Some(caller) = caller else { continue };
                let Some(Binding {
                    kind,
                    target,
                    syntax,
                    dynamic_dispatch,
                }) = resolve_binding(&node, sema, analyzer)
                else {
                    continue;
                };
                if dynamic_dispatch {
                    output
                        .gaps
                        .entry(owner.clone())
                        .or_default()
                        .insert("RUST_DYNAMIC_DISPATCH".into());
                }
                output
                    .lookups
                    .entry(owner.clone())
                    .or_default()
                    .insert(syntax.clone());
                let (bound, external, external_evidence, resolution) =
                    match catalog.bind(sema, analyzer, target, &input.edition) {
                        BoundTarget::Internal(id) => (Some(id), None, None, RustResolution::Exact),
                        BoundTarget::External(path, def) => (
                            None,
                            Some(path),
                            Some(external_evidence(&analyzer.db, def)),
                            RustResolution::Exact,
                        ),
                        BoundTarget::Unresolved => {
                            output
                                .gaps
                                .entry(owner.clone())
                                .or_default()
                                .insert("RUST_UNRESOLVED_REFERENCE".into());
                            (None, None, None, RustResolution::Unresolved)
                        }
                    };
                let range = if *synthetic {
                    sema.original_range(&node).range
                } else {
                    node.text_range()
                };
                output.relations.push(Relation {
                    source: caller,
                    target: bound,
                    external_evidence,
                    external,
                    kind,
                    file: source.path.clone(),
                    world: input.world.clone(),
                    start: u32::from(range.start()) as usize,
                    end: u32::from(range.end()) as usize,
                    syntax,
                    resolution,
                });
            }
        }
        Ok(())
    }
}

struct Binding {
    kind: RustRelation,
    target: Option<ModuleDef>,
    syntax: String,
    dynamic_dispatch: bool,
}

fn resolve_binding(
    node: &SyntaxNode,
    sema: &Semantics<'_, ra_ap_ide_db::RootDatabase>,
    analyzer: &AnalyzerFacade,
) -> Option<Binding> {
    let mut dynamic_dispatch = false;
    let (kind, target, syntax) = if let Some(call) = ast::MethodCallExpr::cast(node.clone()) {
        let resolved = sema.resolve_method_call(&call);
        let dynamic = resolved.is_some_and(|f| {
            matches!(
                f.as_assoc_item(&analyzer.db)
                    .map(|a| a.container(&analyzer.db)),
                Some(ra_ap_hir::AssocItemContainer::Trait(_))
            )
        });
        dynamic_dispatch = dynamic;
        (
            RustRelation::Calls,
            if dynamic {
                None
            } else {
                resolved.map(ModuleDef::Function)
            },
            call.name_ref()
                .map(|n| n.text().to_string())
                .unwrap_or_default(),
        )
    } else if let Some(call) = ast::CallExpr::cast(node.clone()) {
        let expr = call.expr()?;
        let def = if let ast::Expr::PathExpr(path) = &expr {
            path.path()
                .and_then(|p| sema.resolve_path(&p))
                .and_then(|p| {
                    if let PathResolution::Def(
                        d @ (ModuleDef::Function(_)
                        | ModuleDef::Adt(Adt::Struct(_))
                        | ModuleDef::EnumVariant(_)),
                    ) = p
                    {
                        Some(d)
                    } else {
                        None
                    }
                })
        } else {
            None
        };
        (RustRelation::Calls, def, expr.syntax().text().to_string())
    } else {
        let path = ast::Path::cast(node.clone())?;
        if node.parent().is_some_and(|n| ast::Path::can_cast(n.kind())) {
            return None;
        }
        let resolution = sema.resolve_path(&path);
        let def = match resolution {
            Some(PathResolution::Def(ModuleDef::BuiltinType(_))) => return None,
            Some(PathResolution::Def(d)) => Some(d),
            Some(_) => return None,
            None => None,
        };
        (
            RustRelation::References,
            def,
            path.syntax().text().to_string(),
        )
    };

    Some(Binding {
        kind,
        target,
        syntax,
        dynamic_dispatch,
    })
}

enum BoundTarget {
    Internal(String),
    External(String, ModuleDef),
    Unresolved,
}

struct BindingCatalog<'a> {
    anchors: &'a BTreeMap<Anchor, String>,
    syntax_ids: &'a std::collections::HashMap<SyntaxNode, String>,
    published: &'a BTreeSet<String>,
    source_cache: &'a mut std::collections::HashMap<ModuleDef, Option<SyntaxNode>>,
    path_cache: &'a mut std::collections::HashMap<(ModuleDef, String), Option<String>>,
}
impl BindingCatalog<'_> {
    fn bind(
        &mut self,
        sema: &Semantics<'_, ra_ap_ide_db::RootDatabase>,
        analyzer: &AnalyzerFacade,
        target: Option<ModuleDef>,
        edition: &str,
    ) -> BoundTarget {
        let bound = target
            .and_then(|d| {
                self.source_cache
                    .entry(d)
                    .or_insert_with(|| source_node(sema, d))
                    .clone()
            })
            .and_then(|n| {
                self.syntax_ids.get(&n).cloned().or_else(|| {
                    let original = sema.original_range(&n);
                    self.anchors
                        .get(&anchor(
                            original.file_id.file_id(&analyzer.db),
                            original.range,
                        ))
                        .cloned()
                })
            });
        if let Some(id) = bound.filter(|id| self.published.contains(id)) {
            return BoundTarget::Internal(id);
        }
        let external = target
            .filter(|d| {
                self.source_cache
                    .entry(*d)
                    .or_insert_with(|| source_node(sema, *d))
                    .as_ref()
                    .is_none_or(|n| sema.hir_file_for(n).macro_file().is_none())
            })
            .and_then(|d| {
                self.path_cache
                    .entry((d, edition.to_owned()))
                    .or_insert_with(|| d.canonical_path(&analyzer.db, edition.parse().unwrap()))
                    .clone()
            });
        match (external, target) {
            (Some(path), Some(def)) => BoundTarget::External(path, def),
            _ => BoundTarget::Unresolved,
        }
    }
}
