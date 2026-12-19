//! Explicit Maven discovery. Indexing only consumes the resulting immutable manifest.
use anyhow::{Context, Result, bail, ensure};
use codeana_config::java_inputs::{
    Artifact, DependencyFailure, DependencyInput, DependencyMode, ExportReceipt, InputModule,
    InputRoot, JavaInputs,
};
use codeana_model::{hash, hash_file};
use roxmltree::{Document, Node, ParsingOptions};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::AtomicBool,
    thread,
};
mod model;
mod process;
mod protocol;

use model::assemble_export;
use process::Session;
use protocol::{attr, children, dependency_failure, parse, response, write_utf};

#[derive(Debug, thiserror::Error)]
enum MavenFailure {
    #[error("Maven executable required")]
    MissingExecutable,
    #[error("pom.xml required inside project")]
    MissingPom,
    #[error("MAVEN_INPUTS_FAILED status={status}: {log}")]
    Exited {
        status: std::process::ExitStatus,
        log: String,
    },
}

pub(crate) fn permits_files_only(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<MavenFailure>() {
        Some(MavenFailure::MissingExecutable | MavenFailure::MissingPom) => true,
        Some(MavenFailure::Exited { status, .. }) => status.code().is_some_and(|code| code != 0),
        None => false,
    }
}

#[test]
fn files_only_requires_a_typed_recoverable_failure() {
    use std::os::unix::process::ExitStatusExt;
    for cause in [MavenFailure::MissingExecutable, MavenFailure::MissingPom] {
        assert!(!permits_files_only(&anyhow::anyhow!(cause.to_string())));
        assert!(permits_files_only(
            &anyhow::Error::new(cause).context("discovery")
        ));
    }
    for (raw, expected) in [(0, false), (9, false), (256, true)] {
        let cause = MavenFailure::Exited {
            status: std::process::ExitStatus::from_raw(raw),
            log: String::new(),
        };
        assert_eq!(permits_files_only(&cause.into()), expected);
    }
}

