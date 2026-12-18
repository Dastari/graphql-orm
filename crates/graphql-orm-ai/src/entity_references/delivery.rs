//! Freshness-bounded transport delivery for resolved entity references.

/// Longest time a local-process provider registration may allow between the
/// resolution of a dispatch's entity references and the moment the one write
/// that delivers them to the process may begin.
pub const AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE: std::time::Duration =
    std::time::Duration::from_secs(60);

/// How an attempt to write a frame that carries resolved data ended.
#[cfg(any(
    feature = "local-harness",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp",
    feature = "provider-codex-app-server"
))]
pub(crate) enum ResolvedWrite<T> {
    /// The freshness deadline had passed before the write was first polled.
    /// Nothing was written; the caller sends the all-marker frame instead.
    NotStarted,
    /// The write ran to completion and returned this.
    Completed(T),
    /// The deadline passed while the write was in progress. The write future
    /// has been dropped. The caller must fail the turn and make sure nothing
    /// is ever written through that writer again.
    Abandoned,
}

#[cfg(all(
    test,
    any(
        feature = "local-harness",
        feature = "provider-grok-acp",
        feature = "provider-claude-code",
        feature = "provider-antigravity-acp",
        feature = "provider-codex-app-server",
        feature = "provider-openai-core",
        feature = "provider-anthropic-core",
        feature = "provider-xai-core",
        feature = "provider-ollama-core",
        feature = "provider-openai-compatible-core",
        feature = "provider-chat-completions-core"
    )
))]
thread_local! {
    /// Test seam: time that passes between the encoding of a resolved frame
    /// and the start check of its write, on the current thread.
    pub(crate) static DELAY_BEFORE_RESOLVED_WRITE: std::cell::Cell<std::time::Duration> =
        const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// Runs the one write of an already encoded frame that carries resolved
/// data, under the freshness `deadline` of its dispatch.
///
/// The deadline bounds when the write may **begin**. It is compared with the
/// clock here, after encoding, on the first poll of `write` and before `write`
/// itself is polled; if it has passed, `write` is never polled and
/// [`ResolvedWrite::NotStarted`] is returned. Once the write has begun, the
/// deadline is polled before every further poll of `write` (a deadline-first,
/// biased select), so expiry wins over more writing. A write that completes
/// within a poll that began before expiry is allowed to finish.
#[cfg(any(
    feature = "local-harness",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp",
    feature = "provider-codex-app-server"
))]
pub(crate) async fn write_resolved_before<T>(
    deadline: std::time::Instant,
    write: impl std::future::Future<Output = T>,
) -> ResolvedWrite<T> {
    #[cfg(test)]
    {
        let delay = DELAY_BEFORE_RESOLVED_WRITE.get();
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
    }
    let started = std::sync::atomic::AtomicBool::new(false);
    let has_started = || started.load(std::sync::atomic::Ordering::SeqCst);
    let mut write = std::pin::pin!(write);
    let tracked = std::future::poll_fn(|context| {
        if !has_started() {
            if std::time::Instant::now() >= deadline {
                return std::task::Poll::Ready(None);
            }
            started.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        write.as_mut().poll(context).map(Some)
    });
    let expiry = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
    tokio::select! {
        biased;
        () = expiry => {
            if has_started() {
                ResolvedWrite::Abandoned
            } else {
                ResolvedWrite::NotStarted
            }
        }
        output = tracked => match output {
            Some(output) => ResolvedWrite::Completed(output),
            None => ResolvedWrite::NotStarted,
        },
    }
}
