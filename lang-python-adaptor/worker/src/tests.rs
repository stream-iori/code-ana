use super::*;
use codeana_model::{GRAPH_MODEL_VERSION, SourceUnit, WORKER_PROTOCOL_VERSION};
use std::time::Duration;

#[path = "../../tests/support/frozen.rs"]
mod fixture;

#[tokio::test]
async fn declarations_only_keep_decorators_and_separate_parse_errors() -> Result<()> {
    let (mut client, server) = UnixStream::pair()?;
    let worker = tokio::spawn(session(server));
    let mut frames = FrameReader::default();
    write_frame(
        &mut client,
        &envelope(
            "parse",
            Body::Hello(w::Hello {
                protocol: WORKER_PROTOCOL_VERSION,
                graph_model_version: GRAPH_MODEL_VERSION,
                producer: "fixture".into(),
                extract_declarations: true,
                ..Default::default()
            }),
        ),
    )
    .await?;
    assert!(
        matches!(frames.next(&mut client).await?.body,Some(Body::Hello(reply)) if reply.extract_declarations)
    );
    let source = |id, text: &str| w::DeclarationSource {
        id,
        path: "mod.pyi".into(),
        language: "python".into(),
        text: text.into(),
    };
    write_frame(&mut client,&envelope("parse",Body::ExtractDeclarations(w::ExtractDeclarations{
        version:"0.0.14".into(),backend:"python".into(),deadline_ms:Some(10000),
        files:vec![source(0,"def nope("),source(1,"class A:\n    @staticmethod\n    def f(x='a  b'): # hi\n        return 42\n")],
        ..Default::default()
    }))).await?;
    let Some(Body::DeclarationResult(error)) = frames.next(&mut client).await?.body else {
        panic!()
    };
    assert!(!error.last && error.reason == "syntax_error" && error.declarations.is_empty());
    let Some(Body::DeclarationResult(ok)) = frames.next(&mut client).await?.body else {
        panic!()
    };
    assert!(ok.last && ok.reason.is_empty());
    assert_eq!(ok.declarations.len(), 2);
    let method = &ok.declarations[1];
    assert_eq!(method.scope, ["A"]);
    assert!(method.header.contains("staticmethod") && method.header.contains("'a  b'"));
    assert!(!method.header.contains("hi") && !method.header.contains("return"));
    worker.await??;
    Ok(())
}

#[tokio::test]
async fn frozen_source_is_delivered_and_acknowledged() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), frozen_source_session(None)).await??;
    Ok(())
}

struct AnalysisSession {
    client: UnixStream,
    frames: FrameReader,
    worker: tokio::task::JoinHandle<Result<()>>,
    request: w::Envelope,
}

async fn prepare_analysis(
    scratch: &tempfile::TempDir,
    spool: Option<&std::path::Path>,
) -> Result<AnalysisSession> {
    let mut config = fixture::config(scratch, &[("main.py", "def answer():\n    return 42\n")]);
    let file = &config.files[0];
    if spool.is_some() {
        let mut second = config.inputs.contexts[0].clone();
        second.id = "world-two".into();
        config.inputs.contexts.push(second);
    }
    let manifest = Manifest {
        files: config
            .inputs
            .contexts
            .iter()
            .map(|context| SourceUnit {
                path: file.source.clone(),
                hash: file.sha256.clone(),
                size: file.bytes,
                module: context.module.clone(),
                world: context.world(&config.inputs.roots),
                scope: context.scope.clone(),
                language: "python".into(),
                auxiliary: false,
            })
            .collect(),
    };
    let bytes = serde_json::to_vec(&config)?;
    let input = scratch.path().join("config.json");
    std::fs::write(&input, &bytes)?;
    let (mut client, server) = UnixStream::pair()?;
    let worker = tokio::spawn(session(server));
    let mut frames = FrameReader::default();

    write_frame(
        &mut client,
        &envelope(
            "hello",
            Body::Hello(w::Hello {
                protocol: WORKER_PROTOCOL_VERSION,
                graph_model_version: GRAPH_MODEL_VERSION,
                producer: "fixture".into(),
                deadline_ms: Some(0),
                extract_declarations: false,
            }),
        ),
    )
    .await?;
    assert!(matches!(
        frames.next(&mut client).await?.body,
        Some(Body::Hello(_))
    ));
    write_frame(
        &mut client,
        &envelope(
            "discover",
            Body::Discover(w::Discover {
                unit: "python".into(),
                source_languages: vec!["python".into()],
                deadline_ms: Some(0),
                manifest: Some(map(&manifest)?),
                config: Some(w::discover::Config::Python(Box::new(w::PythonConfig {
                    input: input.to_string_lossy().into_owned(),
                    sha256: hash(&bytes),
                    bytes: bytes.len() as u64,
                }))),
            }),
        ),
    )
    .await?;
    let Some(Body::Context(context)) = frames.next(&mut client).await?.body else {
        bail!("expected context")
    };
    assert_eq!(
        context
            .capabilities
            .iter()
            .any(|cap| cap == codeana_worker_runtime::checkpoint::CAPABILITY),
        spool.is_some()
    );
    let request = envelope(
        "analyze",
        Body::Analyze(w::Analyze {
            full: true,
            deadline_ms: Some(0),
            manifest: Some(map(&manifest)?),
            profile: "fixture".into(),
            checkpoint_spool: spool
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            ..Default::default()
        }),
    );
    Ok(AnalysisSession {
        client,
        frames,
        worker,
        request,
    })
}

