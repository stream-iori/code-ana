fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut files = ["hello", "task", "worker", "graph", "worker_diagnostics"]
        .map(|s| format!("../../proto/codeana/v1/{s}.proto"))
        .to_vec();
    files.push("../../proto/codeana/typescript/v1/analysis.proto".into());
    tonic_prost_build::configure()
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
    for file in files {
        println!("cargo:rerun-if-changed={file}");
    }
    Ok(())
}
