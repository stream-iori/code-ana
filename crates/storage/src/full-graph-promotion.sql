-- The full candidate starts empty; the staging pass has resolved references and
-- assigned stable identities. Build shared dictionaries before inserting facts.
INSERT OR IGNORE INTO source_files(path)
SELECT source_file
FROM (
    SELECT source_file FROM staged.stage_nodes
    UNION
    SELECT source_file FROM staged.stage_edges WHERE relation <> 'CALLS'
    UNION
    SELECT source_file FROM staged.stage_annotations
)
WHERE source_file IS NOT NULL;

INSERT OR IGNORE INTO external_evidence_values(value)
SELECT DISTINCT external_evidence FROM staged.stage_edges
WHERE relation <> 'CALLS' AND external_evidence IS NOT NULL;

INSERT OR IGNORE INTO external_targets(
    external_target_fqn, external_target_symbol,
    external_target_language, external_target_provider_id, evidence_pk
)
SELECT DISTINCT external_target_fqn, external_target_symbol,
                external_target_language, external_target_provider_id, ev.evidence_pk
FROM staged.stage_edges
LEFT JOIN external_evidence_values ev ON ev.value=external_evidence
WHERE relation <> 'CALLS'
  AND (external_target_fqn IS NOT NULL OR external_target_symbol IS NOT NULL
       OR external_target_language IS NOT NULL OR external_target_provider_id IS NOT NULL);

INSERT INTO graph_nodes(
    id, symbol_id, domain, language, provider_id, entity_kind, language_kind, label,
    kind, qualified_name, package, namespace, source_file, source_location,
    begin_line, begin_column, end_line, end_column, source_ordinal, module, scope,
    metadata, producer_id, declaration_kind, type_kind, visibility, modifiers,
    declared_modifiers, implicit_modifiers, declaring_type, declaration_namespace,
    declaration_source_location, declaration_begin_line, declaration_begin_column,
    declaration_end_line, declaration_end_column, nesting_depth, direct_member,
    synthetic, binding_resolved, fact_hash, world
)
SELECT n.id, n.symbol_id, coalesce(n.domain, 'language'), n.language,
       coalesce(n.provider_id, 'java-core'), coalesce(n.entity_kind, 'entity'),
       n.language_kind, n.label, n.kind, n.qualified_name, n.package, n.namespace,
       f.file_pk, n.source_location, n.begin_line, n.begin_column, n.end_line, n.end_column,
       n.source_ordinal, n.module, n.scope, n.metadata, coalesce(n.producer_id, 'java-core'),
       d.declaration_kind, d.type_kind, d.visibility, d.modifiers, d.declared_modifiers,
       d.implicit_modifiers, d.declaring_type, d.namespace, d.source_location,
       d.begin_line, d.begin_column, d.end_line, d.end_column, d.nesting_depth,
       d.direct_member, d.synthetic, d.binding_resolved, n.fact_hash, (SELECT world_pk FROM worlds WHERE value=n.world)
FROM staged.stage_nodes n
LEFT JOIN staged.stage_declarations d
    ON d.provider_id = n.provider_id AND d.symbol_id = n.symbol_id
   AND d.module = n.module AND d.scope = n.scope AND d.source_file = n.source_file
   AND d.producer_id = n.producer_id AND d.world = n.world
LEFT JOIN source_files f ON f.path = n.source_file
ORDER BY n.seq;

INSERT INTO graph_edges(
    source_id, target_id, external_pk, relation, semantic, mechanism, language, provider_id,
    call_kind, confidence, resolution, context, is_external, source_file, source_location,
    begin_line, begin_column, end_line, end_column, source_ordinal, syntax_target,
    receiver_static_type, metadata, producer_id, fact_hash, fact_ordinal, world, unit_pk
)
SELECT src.node_pk, dst.node_pk, x.external_pk, s.relation, s.semantic, s.mechanism,
       s.language, coalesce(s.provider_id, 'java-core'), s.call_kind,
       coalesce(s.confidence, 'EXTRACTED'), s.resolution, s.context,
       coalesce(s.is_external, 0), f.file_pk, s.source_location,
       s.begin_line, s.begin_column, s.end_line, s.end_column, s.source_ordinal,
       s.syntax_target, s.receiver_static_type, s.metadata, coalesce(s.producer_id, 'java-core'),
       s.fact_hash, coalesce(s.fact_ordinal, 0), (SELECT world_pk FROM worlds WHERE value=s.world), s.unit_pk
FROM staged.stage_edges s
LEFT JOIN graph_nodes src ON src.id = s.resolved_source
LEFT JOIN graph_nodes dst ON dst.id = s.resolved_target
LEFT JOIN source_files f ON f.path = s.source_file
LEFT JOIN external_evidence_values ev ON ev.value=s.external_evidence
LEFT JOIN external_targets x
    ON (x.external_target_fqn IS NULL) = (s.external_target_fqn IS NULL)
   AND coalesce(x.external_target_fqn, '') = coalesce(s.external_target_fqn, '')
   AND (x.external_target_symbol IS NULL) = (s.external_target_symbol IS NULL)
   AND coalesce(x.external_target_symbol, '') = coalesce(s.external_target_symbol, '')
   AND (x.external_target_language IS NULL) = (s.external_target_language IS NULL)
   AND coalesce(x.external_target_language, '') = coalesce(s.external_target_language, '')
   AND (x.external_target_provider_id IS NULL) = (s.external_target_provider_id IS NULL)
   AND coalesce(x.external_target_provider_id, '') = coalesce(s.external_target_provider_id, '')
   AND coalesce(x.evidence_pk,0) = coalesce(ev.evidence_pk,0)
WHERE s.relation <> 'CALLS'
ORDER BY s.seq;

INSERT INTO graph_annotations(
    node_id, annotation_fqn, raw_name, attributes, target_kind, target_path, language,
    provider_id, mechanism, resolution_status, source_file, source_location, begin_line,
    begin_column, end_line, end_column, producer_id, fact_hash, fact_ordinal, world, unit_pk
)
SELECT n.node_pk, a.annotation_fqn, a.raw_name, a.attributes, a.target_kind, a.target_path,
       a.language, coalesce(a.provider_id, 'java-core'), a.mechanism, a.resolution_status,
       f.file_pk, a.source_location, a.begin_line, a.begin_column, a.end_line, a.end_column,
       coalesce(a.producer_id, 'java-core'), a.fact_hash, coalesce(a.fact_ordinal, 0), (SELECT world_pk FROM worlds WHERE value=a.world), a.unit_pk
FROM staged.stage_annotations a
LEFT JOIN graph_nodes n ON n.id = a.resolved_node
LEFT JOIN source_files f ON f.path = a.source_file
ORDER BY a.seq;
