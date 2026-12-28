//! Navigation uses the same revision transaction as the compact graph.
use anyhow::Result;
use codeana_model::{DomainError, ErrorCode};
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};

pub(crate) fn rebuild(db: &Connection, check: &dyn Fn() -> Result<()>) -> Result<()> {
    db.execute_batch("DELETE FROM navigation_refs; DELETE FROM navigation_config;")?;
    let mut write = db.prepare("INSERT INTO navigation_refs VALUES(?,?,?)")?;
    let mut source=db.prepare("SELECT 1,node_pk,id FROM graph_nodes UNION ALL
        SELECT 2,site_pk,'call-site:'||lower(hex(stable_hash)) FROM graph_call_sites UNION ALL
        SELECT 3,min(external_pk),'external:'||external_target_fqn FROM external_targets t
        WHERE external_target_fqn IS NOT NULL AND EXISTS (SELECT 1 FROM external_target_uses u WHERE u.external_pk=t.external_pk)
        GROUP BY external_target_fqn")?;
    let mut rows = source.query([])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        if count % 512 == 0 {
            check()?;
        }
        count += 1;
        let hash = Sha256::digest(row.get_ref(2)?.as_str()?);
        write.execute((
            hash.as_slice(),
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
        ))?;
    }
    let mut width = 8;
    let mut prior = None::<[u8; 32]>;
    let mut sorted = db.prepare("SELECT digest FROM navigation_refs ORDER BY digest")?;
    let mut rows = sorted.query([])?;
    while let Some(row) = rows.next()? {
        if count % 512 == 0 {
            check()?;
        }
        count += 1;
        let hash = row.get::<_, [u8; 32]>(0)?;
        if let Some(last) = prior {
            let bits = last.iter().zip(hash).take_while(|(a, b)| **a == *b).count();
            if bits == 32 {
                width = 0;
                break;
            }
            width = width.max(2 * (bits + 1));
        }
        prior = Some(hash);
    }
    db.execute("INSERT INTO navigation_config VALUES(?)", [width as i64])?;
    Ok(())
}

pub(crate) fn width(db: &Connection) -> Result<u8> {
    Ok(db
        .query_row("SELECT width FROM navigation_config", [], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

pub(crate) fn resolve(db: &Connection, prefix: &str) -> Result<String> {
    if !(8..=64).contains(&prefix.len()) || !prefix.is_ascii() {
        return Err(DomainError::new(ErrorCode::SymbolNotFound, prefix).into());
    }
    let mut low = [0u8; 32];
    let mut high = [255u8; 32];
    for (i, byte) in prefix.bytes().enumerate() {
        let nibble = (byte as char)
            .to_digit(16)
            .ok_or_else(|| DomainError::new(ErrorCode::SymbolNotFound, prefix))?
            as u8;
        let shift = 4 * (1 - i % 2);
        for buf in [&mut low, &mut high] {
            buf[i / 2] = (buf[i / 2] & !(15 << shift)) | (nibble << shift);
        }
    }
    let mut stmt=db.prepare_cached("SELECT CASE kind
        WHEN 1 THEN (SELECT id FROM graph_nodes WHERE node_pk=locator)
        WHEN 2 THEN (SELECT 'call-site:'||lower(hex(stable_hash)) FROM graph_call_sites WHERE site_pk=locator)
        WHEN 3 THEN (SELECT 'external:'||external_target_fqn FROM external_targets WHERE external_pk=locator)
        END FROM navigation_refs WHERE digest BETWEEN ? AND ? LIMIT 2")?;
    let mut rows = stmt.query([low, high])?;
    let id = rows
        .next()?
        .ok_or_else(|| DomainError::new(ErrorCode::SymbolNotFound, prefix))?
        .get(0)?;
    if rows.next()?.is_some() {
        return Err(DomainError::new(
            ErrorCode::AmbiguousSelector,
            format!("@{prefix}: use a longer reference or full ID"),
        )
        .into());
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ambiguous_prefix_never_selects_a_neighbor() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE navigation_refs(digest BLOB,kind INTEGER,locator INTEGER);
         CREATE TABLE graph_nodes(node_pk INTEGER,id TEXT);
         CREATE TABLE graph_call_sites(site_pk INTEGER,stable_hash BLOB);
         CREATE TABLE external_targets(external_pk INTEGER,external_target_fqn TEXT);
         INSERT INTO graph_nodes VALUES(1,'a'),(2,'b')",
        )?;
        for i in [1u8, 2] {
            let mut digest = [0u8; 32];
            digest[4] = i << 4;
            db.execute("INSERT INTO navigation_refs VALUES(?,1,?)", (digest, i))?;
        }
        for bad in ["bad", "zzzzzzzz", "ffffffff", &"1".repeat(65)] {
            assert!(resolve(&db, bad).is_err());
        }
        let error = resolve(&db, "00000000").unwrap_err();
        assert_eq!(
            error.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::AmbiguousSelector
        );
        assert_eq!(resolve(&db, "000000001")?, "a");
        assert_eq!(resolve(&db, "000000002")?, "b");
        Ok(())
    }
}
