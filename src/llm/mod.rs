pub mod openai;

use anyhow::Result;

pub(crate) const ANSWER_BODY_BYTES: usize = 16 * 1024;
pub(crate) const ANSWER_WITH_REFERENCES_BYTES: usize = 30 * 1024;

/// A definite provider response declining the submitted request. The error
/// carries no upstream body, status details, or request data.
#[derive(Debug)]
pub(crate) struct ProviderRefused;

impl std::fmt::Display for ProviderRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("response service refused this request")
    }
}

impl std::error::Error for ProviderRefused {}

/// Invoked at owned submission, never reconstructed from request JSON. The
/// caller holds its complete ordered admission only while submit runs.
pub type ModelHandoff<'a> = dyn FnMut(&mut dyn FnMut() -> Result<()>) -> Result<()> + 'a;

pub trait LLMEngine {
    /// Guarded adapters emit periodic progress no faster than indicator::CADENCE,
    /// plus at most four preflight/completion calls. Unsupported adapters return
    /// None. This is a timing contract, not permission to submit a request.
    fn guarded_timeout(&self) -> Option<std::time::Duration> {
        None
    }
    fn add_text_content(&mut self, text: &str);
    fn add_image_content(&mut self, base64_image: &str);
    fn add_png_content(&mut self, png: &[u8]) {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        self.add_image_content(&STANDARD.encode(png));
    }
    fn clear_content(&mut self);
    fn execute(&mut self) -> Result<String>;
    fn execute_with_progress(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        progress()?;
        self.execute()
    }
    fn execute_with_handoff(
        &mut self,
        _progress: &mut dyn FnMut() -> Result<()>,
        _handoff: &mut ModelHandoff<'_>,
    ) -> Result<String> {
        anyhow::bail!("model adapter does not support guarded submission")
    }
    fn execute_with_deadline(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut ModelHandoff<'_>,
        deadline: std::time::Instant,
    ) -> Result<String> {
        anyhow::ensure!(
            self.guarded_timeout()
                .is_some_and(|timeout| timeout
                    <= deadline.saturating_duration_since(std::time::Instant::now())),
            "model adapter cannot honor the original request deadline"
        );
        self.execute_with_handoff(progress, handoff)
    }

    /// Whether this configured adapter can offer hosted web search in the answer request.
    fn supports_optional_web(&self) -> bool {
        false
    }

    /// Bound the model's answer to 16 KiB before appending verified citation
    /// links. The complete plain-text result, including links, may use 30 KiB.
    fn execute_with_optional_web(
        &mut self,
        _progress: &mut dyn FnMut() -> Result<()>,
        _handoff: &mut ModelHandoff<'_>,
        _deadline: std::time::Instant,
    ) -> Result<String> {
        anyhow::bail!("model adapter does not support optional web search")
    }
}