#[tokio::test]
async fn queued_cancellation_preempts_analysis_and_replies_on_the_same_attempt() -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let scratch = tempfile::tempdir()?;
    let AnalysisSession {
        mut client,
        mut frames,
        worker,
        request,
    } = prepare_analysis(&scratch, None).await?;
    // Deliver both frames in one write so there is no scheduler race with analysis.
    let mut commands = Vec::new();
    write_frame(&mut commands, &request).await?;
    write_frame(
        &mut commands,
        &envelope("analyze", Body::Cancel(w::Cancel {})),
    )
    .await?;
    client.write_all(&commands).await?;
    let response = tokio::time::timeout(Duration::from_secs(5), frames.next(&mut client)).await??;
    assert_eq!(response.attempt, "analyze");
    assert!(matches!(response.body, Some(Body::Failure(failure)) if failure.code == "CANCELLED"));
    tokio::time::timeout(Duration::from_secs(5), worker).await???;
    Ok(())
}

async fn frozen_source_session(spool: Option<&std::path::Path>) -> Result<String> {
    let scratch = tempfile::tempdir()?;
    let AnalysisSession {
        mut client,
        mut frames,
        worker,
        request,
    } = prepare_analysis(&scratch, spool).await?;
    write_frame(&mut client, &request).await?;
    assert!(matches!(
        frames.next(&mut client).await?.body,
        Some(Body::Begin(_))
    ));

    let mut chunks = 0;
    let mut rows = 0;
    let checksum = loop {
        let frame = frames.next(&mut client).await?;
        assert_eq!(frame.attempt, "analyze");
        match frame.body {
            Some(Body::Chunk(chunk)) => {
                assert_eq!(chunk.seq, chunks);
                chunks += 1;
                rows += chunk.rows.len() as u64;
            }
            Some(Body::End(end)) => {
                assert!(rows > 0);
                assert_eq!((end.chunks, end.count), (chunks, rows));
                break end.checksum;
            }
            body => bail!("prescribed graph stream ended with {body:?}"),
        }
    };
    write_frame(
        &mut client,
        &envelope(
            "analyze",
            Body::Ack(w::Ack {
                revision: "fixture".into(),
            }),
        ),
    )
    .await?;
    assert!(matches!(frames.next(&mut client).await?.body,
                    Some(Body::Acked(ack)) if ack.revision == "fixture"));
    worker.await??;
    Ok(checksum)
}

#[tokio::test]
async fn world_checkpoint_replays_the_original_graph_in_a_new_session() -> Result<()> {
    let spool = tempfile::tempdir()?;
    let root = spool.path().to_owned();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let daemon = tokio::spawn(async move {
        let mut keep = true;
        loop {
            for entry in std::fs::read_dir(&root)? {
                let path = entry?.path();
                let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");
                match extension {
                    "offer" if keep => {
                        std::fs::rename(&path, path.with_extension("restore"))?;
                        keep = false;
                    }
                    "offer" | "hit" => std::fs::remove_file(&path)?,
                    _ => continue,
                }
                sender.send(extension.to_owned())?;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        #[allow(unreachable_code)]
        Ok::<_, anyhow::Error>(())
    });
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        let first = frozen_source_session(Some(spool.path())).await?;
        let second = frozen_source_session(Some(spool.path())).await?;
        assert_eq!(first, second);
        for expected in ["offer", "offer", "hit", "offer"] {
            assert_eq!(receiver.recv().await.as_deref(), Some(expected));
        }
        Ok(())
    })
    .await;
    daemon.abort();
    result?
}
