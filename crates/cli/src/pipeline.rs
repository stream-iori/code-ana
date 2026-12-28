//! A bounded text query specification, not a shell program.
use anyhow::{Context, Result, ensure};
use clap::{Args, FromArgMatches};
use codeana_model::{DomainError, ErrorCode, Operation, Stage, TaskInput};
use std::{fs::File, io::Read, path::Path};

const MAX_SPEC_BYTES: u64 = 1024 * 1024;
const STAGE_FIELDS: &[&str] = &[
    "selector",
    "direction",
    "relation",
    "unique",
    "meta",
    "instantiability",
    "transitive",
    "algorithm",
    "analysis_world",
    "depth",
    "target",
    "source_mode",
    "before",
    "after",
    "owner",
];

fn stage_fields(operation: Operation) -> Option<Vec<&'static str>> {
    if operation == Operation::Pipeline {
        return None;
    }
    let mut fields = codeana_application::query_input_fields(operation)?;
    fields.retain(|field| STAGE_FIELDS.contains(field));
    if codeana_application::stage_consumes_input(operation) {
        fields.push("from");
    }
    if operation == Operation::Overview {
        // The stage projects only the project section. Mode options belong to single queries.
        fields.clear();
    }
    Some(fields)
}

pub fn stage_options(operation: Operation) -> Option<String> {
    Some(
        stage_fields(operation)?
            .into_iter()
            .filter(|&field| field != "selector")
            .map(|field| format!("--{}", field.replace('_', "-")))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

pub fn read(path: &Path) -> Result<(Vec<Stage>, Vec<usize>)> {
    let mut bytes = Vec::new();
    if path == Path::new("-") {
        std::io::stdin()
            .lock()
            .take(MAX_SPEC_BYTES + 1)
            .read_to_end(&mut bytes)?;
    } else {
        File::open(path)
            .and_then(|file| file.take(MAX_SPEC_BYTES + 1).read_to_end(&mut bytes))
            .with_context(|| format!("read pipeline file {}", path.display()))?;
    }
    ensure!(
        bytes.len() as u64 <= MAX_SPEC_BYTES,
        DomainError::new(ErrorCode::PipelineSpecBudget, "maximum 1 MiB")
    );
    parse(std::str::from_utf8(&bytes).context("pipeline file must be UTF-8")?)
}

pub fn inline(expression: &str) -> Result<(Vec<Stage>, Vec<usize>)> {
    ensure!(
        expression.len() as u64 <= MAX_SPEC_BYTES,
        DomainError::new(ErrorCode::PipelineSpecBudget, "maximum 1 MiB")
    );
    let mut spec = String::with_capacity(expression.len());
    let mut quote = None;
    let mut escaped = false;
    for c in expression.chars() {
        if escaped {
            escaped = false;
        } else if c == '\\' && quote != Some('\'') {
            escaped = true;
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_none() {
            if matches!(c, '\'' | '"') {
                quote = Some(c);
            }
            if c == '|' {
                spec.push('\n');
                continue;
            }
        }
        ensure!(
            !matches!(c, '\r' | '\n'),
            "inline query expects a single line"
        );
        spec.push(c);
    }
    ensure!(
        !spec.split('\n').any(|s| s.trim().is_empty()),
        "empty pipeline stage"
    );
    parse(&spec)
}

fn parse(text: &str) -> Result<(Vec<Stage>, Vec<usize>)> {
    let mut stages = Vec::new();
    let mut lines = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let name = line.split_whitespace().next().unwrap_or_default();
        let location = || format!("pipeline line {} ({name})", index + 1);
        ensure!(
            stages.len() < 16,
            DomainError::new(
                ErrorCode::PipelineStageBudget,
                format!("{}: maximum 16 stages", location())
            )
        );
        stages.push(parse_stage(line, stages.is_empty()).with_context(location)?);
        lines.push(index + 1);
    }
    ensure!(
        !stages.is_empty(),
        DomainError::new(ErrorCode::PipelineRequired, "at least one stage")
    );
    Ok((stages, lines))
}

pub fn diagnostic(error: &anyhow::Error, request: &TaskInput, lines: &[usize]) -> String {
    if let Some(&codeana_application::PipelineStageIndex(index)) = error.downcast_ref()
        && let Some((&line, stage)) = lines.get(index).zip(request.command.stages.get(index))
    {
        let causes = error
            .chain()
            .skip(1)
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(": ");
        return format!("pipeline line {line} ({}): {causes}", stage.operation);
    }
    format!("{error:#}")
}

fn parse_stage(line: &str, first: bool) -> Result<Stage> {
    let words = words(line)?;
    let operation: Operation = words[0].parse()?;
    let fields = stage_fields(operation).context(DomainError::new(
        ErrorCode::UnsupportedOperation,
        "pipeline accepts non-nested core queries only",
    ))?;
    let mut command = super::QueryArgs::augment_args(
        clap::Command::new(operation.as_str()).disable_help_flag(true),
    )
    .arg(
        clap::Arg::new("from")
            .long("from")
            .value_parser(["entity", "caller", "callee", "target", "parent", "site"])
            .default_value("entity"),
    );
    let matches = command.try_get_matches_from_mut(words.iter())?;
    for field in super::command_contract::explicit(&matches) {
        if field == "from" {
            ensure!(
                codeana_application::stage_consumes_input(operation),
                DomainError::new(
                    ErrorCode::PipelineStageDoesNotConsumeInput,
                    "use this operation as the first stage without --from"
                )
            );
            ensure!(
                !first,
                DomainError::new(
                    ErrorCode::PipelineInvalidEndpoint,
                    "--from requires a preceding stage"
                )
            );
        }
        if field == "depth" && codeana_application::depth_requires_transitive(operation) {
            ensure!(
                matches.get_flag("transitive"),
                DomainError::new(ErrorCode::InvalidArgument, "--depth requires --transitive")
            );
        }
        if !fields.contains(&field.as_str()) {
            let flag = command
                .get_arguments()
                .find(|arg| arg.get_id().as_str() == field)
                .and_then(clap::Arg::get_long)
                .unwrap_or(&field);
            let scope = if super::command_contract::fields("pipeline")
                .is_some_and(|outer| outer.contains(&field.as_str()))
            {
                "belongs on the outer pipeline command"
            } else {
                "is not supported by this stage"
            };
            return Err(
                DomainError::new(ErrorCode::InvalidArgument, format!("--{flag} {scope}")).into(),
            );
        }
    }
    let from = matches.get_one::<String>("from").expect("stage endpoint");
    let args = super::QueryArgs::from_arg_matches(&matches)?;
    let default_direction = if operation == Operation::References {
        "in"
    } else {
        "out"
    };
    Ok(Stage {
        operation,
        before: args.source.before,
        after: args.source.after,
        owner: args.source.owner,
        source_mode: args
            .source
            .source_mode
            .as_deref()
            .map(str::parse)
            .transpose()?,
        target: args.traversal.target,
        selector: args.selector,
        direction: args
            .traversal
            .direction
            .as_deref()
            .unwrap_or(default_direction)
            .parse()?,
        relation: args.traversal.relation,
        unique: args.traversal.unique,
        meta: args.traversal.meta,
        instantiability: args.traversal.instantiability.parse()?,
        transitive: args.traversal.transitive,
        algorithm: args.traversal.algorithm.parse()?,
        analysis_world: args.traversal.analysis_world.parse()?,
        depth: args.traversal.depth,
        endpoint: if from == "entity" {
            codeana_model::Endpoint::Entity
        } else {
            from.parse()?
        },
    })
}

fn words(line: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut started = false;
    for c in line.chars() {
        if escaped {
            current.push(match c {
                'n' if quote == Some('"') => '\n',
                'r' if quote == Some('"') => '\r',
                't' if quote == Some('"') => '\t',
                other => other,
            });
            escaped = false;
            started = true;
            continue;
        }
        if c == '\\' && quote != Some('\'') {
            escaped = true;
            started = true;
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                current.push(c);
            }
            started = true;
        } else if c == '\'' || c == '"' {
            quote = Some(c);
            started = true;
        } else if c.is_whitespace() {
            if started {
                result.push(std::mem::take(&mut current));
                started = false;
            }
        } else {
            current.push(c);
            started = true;
        }
    }
    ensure!(
        quote.is_none() && !escaped,
        DomainError::new(
            ErrorCode::InvalidArgument,
            "unterminated pipeline quote or escape"
        )
    );
    if started {
        result.push(current);
    }
    ensure!(
        !result.is_empty(),
        DomainError::new(ErrorCode::PipelineRequired, "empty stage")
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selector_hash_and_typed_endpoints_survive_text_parsing() {
        let (stages, lines) = parse("search-code 'greet'\n\nsource --from entity\n").unwrap();
        assert_eq!(stages.len(), 2);
        assert_eq!(lines, [1, 3]);
        assert_eq!(
            words("source 'p.Service#greet(java.lang.String)'").unwrap()[1],
            "p.Service#greet(java.lang.String)"
        );
        assert!(parse("pipeline nested.txt").is_err());
        assert!(parse("source 'unterminated").is_err());
        assert!(parse("source --execute").is_err());
    }
    #[test]
    fn inline_preserves_escaped_and_quoted_separators() {
        let (stages, _) = inline(r#"resolve 'a|b' | source"#).unwrap();
        assert_eq!(stages.len(), 2);
        assert_eq!(stages[0].selector, "a|b");
        assert_eq!(inline(r"resolve a\|b").unwrap().0[0].selector, "a|b");
        assert!(inline("resolve a || source").is_err());
    }
    #[test]
    fn shell_substitutions_are_data_not_execution() {
        assert_eq!(
            words("search-code '$(touch /tmp/no)' ").unwrap()[1],
            "$(touch /tmp/no)"
        );
    }
}
