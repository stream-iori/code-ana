use super::*;
use std::time::Duration;

#[path = "../../tests/support/frozen.rs"]
mod fixture;

#[tokio::test]
async fn frozen_source_is_delivered_and_acknowledged() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), frozen_source_session()).await?
}

async fn frozen_source_session() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let config = fixture::config(&scratch, &[("main.py", "def answer():\n    return 42\n")]);
    let file = &config.files[0];
    let context = &config.inputs.contexts[0];
    let manifest = Manifest {
        files: vec![SourceUnit {
            path: file.source.clone(),
            hash: file.sha256.clone(),
            size: file.bytes,
            module: context.module.clone(),
            world: context.world(&config.inputs.roots),
            scope: context.scope.clone(),
            language: "python".into(),
            auxiliary: false,
        }],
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
                fact_ir: VERSION,
                producer: "fixture".into(),
                deadline_ms: Some(0),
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
    assert!(matches!(
        frames.next(&mut client).await?.body,
        Some(Body::Context(_))
    ));
    write_frame(
        &mut client,
        &envelope(
            "analyze",
            Body::Analyze(w::Analyze {
                full: true,
                deadline_ms: Some(0),
                manifest: Some(map(&manifest)?),
                profile: "fixture".into(),
                ..Default::default()
            }),
        ),
    )
    .await?;
    assert!(matches!(
        frames.next(&mut client).await?.body,
        Some(Body::Begin(_))
    ));

    let mut chunks = 0;
    let mut rows = 0;
    loop {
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
                break;
            }
            body => bail!("prescribed graph stream ended with {body:?}"),
        }
    }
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
    Ok(())
}