const MAX_RESPONSE: u64 = 32 * 1024 * 1024;
const MAX_LOG: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub project: PathBuf,
    pub manifest: Option<PathBuf>,
    pub output: PathBuf,
    pub maven: String,
    pub settings: Option<PathBuf>,
    pub profiles: Vec<String>,
    pub modules: Vec<String>,
    pub scopes: Vec<String>,
    pub offline: bool,
    pub source_only: bool,
    pub timeout: u64,
    pub extension: Option<PathBuf>,
    pub java_home: Option<PathBuf>,
}
fn resolve(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    if absolute.exists() {
        return Ok(absolute.canonicalize()?);
    }
    let parent = absolute.parent().context(codeana_model::DomainError::new(
        codeana_model::ErrorCode::MavenInputPath,
        "",
    ))?;
    let name = absolute
        .file_name()
        .context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::MavenInputPath,
            "",
        ))?;
    Ok(resolve(parent)?.join(name))
}
fn inside(root: &Path, value: &str) -> Result<PathBuf> {
    let path = resolve(Path::new(value))?;
    ensure!(
        path.starts_with(root),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::MavenInputOutsideProject,
            format!("{}", path.display())
        )
    );
    Ok(path)
}
fn relative(root: &Path, path: &Path) -> Result<String> {
    let value = path.strip_prefix(root)?.to_string_lossy();
    Ok(if value.is_empty() {
        ".".into()
    } else {
        value.into_owned()
    })
}
fn relative_root(module: &Path, path: &Path) -> String {
    let a: Vec<_> = module.components().collect();
    let b: Vec<_> = path.components().collect();
    let shared = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in shared..a.len() {
        out.push("..");
    }
    for part in &b[shared..] {
        out.push(part.as_os_str());
    }
    if out.as_os_str().is_empty() {
        ".".into()
    } else {
        out.to_string_lossy().into_owned()
    }
}
fn executable(value: &str) -> Result<PathBuf> {
    let direct = Path::new(value);
    if direct.is_file() {
        return Ok(direct.canonicalize()?);
    }
    for directory in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let path = directory.join(value);
        if path.is_file() {
            return Ok(path.canonicalize()?);
        }
    }
    bail!(MavenFailure::MissingExecutable)
}
fn prerequisite_modules(
    xml: &str,
    root: &Path,
    names: &BTreeMap<PathBuf, String>,
    selected: &BTreeSet<PathBuf>,
    tests: bool,
) -> Result<BTreeSet<PathBuf>> {
    let document = parse(xml)?;
    let mut modules = BTreeMap::new();
    for node in children(document.root_element(), "module") {
        let directory = inside(root, attr(node, "directory")?)?;
        ensure!(
            names.contains_key(&directory) && modules.insert(directory, node).is_none(),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenModuleInventoryChanged,
                ""
            )
        );
    }
    ensure!(
        modules.len() == names.len(),
        codeana_model::DomainError::new(codeana_model::ErrorCode::MavenModuleInventoryChanged, "")
    );
    let mut queue: VecDeque<_> = selected.iter().cloned().collect();
    let mut visited = BTreeSet::new();
    let mut pending = BTreeSet::new();
    while let Some(directory) = queue.pop_front() {
        if !visited.insert(directory.clone()) {
            continue;
        }
        let node = *modules
            .get(&directory)
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenPrerequisiteModule,
                "",
            ))?;
        if node.attribute("resolved") != Some("true") {
            ensure!(
                !selected.contains(&directory),
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::MavenSelectedClasspathRequired,
                    ""
                )
            );
            pending.insert(directory);
            continue;
        }
        for tag in ["main-dependencies", "test-dependencies"] {
            if tag == "test-dependencies" && !(tests && selected.contains(&directory)) {
                continue;
            }
            if let Some(section) = children(node, tag).next() {
                for dependency in children(section, "reactor") {
                    let parent = inside(root, attr(dependency, "directory")?)?;
                    ensure!(
                        modules.contains_key(&parent),
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::MavenPrerequisiteModule,
                            ""
                        )
                    );
                    queue.push_back(parent);
                }
            }
        }
    }
    Ok(pending)
}

fn unique(values: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    values
        .iter()
        .filter(|s| seen.insert((*s).clone()))
        .cloned()
        .collect()
}

pub(crate) use crate::input_process::failure_details;

fn controls(root: &Path) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if root.join(".mvn").is_dir() {
        for item in walkdir::WalkDir::new(root.join(".mvn")) {
            let item = item?;
            if item.file_type().is_file() {
                out.insert(relative(root, item.path())?, hash_file(item.path())?);
            }
        }
    }
    Ok(out)
}
fn extension(options: &ExportOptions) -> Result<PathBuf> {
    if let Some(p) = &options.extension {
        return Ok(p.canonicalize()?);
    }
    let exe = std::env::current_exe()?;
    let base = exe.parent().context(codeana_model::DomainError::new(
        codeana_model::ErrorCode::MavenExtension,
        "",
    ))?;
    for p in [
        base.join("lib/java/maven-input-worker.jar"),
        base.join("../lib/java/maven-input-worker.jar"),
    ] {
        if p.is_file() {
            return Ok(p.canonicalize()?);
        }
    }
    if cfg!(debug_assertions) {
        let dev = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../lang-java-adaptor/target/maven-input-worker.jar");
        if dev.is_file() {
            return Ok(dev.canonicalize()?);
        }
    }
    bail!("Maven extension missing; run scripts/build-java-maven.sh")
}

