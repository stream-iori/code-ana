use super::{
    BTreeSet, DependencyFailure, Document, MAX_RESPONSE, Node, ParsingOptions, Read,
    failure_details, fs, hash, inside, relative,
};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(super) fn parse(text: &str) -> Result<Document<'_>> {
    ensure!(
        !text.to_ascii_uppercase().contains("<!DOCTYPE")
            && !text.to_ascii_uppercase().contains("<!ENTITY"),
        codeana_model::DomainError::new(codeana_model::ErrorCode::MavenResponseEntity, "")
    );
    Ok(Document::parse_with_options(
        text,
        ParsingOptions {
            nodes_limit: 1_000_000,
            ..Default::default()
        },
    )?)
}
pub(super) fn attr<'a, 'i>(node: Node<'a, 'i>, key: &str) -> Result<&'a str> {
    node.attribute(key)
        .with_context(|| format!("MAVEN_RESPONSE_ATTRIBUTE: {key}"))
}
pub(super) fn children<'a, 'i>(
    node: Node<'a, 'i>,
    name: &'a str,
) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children()
        .filter(move |n| n.is_element() && n.tag_name().name() == name)
}
pub(super) fn response(directory: &Path, name: &str, nonce: &str) -> Result<(String, String)> {
    let path = directory.join(format!("{name}.xml"));
    let receipt = directory.join(format!("{name}.sha256"));
    ensure!(
        path.is_file()
            && fs::metadata(&path)?.len() <= MAX_RESPONSE
            && receipt.is_file()
            && fs::metadata(&receipt)?.len() <= 128,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::MavenReceiptMissingOrOversized,
            ""
        )
    );
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(MAX_RESPONSE + 1)
        .read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= MAX_RESPONSE,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::MavenReceiptMissingOrOversized,
            ""
        )
    );
    let digest = hash(&data);
    ensure!(
        fs::read_to_string(receipt)?.trim() == digest,
        codeana_model::DomainError::new(codeana_model::ErrorCode::MavenReceiptChecksum, "")
    );
    let text = String::from_utf8(data)?;
    let document = parse(&text)?;
    let root = document.root_element();
    ensure!(
        root.has_tag_name(if name == "dependency-failure" {
            "maven-dependency-failure"
        } else {
            "maven-inputs"
        }) && root.attribute("format") == Some("maven-inputs-v2")
            && root.attribute("nonce") == Some(nonce),
        codeana_model::DomainError::new(codeana_model::ErrorCode::MavenReceiptIdentity, "")
    );
    Ok((text, digest))
}
pub(super) fn write_utf(out: &mut Vec<u8>, text: &str) -> Result<()> {
    let mut bytes = Vec::new();
    for c in text.encode_utf16() {
        if (1..=127).contains(&c) {
            bytes.push(c as u8);
        } else if c <= 2047 {
            bytes.extend([192 | (c >> 6) as u8, 128 | (c & 63) as u8]);
        } else {
            bytes.extend([
                224 | (c >> 12) as u8,
                128 | ((c >> 6) & 63) as u8,
                128 | (c & 63) as u8,
            ]);
        }
    }
    ensure!(
        bytes.len() <= 65535,
        "Maven selection path exceeds protocol budget"
    );
    out.extend((bytes.len() as u16).to_be_bytes());
    out.extend(bytes);
    Ok(())
}
#[allow(clippy::too_many_arguments)] // Receipt identity spans the immutable export attempt and its current selection.
pub(super) fn dependency_failure(
    directory: &Path,
    nonce: &str,
    round: usize,
    metadata_hash: &str,
    root: &Path,
    names: &BTreeMap<PathBuf, String>,
    attempted: &BTreeSet<PathBuf>,
) -> Result<(DependencyFailure, String)> {
    let (text, digest) = response(directory, "dependency-failure", nonce)?;
    let document = parse(&text)?;
    let node = document.root_element();
    ensure!(
        attr(node, "round")?.parse::<usize>()? == round
            && attr(node, "metadata-sha256")? == metadata_hash,
        "MAVEN_FAILURE_IDENTITY"
    );
    let (metadata, current_hash) = response(directory, "metadata", nonce)?;
    ensure!(current_hash == metadata_hash, "MAVEN_METADATA_CHANGED");
    let path = inside(root, attr(node, "directory")?)?;
    ensure!(attempted.contains(&path), "MAVEN_FAILURE_MODULE");
    let module = names.get(&path).context("MAVEN_FAILURE_MODULE")?.clone();
    let pom = inside(root, attr(node, "pom")?)?;
    let model = parse(&metadata)?;
    let owner = children(model.root_element(), "module")
        .find(|m| m.attribute("directory") == path.to_str())
        .context("MAVEN_FAILURE_MODULE")?;
    ensure!(owner.attribute("pom") == pom.to_str(), "MAVEN_FAILURE_POM");
    // Do not assume the effective POM is literally <module>/pom.xml.
    ensure!(
        children(owner, "model-input").any(|i| i.attribute("path") == pom.to_str()),
        "MAVEN_FAILURE_POM"
    );
    if directory.join("inputs.xml").exists() {
        let (inputs, _) = response(directory, "inputs", nonce)?;
        let inputs = parse(&inputs)?;
        ensure!(
            attr(inputs.root_element(), "round")?
                .parse::<usize>()?
                .checked_add(1)
                == Some(round),
            "MAVEN_CONFLICTING_TERMINAL"
        );
    }
    Ok((
        DependencyFailure {
            module,
            pom: relative(root, &pom)?,
            coordinate: failure_details(attr(node, "coordinate")?),
            reason: failure_details(node.text().unwrap_or_default()),
            round: round as u32,
        },
        digest,
    ))
}
