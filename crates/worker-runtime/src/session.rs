//! One request/terminal state machine for every worker. Engine/context data stays outside it.
use anyhow::{Result, bail, ensure};
use codeana_contracts::worker::{Envelope, envelope::Body};
use codeana_model::{DomainError, ErrorCode, GRAPH_MODEL_VERSION, WORKER_PROTOCOL_VERSION};

/// All backends negotiate the same protocol before accepting any input paths.
pub fn hello_reply(request: &codeana_contracts::worker::Hello, producer: &str) -> Result<Body> {
    ensure!(
        request.protocol == WORKER_PROTOCOL_VERSION
            && request.graph_model_version == GRAPH_MODEL_VERSION,
        DomainError::new(ErrorCode::WorkerVersionMismatch, "")
    );
    Ok(Body::Hello(codeana_contracts::worker::Hello {
        protocol: WORKER_PROTOCOL_VERSION,
        graph_model_version: GRAPH_MODEL_VERSION,
        producer: producer.to_owned(),
        extract_declarations: matches!(
            producer,
            "javac-v3"
                | codeana_model::rust::PRODUCER
                | codeana_model::python::PRODUCER
                | codeana_model::go::PRODUCER
                | codeana_model::typescript::PRODUCER
        ),
        ..Default::default()
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReusePolicy {
    FreshProcess,
    HealthyReuse,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Hello,
    Extracting,
    Discovering,
    Ready,
    Analyzing,
    AwaitAck,
    Acking,
    Reusing,
    Closed,
}
pub struct Session {
    phase: Phase,
    policy: ReusePolicy,
    attempt: Option<String>,
    replanned: bool,
}
impl Session {
    pub fn new(policy: ReusePolicy) -> Self {
        Self {
            phase: Phase::Idle,
            policy,
            attempt: None,
            replanned: false,
        }
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn attempt(&self) -> Option<&str> {
        self.attempt.as_deref()
    }
    pub fn awaiting_ack(&self) -> bool {
        matches!(self.phase, Phase::AwaitAck | Phase::Acking)
    }
    /// Discovery and analysis may start new attempts, but only at their legitimate phase.
    /// Bootstrap frames are deliberately smaller. A reused Java process starts
    /// a fresh handshake even though it remembers the previous attempt.
    pub async fn receive<R: tokio::io::AsyncRead + Unpin>(
        &mut self,
        frames: &mut crate::FrameReader,
        input: &mut R,
    ) -> Result<Envelope> {
        let frame = if self.phase == Phase::Idle {
            frames.next_bootstrap(input).await?
        } else {
            frames.next(input).await?
        };
        self.admit(&frame)?;
        Ok(frame)
    }

    /// Acknowledge only after the backend has finished its publication work.
    pub async fn acknowledge<W: tokio::io::AsyncWrite + Unpin>(
        &mut self,
        writer: &mut W,
        ack: codeana_contracts::worker::Ack,
    ) -> Result<()> {
        ensure!(self.phase == Phase::Acking, "PUBLISH_ACK_REQUIRED");
        let attempt = self
            .attempt()
            .ok_or_else(|| anyhow::anyhow!("ATTEMPT_INVALID"))?;
        let reply = Body::Acked(codeana_contracts::worker::Acked {
            revision: ack.revision,
        });
        crate::write_frame(writer, &codeana_contracts::envelope(attempt, reply)).await?;
        self.acked()
    }

    pub fn admit(&mut self, frame: &Envelope) -> Result<()> {
        ensure!(
            !frame.attempt.is_empty() && frame.attempt.len() <= 256,
            "ATTEMPT_INVALID"
        );
        let body = frame
            .body
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("EMPTY_FRAME"))?;
        let next = match body {
            Body::Hello(_) => {
                ensure!(self.phase == Phase::Idle, "DUPLICATE_HELLO");
                Phase::Hello
            }
            Body::ExtractDeclarations(request) => {
                ensure!(
                    self.phase == Phase::Hello && self.attempt.as_deref() == Some(&frame.attempt),
                    "DECLARATION_STATE"
                );
                let mut ids = std::collections::BTreeSet::new();
                ensure!(
                    (1..=128).contains(&request.files.len())
                        && request.files.iter().all(|file| file.text.len() <= 512 << 10
                            && ids.insert(file.id)
                            && codeana_model::safe_path(&file.path)),
                    "DECLARATION_INPUT"
                );
                Phase::Extracting
            }
            Body::Discover(_) => {
                ensure!(self.phase == Phase::Hello, "DISCOVER_STATE");
                Phase::Discovering
            }
            Body::Analyze(_) => {
                ensure!(self.phase == Phase::Ready, "ANALYZE_STATE");
                Phase::Analyzing
            }
            _ => {
                ensure!(
                    self.attempt.as_deref() == Some(frame.attempt.as_str()),
                    "ATTEMPT_MISMATCH"
                );
                match body {
                    Body::Ack(ack) => {
                        ensure!(
                            self.phase == Phase::AwaitAck && !ack.revision.is_empty(),
                            "PUBLISH_ACK_REQUIRED"
                        );
                        Phase::Acking
                    }
                    Body::Reuse(_) => {
                        ensure!(self.phase == Phase::Ready, "ANALYSIS_REUSE_STATE");
                        Phase::Reusing
                    }
                    Body::Cancel(_) => Phase::Closed,
                    _ => bail!("UNEXPECTED_WORKER_MESSAGE"),
                }
            }
        };
        self.attempt = Some(frame.attempt.clone());
        self.phase = next;
        Ok(())
    }
    pub fn extracted(&mut self) -> Result<()> {
        ensure!(self.phase == Phase::Extracting, "DECLARATION_RESULT_STATE");
        self.retire();
        Ok(())
    }
    pub fn discovered(&mut self) -> Result<()> {
        ensure!(self.phase == Phase::Discovering, "DISCOVER_STATE");
        self.phase = Phase::Ready;
        Ok(())
    }
    pub fn completed(&mut self) -> Result<()> {
        ensure!(self.phase == Phase::Analyzing, "RESULT_END_STATE");
        self.phase = Phase::AwaitAck;
        Ok(())
    }
    pub fn replan(&mut self) -> Result<()> {
        ensure!(
            self.phase == Phase::Analyzing && !self.replanned,
            "REPLAN_STATE"
        );
        self.replanned = true;
        self.phase = Phase::Ready;
        Ok(())
    }
    fn retire(&mut self) {
        self.replanned = false;
        self.phase = match self.policy {
            ReusePolicy::FreshProcess => Phase::Closed,
            ReusePolicy::HealthyReuse => Phase::Idle,
        };
        // The host may retire an unused session with Reuse followed by Cancel.
        // Keep only its control identity until a new Hello replaces it; releasing
        // the engine/input state belongs to the caller, independently of pooling.
    }
    pub fn acked(&mut self) -> Result<()> {
        ensure!(self.phase == Phase::Acking, "ACK_STATE");
        self.retire();
        Ok(())
    }
    pub fn reused(&mut self) -> Result<()> {
        ensure!(self.phase == Phase::Reusing, "REUSE_STATE");
        self.retire();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_contracts::{envelope, worker as w};
    #[test]
    fn handshake_checks_both_versions_and_returns_only_the_local_identity() {
        let mut request = codeana_contracts::worker::Hello {
            protocol: WORKER_PROTOCOL_VERSION,
            graph_model_version: GRAPH_MODEL_VERSION,
            producer: "caller".into(),
            deadline_ms: Some(42),
            extract_declarations: false,
        };
        let Body::Hello(reply) = hello_reply(&request, "backend").unwrap() else {
            panic!()
        };
        assert_eq!(reply.producer, "backend");
        assert_eq!(reply.deadline_ms, None);
        request.protocol -= 1;
        assert!(hello_reply(&request, "backend").is_err());
        request.protocol += 1;
        request.graph_model_version -= 1;
        assert!(hello_reply(&request, "backend").is_err());
    }

    #[tokio::test]
    async fn admitted_frames_and_acknowledgements_keep_the_attempt_and_revision() -> Result<()> {
        let mut state = Session::new(ReusePolicy::HealthyReuse);
        let mut frames = crate::FrameReader::default();
        let (mut host, mut worker) = tokio::io::duplex(4096);
        let mut responses = crate::FrameReader::default();
        for attempt in ["one", "two"] {
            for message in [
                hello(attempt),
                discover(attempt),
                analyze(attempt),
                ack(attempt, "r"),
            ] {
                crate::write_frame(&mut host, &message).await?;
                let frame = state.receive(&mut frames, &mut worker).await?;
                match frame.body.unwrap() {
                    Body::Hello(_) => {}
                    Body::Discover(_) => state.discovered()?,
                    Body::Analyze(_) => state.completed()?,
                    Body::Ack(ack) => state.acknowledge(&mut worker, ack).await?,
                    _ => unreachable!(),
                }
            }
            let response = responses.next(&mut host).await?;
            assert_eq!(response.attempt, attempt);
            assert!(matches!(response.body, Some(Body::Acked(result)) if result.revision == "r"));
            assert_eq!(state.phase(), Phase::Idle);
        }
        Ok(())
    }
    fn hello(id: &str) -> Envelope {
        envelope(id, Body::Hello(w::Hello::default()))
    }
    fn discover(id: &str) -> Envelope {
        envelope(
            id,
            Body::Discover(w::Discover {
                unit: "rust".into(),
                source_languages: vec!["rust".into()],
                config: Some(w::discover::Config::Rust(Box::default())),
                ..Default::default()
            }),
        )
    }
    fn analyze(id: &str) -> Envelope {
        envelope(id, Body::Analyze(w::Analyze::default()))
    }
    fn ack(id: &str, revision: &str) -> Envelope {
        envelope(
            id,
            Body::Ack(w::Ack {
                revision: revision.into(),
            }),
        )
    }
    #[test]
    fn declaration_batches_bind_the_attempt_and_skip_index_phases() {
        let file = w::DeclarationSource {
            path: "lib.rs".into(),
            language: "rust".into(),
            ..Default::default()
        };
        let request = |id: &str, files| {
            envelope(
                id,
                Body::ExtractDeclarations(w::ExtractDeclarations {
                    files,
                    backend: "rust".into(),
                    version: "2024".into(),
                    deadline_ms: Some(5000),
                    ..Default::default()
                }),
            )
        };
        for (policy, end) in [
            (ReusePolicy::FreshProcess, Phase::Closed),
            (ReusePolicy::HealthyReuse, Phase::Idle),
        ] {
            let mut session = Session::new(policy);
            assert!(session.admit(&request("h", vec![file.clone()])).is_err());
            session.admit(&hello("h")).unwrap();
            assert!(session.admit(&request("x", vec![file.clone()])).is_err());
            assert!(
                session
                    .admit(&request("h", vec![file.clone(), file.clone()]))
                    .is_err()
            );
            assert!(
                session
                    .admit(&request(
                        "h",
                        vec![w::DeclarationSource {
                            text: "x".repeat((512 << 10) + 1),
                            ..file.clone()
                        }]
                    ))
                    .is_err()
            );
            assert_eq!(session.phase(), Phase::Hello);
            session.admit(&request("h", vec![file.clone()])).unwrap();
            assert!(session.admit(&discover("h")).is_err());
            assert!(session.admit(&ack("h", "revision")).is_err());
            session.extracted().unwrap();
            assert_eq!(session.phase(), end);
        }
    }
    #[test]
    fn illegal_requests_are_atomic_and_never_default_a_context_or_attempt() {
        let mut session = Session::new(ReusePolicy::FreshProcess);
        for frame in [
            discover("d"),
            analyze("a"),
            ack("a", "revision"),
            envelope("a", Body::Reuse(w::Reuse {})),
        ] {
            assert!(session.admit(&frame).is_err());
            assert_eq!(session.phase(), Phase::Idle);
            assert_eq!(session.attempt(), None);
        }
        session.admit(&hello("h")).unwrap();
        assert!(session.admit(&hello("other")).is_err());
        assert_eq!(session.attempt(), Some("h"));
        session.admit(&discover("d")).unwrap();
        assert!(session.admit(&analyze("a")).is_err());
        session.discovered().unwrap();
        assert!(session.discovered().is_err());
        session.admit(&analyze("a")).unwrap();
        assert!(session.admit(&ack("a", "revision")).is_err());
        session.completed().unwrap();
        assert!(session.completed().is_err());
        assert!(session.admit(&analyze("other")).is_err());
        assert!(session.admit(&ack("old", "revision")).is_err());
        assert!(session.admit(&ack("a", "")).is_err());
        session.admit(&ack("a", "revision")).unwrap();
        session.acked().unwrap();
        assert_eq!(session.phase(), Phase::Closed);
        assert!(session.admit(&hello("next")).is_err());
    }
    #[test]
    fn successful_ack_or_reuse_only_reopens_the_explicit_healthy_policy() {
        for policy in [ReusePolicy::FreshProcess, ReusePolicy::HealthyReuse] {
            for reused in [false, true] {
                let mut session = Session::new(policy);
                session.admit(&hello("h")).unwrap();
                session.admit(&discover("d")).unwrap();
                session.discovered().unwrap();
                if reused {
                    session
                        .admit(&envelope("d", Body::Reuse(w::Reuse {})))
                        .unwrap();
                    session.reused().unwrap();
                } else {
                    session.admit(&analyze("a")).unwrap();
                    session.completed().unwrap();
                    session.admit(&ack("a", "revision")).unwrap();
                    session.acked().unwrap();
                }
                assert_eq!(
                    session.admit(&hello("next")).is_ok(),
                    policy == ReusePolicy::HealthyReuse
                );
            }
        }
    }
    #[test]
    fn replan_and_cancel_cannot_switch_a_control_attempt_or_renew_the_task() {
        let mut session = Session::new(ReusePolicy::HealthyReuse);
        session.admit(&hello("h")).unwrap();
        session.admit(&discover("d")).unwrap();
        session.discovered().unwrap();
        session.admit(&analyze("a")).unwrap();
        assert!(
            session
                .admit(&envelope("d", Body::Cancel(w::Cancel {})))
                .is_err()
        );
        session.replan().unwrap();
        session.admit(&analyze("retry")).unwrap();
        assert!(session.replan().is_err());
        session
            .admit(&envelope("retry", Body::Cancel(w::Cancel {})))
            .unwrap();
        assert_eq!(session.phase(), Phase::Closed);
        assert!(session.admit(&hello("next")).is_err());
    }
    #[test]
    fn reused_sessions_accept_the_retiring_cancel_for_both_lifecycle_policies() {
        for policy in [ReusePolicy::FreshProcess, ReusePolicy::HealthyReuse] {
            let mut session = Session::new(policy);
            session.admit(&hello("h")).unwrap();
            session.admit(&discover("d")).unwrap();
            session.discovered().unwrap();
            session
                .admit(&envelope("d", Body::Reuse(w::Reuse {})))
                .unwrap();
            session.reused().unwrap();
            assert!(
                session
                    .admit(&envelope("other", Body::Cancel(w::Cancel {})))
                    .is_err()
            );
            session
                .admit(&envelope("d", Body::Cancel(w::Cancel {})))
                .unwrap();
            assert_eq!(session.phase(), Phase::Closed);
        }
    }
}
