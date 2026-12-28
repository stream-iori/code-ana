use super::{
    Args, LocalOutputArgs, Parser, PathBuf, Result, Subcommand, branch_compare, operations,
};

#[derive(Parser)]
#[command(name = "codeana-cli", about = "Index and inspect source code")]
pub(super) struct Cli {
    #[arg(long, global = true)]
    pub(super) home: Option<PathBuf>,
    #[arg(long, global = true, default_value = ".")]
    pub(super) project: PathBuf,
    #[command(subcommand)]
    pub(super) command: Command,
    #[arg(skip)]
    pub(super) project_explicit: bool,
    #[arg(skip)]
    pub(super) inline: bool,
}
#[derive(Subcommand)]
pub(super) enum Command {
    #[command(hide = true, about = "Development gRPC smoke check")]
    Hello {
        #[command(flatten)]
        output: LocalOutputArgs,
        #[arg(default_value = "world")]
        name: String,
    },
    Daemon {
        #[command(subcommand)]
        action: operations::DaemonAction,
    },
    Task {
        #[command(subcommand)]
        action: operations::TaskAction,
    },
    #[command(subcommand)]
    Search(SearchAction),
    #[command(subcommand)]
    Relations(RelationsAction),
    #[command(subcommand)]
    Storage(StorageAction),
    #[command(subcommand)]
    Query(QueryAction),
    #[command(subcommand)]
    Index(IndexAction),
    #[command(subcommand)]
    Report(ReportAction),
    Compare(branch_compare::Args),
    Doctor(QueryArgs),
    Resolve(QueryArgs),
    Structure(QueryArgs),
    Calls(QueryArgs),
    CallSites(QueryArgs),
    References(QueryArgs),
    Source(QueryArgs),
    Annotations(QueryArgs),
    Dispatch(QueryArgs),
    Trace(QueryArgs),
    Overview(QueryArgs),
}
#[derive(Args)]
pub(super) struct IndexArgs {
    #[command(flatten)]
    pub(super) query: QueryArgs,
    #[arg(long, help = "Prepare configured inputs before indexing")]
    pub(super) prepare: bool,
}
#[derive(Args)]
pub(super) struct ShowReport {
    #[command(flatten)]
    pub(super) query: QueryArgs,
    #[arg(
        long,
        conflicts_with = "format",
        requires = "export",
        help = "Write a Markdown report to --export"
    )]
    pub(super) markdown: bool,
}
#[derive(Args)]
pub(super) struct CompareReports {
    #[arg(value_name = "BASE", help = "Baseline report ID")]
    pub(super) base: String,
    #[command(flatten)]
    pub(super) query: QueryArgs,
}
#[derive(Subcommand)]
pub(super) enum SearchAction {
    Code(QueryArgs),
    Text(QueryArgs),
    Comments(QueryArgs),
}
#[derive(Subcommand)]
pub(super) enum RelationsAction {
    Type(QueryArgs),
    Callable(QueryArgs),
    Runtime(QueryArgs),
}
#[derive(Subcommand)]
pub(super) enum StorageAction {
    Gc(QueryArgs),
    Recover(QueryArgs),
}
#[derive(Subcommand)]
pub(super) enum QueryAction {
    Pipeline(Box<QueryArgs>),
    Batch {
        #[arg(
            value_name = "PLAN.json",
            help = "File with 1 to 8 independent branches"
        )]
        plan: PathBuf,
        #[arg(long, help = "Exit 3 on partial results and keep successful branches")]
        strict: bool,
        #[arg(long, hide_short_help = true, help = "Emit JSON for tests and scripts")]
        json: bool,
    },
}
#[derive(Subcommand)]
pub(super) enum IndexAction {
    Build(IndexArgs),
    Prepare(QueryArgs),
    Resume(QueryArgs),
    Activate(IndexArgs),
}
#[derive(Subcommand)]
pub(super) enum ReportAction {
    Show(ShowReport),
    Compare(CompareReports),
}
#[derive(Args, Default)]
pub(super) struct QueryArgs {
    #[command(flatten)]
    pub(super) delivery: DeliveryArgs,
    #[command(flatten)]
    pub(super) execution: ExecutionArgs,
    #[command(flatten)]
    pub(super) filters: FiltersArgs,
    #[command(flatten)]
    pub(super) source: SourceArgs,
    #[command(flatten)]
    pub(super) traversal: TraversalArgs,
    #[command(flatten)]
    pub(super) build: BuildArgs,
    #[command(flatten)]
    pub(super) scope: ScopeArgs,
    #[command(flatten)]
    pub(super) overview: OverviewArgs,
    #[arg(skip)]
    pub(super) supplied: Vec<String>,
    #[arg(default_value = "")]
    pub(super) selector: String,
    #[arg(long = "apply")]
    pub(super) execute: bool,
    #[arg(long)]
    pub(super) verify_inventory: bool,
    #[arg(long)]
    pub(super) verify_content: bool,
    #[arg(long, default_value = "")]
    pub(super) name: String,
}

