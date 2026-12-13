-- Compare physical file and world identities directly. Annotations still need
-- the logical view for binding visibility. The primary key removes duplicates.
INSERT OR IGNORE INTO wanted_file_dependencies
 SELECT e.unit_pk,1,sn.provider_id,sn.source_file,tn.provider_id,tn.source_file,sn.world,tn.world
 FROM graph_edges e JOIN graph_nodes sn ON sn.node_pk=e.source_id JOIN graph_nodes tn ON tn.node_pk=e.target_id
 JOIN source_files sf ON sf.file_pk=sn.source_file JOIN source_files tf ON tf.file_pk=tn.source_file
 WHERE e.is_external=0 AND sf.path<>'' AND tf.path<>'' AND (sn.source_file<>tn.source_file OR sn.world<>tn.world)
 UNION ALL
 SELECT o.unit_pk,1,sn.provider_id,o.source_file,tn.provider_id,tn.source_file,o.world,tn.world
 FROM graph_call_site_owners o JOIN graph_call_sites c USING(owner_pk)
 JOIN graph_call_site_targets t ON t.call_site_pk=c.site_pk
 JOIN graph_nodes sn ON sn.node_pk=o.caller_id JOIN graph_nodes tn ON tn.node_pk=t.target_id
 JOIN source_files sf ON sf.file_pk=o.source_file JOIN source_files tf ON tf.file_pk=tn.source_file
 WHERE sf.path<>'' AND tf.path<>'' AND (o.source_file<>tn.source_file OR o.world<>tn.world)
 UNION ALL
 SELECT g.unit_pk,1,a.provider_id,g.source_file,tn.provider_id,(SELECT file_pk FROM source_files WHERE path=tn.source_file),g.world,(SELECT world_pk FROM worlds WHERE value=tn.world)
 FROM annotations a JOIN graph_annotations g ON g.id=a.id JOIN nodes tn ON tn.provider_id=a.provider_id AND tn.language=a.language AND tn.qualified_name=a.annotation_fqn
 WHERE coalesce(a.source_file,'')<>'' AND coalesce(tn.source_file,'')<>'' AND (a.source_file<>tn.source_file OR a.world<>tn.world) AND __VISIBLE_TARGET__
 UNION ALL
 SELECT g.unit_pk,1,g.provider_id,(SELECT file_pk FROM source_files WHERE path=g.source_file),tn.provider_id,(SELECT file_pk FROM source_files WHERE path=tn.source_file),
 (SELECT world_pk FROM worlds WHERE value=g.world),(SELECT world_pk FROM worlds WHERE value=tn.world)
 FROM annotation_meta_units g JOIN nodes tn ON tn.provider_id=g.provider_id AND tn.language=g.language AND tn.qualified_name=g.meta_annotation_fqn
 WHERE coalesce(g.source_file,'')<>'' AND coalesce(tn.source_file,'')<>'' AND (g.source_file<>tn.source_file OR g.world<>tn.world) AND __VISIBLE_TARGET__;
