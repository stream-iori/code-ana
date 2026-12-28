//! The CLI view of domain input capabilities. Unsupported fields are hidden
//! from help and rejected locally before daemon discovery or task submission.
use super::commands::Cli;
use clap::{ArgMatches, CommandFactory, FromArgMatches, parser::ValueSource};
use std::fmt::Write;

const COMMAND_GROUPS: &[(&str, &[&str])] = &[
    (
        "Find and read",
        &[
            "search",
            "resolve",
            "structure",
            "source",
            "overview",
            "annotations",
        ],
    ),
    (
        "Calls and relations",
        &[
            "calls",
            "call-sites",
            "dispatch",
            "trace",
            "references",
            "relations",
        ],
    ),
    ("Index and compare", &["index", "compare", "report"]),
    ("Compose queries", &["query"]),
    (
        "Diagnostics and maintenance",
        &["doctor", "daemon", "task", "storage"],
    ),
];

fn operation<'a>(group: &'a str, leaf: &str) -> &'a str {
    match (group, leaf) {
        ("search", "code") => "search-code",
        ("search", "text") => "search-text",
        ("search", "comments") => "search-comments",
        ("relations", "type") => "type-relations",
        ("relations", "callable") => "callable-relations",
        ("relations", "runtime") => "runtime-implementations",
        ("storage", "gc") => "gc",
        ("storage", "recover") => "recover",
        ("query", "pipeline") => "pipeline",
        ("query", "batch") => "query-batch",
        ("index", "build") => "index",
        ("index", "prepare") => "index",
        ("index", "resume") => "index",
        ("index", "activate") => "index",
        ("report", "show") => "report",
        ("report", "compare") => "report",
        _ => group,
    }
}

fn leaf_matches(matches: &ArgMatches) -> Option<(&str, &str, &ArgMatches)> {
    let (group, sub) = matches.subcommand()?;
    if let Some((leaf, args)) = sub.subcommand() {
        return Some((operation(group, leaf), leaf, args));
    }
    Some((group, "", sub))
}

const PIPELINE_EXAMPLE: &str = "Put these lines in query.txt, then run codeana-cli query pipeline query.txt.\n  calls main\n  source --from site";
const OVERVIEW_EXAMPLE: &str = "Count declarations by package\n  codeana-cli overview --section packages --package-prefix app\nA prefix includes that package and its descendants. Each row gives the declaration count for its package.";
const REVISION_GUIDANCE: &str = "On stale evidence, check the worktree. Refresh for current graph relations and guard follow-up reads with the returned --revision.";
const SITE_HANDOFF: &str = "Read call-site text with call-sites CALLER, then source SITE_ID.";
const COMMAND_HELP: &str =
    "Use codeana-cli <command> --help for details. Try: codeana-cli search code NAME";