#[derive(Args, Default)]
pub(super) struct DeliveryArgs {
    #[arg(long, conflicts_with_all=["ids","detail","debug","background"],help="Count logical matches before pagination and mark incomplete counts")]
    pub(super) count: bool,
    #[arg(long, conflicts_with_all=["detail","debug","background"],help="Return navigable IDs with evidence")]
    pub(super) ids: bool,
    #[arg(
        long,
        hide_short_help = true,
        conflicts_with = "background",
        help = "Include diagnostic producer fields"
    )]
    pub(super) debug: bool,
    #[arg(id = "format", long = "json")]
    pub(super) json: bool,
    #[arg(long)]
    pub(super) detail: bool,
    #[arg(long)]
    pub(super) export: Option<PathBuf>,
    #[arg(long="limit", default_value_t = codeana_model::DEFAULT_MAX_RECORDS, help = "Maximum records in the response page")]
    pub(super) max_records: u32,
    #[arg(long="max-bytes", default_value_t = codeana_model::DEFAULT_MAX_OUTPUT_BYTES, value_parser = clap::value_parser!(u64).range(2048..=8388608), help = "Maximum encoded response bytes per page")]
    pub(super) max_output_bytes: u64,
    #[arg(long, default_value = "")]
    pub(super) cursor: String,
}

#[derive(Args, Default)]
pub(super) struct ExecutionArgs {
    #[arg(long)]
    pub(super) strict: bool,
    #[arg(long)]
    pub(super) background: bool,
    #[arg(long="timeout", default_value_t = 120, value_parser = clap::value_parser!(u64).range(0..=codeana_model::MAX_TASK_DEADLINE_SECONDS))]
    pub(super) deadline_seconds: u64,
    #[arg(long)]
    pub(super) request_id: Option<String>,
}

#[derive(Args, Default)]
pub(super) struct FiltersArgs {
    #[arg(long, default_value = "")]
    pub(super) signature: String,
    #[arg(long, default_value = "", conflicts_with = "package_prefix")]
    pub(super) package: String,
    #[arg(long, default_value = "", conflicts_with = "package")]
    pub(super) package_prefix: String,
    #[arg(long = "kind", default_value = "")]
    pub(super) entity_kind: String,
    #[arg(long, default_value = "")]
    pub(super) annotation: String,
    #[arg(long, default_value = "")]
    pub(super) visibility: String,
    #[arg(long)]
    pub(super) synthetic: Option<bool>,
    #[arg(long = "path")]
    pub(super) paths: Vec<String>,
}

#[derive(Args, Default)]
pub(super) struct SourceArgs {
    #[arg(long, value_parser=clap::value_parser!(u32).range(0..=100), help="Whole lines preceding a call site")]
    pub(super) before: Option<u32>,
    #[arg(long, value_parser=clap::value_parser!(u32).range(0..=100), help="Whole lines following a call site")]
    pub(super) after: Option<u32>,
    #[arg(long, conflicts_with_all=["before","after"], help="Read the enclosing declaration of a call site")]
    pub(super) owner: bool,
    #[arg(long, value_name = "START:END", value_parser = parse_source_lines)]
    pub(super) lines: Option<(u32, u32)>,
    #[arg(long, value_parser = ["worktree", "archive"], help = "Select the source of checked text")]
    pub(super) source_mode: Option<String>,
    #[arg(long)]
    pub(super) regex: bool,
    #[arg(long)]
    pub(super) ignore_case: bool,
    #[arg(long, default_value_t = 0)]
    pub(super) context: u32,
    #[arg(long = "in", default_value = "names", value_parser = ["names", "comments", "names,comments"])]
    pub(super) search_in: String,
}

