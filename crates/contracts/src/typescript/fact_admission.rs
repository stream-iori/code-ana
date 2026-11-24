use anyhow::{Context, Result, ensure};
use prost::encoding::{WireType, decode_key, decode_varint};

enum Wire {
    Bytes,
    Bool,
    Uint32,
    Uint64,
    Message(&'static [Field]),
}

struct Field(u32, bool, Wire);

const RECORDS: &[Field] = include!(concat!(env!("OUT_DIR"), "/typescript-fact-fields.rs"));

/// Count present protobuf values before the worker allocates decoded facts.
pub fn admit_fact(mut bytes: &[u8]) -> Result<u64> {
    let (tag, wire) = decode_key(&mut bytes)?;
    let record = field(RECORDS, tag).context("TYPESCRIPT_FACT_WIRE_RECORD")?;
    let Wire::Message(fields) = record.2 else {
        unreachable!("Fact variants are checked when generating the schema")
    };
    ensure!(
        wire == WireType::LengthDelimited,
        "TYPESCRIPT_FACT_WIRE_RECORD"
    );
    let data = payload(&mut bytes)?;
    ensure!(bytes.is_empty(), "TYPESCRIPT_FACT_WIRE_OUTCOME");
    message(data, fields)
}

fn field(schema: &[Field], tag: u32) -> Option<&Field> {
    let index = schema.binary_search_by_key(&tag, |field| field.0).ok()?;
    Some(&schema[index])
}

fn payload<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8]> {
    let size = usize::try_from(decode_varint(bytes)?)?;
    let (value, tail) = bytes
        .split_at_checked(size)
        .context("TYPESCRIPT_FACT_WIRE_LENGTH")?;
    *bytes = tail;
    Ok(value)
}

fn message(mut bytes: &[u8], schema: &[Field]) -> Result<u64> {
    let mut seen = 0u64;
    let mut fields = 1;
    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes)?;
        let Field(_, repeated, kind) = field(schema, tag).context("TYPESCRIPT_FACT_WIRE_FIELD")?;
        let bit = 1 << tag;
        ensure!(
            seen & bit == 0 || *repeated,
            "TYPESCRIPT_FACT_WIRE_DUPLICATE"
        );
        seen |= bit;
        match kind {
            Wire::Bytes | Wire::Message(_) => {
                ensure!(
                    wire == WireType::LengthDelimited,
                    "TYPESCRIPT_FACT_WIRE_TYPE"
                );
                let data = payload(&mut bytes)?;
                if let Wire::Message(fields_schema) = kind {
                    fields += message(data, fields_schema)?;
                }
            }
            Wire::Bool | Wire::Uint32 | Wire::Uint64 => {
                ensure!(wire == WireType::Varint, "TYPESCRIPT_FACT_WIRE_TYPE");
                let value = decode_varint(&mut bytes)?;
                match kind {
                    Wire::Bool => ensure!(value <= 1, "TYPESCRIPT_FACT_WIRE_BOOL"),
                    Wire::Uint32 => ensure!(value <= u32::MAX.into(), "TYPESCRIPT_FACT_WIRE_DEPTH"),
                    _ => {}
                }
            }
        }
        fields += 1;
    }
    Ok(fields)
}
