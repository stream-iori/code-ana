use super::{AnalysisConfig, BTreeMap, BTreeSet, Relation, Result, SourceOwner, ensure};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Batch {
    pub(super) owners: Vec<SourceOwner>,
    pub(super) comments: Vec<crate::comments::Observation>,
    pub(super) comment_gaps: Vec<(SourceOwner, BTreeSet<String>)>,
    pub(super) implementations: Vec<Relation>,
    pub(super) relations: Vec<Relation>,
    pub(super) gaps: Vec<(SourceOwner, BTreeSet<String>)>,
    pub(super) lookups: Vec<(SourceOwner, BTreeSet<String>)>,
}

impl Batch {
    pub fn decode(input: impl std::io::Read, owners: &[SourceOwner]) -> Result<Self> {
        let batch: Self = serde_json::from_reader(input).map_err(|error| {
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::IndexCheckpointMismatch,
                format!("invalid Rust batch: {error}"),
            )
        })?;
        batch.validate(owners)?;
        Ok(batch)
    }

    pub fn encode(&self, output: impl std::io::Write) -> Result<()> {
        serde_json::to_writer(output, self)?;
        Ok(())
    }

    pub(super) fn validate(&self, owners: &[SourceOwner]) -> Result<()> {
        let selected: BTreeSet<_> = owners
            .iter()
            .map(|(path, world)| (path.as_str(), world.as_str()))
            .collect();
        ensure!(
            self.owners == owners
                && self
                    .implementations
                    .iter()
                    .chain(&self.relations)
                    .all(|r| selected.contains(&(r.file.as_str(), r.world.as_str())))
                && self
                    .comments
                    .iter()
                    .all(|c| selected
                        .contains(&(c.fact.source_file.as_str(), c.fact.world.as_str())))
                && self
                    .comment_gaps
                    .iter()
                    .chain(&self.gaps)
                    .chain(&self.lookups)
                    .all(|(owner, _)| selected.contains(&(owner.0.as_str(), owner.1.as_str()))),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::IndexCheckpointMismatch,
                "Rust batch owners changed"
            )
        );
        Ok(())
    }
}

pub type BatchHandler<'a> =
    dyn FnMut(&str, &[SourceOwner], &mut dyn FnMut() -> Result<Batch>) -> Result<Batch> + 'a;

pub fn checkpoint_batches(config: &AnalysisConfig) -> Vec<Vec<SourceOwner>> {
    if config.mode != codeana_model::rust::RustAnalysisMode::Semantic {
        return Vec::new();
    }
    let published: BTreeMap<_, _> = config
        .inputs
        .crates
        .iter()
        .filter(|input| input.publish)
        .map(|input| (&input.id, &input.world))
        .collect();
    let mut worlds = BTreeMap::<_, BTreeSet<_>>::new();
    for file in &config.files {
        for id in &file.crates {
            if let Some(world) = published.get(id) {
                let owner = (file.path.clone(), (*world).clone());
                if !config.excluded.contains(&owner) {
                    worlds.entry(*world).or_default().insert(owner);
                }
            }
        }
    }
    let mut batches = Vec::new();
    for owners in worlds.into_values() {
        let owners: Vec<_> = owners.into_iter().collect();
        batches.extend(owners.chunks(64).map(<[SourceOwner]>::to_vec));
    }
    if batches.len() == 1 && batches[0].len() > 1 {
        let middle = batches[0].len().div_ceil(2);
        let second = batches[0].split_off(middle);
        batches.push(second);
    }
    batches
}