#[derive(Args, Default)]
pub(super) struct TraversalArgs {
    #[arg(long, default_value = "")]
    pub(super) relation: String,
    #[arg(long,value_parser=["in","out","both"])]
    pub(super) direction: Option<String>,
    #[arg(long)]
    pub(super) unique: bool,
    #[arg(long)]
    pub(super) meta: bool,
    #[arg(long, default_value = "", value_parser = ["", "yes", "unknown", "all"])]
    pub(super) instantiability: String,
    #[arg(long)]
    pub(super) transitive: bool,
    #[arg(long, default_value = "", value_parser = ["", "auto", "exact", "cha"])]
    pub(super) algorithm: String,
    #[arg(long, default_value = "", value_parser = ["", "workspace-open", "workspace-closed", "classpath-open"])]
    pub(super) analysis_world: String,
    #[arg(long, default_value_t = 1)]
    pub(super) depth: u32,
    #[arg(long, default_value = "")]
    pub(super) target: String,
}

#[derive(Args, Default)]
pub(super) struct BuildArgs {
    #[arg(long)]
    pub(super) full: bool,
    #[arg(long)]
    pub(super) source_version: Option<String>,
    #[arg(long)]
    pub(super) toolchain: Option<String>,
    #[arg(long)]
    pub(super) suggestions: Option<bool>,
    #[arg(long, default_value = "")]
    pub(super) expected_revision: String,
}

#[derive(Args, Default)]
pub(super) struct ScopeArgs {
    #[arg(long, default_value = "")]
    pub(super) revision: String,
    #[arg(long, default_value = "")]
    pub(super) world: String,
    #[arg(long, default_value = "")]
    pub(super) module: String,
    #[arg(long, default_value = "ALL")]
    pub(super) scope: String,
}

#[derive(Args, Default)]
pub(super) struct OverviewArgs {
    #[arg(long, default_value = "", value_parser = ["", "project", "modules", "packages", "dependencies"])]
    pub(super) section: String,
    #[arg(long, default_value_t = 0)]
    pub(super) package_depth: u32,
}

impl Command {
    pub(super) fn query_mut(&mut self) -> Option<&mut QueryArgs> {
        match self {
            Command::Index(IndexAction::Activate(a) | IndexAction::Build(a)) => Some(&mut a.query),
            Command::Index(IndexAction::Prepare(a) | IndexAction::Resume(a)) => Some(a),
            Command::Report(ReportAction::Show(a)) => Some(&mut a.query),
            Command::Report(ReportAction::Compare(a)) => Some(&mut a.query),
            Command::Query(QueryAction::Pipeline(a)) => Some(a.as_mut()),
            Command::Doctor(a)
            | Command::Resolve(a)
            | Command::Search(SearchAction::Code(a))
            | Command::Search(SearchAction::Comments(a))
            | Command::Structure(a)
            | Command::Calls(a)
            | Command::CallSites(a)
            | Command::References(a)
            | Command::Source(a)
            | Command::Annotations(a)
            | Command::Relations(RelationsAction::Type(a))
            | Command::Relations(RelationsAction::Callable(a))
            | Command::Relations(RelationsAction::Runtime(a))
            | Command::Dispatch(a)
            | Command::Trace(a)
            | Command::Overview(a)
            | Command::Search(SearchAction::Text(a))
            | Command::Storage(StorageAction::Gc(a))
            | Command::Storage(StorageAction::Recover(a)) => Some(a),
            _ => None,
        }
    }
}

fn parse_source_lines(value: &str) -> Result<(u32, u32), &'static str> {
    let range = value
        .split_once(':')
        .and_then(|(start, end)| Some((start.parse().ok()?, end.parse().ok()?)))
        .filter(|&(start, end)| start > 0 && start <= end);
    range.ok_or("use START:END with 1 <= START <= END")
}
