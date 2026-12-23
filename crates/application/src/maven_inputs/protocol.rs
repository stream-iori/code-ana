use super::{Document, MAX_RESPONSE, Node, ParsingOptions, Read, fs, hash};
use anyhow::{Context, Result, ensure};
use std::path::Path;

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
        root.has_tag_name("maven-inputs")
            && root.attribute("format") == Some("maven-inputs-v3")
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