struct PreparedExport {
    root: PathBuf,
    output: PathBuf,
    scopes: Vec<String>,
    profiles: Vec<String>,
    extension: PathBuf,
    external: BTreeMap<String, String>,
    control: BTreeMap<String, String>,
    tmp: tempfile::TempDir,
    nonce: String,
    tests: bool,
    command: Command,
}
struct ExportDiscovery {
    names: BTreeMap<PathBuf, String>,
    selected: BTreeSet<PathBuf>,
    metadata_hash: String,
    inputs: String,
    inputs_hash: String,
    failed: Option<(DependencyFailure, String)>,
    classpath_rounds: u32,
}
pub fn export(options: &ExportOptions, cancel: &AtomicBool) -> Result<JavaInputs> {
    let mut prepared = prepare_export(options)?;
    let mut session = Session::start(&mut prepared.command, &prepared.nonce, options.timeout)?;
    session.ready(cancel)?;
    let discovered = discover_export(&prepared, &mut session, options, cancel)?;
    let output = prepared.output.clone();
    let (result, _scratch) = assemble_export(prepared, discovered, &session, options, cancel)?;
    write_export(&output, &result, &session, cancel)?;
    Ok(result)
}

pub fn preflight_destinations(output: &Path, receipt: Option<&Path>) -> Result<()> {
    let output = new_output_path(output)?;
    if let Some(receipt) = receipt {
        ensure!(
            output != resolve(receipt)?,
            "--output and --export require distinct destinations"
        );
    }
    Ok(())
}

fn new_output_path(path: &Path) -> Result<PathBuf> {
    let output = resolve(path)?;
    match fs::symlink_metadata(&output) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(output),
        Err(error) => Err(error.into()),
        Ok(_) => bail!("output must not exist: {}", output.display()),
    }
}