fn guidance(name: &str) -> String {
    let core = match name {
        "index" => {
            "Index ranges come from .code-ana/config.toml ([scan], modules.scan) and prepared inputs. Use index prepare to prepare inputs, index build --prepare to also index, index resume for an interrupted full build and index activate to switch checkout."
        }
        "compare" => {
            "Scan two Git refs. Verify a returned candidate with --verify-ref REF. Manual checks read a JSON file with 1-based lines and UTF-16 columns. --cursor restores the pinned refs and layout."
        }
        "doctor" => {
            "Check local project configuration, toolchains and files near this CLI. Show the authenticated runtime when available. SDK presence still requires index validation."
        }
        "resolve" => {
            "Use a public ID, canonical selector or name. --unique lists candidate IDs on ambiguity.\n  codeana-cli resolve \"p.App#main()\" --unique"
        }
        "search-code" => {
            "Supply a pattern or a declaration filter. --in comments returns linked declarations. Use search comments for individual occurrences.\n  codeana-cli search code --path \"src/**\""
        }
        "search-comments" => {
            "Each word must match. Quote multiple terms as a single argument.\n  codeana-cli search comments \"foo bar\""
        }
        "structure" => {
            "Read contained declarations from the selected entity. The default depth is 1."
        }
        "calls" => {
            "Grouped static caller/callee relations with site IDs. Use call-sites for individual occurrences.\n  codeana-cli calls main --direction in"
        }
        "call-sites" => {
            "One static occurrence per record. Copy its ID to source SITE_ID or dispatch SITE_ID. Use --detail for binding evidence.\n  codeana-cli call-sites main"
        }
        "references" => {
            "Typed references exclude calls and inheritance. Use calls for invocations and type-relations for inheritance.\n  codeana-cli references main --relation reads"
        }
        "source" => {
            "Use --before and --after (0-100) for lines around a call site, or --owner for its enclosing declaration. A selector (symbol, site ID, reference ID or captured path) requires a graph. Verify worktree hashes by default or read archived bytes with --source-mode archive. --revision guards either read.\n  codeana-cli source main\nRead current worktree lines without an index. Omit graph options and --background.\n  codeana-cli source --path src/App.java --lines 1:3"
        }
        "annotations" => {
            "Java annotation occurrences on the selected declaration. --meta includes meta-annotation paths."
        }
        "type-relations" => {
            "Inspect inheritance and implementation. --transitive enables bounded traversal."
        }
        "callable-relations" => {
            "Inspect overrides and implementations. --transitive enables bounded traversal."
        }
        "runtime-implementations" => {
            "List statically inferred Java implementation candidates with instantiability evidence. Use source to verify the binding context."
        }
        "dispatch" => {
            "Get SITE_ID from call-sites CALLER. --world selects captured evidence. --analysis-world controls Java CHA assumptions.\n  codeana-cli call-sites main\n  codeana-cli dispatch SITE_ID"
        }
        "trace" => {
            "Find a bounded path, default depth 1. An empty result cannot rule out longer paths.\n  codeana-cli trace main --target greet --depth 3"
        }
        "overview" => {
            "Scope, world and module work in every section. For dependencies, --relation all excludes calls, extends and implements. Request them explicitly."
        }
        "search-text" => {
            "Search current files without an index. Defaults to a case-sensitive literal. --source-mode archive reads captured text. --revision guards the graph version.\n  codeana-cli search text greet --context 2"
        }
        "pipeline" => {
            "Up to 16 dependent stages at one revision. calls yields relations and needs --from site to read sites. call-sites already yields site IDs, so follow it with source alone. Set --target on the trace stage. Put scope, revision, filters and page limits on the outer command. search-text and overview run alone."
        }
        "query-batch" => {
            r#"Run 1 to 8 independent branches with a shared scope and revision. Run codeana-cli query batch PLAN.json or query batch - for stdin. A root selector supplies the default for branches.
  {"branches":[{"name":"sites","operation":"call-sites","selector":"main"},{"name":"body","operation":"source","selector":"main"}]}
Use resolve, one-hop calls, call-sites, references, dispatch or source. Exit 0 can include failed branches. Check partial, then each result, evidence, delivery and next. --strict exits 3 for partial results. No cursor. Refine and rerun at the returned revision. On REVISION_CHANGED, rerun dependent reads."#
        }
        "report" => {
            "Copy REPORT_ID from the index result (report). Use report compare BASE REPORT_ID to compare reports.\n  codeana-cli report show REPORT_ID --markdown --export NEWPATH"
        }
        "gc" => "Preview unreferenced assets in the selected project. Add --apply to collect them.",
        "recover" => {
            "Preview remnants in this home's storage. Add --apply to repair while tasks are idle."
        }
        _ => "",
    };
    let mut instructions = core.to_owned();
    if let Ok(operation) = name.parse() {
        if let Some(options) = super::pipeline::stage_options(operation) {
            if !instructions.is_empty() {
                instructions.push('\n');
            }
            instructions.push_str("Pipeline. ");
            if !codeana_application::stage_consumes_input(operation) {
                instructions.push_str("First stage only. ");
            }
            if !options.is_empty() {
                write!(instructions, "Stage options: {options}. ").unwrap();
            }
            if let Some(handoff) = codeana_application::stage_handoff(operation) {
                instructions.push_str(&handoff);
            }
        }
        if matches!(
            name,
            "calls" | "call-sites" | "references" | "pipeline" | "trace"
        ) {
            instructions.push('\n');
            instructions.push_str(REVISION_GUIDANCE);
        }
    }
    instructions
}

