use prost::Message;
use prost_types::{
    DescriptorProto, FileDescriptorSet,
    field_descriptor_proto::{Label, Type},
};
use std::{error::Error, fmt::Write, fs, path::Path};

const TS_PACKAGE: &str = "codeana.typescript.v1";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut files = ["hello", "task", "worker", "graph", "worker_diagnostics"]
        .map(|s| format!("../../proto/codeana/v1/{s}.proto"))
        .to_vec();
    files.push("../../proto/codeana/typescript/v1/analysis.proto".into());
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR missing")?);
    let descriptor = output.join("codeana-proto.bin");
    tonic_prost_build::configure()
        .file_descriptor_set_path(&descriptor)
        .boxed("codeana.worker.v1.BuildContext.details.java")
        .boxed("codeana.worker.v1.Discover.config.java")
        .boxed("codeana.worker.v1.Discover.config.rust")
        .boxed("codeana.worker.v1.Discover.config.python")
        .boxed("codeana.worker.v1.Discover.config.typescript")
        .boxed("codeana.worker.v1.Discover.analysis_grant")
        .type_attribute(".", "#[derive(serde::Serialize, serde::Deserialize)]")
        .type_attribute(
            "codeana.v1.QueryBatchRequest",
            "#[serde(default, deny_unknown_fields)]",
        )
        .field_attribute(
            "codeana.v1.QueryBatchRequest.compact_text",
            "#[serde(skip)]",
        )
        .type_attribute(
            "codeana.v1.QueryBatchBranch",
            "#[serde(default, deny_unknown_fields)]",
        )
        .type_attribute(
            "codeana.v1.QueryBatchJoin",
            "#[serde(default, deny_unknown_fields)]",
        )
        .field_attribute(
            "codeana.worker.v1.SourceUnit.auxiliary",
            "#[serde(default)]",
        )
        .field_attribute(
            "codeana.worker.v1.JavaContext.prerequisite",
            "#[serde(default)]",
        )
        .field_attribute(
            "codeana.v1.Evidence.resource_usage",
            "#[serde(default, skip_serializing_if = \"Option::is_none\")]",
        )
        .compile_protos(&files, &["../../proto".to_string()])?;
    generate_fact_admission(&descriptor, &output)?;
    for file in files {
        println!("cargo:rerun-if-changed={file}");
    }
    Ok(())
}

fn generate_fact_admission(descriptor: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let descriptor = FileDescriptorSet::decode(fs::read(descriptor)?.as_slice())?;
    let schema = &descriptor
        .file
        .iter()
        .find(|file| file.package.as_deref() == Some(TS_PACKAGE))
        .ok_or("TypeScript protobuf descriptor missing")?
        .message_type;
    let fact = schema
        .iter()
        .find(|message| message.name() == "Fact")
        .ok_or("Fact descriptor missing")?;
    if fact.oneof_decl.len() != 1
        || fact
            .field
            .iter()
            .any(|f| f.oneof_index != Some(0) || f.r#type() != Type::Message)
    {
        return Err("Fact must be a oneof of message records".into());
    }
    let mut generated = String::new();
    fact_fields(&mut generated, schema, fact, 0)?;
    fs::write(output.join("typescript-fact-fields.rs"), generated)?;
    Ok(())
}

fn fact_fields(
    output: &mut String,
    schema: &[DescriptorProto],
    message: &DescriptorProto,
    depth: usize,
) -> Result<(), Box<dyn Error>> {
    if depth > 8 {
        return Err("TypeScript fact schema has excessive nesting or a cycle".into());
    }
    let mut fields = message.field.iter().collect::<Vec<_>>();
    fields.sort_unstable_by_key(|field| field.number());
    output.push_str("&[");
    for field in fields {
        let tag = field.number();
        let repeated = field.label() == Label::Repeated;
        let kind = match (field.r#type(), repeated) {
            (Type::String | Type::Bytes, _) => "Bytes",
            (Type::Bool, false) => "Bool",
            (Type::Uint32, false) => "Uint32",
            (Type::Uint64, false) => "Uint64",
            (Type::Message, _) => "Message",
            _ => {
                return Err(format!(
                    "TypeScript fact requires explicit admission for {}",
                    field.name()
                )
                .into());
            }
        };
        if !(1..64).contains(&tag)
            || field.proto3_optional.unwrap_or(false)
            || depth != 0 && field.oneof_index.is_some()
        {
            return Err(format!("Unsupported TypeScript fact field shape {}", field.name()).into());
        }
        write!(output, "Field({tag}, {repeated}, Wire::{kind}")?;
        if field.r#type() == Type::Message {
            let name = field
                .type_name()
                .strip_prefix(".codeana.typescript.v1.")
                .ok_or("TypeScript fact message must belong to its protocol package")?;
            let child = schema
                .iter()
                .find(|candidate| candidate.name() == name)
                .ok_or("TypeScript fact nested message missing")?;
            output.push('(');
            fact_fields(output, schema, child, depth + 1)?;
            output.push(')');
        }
        output.push_str("),");
    }
    output.push(']');
    Ok(())
}
