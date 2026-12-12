//! The CLI view of domain input capabilities. Unsupported fields are hidden
//! from help and rejected locally before daemon discovery or task submission.
use super::{Cli, Command, QueryArgs};
use clap::{ArgMatches, CommandFactory, FromArgMatches, parser::ValueSource};
use std::fmt::Write;

const COMMAND_GROUPS: &[(&str, &[&str])] = &[
    (
        "Find and read",
        &[
            "search-code",
            "search-text",
            "search-comments",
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
            "type-relations",
            "callable-relations",
            "runtime-implementations",
        ],
    ),
    ("Index and compare", &["index", "compare"]),
    ("Compose queries", &["pipeline", "query-batch"]),
    (
        "Diagnostics and maintenance",
        &["doctor", "report", "daemon", "task", "gc", "recover"],
    ),
];

const PIPELINE_EXAMPLE: &str = "Put these lines in query.txt, then run codeana-cli pipeline query.txt.\n  calls main\n  source --from site";
const OVERVIEW_EXAMPLE: &str = "Count declarations by package\n  codeana-cli overview --section packages --package-prefix app\nA prefix includes that package and its descendants. Each row gives the declaration count for its package.";
const REVISION_GUIDANCE: &str = "On stale evidence, check the worktree. Refresh for current graph relations and guard follow-up reads with the returned --revision.";
const SITE_HANDOFF: &str = "Read call-site text with call-sites CALLER, then source SITE_ID.";
const COMMAND_HELP: &str = "Use codeana-cli <command> --help for details.";

