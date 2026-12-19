use super::{BufReader, Context, MAX_FRAME, Message, Path, Read, Result, ensure, p};

pub(super) fn visit(
    path: &Path,
    descriptor: &str,
    check: &dyn Fn() -> Result<()>,
    mut visit: impl FnMut(p::Fact) -> Result<()>,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    let fields: Vec<_> = descriptor.split_ascii_whitespace().collect();
    ensure!(fields.len() == 3, "GO_FACT_DESCRIPTOR");
    let count = fields[0].parse::<u64>()?;
    let size = fields[1].parse::<u64>()?;
    let file =
        codeana_graph_io::reader::open_owned_file(path.parent().context("GO_SCRATCH")?, path)?;
    ensure!(
        size == file.metadata()?.len()
            && (4..=512 << 20).contains(&size)
            && count <= (size - 4) / 5,
        "GO_FACT_SIZE"
    );
    let mut reader = BufReader::new(file);
    let mut head = [0u8; 4];
    reader.read_exact(&mut head)?;
    ensure!(&head == b"GOF1", "GO_FACT_MAGIC");
    let mut digest = Sha256::new();
    digest.update(head);
    let mut remaining = size - 4;
    let mut buffer = vec![];
    let mut encoded = Vec::new();
    for _ in 0..count {
        check()?;
        reader.read_exact(&mut head)?;
        let n = u32::from_be_bytes(head) as usize;
        ensure!(
            (1..=MAX_FRAME).contains(&n) && remaining >= 4 + n as u64,
            "GO_FACT_FRAME"
        );
        remaining -= 4 + n as u64;
        buffer.resize(n, 0);
        reader.read_exact(&mut buffer)?;
        digest.update(head);
        digest.update(&buffer);
        let fact = p::Fact::decode(buffer.as_slice())?;
        encoded.clear();
        fact.encode(&mut encoded)?;
        ensure!(encoded == buffer, "GO_FACT_WIRE");
        visit(fact)?;
    }
    ensure!(
        remaining == 0
            && reader.read(&mut head)? == 0
            && format!("{:x}", digest.finalize()) == fields[2],
        "GO_FACT_DIGEST"
    );
    Ok(())
}