pub fn fields(name: &str) -> Option<Vec<&'static str>> {
    if name == "compare" {
        return None;
    }
    codeana_application::command_input_fields(name.parse().ok()?)
}

fn allowed_fields(name: &str, leaf: &str) -> Option<Vec<&'static str>> {
    let mut options = fields(name)?;
    match (name, leaf) {
        ("index", "prepare") => {
            options.retain(|id| matches!(*id, "format" | "detail" | "export" | "max_output_bytes"))
        }
        ("index", "activate" | "resume") => options.retain(|id| *id != "full"),
        ("report", "show") => options.push("markdown"),
        _ => {}
    }
    Some(options)
}

fn version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        format!(
            "{} (commit {} / {} / daemon protocol {})",
            env!("CARGO_PKG_VERSION"),
            env!("CODEANA_BUILD_COMMIT"),
            env!("CODEANA_BUILD_PROFILE"),
            codeana_model::DAEMON_PROTOCOL_VERSION,
        )
    })
}

fn root_help_template() -> String {
    let mut template = String::from("{about-with-newline}\n{usage-heading} {usage}\n\n");
    for &(heading, names) in COMMAND_GROUPS {
        let width = names.iter().map(|name| name.len()).max().unwrap_or(0);
        writeln!(template, "{heading}:").unwrap();
        for name in names {
            writeln!(template, "  {name:<width$}  {}", description(name)).unwrap();
        }
        template.push('\n');
    }
    template.push_str("Options:\n{options}{after-help}");
    template
}

pub fn command() -> clap::Command {
    let mut root = Cli::command()
        .version(version())
        .help_template(root_help_template())
        .after_help(COMMAND_HELP)
        .after_long_help(format!("{COMMAND_HELP}\n{SITE_HANDOFF}\nStale confirms workspace input changes of unknown scope. Omission means no confirmed signal. See the code-ana skill for refresh steps."))
        .mut_arg("home", |a| a.value_name("DIR").help("Application home"))
        .mut_arg("project", |a| a.value_name("DIR").help("Project root for project commands"));
    let hidden_project = root
        .get_arguments()
        .find(|a| a.get_id() == "project")
        .expect("global project option")
        .clone()
        .hide(true);
    for sub in root.get_subcommands_mut() {
        let group = sub.get_name().to_owned();
        if let Some(order) = COMMAND_GROUPS
            .iter()
            .flat_map(|(_, names)| names.iter())
            .position(|&entry| entry == group)
        {
            *sub = sub.clone().about(description(&group)).display_order(order);
        }
        if matches!(
            group.as_str(),
            "search" | "relations" | "query" | "storage" | "index" | "report"
        ) {
            for child in sub.get_subcommands_mut() {
                let leaf = child.get_name().to_owned();
                let name = operation(&group, &leaf);
                *child = configure_command(
                    child.clone(),
                    name.to_owned(),
                    &leaf,
                    &format!("{group} {leaf}"),
                    &hidden_project,
                );
            }
        } else {
            *sub = configure_command(sub.clone(), group.clone(), "", &group, &hidden_project);
        }
    }
    root
}