fn prepare_export(options: &ExportOptions) -> Result<PreparedExport> {
    let root = options.project.canonicalize()?;
    let output = new_output_path(&options.output)?;
    let manifest = options
        .manifest
        .clone()
        .unwrap_or_else(|| root.join("pom.xml"));
    ensure!(manifest.is_file(), MavenFailure::MissingPom);
    ensure!(
        manifest.canonicalize()?.starts_with(&root),
        "pom.xml required inside project"
    );
    ensure!(
        (1..=3600).contains(&options.timeout),
        "timeout must be 1..3600 seconds"
    );
    let scopes = unique(&options.scopes);
    ensure!(
        !scopes.is_empty() && scopes.iter().all(|s| s == "MAIN" || s == "TEST"),
        "scope must be MAIN or TEST"
    );
    let profiles = unique(&options.profiles);
    ensure!(
        profiles.iter().all(|p| !p.is_empty() && !p.contains(',')),
        "invalid profile name"
    );
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME missing")?);
    let maven = executable(&options.maven)?;
    let extension = extension(options)?;
    let java = options
        .java_home
        .clone()
        .or_else(|| std::env::var_os("CODEANA_JAVA8_HOME").map(PathBuf::from))
        .unwrap_or_else(|| home.join(".sdkman/candidates/java/8.0.492-zulu"))
        .canonicalize()?;
    ensure!(
        java.join("lib/tools.jar").is_file(),
        "SDKMAN Java 8 JDK required for Maven input discovery"
    );
    let mut external = BTreeMap::new();
    for p in [&maven, &extension, &java.join("release")] {
        external.insert(p.to_string_lossy().into_owned(), hash_file(p)?);
    }
    let settings = options
        .settings
        .clone()
        .unwrap_or_else(|| home.join(".m2/settings.xml"));
    ensure!(
        options.settings.is_none() || settings.is_file(),
        "explicit Maven settings file missing"
    );
    for p in [
        settings.clone(),
        maven
            .parent()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenHome,
                "",
            ))?
            .parent()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenHome,
                "",
            ))?
            .join("conf/settings.xml"),
    ] {
        if p.is_file() {
            let p = p.canonicalize()?;
            external.insert(p.to_string_lossy().into_owned(), hash_file(&p)?);
        }
    }
    let mut control = controls(&root)?;
    let entry = manifest.parent().context("MAVEN_ENTRY_PARENT")?;
    for directory in entry.ancestors().take_while(|p| p.starts_with(&root)) {
        if directory != root {
            for (path, sha) in controls(directory)? {
                control.insert(relative(&root, &directory.join(path))?, sha);
            }
        }
    }
    let tmp = tempfile::Builder::new()
        .prefix("codeana-maven-export-")
        .tempdir()?;
    let nonce = uuid::Uuid::new_v4().to_string();
    let tests = scopes.iter().any(|s| s == "TEST");
    let mut command = Command::new(&maven);
    command
        .current_dir(entry)
        .args(["-B", "-q", "-Dstyle.color=never"]);
    for key in [
        "JAVA_TOOL_OPTIONS",
        "_JAVA_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "MAVEN_OPTS",
        "MAVEN_ARGS",
    ] {
        command.env_remove(key);
    }
    let paths = std::env::join_paths(std::iter::once(java.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))?;
    command
        .env("JAVA_HOME", &java)
        .env("PATH", paths)
        .env("MAVEN_OPTS", "-Xmx512m");
    if options.settings.is_some() {
        command.arg("-s").arg(settings.canonicalize()?);
    }
    if !profiles.is_empty() {
        command.arg("-P").arg(profiles.join(","));
    }
    if options.offline {
        command.arg("-o");
    }
    command.arg("-f").arg(&manifest);
    command
        .arg(format!("-Dmaven.ext.class.path={}", extension.display()))
        .arg(format!("-Dcodeana.inputs.output={}", tmp.path().display()))
        .arg(format!("-Dcodeana.inputs.project={}", root.display()))
        .arg("-Dcodeana.inputs.interactive=true")
        .arg(format!("-Dcodeana.inputs.resolve={}", !options.source_only))
        .arg(format!("-Dcodeana.inputs.tests={tests}"))
        .arg(format!("-Dcodeana.inputs.nonce={nonce}"))
        .arg("validate");
    Ok(PreparedExport {
        root,
        output,
        scopes,
        profiles,
        extension,
        external,
        control,
        tmp,
        nonce,
        tests,
        command,
    })
}
fn discover_export(
    prepared: &PreparedExport,
    session: &mut Session,
    options: &ExportOptions,
    cancel: &AtomicBool,
) -> Result<ExportDiscovery> {
    let root = &prepared.root;
    let tmp = &prepared.tmp;
    let nonce = &prepared.nonce;
    let tests = prepared.tests;
    let (metadata, metadata_hash) = response(tmp.path(), "metadata", nonce)?;
    let meta = parse(&metadata)?;
    let inventory: Vec<_> = children(meta.root_element(), "module").collect();
    ensure!(
        !inventory.is_empty() && inventory.len() <= 256,
        codeana_model::DomainError::new(codeana_model::ErrorCode::MavenModuleBudget, "")
    );
    let mut names = BTreeMap::new();
    for node in &inventory {
        let path = inside(root, attr(*node, "directory")?)?;
        let rel = relative(root, &path)?;
        let name = if rel == "." {
            attr(*node, "coordinate")?
                .split(':')
                .nth(1)
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::MavenCoordinate,
                    "",
                ))?
                .into()
        } else {
            rel
        };
        ensure!(
            names.insert(path, name).is_none(),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenDuplicateModuleDirectory,
                ""
            )
        );
    }
    let mut selected = BTreeSet::new();
    for label in &options.modules {
        let found: Vec<_> = names
            .iter()
            .filter(|(p, n)| label == *n || relative(root, p).is_ok_and(|s| &s == label))
            .collect();
        ensure!(
            found.len() == 1,
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenModuleSelection,
                label.to_string()
            )
        );
        selected.insert(found[0].0.clone());
    }
    if options.modules.is_empty() {
        selected.extend(names.keys().cloned());
    }
    let mut selection = 0x414d5331u32.to_be_bytes().to_vec();
    write_utf(&mut selection, nonce)?;
    selection.push(u8::from(tests));
    selection.extend((selected.len() as u32).to_be_bytes());
    for p in &selected {
        write_utf(&mut selection, &p.to_string_lossy())?;
    }
    session.selection(&selection, cancel)?;
    let mut classpath_rounds = 0;
    let mut attempted = selected.clone();
    let mut failed = None;
    for round in 0..=256 {
        if !session.classpath_ready(round, cancel)? {
            ensure!(!options.source_only, "MAVEN_UNEXPECTED_DEPENDENCY_FAILURE");
            failed = Some(dependency_failure(
                tmp.path(),
                nonce,
                round,
                &metadata_hash,
                root,
                &names,
                &attempted,
            )?);
            break;
        }
        let (candidate, _) = response(tmp.path(), "inputs", nonce)?;
        ensure!(
            attr(parse(&candidate)?.root_element(), "round")?.parse::<usize>()? == round,
            "MAVEN_RESPONSE_ROUND"
        );
        let pending = if options.source_only {
            BTreeSet::new()
        } else {
            prerequisite_modules(&candidate, root, &names, &selected, tests)?
        };
        let mut frame = 0x414d5031u32.to_be_bytes().to_vec();
        write_utf(&mut frame, nonce)?;
        frame.extend((pending.len() as u32).to_be_bytes());
        for directory in &pending {
            write_utf(&mut frame, &directory.to_string_lossy())?;
        }
        attempted.extend(pending.iter().cloned());
        session.selection(&frame, cancel)?;
        if pending.is_empty() {
            break;
        }
        ensure!(
            round < 256,
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenPrerequisiteRoundBudget,
                ""
            )
        );
        classpath_rounds += 1;
    }
    session.finish(cancel)?;
    ensure!(
        failed.is_some() || !tmp.path().join("dependency-failure.xml").exists(),
        "MAVEN_UNEXPECTED_DEPENDENCY_FAILURE"
    );
    if let Some((failure, digest)) = &failed {
        let (confirmed, confirmed_digest) = dependency_failure(
            tmp.path(),
            nonce,
            failure.round as usize,
            &metadata_hash,
            root,
            &names,
            &attempted,
        )?;
        ensure!(
            confirmed_digest == *digest
                && serde_json::to_vec(&confirmed)? == serde_json::to_vec(failure)?,
            "MAVEN_FAILURE_CHANGED"
        );
    }
    let (inputs, inputs_hash) = response(
        tmp.path(),
        if failed.is_some() {
            "metadata"
        } else {
            "inputs"
        },
        nonce,
    )?;
    if failed.is_some() {
        ensure!(inputs_hash == metadata_hash, "MAVEN_METADATA_CHANGED");
    }
    Ok(ExportDiscovery {
        names,
        selected,
        metadata_hash,
        inputs,
        inputs_hash,
        failed,
        classpath_rounds,
    })
}
fn write_export(
    output: &Path,
    result: &JavaInputs,
    session: &Session,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut encoded = serde_json::to_vec_pretty(&result)?;
    encoded.push(b'\n');
    ensure!(
        encoded.len() as u64 <= MAX_RESPONSE,
        codeana_model::DomainError::new(codeana_model::ErrorCode::MavenManifestBudget, "")
    );
    if let Some(p) = output.parent() {
        fs::create_dir_all(p)?;
    }
    session.check(cancel)?;
    crate::presentation::export_file(output, &encoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    #[test]
    fn dependency_receipt_requires_current_model_scope_and_round() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let directory = root.join("receipt");
        fs::create_dir(&directory).unwrap();
        let pom = root.join("pom.xml");
        fs::write(&pom, "<project/>").unwrap();
        let metadata = format!(
            "<maven-inputs format=\"maven-inputs-v2\" nonce=\"ok\"><module directory=\"{}\" pom=\"{1}\"><model-input path=\"{}\"/></module></maven-inputs>",
            root.display(),
            pom.display()
        );
        let write = |name: &str, text: &str| {
            fs::write(directory.join(format!("{name}.xml")), text).unwrap();
            fs::write(directory.join(format!("{name}.sha256")), hash(text)).unwrap();
        };
        write("metadata", &metadata);
        let receipt = format!(
            "<maven-dependency-failure format=\"maven-inputs-v2\" nonce=\"ok\" round=\"1\" metadata-sha256=\"{}\" directory=\"{}\" pom=\"{}\" coordinate=\"fixture:missing:1\">offline</maven-dependency-failure>",
            hash(&metadata),
            root.display(),
            pom.display()
        );
        let names = BTreeMap::from([(root.clone(), "app".into())]);
        let attempted = BTreeSet::from([root.clone()]);
        write("dependency-failure", &receipt);
        write(
            "inputs",
            "<maven-inputs format=\"maven-inputs-v2\" nonce=\"ok\" round=\"0\"/>",
        );
        assert_eq!(
            dependency_failure(
                &directory,
                "ok",
                1,
                &hash(&metadata),
                &root,
                &names,
                &attempted
            )
            .unwrap()
            .0
            .module,
            "app"
        );
        for changed in [
            receipt.replace("nonce=\"ok\"", "nonce=\"wrong\""),
            receipt.replace("round=\"1\"", "round=\"0\""),
            receipt.replace(&hash(&metadata), &"0".repeat(64)),
            receipt.replace("pom.xml", "other.xml"),
        ] {
            write("dependency-failure", &changed);
            assert!(
                dependency_failure(
                    &directory,
                    "ok",
                    1,
                    &hash(&metadata),
                    &root,
                    &names,
                    &attempted
                )
                .is_err()
            );
        }
        write("dependency-failure", &receipt);
        assert!(
            dependency_failure(
                &directory,
                "ok",
                1,
                &hash(&metadata),
                &root,
                &names,
                &BTreeSet::new()
            )
            .is_err()
        );
        write(
            "inputs",
            "<maven-inputs format=\"maven-inputs-v2\" nonce=\"ok\" round=\"1\"/>",
        );
        assert!(
            dependency_failure(
                &directory,
                "ok",
                1,
                &hash(&metadata),
                &root,
                &names,
                &attempted
            )
            .is_err()
        );
        write(
            "metadata",
            &metadata.replace("module directory", "module changed=\"true\" directory"),
        );
        assert!(
            dependency_failure(
                &directory,
                "ok",
                1,
                &hash(&metadata),
                &root,
                &names,
                &attempted
            )
            .is_err()
        );
    }

    #[test]
    fn dependency_failure_text_is_bounded_and_sanitized() {
        let value = failure_details(&format!(
            "\u{1b}[31moffline https://user:secret@repo/path\u{1b}[0m\nPicked up JAVA_TOOL_OPTIONS: secret\n[ERROR] Re-run Maven using -X\n{}",
            "汉".repeat(5000)
        ));
        assert!(value.starts_with("offline <repository>"));
        assert!(!value.contains("secret") && !value.contains("-X") && value.len() <= 4096);
    }

    #[test]
    fn terminal_markers_reject_duplicates_conflicts_and_out_of_order_rounds() {
        for events in [
            "CODEANA_MAVEN_INPUTS_READY:nonce\nCODEANA_MAVEN_INPUTS_READY:nonce\n",
            "CODEANA_MAVEN_INPUTS_READY:nonce\nCODEANA_MAVEN_CLASSPATH_READY:nonce:1\n",
            "CODEANA_MAVEN_INPUTS_READY:nonce\nCODEANA_MAVEN_CLASSPATH_READY:nonce:0\nCODEANA_MAVEN_DEPENDENCY_FAILED:nonce:0\n",
            "CODEANA_MAVEN_INPUTS_READY:nonce\nCODEANA_MAVEN_DEPENDENCY_FAILED:nonce:0\nCODEANA_MAVEN_DEPENDENCY_FAILED:nonce:0\n",
        ] {
            let mut command = Command::new("python3");
            command.args(["-c", "import sys; print(sys.argv[1],end='',flush=True); print('CODEANA_MAVEN_INPUTS_COMPLETE',flush=True); sys.exit(1)", events]);
            let mut session = Session::start(&mut command, "nonce", 5).unwrap();
            let cancel = AtomicBool::new(false);
            let result = session
                .ready(&cancel)
                .and_then(|_| session.classpath_ready(0, &cancel))
                .and_then(|_| session.finish(&cancel));
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("MAVEN_RESPONSE_SEQUENCE")
            );
        }
    }

    #[test]
    fn dependency_terminal_remains_visible_after_process_exit() {
        let mut command = Command::new("python3");
        command.args(["-c", "import sys; print('CODEANA_MAVEN_INPUTS_READY:nonce',flush=True); print('CODEANA_MAVEN_DEPENDENCY_FAILED:nonce:0',flush=True); print('CODEANA_MAVEN_INPUTS_COMPLETE',flush=True); sys.exit(1)"]);
        let mut session = Session::start(&mut command, "nonce", 5).unwrap();
        session.child.wait().unwrap();
        let cancel = AtomicBool::new(false);
        session.ready(&cancel).unwrap();
        assert!(!session.classpath_ready(0, &cancel).unwrap());
        session.finish(&cancel).unwrap();
    }

    #[test]
    fn timeout_after_metadata_never_becomes_source_only() {
        let mut command = Command::new("python3");
        command.args([
            "-c",
            "import time; print('CODEANA_MAVEN_INPUTS_READY:nonce',flush=True); time.sleep(30)",
        ]);
        let mut session = Session::start(&mut command, "nonce", 15).unwrap();
        let cancel = AtomicBool::new(false);
        session.ready(&cancel).unwrap();
        session.deadline = Instant::now();
        assert!(
            session
                .classpath_ready(0, &cancel)
                .unwrap_err()
                .to_string()
                .contains("TIMEOUT")
        );
    }
    #[test]
    fn modified_utf8_handles_nul_and_supplementary_paths() {
        let mut bytes = Vec::new();
        write_utf(&mut bytes, "A\0😀").unwrap();
        assert_eq!(
            bytes,
            vec![0, 9, 65, 192, 128, 237, 160, 189, 237, 184, 128]
        );
        assert!(write_utf(&mut Vec::new(), &"x".repeat(65536)).is_err());
    }
    #[test]
    fn prerequisites_follow_only_resolved_scope_graphs() {
        let root = tempfile::tempdir().unwrap();
        let project_root = root.path().canonicalize().unwrap();
        let mut names = BTreeMap::new();
        for id in ["app", "lib", "helper", "unused"] {
            let path = project_root.as_path().join(id);
            fs::create_dir(&path).unwrap();
            names.insert(path, id.to_owned());
        }
        let selected = BTreeSet::from([project_root.as_path().join("app")]);
        let xml = |lib_resolved: bool| {
            format!(
                "<maven-inputs><module directory=\"{0}/app\" resolved=\"true\"><main-dependencies><reactor directory=\"{0}/lib\"/></main-dependencies></module><module directory=\"{0}/lib\" resolved=\"{1}\"><main-dependencies><reactor directory=\"{0}/helper\"/></main-dependencies><test-dependencies><reactor directory=\"{0}/unused\"/></test-dependencies></module><module directory=\"{0}/helper\" resolved=\"false\"/><module directory=\"{0}/unused\" resolved=\"false\"/></maven-inputs>",
                project_root.as_path().display(),
                lib_resolved
            )
        };
        assert_eq!(
            prerequisite_modules(&xml(false), project_root.as_path(), &names, &selected, true)
                .unwrap(),
            BTreeSet::from([project_root.as_path().join("lib")])
        );
        assert_eq!(
            prerequisite_modules(&xml(true), project_root.as_path(), &names, &selected, true)
                .unwrap(),
            BTreeSet::from([project_root.as_path().join("helper")])
        );
        let wrong = xml(true).replace("/helper\"", "/missing\"");
        assert!(
            prerequisite_modules(&wrong, project_root.as_path(), &names, &selected, true).is_err()
        );
    }

    #[test]
    fn response_rejects_drift_identity_and_entities() {
        let tmp = tempfile::tempdir().unwrap();
        let raw = b"<maven-inputs format=\"maven-inputs-v2\" nonce=\"ok\"/>";
        fs::write(tmp.path().join("inputs.xml"), raw).unwrap();
        fs::write(tmp.path().join("inputs.sha256"), hash(raw)).unwrap();
        assert!(response(tmp.path(), "inputs", "ok").is_ok());
        assert!(response(tmp.path(), "inputs", "wrong").is_err());
        fs::write(tmp.path().join("inputs.sha256"), "bad").unwrap();
        assert!(response(tmp.path(), "inputs", "ok").is_err());
        assert!(parse("<!DOCTYPE x [<!ENTITY a 'b'>]><x/>").is_err());
        fs::OpenOptions::new()
            .write(true)
            .open(tmp.path().join("inputs.xml"))
            .unwrap()
            .set_len(MAX_RESPONSE + 1)
            .unwrap();
        assert!(
            response(tmp.path(), "inputs", "ok")
                .unwrap_err()
                .to_string()
                .contains("OVERSIZED")
        );
    }

    #[test]
    fn timeout_and_cancellation_reap_owned_process_and_log_readers() {
        for cancelled in [false, true] {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "sleep 30"]);
            let mut session = Session::start(&mut command, "nonce", 1).unwrap();
            let pid = session.child.id();
            let error = session.ready(&AtomicBool::new(cancelled)).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(if cancelled { "CANCELLED" } else { "TIMEOUT" })
            );
            drop(session);
            // SAFETY: signal 0 checks the fixture PID without delivering a signal.
            assert_eq!(unsafe { libc::kill(pid as i32, 0) }, -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
        }
    }

    #[test]
    fn inherited_log_pipe_does_not_block_export_cleanup() {
        struct FixtureChild(i32);
        impl Drop for FixtureChild {
            fn drop(&mut self) {
                // SAFETY: the PID is the dedicated fixture descendant recorded by the test. kill
                // takes only integer arguments.
                unsafe {
                    libc::kill(self.0, libc::SIGKILL);
                }
            }
        }
        let temporary = tempfile::tempdir().unwrap();
        let pid_file = temporary.path().join("descendant.pid");
        let mut command = Command::new("python3");
        command.args(["-c", "import pathlib,subprocess,sys,time; child=subprocess.Popen([sys.executable,'-c','import time; time.sleep(30)'],start_new_session=True); pathlib.Path(sys.argv[1]).write_text(str(child.pid)); print('CODEANA_MAVEN_INPUTS_READY:nonce',flush=True); print('CODEANA_MAVEN_INPUTS_COMPLETE',flush=True); time.sleep(.1); sys.exit(1)"]);
        command.arg(&pid_file);
        let mut session = Session::start(&mut command, "nonce", 10).unwrap();
        let cancel = AtomicBool::new(false);
        session.ready(&cancel).unwrap();
        let _fixture = FixtureChild(fs::read_to_string(pid_file).unwrap().parse().unwrap());
        let started = Instant::now();
        assert!(
            session
                .finish(&cancel)
                .unwrap_err()
                .to_string()
                .contains("MAVEN_CLEANUP_INCOMPLETE")
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(session.readers.is_empty());
    }
}