fn guidance(name: &str) -> String {
    let core = match name {
        "index" => {
            "Enable languages and set scan ranges in the project config. Each project has one active checkout per home. --activate transfers it after a full rebuild. --prepare prepares inputs and submits the index. --background starts when that index is submitted. --prepare-only prepares inputs locally and returns the input manifest."
        }
        "compare" => {
            "Scan two Git refs and retain candidates for --verify-ref. Use --verify REQUEST with both refs for manual anchors, or --path PATH for one changed file. --cursor restores the pinned refs and layout."
        }
        "doctor" => {
            "Check local project configuration, toolchains and files near this CLI. Show the authenticated runtime when available. SDK presence still requires index validation."
        }
        "resolve" => {
            "Use a public ID, canonical selector or name. Copy the returned ID into a follow-up query. --unique requires exactly one match and shows a few candidate IDs when ambiguous."
        }
        "search-code" => {
            "Search declaration and configuration names by default. Supply a pattern or a declaration filter such as --path. --in comments requires search terms and returns linked declarations. Use search-comments for the comment occurrences themselves."
        }
        "search-comments" => {
            "Find captured comment occurrences with ranges and declaration links. Each query term must match."
        }
        "structure" => {
            "Read contained declarations from the selected entity. The default depth is 1."
        }
        "calls" => {
            "Read grouped static caller/callee relations with their call-site IDs. Use call-sites for individual occurrences. recursion=direct marks a method calling itself."
        }
        "call-sites" => {
            "Return each static call occurrence with its own location and binding. Foreground text groups shared context by default. Use --detail for expanded proof."
        }
        "references" => {
            "Return typed reference occurrences. Direction defaults to in. Use calls or call-sites for invocations."
        }
        "source" => {
            "Use a declaration, call-site ID, reference ID, or captured project-relative file path to read verified indexed bytes. Use --source-mode archive for archived bytes. --revision guards the graph in either mode. Read the full declaration in the worktree after an edit with --path FILE --lines START:END, which works before indexing."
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
            "Read call target evidence. CHA and --analysis-world apply to Java. Exact bindings follow the indexed language's evidence."
        }
        "trace" => {
            "Locate a bounded static path. --target names the destination, and direction defaults to out."
        }
        "overview" => "Scope, world and module work in every section.",
        "search-text" => {
            "Search a fresh worktree capture by default. With no project config, built-in scan rules apply. Use --source-mode archive for captured text and --revision to guard the graph version."
        }
        "pipeline" => {
            "Run one typed query per line. Start with a selector or search. Later stages consume an endpoint from the prior stage. Set --target on the trace stage. Put scope, revision, filters and page limits on the outer command."
        }
        "query-batch" => {
            r#"Branches support resolve, one-hop calls, call-sites and source. Share scope and revision across branches. Pass a plan such as the following.
  {"branches":[{"name":"sites","operation":"call-sites","selector":"main"},{"name":"body","operation":"source","selector":"main"}]}
Use the returned revision in a follow-up plan. Rerun dependent reads on REVISION_CHANGED."#
        }
        "report" => {
            "Use --base BASE_REPORT_ID for comparable reports. Export Markdown with --format markdown --export NEWPATH."
        }
        "gc" => {
            "Preview unreferenced assets in the selected project. Add --execute to collect them."
        }
        "recover" => {
            "Preview remnants in this home's storage. Add --execute to repair while tasks are idle."
        }
        _ => "",
    };
    let mut instructions = core.to_owned();
    if let Ok(operation) = name.parse() {
        if let Some(options) = super::pipeline::stage_options(operation) {
            if !instructions.is_empty() {
                instructions.push('\n');
            }
            if codeana_application::stage_consumes_input(operation) {
                instructions.push_str("Pipeline stage options: ");
                instructions.push_str(&options);
            } else {
                instructions
                    .push_str("Pipeline first stage only. Set filters on the outer command.");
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
    let mut fields = codeana_application::command_input_fields(name.parse().ok()?)?;
    if name == "index" {
        fields.push("prepare_only");
    }
    Some(fields)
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
    let names: Vec<_> = root
        .get_subcommands()
        .map(|s| s.get_name().to_owned())
        .collect();
    for name in names {
        root = root.mut_subcommand(&name, |mut sub| {
            if matches!(name.as_str(), "daemon" | "task" | "recover" | "hello") {
                sub = sub.arg(hidden_project.clone());
            }
            if let Some(order) = COMMAND_GROUPS
                .iter()
                .flat_map(|(_, names)| names.iter())
                .position(|&entry| entry == name)
            {
                sub = sub.display_order(order).about(description(&name));
            }
            let long = guidance(&name);
            if !long.is_empty() {
                sub = sub.after_long_help(long);
            }
            match name.as_str() {
                "pipeline" => sub = sub.after_help(PIPELINE_EXAMPLE).after_long_help(format!("{PIPELINE_EXAMPLE}\n\n{}", guidance(&name))),
                "report" => sub = sub.after_help("Export Markdown with --format markdown --export NEWPATH."),
                "overview" => sub = sub.after_help(OVERVIEW_EXAMPLE).after_long_help(format!("{OVERVIEW_EXAMPLE}\n{}", guidance(&name))),
                "call-sites" => sub = sub.after_help("Read exact site text with codeana-cli source SITE_ID."),
                "query-batch" => sub = sub.after_help("Branches support resolve, one-hop calls, call-sites and source."),
                "compare" => {
                    sub = sub.override_usage("codeana-cli compare BEFORE AFTER [OPTIONS]\n       codeana-cli compare --verify-ref REF [OPTIONS]\n       codeana-cli compare --cursor CURSOR [OPTIONS]");
                }
                _ => {}
            }
            let Some(allowed) = fields(&name) else {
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
                sub = sub.override_usage(format!("codeana-cli {name}{input} [OPTIONS]{file_range}\n       codeana-cli {name} --cursor CURSOR [OPTIONS]"));
            }
            let ids: Vec<_> = sub.get_arguments().map(|a| a.get_id().to_string()).collect();
            for id in ids {
                if !allowed.contains(&id.as_str()) && id != "help" {
                    sub = sub.mut_arg(id, |a| a.hide(true));
                } else if id != "help" {
                    sub = sub.mut_arg(&id, |a| configure_arg(a, &name, &id, selector));
                }
            }
            sub
        });
    }
    root
}

fn selector_name(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "pipeline" => Some(("FILE", " FILE")),
        "report" => Some(("REPORT_ID", " REPORT_ID")),
        "search-code" => Some(("PATTERN", " [PATTERN]")),
        "search-text" => Some(("PATTERN", " PATTERN")),
        "search-comments" => Some(("TERMS", " TERMS")),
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
            | "compact"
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
        "depth" => arg.help("Maximum traversal depth"),
        "direction" => arg
            .value_parser(["in", "out"])
            .help(if name == "references" {
                "Defaults to in"
            } else {
                "Defaults to out"
            }),
        "revision" => arg
            .value_name("REV")
            .help("Require this graph revision")
            .help_heading("Scope"),
        "scope" => arg.help("Source scope").help_heading("Scope"),
        "world" => arg.help("Analysis world ID").help_heading("Scope"),
        "module" => arg.help("Module ID").help_heading("Scope"),
        "expected_revision" => arg.help("Require this revision before replacing the index"),
        "source_version" => arg.help("Override the Java source version"),
        "toolchain" => arg.help("Select a configured Java JDK"),
        "suggestions" => arg.help("Enable or suppress build suggestions"),
        "algorithm" => arg.help("Binding algorithm. CHA is Java-only"),
        "analysis_world" => arg.help("Java CHA world assumption"),
        "instantiability" => arg.help("Filter Java candidates by instantiability evidence"),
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
        "compact" | "max_records" | "max_output_bytes" => arg.help_heading("Delivery"),
        "export" => arg
            .value_name("NEWPATH")
            .help("Save the response to a new file")
            .help_heading("Delivery"),
        "format" => {
            let arg = arg
                .help("Text output by default. Use --format json for structured output")
                .help_heading("Delivery");
            if name == "report" {
                arg
            } else {
                arg.value_parser(["text", "json"])
            }
        }
        _ => arg,
    }
}

fn description(name: &str) -> &'static str {
    match name {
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
        "annotations" => "Inspect annotation occurrences",
        "type-relations" => "Inspect inheritance and implementation",
        "callable-relations" => "Inspect override and implementation relations",
        "runtime-implementations" => "Find static implementation candidates",
        "dispatch" => "Inspect call target evidence",
        "trace" => "Find a static call path",
        "pipeline" => "Run dependent queries in one revision",
        "query-batch" => "Run independent queries in one revision",
        "report" => "Read or export a stored report",
        "task" => "Observe or cancel a submitted task",
        "daemon" => "Manage this home's service",
        "gc" => "Collect unreferenced project assets",
        "recover" => "Inspect or repair this home's storage",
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
    let matches = command().try_get_matches_from(args)?;
    validate(&matches)?;
    let mut cli = Cli::from_arg_matches(&matches)?;
    if let Some((_, sub)) = matches.subcommand()
        && let Some(query) = query_mut(&mut cli.command)
    {
        query.supplied = explicit(sub);
    }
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
    let Some((name, sub)) = matches.subcommand() else {
        return Ok(());
    };
    if ["daemon", "task", "hello", "recover"].contains(&name)
        && matches.value_source("project") == Some(ValueSource::CommandLine)
    {
        return Err(invalid(format!(
            "{name} acts on the current home; --project does not scope this command"
        )));
    }
    let Some(allowed) = fields(name) else {
        return Ok(());
    };
    if name == "index" && sub.get_flag("prepare_only") {
        for field in explicit(sub) {
            if !matches!(
                field.as_str(),
                "prepare_only"
                    | "home"
                    | "project"
                    | "format"
                    | "detail"
                    | "export"
                    | "max_output_bytes"
            ) {
                return Err(invalid(format!(
                    "--prepare-only does not accept --{}",
                    field.replace('_', "-")
                )));
            }
        }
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
    if name == "call-sites"
        && sub.get_flag("compact")
        && sub
            .get_one::<String>("format")
            .is_some_and(|format| format != "text")
    {
        return Err(invalid("--compact requires text output"));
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
    if name == "report"
        && sub
            .get_one::<String>("format")
            .is_some_and(|s| s == "markdown")
    {
        if !export {
            return Err(invalid("report --format markdown requires --export"));
        }
        if sub.get_one::<String>("base").is_some_and(|s| !s.is_empty()) {
            return Err(invalid(
                "report --format markdown requires a single report. Omit --base",
            ));
        }
    }
    Ok(())
}

pub fn query_mut(command: &mut Command) -> Option<&mut QueryArgs> {
    match command {
        Command::Index(a) => Some(&mut a.query),
        Command::Report(a) => Some(&mut a.query),
        Command::Doctor(a)
        | Command::Resolve(a)
        | Command::SearchCode(a)
        | Command::SearchComments(a)
        | Command::Structure(a)
        | Command::Calls(a)
        | Command::CallSites(a)
        | Command::References(a)
        | Command::Source(a)
        | Command::Annotations(a)
        | Command::TypeRelations(a)
        | Command::CallableRelations(a)
        | Command::RuntimeImplementations(a)
        | Command::Dispatch(a)
        | Command::Trace(a)
        | Command::Overview(a)
        | Command::SearchText(a)
        | Command::Pipeline(a)
        | Command::Gc(a)
        | Command::Recover(a) => Some(a),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calls_help_and_parser_reject_index_options() {
        let help = parse_from(["codeana-cli", "calls", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains("--direction"));
        assert!(!help.contains("--execute"));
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
                "--deadline-seconds",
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
                "--max-output-bytes",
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
        assert!(parse_from(["codeana-cli", "search-code", "--cursor", "page:1"]).is_ok());
        assert!(parse_from(["codeana-cli", "search-code", "foo", "--cursor", "page:1"]).is_err());
    }
}