fn configure_command(
    mut sub: clap::Command,
    name: String,
    leaf: &str,
    path: &str,
    hidden_project: &clap::Arg,
) -> clap::Command {
    if matches!(name.as_str(), "daemon" | "task" | "recover" | "hello") {
        sub = sub.arg(hidden_project.clone());
    }
    if !leaf.is_empty() {
        sub = sub.about(match (name.as_str(), leaf) {
            ("index", "build") => "Build or update the active index",
            ("index", "activate") => "Rebuild and activate this checkout",
            ("index", "resume") => "Resume a full index from checkpoints",
            ("index", "prepare") => "Prepare inputs without indexing",
            ("report", "compare") => "Compare two reports",
            _ => description(&name),
        });
    }
    let long = guidance(&name);
    if !long.is_empty() {
        sub = sub.before_long_help(long);
    }
    match name.as_str() {
        "pipeline" => {
            sub = sub
                .after_help(format!("{PIPELINE_EXAMPLE}\nUse - for stdin or codeana-cli query 'resolve main | structure'."))
                .before_long_help(format!("{PIPELINE_EXAMPLE}\n\n{}", guidance(&name)))
        }
        "report" => sub = sub.after_help("Export Markdown with --markdown --export NEWPATH."),
        "overview" => {
            sub = sub
                .after_help(OVERVIEW_EXAMPLE)
                .before_long_help(format!("{OVERVIEW_EXAMPLE}\n{}", guidance(&name)))
        }
        "call-sites" => {
            sub = sub.after_help("Read exact site text with codeana-cli source SITE_ID.")
        }
        "query-batch" => sub = sub.after_help(
            "Branches support resolve, one-hop calls, call-sites, references, dispatch and source.",
        ),
        "compare" => {
            sub = sub.override_usage("codeana-cli compare BEFORE AFTER [OPTIONS]\n       codeana-cli compare BEFORE AFTER --verify REQUEST.json [OPTIONS]\n       codeana-cli compare --verify-ref REF [OPTIONS]\n       codeana-cli compare --cursor CURSOR [OPTIONS]");
        }
        _ => {}
    }
    let Some(allowed) = allowed_fields(&name, leaf) else {
        return sub;
    };
    let selector = selector_name(&name);
    if allowed.contains(&"cursor") {
        let mut input = match name.as_str() {
            "overview" => "",
            "search-code" => " [PATTERN]",
            "trace" => " SYMBOL --target SYMBOL",
            _ => selector.map_or("", |(_, usage)| usage),
        };
        if name == "pipeline" {
            input = " FILE";
        }
        let file_range = if name == "source" {
            "\n       codeana-cli source --path FILE --lines START:END [OPTIONS]"
        } else {
            ""
        };
        sub = sub.override_usage(format!("codeana-cli {path}{input} [OPTIONS]{file_range}\n       codeana-cli {path} --cursor CURSOR [OPTIONS]"));
    }
    let ids: Vec<_> = sub
        .get_arguments()
        .map(|a| a.get_id().to_string())
        .collect();
    for id in ids {
        if !allowed.contains(&id.as_str()) && id != "help" {
            sub = sub.mut_arg(id, |a| a.hide(true));
        } else if id != "help" {
            sub = sub.mut_arg(&id, |a| configure_arg(a, &name, &id, selector));
        }
    }
    sub
}

fn selector_name(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "pipeline" => Some(("FILE", " FILE")),
        "report" => Some(("REPORT_ID", " REPORT_ID")),
        "search-code" => Some(("PATTERN", " [PATTERN]")),
        "search-text" => Some(("PATTERN", " PATTERN")),
        "search-comments" => Some(("TERMS", " TERMS")),
        "dispatch" => Some(("SITE_ID", " SITE_ID")),
        "runtime-implementations" => Some(("TYPE", " TYPE")),
        "source" => Some(("SYMBOL_SITE_OR_PATH", " SYMBOL_SITE_OR_PATH")),
        _ => Some(("SYMBOL", " SYMBOL")),
    }
}

