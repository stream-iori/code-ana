//! Index source observations by path while building the sorted, serialized manifest.
use anyhow::{Result, ensure};
use codeana_model::{DomainError, ErrorCode, Manifest, SourceUnit, safe_path};
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct CaptureManifest {
    by_path: BTreeMap<String, Vec<SourceUnit>>,
    len: usize,
    pub archive: codeana_model::SourceArchive,
}

impl CaptureManifest {
    pub fn files(&self) -> impl Iterator<Item = &SourceUnit> {
        self.by_path.values().flatten()
    }

    pub fn files_mut(&mut self) -> impl Iterator<Item = &mut SourceUnit> {
        self.by_path.values_mut().flatten()
    }

    pub fn contains_path(&self, path: &str) -> bool {
        self.by_path
            .get(path)
            .is_some_and(|units| !units.is_empty())
    }

    pub fn get(&self, path: &str, world: &str) -> Option<&SourceUnit> {
        self.by_path
            .get(path)?
            .iter()
            .find(|unit| unit.world == world)
    }

    pub fn files_at_mut(&mut self, path: &str) -> impl Iterator<Item = &mut SourceUnit> {
        self.by_path.get_mut(path).into_iter().flatten()
    }

    pub fn finish(self) -> Manifest {
        let files = self
            .by_path
            .into_values()
            .flat_map(|mut units| {
                units.sort_by(|a, b| a.world.cmp(&b.world));
                units
            })
            .collect();
        Manifest { files }
    }

    /// Unit-local registration has checked role consistency. The workspace publishes a
    /// shared source if any independent unit publishes it.
    pub fn merge_view(&mut self, unit: &SourceUnit, input_only: bool) -> Result<()> {
        let existing = self.by_path.get_mut(&unit.path).and_then(|units| {
            units
                .iter_mut()
                .find(|existing| existing.world == unit.world)
        });
        let Some(previous) = existing else {
            return self.register_role(unit.clone(), input_only);
        };
        same_content(previous, unit)?;
        if !semantic(previous)
            && previous.scope == "RESOURCE"
            && !semantic(unit)
            && matches!(
                unit.scope.as_str(),
                "CONTROL" | "PREPARATION" | "JAVA_CONFIG" | "DEPENDENCY"
            )
        {
            *previous = unit.clone();
            if input_only {
                self.archive.omit(unit);
            }
            return Ok(());
        }
        let mut compared = unit.clone();
        compared.auxiliary = previous.auxiliary;
        ensure!(
            previous == &compared,
            DomainError::new(ErrorCode::CaptureOwnerConflict, &unit.path)
        );
        previous.auxiliary &= unit.auxiliary;
        if !input_only {
            self.archive.include(&unit.path, &unit.world);
        }
        Ok(())
    }

    pub fn register_role(&mut self, unit: SourceUnit, input_only: bool) -> Result<()> {
        if input_only {
            self.archive.omit(&unit);
        }
        self.register(unit)
    }

    pub fn register(&mut self, unit: SourceUnit) -> Result<()> {
        ensure!(
            safe_path(&unit.path),
            DomainError::new(ErrorCode::UnsafeCapturePath, &unit.path)
        );
        let units = self.by_path.entry(unit.path.clone()).or_default();
        // Once an entry is registered, all worlds at its path share the same bytes.
        if let Some(previous) = units.first() {
            same_content(previous, &unit)?;
        }
        if let Some(previous) = units.iter().find(|s| s.world == unit.world) {
            ensure!(
                previous == &unit,
                DomainError::new(ErrorCode::CaptureOwnerConflict, &unit.path)
            );
            return Ok(());
        }
        // An explicit semantic source supersedes the generic FILES observation.
        if semantic(&unit) {
            let count = units.len();
            units.retain(semantic);
            self.len -= count - units.len();
        } else if units.iter().any(semantic) {
            return Ok(());
        }
        ensure!(
            self.len < 10_000,
            DomainError::new(ErrorCode::CaptureReferenceBudget, "")
        );
        units.push(unit);
        self.len += 1;
        Ok(())
    }
}

fn semantic(unit: &SourceUnit) -> bool {
    !unit.language.is_empty() || !unit.module.is_empty()
}

fn same_content(previous: &SourceUnit, unit: &SourceUnit) -> Result<()> {
    ensure!(
        previous.hash == unit.hash && previous.size == unit.size,
        DomainError::new(ErrorCode::CaptureContentConflict, &unit.path)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::hash;

    fn source(world: &str, auxiliary: bool) -> SourceUnit {
        SourceUnit {
            path: "src/shared.py".into(),
            hash: hash(b"shared"),
            size: 6,
            module: "app".into(),
            world: world.into(),
            scope: "MAIN".into(),
            language: "python".into(),
            auxiliary,
        }
    }

    #[test]
    fn a_unit_control_promotes_only_the_generic_workspace_placeholder() -> Result<()> {
        let mut resource = source("files", false);
        resource.module.clear();
        resource.language.clear();
        resource.scope = "RESOURCE".into();
        let mut control = resource.clone();
        control.scope = "CONTROL".into();
        let mut manifest = CaptureManifest::default();
        manifest.register(resource)?;
        manifest.merge_view(&control, false)?;
        assert_eq!(manifest.get(&control.path, "files"), Some(&control));
        let mut incompatible = control;
        incompatible.scope = "PREPARATION".into();
        assert!(manifest.merge_view(&incompatible, false).is_err());
        Ok(())
    }

    #[test]
    fn independent_views_merge_publication_roles_without_relaxing_local_registration() -> Result<()>
    {
        let mut local = CaptureManifest::default();
        local.register(source("shared", true))?;
        assert!(local.register(source("shared", false)).is_err());
        let mut global = CaptureManifest::default();
        global.merge_view(local.files().next().unwrap(), false)?;
        global.merge_view(&source("shared", false), false)?;
        global.merge_view(&source("shared", true), false)?;
        let mut conflict = source("shared", false);
        conflict.module = "different".into();
        assert!(global.merge_view(&conflict, false).is_err());
        assert_eq!(global.finish().files, [source("shared", false)]);
        Ok(())
    }

    #[test]
    fn same_file_content_and_same_world_ownership_cannot_change() -> Result<()> {
        let mut manifest = CaptureManifest::default();
        manifest.register(source("a", false))?;
        for mut changed in [source("a", true), source("b", false), source("a", false)] {
            if changed.world == "b" {
                changed.hash = hash(b"edited");
            } else if !changed.auxiliary {
                changed.scope = "TEST".into();
            }
            assert!(manifest.register(changed).is_err());
        }
        assert_eq!(manifest.finish().files, [source("a", false)]);
        Ok(())
    }

    #[test]
    fn semantic_worlds_replace_the_placeholder_and_serialize_in_path_world_order() -> Result<()> {
        let mut resource = source("files", false);
        resource.module.clear();
        resource.language.clear();
        resource.scope = "RESOURCE".into();
        let mut manifest = CaptureManifest::default();
        manifest.register(resource)?;
        manifest.register(source("b", true))?;
        manifest.register(source("a", false))?;
        assert_eq!(
            manifest.finish().files,
            [source("a", false), source("b", true)]
        );
        Ok(())
    }
}
