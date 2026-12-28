//! Attach Spring support to existing CHA candidates. A name match never prunes a type.
use super::{BTreeMap, Fact, FactFilter, FactKind, GraphAccess, Result, select};
use codeana_model::WiringEvidence;

pub(crate) fn lookup(
    reader: &dyn GraphAccess,
    site: &Fact,
    types: &BTreeMap<String, Fact>,
) -> Result<BTreeMap<String, Vec<WiringEvidence>>> {
    let mut support = BTreeMap::new();
    let Some(field) = site.attributes.receiver_field.as_ref() else {
        return Ok(support);
    };
    let world = Some(site.owner.world.to_string());
    let fields = select(
        reader,
        FactFilter {
            kinds: vec![FactKind::Declaration],
            world: world.clone(),
            signature: Some(field.clone()),
            ..Default::default()
        },
    )?;
    let [member] = fields.as_slice() else {
        return Ok(support);
    };
    if member.declaring_owner.is_empty() || member.attributes.element_kind() != "FIELD" {
        return Ok(support);
    }
    let owners = select(
        reader,
        FactFilter {
            kinds: vec![FactKind::Declaration],
            ids: vec![member.declaring_owner.clone()],
            world: world.clone(),
            ..Default::default()
        },
    )?;
    let [owner] = owners.as_slice() else {
        return Ok(support);
    };
    let wires = select(
        reader,
        FactFilter {
            kinds: vec![FactKind::Relation],
            parent: Some(owner.id.to_string()),
            world: world.clone(),
            relation: Some("wires_possible".into()),
            ..Default::default()
        },
    )?;
    let mut by_name = BTreeMap::new();
    for wire in wires {
        if wire.attributes.injection_point.as_ref() != Some(field) {
            continue;
        }
        let qualifier = wire.attributes.qualifier.as_ref().cloned();
        let resource_name = wire.attributes.resource_name.as_ref().cloned();
        let mut matching_bean = None;
        if let Some(name) = qualifier.as_ref().or(resource_name.as_ref()) {
            if !by_name.contains_key(name) {
                let beans = select(
                    reader,
                    FactFilter {
                        kinds: vec![FactKind::Declaration],
                        name: Some(name.clone()),
                        world: world.clone(),
                        ..Default::default()
                    },
                )?;
                by_name.insert(name.clone(), beans);
            }
            if let Some(candidate) = types.get(&wire.target)
                && let Some(bean) = by_name[name].iter().find(|bean| {
                    bean.owner.producer == "spring-components"
                        && bean.attributes.class_name.as_ref() == Some(&candidate.signature)
                })
            {
                matching_bean = Some(bean.id.to_string());
            }
            let beans = select(
                reader,
                FactFilter {
                    kinds: vec![FactKind::Relation],
                    target: Some(wire.target.clone()),
                    world: world.clone(),
                    relation: Some("defined_by".into()),
                    ..Default::default()
                },
            )?;
            for edge in beans {
                let bean = select(
                    reader,
                    FactFilter {
                        kinds: vec![FactKind::Declaration],
                        ids: vec![edge.source_id],
                        world: world.clone(),
                        ..Default::default()
                    },
                )?;
                if let [bean] = bean.as_slice()
                    && (bean.name == *name
                        || qualifier.is_some() && bean.attributes.qualifier.as_ref() == Some(name))
                {
                    matching_bean = Some(bean.id.to_string());
                    break;
                }
            }
        }
        support
            .entry(wire.target)
            .or_insert_with(Vec::new)
            .push(WiringEvidence {
                injection_point: field.clone(),
                wire: wire.id.to_string(),
                qualifier,
                resource_name,
                matching_bean,
            });
    }
    Ok(support)
}