fn configure_arg(
    mut arg: clap::Arg,
    name: &str,
    id: &str,
    selector: Option<(&'static str, &'static str)>,
) -> clap::Arg {
    if arg
        .get_default_values()
        .iter()
        .any(|value| value.is_empty())
    {
        arg = arg.hide_default_value(true);
    }
    let operation = name.parse().ok();
    let long_only = matches!(
        id,
        "max_output_bytes"
            | "deadline_seconds"
            | "request_id"
            | "source_version"
            | "toolchain"
            | "suggestions"
            | "expected_revision"
            | "synthetic"
            | "visibility"
            | "format"
    );
    arg = arg.hide_short_help(long_only);
    if name == "overview"
        && let Some(sections) = codeana_application::overview_sections_for(id)
    {
        let mode = format!("For --section {}", sections.join(", "));
        return if id == "direction" {
            arg.hide_possible_values(true)
                .help(format!("{mode} (in|out|both, default out)"))
        } else {
            arg.help(mode)
        };
    }
    match id {
        "selector" if name == "report" => arg
            .value_name("REPORT_ID")
            .default_value(clap::builder::Resettable::Reset)
            .required(true),
        "selector" => arg.value_name(selector.expect("selector name").0),
        "section" => arg
            .hide_possible_values(true)
            .help("project (default), modules, packages, or dependencies"),
        "depth" if operation.is_some_and(codeana_application::depth_requires_transitive) => {
            arg.help("Maximum hops with --transitive")
        }
        "full" => arg.help("Rebuild the complete configured index"),
        "execute" if name == "gc" => {
            arg.help("Delete unused assets in this project (default: preview)")
        }
        "execute" => arg.help("Repair storage across this home (default: preview)"),
        "relation" if name == "references" => arg.help(format!(
            "Comma-separated reference groups: {}",
            codeana_application::REFERENCE_RELATIONS
        )),
        "relation" => arg.help(format!(
            "Select one of {}",
            codeana_application::hierarchy_relations(operation.unwrap()).join(", ")
        )),
        "entity_kind" => arg.help("Exact indexed kind, e.g. method or class (case sensitive)"),
        "signature" => arg.help("Filter declarations by signature"),
        "annotation" => arg.help("Filter declarations by annotation"),
        "synthetic" => arg.help("Select synthetic or explicit declarations"),
        "meta" => arg.help("Follow Java meta-annotation paths"),
        "transitive" => arg.help("Traverse multiple levels, bounded by --depth"),
        "regex" => arg.help("Use a regular expression instead of a literal"),
        "ignore_case" => arg.help("Match without case sensitivity"),
        "context" => arg.help("Lines before and after each match (maximum 100)"),
        "depth" => arg.help("Maximum traversal depth"),
        "direction" => arg
            .value_parser(["in", "out"])
            .help(if name == "references" {
                "in finds uses of this entity (default), out follows its references"
            } else if matches!(name, "type-relations" | "callable-relations") {
                "Relationship direction (default out)"
            } else {
                "out follows callees (default), in finds callers"
            }),
        "revision" => arg
            .value_name("REV")
            .help("Require this graph revision")
            .help_heading("Scope"),
        "scope" => arg
            .help("Source scope (case sensitive)")
            .value_parser(clap::builder::PossibleValuesParser::new(
                codeana_application::QUERY_SCOPES.iter().copied(),
            ))
            .help_heading("Scope"),
        "world" => arg.help("Analysis world ID").help_heading("Scope"),
        "module" => arg.help("Module ID").help_heading("Scope"),
        "expected_revision" => arg.help("Require this revision before replacing the index"),
        "source_version" => arg.help("Override the Java source version"),
        "toolchain" => arg.help("Select a configured Java JDK"),
        "verify_inventory" => {
            arg.help("Check published paths, controls and environment using an existing daemon")
        }
        "verify_content" => arg.help("Check indexed file hashes using an existing daemon"),
        "suggestions" => arg.help("Enable or suppress build suggestions"),
        "algorithm" => arg
            .hide_possible_values(true)
            .help("auto (default), exact, or cha (Java only)"),
        "analysis_world" => arg
            .hide_possible_values(true)
            .help("Java CHA: workspace-open, workspace-closed or classpath-open"),
        "instantiability" => arg
            .hide_possible_values(true)
            .help("Java candidates: yes (default), unknown or all"),
        "source_mode" => arg.help(if name == "source" {
            "Verified worktree (default) or archived bytes"
        } else {
            "Worktree capture (default) or archived bytes"
        }),
        "visibility" => arg.help(codeana_model::VisibilityFilter::HELP),
        "search_in" => arg.help("Declaration names or linked comment evidence"),
        "base" => arg
            .value_name("BASE_REPORT_ID")
            .help("Compare with a compatible stored report"),
        "target" => arg
            .value_name("SYMBOL")
            .help("Target of the static call path"),
        "package" => arg.help("Match an exact package"),
        "package_prefix" => arg.help("Match a package and its descendants"),
        "paths" if name == "source" => arg
            .value_name("FILE")
            .help("Read this project-relative worktree file"),
        "paths" => arg.value_name("GLOB").help("Project-relative path filter"),
        "lines" => arg.help("Read an inclusive worktree line range starting at 1"),
        "unique" => arg.help("Require a unique selector match"),
        "strict" => arg.help("Exit 3 on incomplete evidence"),
        "background" => arg.help("Submit and return a task ID"),
        "deadline_seconds" => arg.help("Execution deadline in seconds"),
        "request_id" => arg.help("Caller-supplied idempotency key"),
        "cursor" => arg
            .help("Continue the frozen result")
            .help_heading("Delivery"),
        "detail" => arg.help("Show expanded evidence").help_heading("Delivery"),
        "max_records" | "max_output_bytes" => arg.help_heading("Delivery"),
        "export" => arg
            .value_name("NEWPATH")
            .help("Save the response to a new file")
            .help_heading("Delivery"),
        "format" => arg
            .help("Emit JSON for tests and scripts")
            .help_heading("Delivery"),
        _ => arg,
    }
}

