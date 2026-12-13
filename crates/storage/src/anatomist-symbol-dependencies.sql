-- Host-derived symbol identity is (unit, target digest, source file, world).
-- Deduplicate repeated calls before hashing and avoid re-resolving source paths.
 SELECT e.unit_pk,coalesce(tn.id,x.external_target_fqn),sn.source_file,sn.world
 FROM graph_edges e JOIN graph_nodes sn ON sn.node_pk=e.source_id
 JOIN source_files sf ON sf.file_pk=sn.source_file
 LEFT JOIN graph_nodes tn ON tn.node_pk=e.target_id
 LEFT JOIN external_targets x ON x.external_pk=e.external_pk
 WHERE sf.path<>'' AND (tn.id IS NOT NULL OR x.external_target_fqn IS NOT NULL)
 UNION
 SELECT o.unit_pk,coalesce(tn.id,x.external_target_fqn),o.source_file,o.world
 FROM graph_call_site_targets t JOIN graph_call_sites c ON c.site_pk=t.call_site_pk
 JOIN graph_call_site_owners o USING(owner_pk) JOIN source_files sf ON sf.file_pk=o.source_file
 LEFT JOIN graph_nodes tn ON tn.node_pk=t.target_id
 LEFT JOIN external_targets x ON x.external_pk=t.external_pk
 WHERE sf.path<>'' AND (tn.id IS NOT NULL OR x.external_target_fqn IS NOT NULL)
 UNION
 SELECT g.unit_pk,tn.id,g.source_file,g.world
 FROM annotations a JOIN graph_annotations g ON g.id=a.id JOIN nodes tn ON tn.provider_id=a.provider_id AND tn.language=a.language AND tn.qualified_name=a.annotation_fqn
 WHERE coalesce(a.source_file,'')<>'' AND __VISIBLE_TARGET__
 UNION
 SELECT g.unit_pk,tn.id,(SELECT file_pk FROM source_files WHERE path=g.source_file),(SELECT world_pk FROM worlds WHERE value=g.world)
 FROM annotation_meta_units g JOIN nodes tn ON tn.provider_id=g.provider_id AND tn.language=g.language AND tn.qualified_name=g.meta_annotation_fqn
 WHERE coalesce(g.source_file,'')<>'' AND __VISIBLE_TARGET__;