fn description(name: &str) -> &'static str {
    match name {
        "search" => "Search code, text or comments",
        "relations" => "Explore types, callables or runtime candidates",
        "storage" => "Preview or apply storage maintenance",
        "query" => {
            "Run 'resolve NAME | structure', pipeline FILE or batch PLAN.json (use - for stdin)"
        }
        "index" => "Build and publish a project index",
        "compare" => "Compare Git refs and verify changed bindings",
        "overview" => "Summarize indexed packages, modules and dependencies",
        "doctor" => "Check project inputs and local readiness",
        "resolve" => "Find the IDs of matching entities",
        "search-code" => "Find indexed declarations",
        "search-comments" => "Find indexed comment occurrences",
        "search-text" => "Find matching lines in files",
        "structure" => "List declarations inside an entity",
        "calls" => "Group static caller and callee relations",
        "call-sites" => "List individual static calls and their site IDs",
        "references" => "Locate typed reference occurrences",
        "source" => "Read indexed source or worktree lines",
        "annotations" => "Inspect Java annotation occurrences",
        "type-relations" => "Inspect inheritance and implementation",
        "callable-relations" => "Inspect override and implementation relations",
        "runtime-implementations" => "Find static Java implementation candidates",
        "dispatch" => "Inspect targets of a call-site ID",
        "trace" => "Find a static call path",
        "pipeline" => "Run dependent queries in one revision",
        "query-batch" => "Run independent queries in one revision",
        "report" => "Read or export a stored report",
        "task" => "Observe or cancel a submitted task",
        "daemon" => "Manage this home's service",
        "gc" => "Preview or delete unused project assets",
        "recover" => "Preview or repair this home's storage",
        _ => "",
    }
}

pub fn parse() -> Result<Cli, clap::Error> {
    parse_from(std::env::args_os())
}

pub fn parse_from<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    // Only expand the root query command. Global option values and selectors can be named "query".
    let mut args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
    let mut i = 1;
    while let Some(arg) = args.get(i).and_then(|s| s.to_str()) {
        if matches!(arg, "--home" | "--project") {
            i += 2;
        } else if arg.starts_with("--home=") || arg.starts_with("--project=") {
            i += 1;
        } else {
            break;
        }
    }
    let inline = args.get(i).is_some_and(|v| v == "query")
        && args
            .get(i + 1)
            .and_then(|s| s.to_str())
            .is_some_and(|v| !v.starts_with('-') && v.contains(char::is_whitespace));
    if inline {
        args.insert(i + 1, "pipeline".into());
    }
    let matches = command().try_get_matches_from(args)?;
    validate(&matches)?;
    let mut cli = Cli::from_arg_matches(&matches)?;
    if let Some((_, _, sub)) = leaf_matches(&matches)
        && let Some(query) = cli.command.query_mut()
    {
        query.supplied = explicit(sub)
            .into_iter()
            .filter(|id| id != "markdown")
            .collect();
    }
    cli.inline = inline;
    cli.project_explicit = matches.value_source("project") == Some(ValueSource::CommandLine);
    Ok(cli)
}

fn invalid(message: impl Into<String>) -> clap::Error {
    clap::Error::raw(
        clap::error::ErrorKind::ArgumentConflict,
        format!("INVALID_ARGUMENT: {}", message.into()),
    )
}

pub fn explicit(matches: &ArgMatches) -> Vec<String> {
    matches
        .ids()
        .filter(|id| {
            id.as_str().starts_with(|c: char| c.is_ascii_lowercase())
                && matches.value_source(id.as_str()) == Some(ValueSource::CommandLine)
        })
        .map(ToString::to_string)
        .collect()
}

fn validate(matches: &ArgMatches) -> Result<(), clap::Error> {
    let Some((name, leaf, sub)) = leaf_matches(matches) else {
        return Ok(());
    };
    if ["daemon", "task", "hello", "recover"].contains(&name)
        && matches.value_source("project") == Some(ValueSource::CommandLine)
    {
        return Err(invalid(format!(
            "{name} acts on the current home; --project does not scope this command"
        )));
    }
    let Some(allowed) = allowed_fields(name, leaf) else {
        return Ok(());
    };
    if name == "index"
        && let Some(field) = explicit(sub)
            .into_iter()
            .find(|s| matches!(s.as_str(), "scope" | "module" | "world"))
    {
        return Err(invalid(format!(
            "index does not accept --{field}. Set [scan] or modules.scan in .code-ana/config.toml and prepare project inputs"
        )));
    }
    for field in explicit(sub) {
        if !allowed.contains(&field.as_str()) && !matches!(field.as_str(), "home" | "project") {
            if field == "selector" {
                return Err(invalid(format!("{name} takes no positional selector")));
            }
            return Err(invalid(format!(
                "{name} does not accept --{}",
                field.replace('_', "-")
            )));
        }
    }
    let cursor = sub
        .try_get_one::<String>("cursor")
        .ok()
        .flatten()
        .is_some_and(|s| !s.is_empty());
    if !cursor {
        let selector = sub
            .get_one::<String>("selector")
            .is_some_and(|s| !s.is_empty());
        let source_range = if name == "source" {
            let paths = sub
                .get_many::<String>("paths")
                .map_or(0, |paths| paths.len());
            let lines = sub.contains_id("lines");
            if (paths != 0 || lines) && (paths != 1 || !lines) {
                return Err(invalid(
                    "source requires one --path FILE with --lines START:END",
                ));
            }
            lines
        } else {
            false
        };
        if name == "pipeline" && !selector {
            return Err(invalid("pipeline requires FILE or --cursor"));
        }
        if [
            "resolve",
            "structure",
            "calls",
            "call-sites",
            "references",
            "source",
            "annotations",
            "type-relations",
            "callable-relations",
            "runtime-implementations",
            "dispatch",
            "trace",
            "report",
        ]
        .contains(&name)
            && !selector
            && !source_range
        {
            return Err(invalid(format!(
                "{name} requires a selector (or --cursor where supported)"
            )));
        }
        if name == "trace" && sub.get_one::<String>("target").is_none_or(String::is_empty) {
            return Err(invalid("trace requires --target"));
        }
    }
    let background = *sub.get_one::<bool>("background").unwrap_or(&false);
    let export = sub.get_one::<std::path::PathBuf>("export").is_some();
    if background && (export || cursor) {
        return Err(invalid(
            "--background cannot be combined with --export or --cursor",
        ));
    }
    if cursor {
        for id in explicit(sub) {
            if ![
                "cursor",
                "max_records",
                "max_output_bytes",
                "format",
                "detail",
                "export",
                "deadline_seconds",
                "request_id",
                "project",
                "home",
            ]
            .contains(&id.as_str())
            {
                return Err(invalid(format!(
                    "--cursor restores the original request; omit {id}"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_visible_option_explains_its_effect() {
        fn inspect(command: &clap::Command) {
            for arg in command
                .get_arguments()
                .filter(|arg| arg.get_long().is_some() && !arg.is_hide_set())
            {
                assert!(
                    arg.get_help().is_some(),
                    "{} --{}",
                    command.get_name(),
                    arg.get_long().unwrap()
                );
            }
            for child in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
                inspect(child);
            }
        }
        inspect(&command());
    }

    #[test]
    fn rejects_invalid_combinations_before_opening_a_home() {
        for args in [
            "calls main --full",
            "overview --activate",
            "compare HEAD",
            "index --resume",
            "index --full --resume --prepare",
            "index --full --resume --activate",
            "index --prepare-only --background",
            "index --background --export output",
            "report one --base two --markdown --export file",
            "report one --markdown",
            "source --lines 1:3",
            "source --path file",
            "source --path file --lines 3:1",
            "overview App",
            "pipeline file --cursor page:1",
            "resolve main --scope main",
        ] {
            assert!(
                parse_from(std::iter::once("codeana-cli").chain(args.split_whitespace())).is_err(),
                "{args}"
            );
        }
        for args in [
            "index resume",
            "resolve main --scope MAIN",
            "query batch plan.json --strict",
            "source --path file --lines 1:3",
            "dispatch site",
        ] {
            assert!(
                parse_from(std::iter::once("codeana-cli").chain(args.split_whitespace())).is_ok(),
                "{args}"
            );
        }
    }

    #[test]
    fn calls_help_and_parser_reject_index_options() {
        let help = parse_from(["codeana-cli", "calls", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains("--direction"));
        assert!(!help.contains("--apply"));
        assert!(!help.contains("--full"));
        assert!(parse_from(["codeana-cli", "calls", "foo", "--full"]).is_err());
        assert!(parse_from(["codeana-cli", "calls", "foo", "--direction", "both"]).is_err());
    }
    #[test]
    fn local_management_and_export_budgets_are_checked_before_effects() {
        assert!(
            parse_from([
                "codeana-cli",
                "daemon",
                "stop",
                "--timeout",
                "18446744073709551615"
            ])
            .is_err()
        );
        assert!(
            parse_from([
                "codeana-cli",
                "doctor",
                "--export",
                "new.txt",
                "--max-bytes",
                "1"
            ])
            .is_err()
        );
        assert!(parse_from(["codeana-cli", "pipeline", "stages.txt", "--target", "end"]).is_err());
    }
    #[test]
    fn cursor_contract_and_removed_history_commands() {
        for command in ["snapshot", "snapshot-list", "snapshot-remove", "diff"] {
            assert!(parse_from(["codeana-cli", command]).is_err());
        }
        assert!(parse_from(["codeana-cli", "search", "code", "--cursor", "page:1"]).is_ok());
        assert!(
            parse_from(["codeana-cli", "search", "code", "foo", "--cursor", "page:1"]).is_err()
        );
    }
}
