use super::{LLMEngine, ProviderRefused};
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use log::{debug, info};
use serde::Serialize;
use serde_json::json;
use serde_json::Value as JsonValue;

mod responses;

pub const DEFAULT_MODEL: &str = "gpt-5.6-terra";
pub(crate) const DEFAULT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
const PNG_DATA_PREFIX: &str = "data:image/png;base64,";

#[derive(Serialize)]
struct ChatRequest<'a> {
    max_completion_tokens: u32,
    messages: [UserMessage<'a>; 1],
    model: &'a str,
}

#[derive(Serialize)]
struct UserMessage<'a> {
    content: &'a [JsonValue],
    role: &'static str,
}

pub struct OpenAI {
    timeout: std::time::Duration,
    model: String,
    base_url: String,
    api_key: String,
    content: Vec<JsonValue>,
    single_request: bool,
    #[cfg(test)]
    optional_web_loopback: bool,
}

impl OpenAI {
    pub fn new(model: String, api_key: String, base_url: Option<String>) -> Self {
        let base_url = base_url.unwrap_or_else(|| "https://api.openai.com".to_string());

        Self {
            timeout: DEFAULT_TIMEOUT,
            model,
            base_url,
            api_key,
            content: Vec::new(),
            single_request: false,
            #[cfg(test)]
            optional_web_loopback: false,
        }
    }

    pub fn from_env(model: Option<String>) -> Result<Self> {
        let api_key = std::env::var("OPENAI_API_KEY")
            .map_err(|_| anyhow::anyhow!("OPENAI_API_KEY environment variable not set"))?;
        anyhow::ensure!(!api_key.trim().is_empty(), "OPENAI_API_KEY is empty");
        let base_url = std::env::var("OPENAI_BASE_URL").ok();
        let model = model.unwrap_or_else(|| DEFAULT_MODEL.to_string());

        Ok(Self::new(model, api_key, base_url))
    }

    /// Bound explicitly requested development calls without changing tablet defaults.
    pub fn with_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Opt-in qualification: never replay a POST through retries or redirects.
    pub(crate) fn with_single_request(mut self) -> Self {
        self.single_request = true;
        self
    }

    pub fn add_content(&mut self, content: JsonValue) {
        self.content.push(content);
    }

    #[cfg(test)]
    pub(crate) fn with_optional_web_loopback(mut self) -> Self {
        self.optional_web_loopback = true;
        self
    }

    fn responses_endpoint(&self) -> Option<String> {
        if self.model != DEFAULT_MODEL {
            return None;
        }
        let origin = self.base_url.trim_end_matches('/');
        if origin == "https://api.openai.com" {
            return Some(format!("{origin}/v1/responses"));
        }
        #[cfg(test)]
        if self.optional_web_loopback {
            let url = reqwest::Url::parse(origin).ok()?;
            if url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
            {
                return Some(format!("{origin}/v1/responses"));
            }
        }
        None
    }
}

impl LLMEngine for OpenAI {
    fn guarded_timeout(&self) -> Option<std::time::Duration> {
        Some(self.timeout)
    }
    fn add_text_content(&mut self, text: &str) {
        self.add_content(json!({
            "type": "text",
            "text": text,
        }));
    }

    fn add_image_content(&mut self, base64_image: &str) {
        self.add_content(image_part(base64_image));
    }

    fn add_png_content(&mut self, png: &[u8]) {
        let encoded_len = base64::encoded_len(png.len(), true).expect("PNG base64 length overflow");
        let mut url = String::with_capacity(PNG_DATA_PREFIX.len() + encoded_len);
        url.push_str(PNG_DATA_PREFIX);
        STANDARD.encode_string(png, &mut url);
        self.add_content(image_url_part(url));
    }

    fn clear_content(&mut self) {
        self.content.clear();
    }

    fn execute(&mut self) -> Result<String> {
        self.execute_with_progress(&mut || Ok(()))
    }

    fn execute_with_progress(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
    ) -> Result<String> {
        self.execute_guarded(progress, &mut |submit| submit(), None)
    }
    fn execute_with_handoff(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut super::ModelHandoff<'_>,
    ) -> Result<String> {
        self.execute_guarded(progress, handoff, None)
    }
    fn execute_with_deadline(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut super::ModelHandoff<'_>,
        deadline: std::time::Instant,
    ) -> Result<String> {
        self.execute_guarded(progress, handoff, Some(deadline))
    }

    fn supports_optional_web(&self) -> bool {
        self.responses_endpoint().is_some()
    }

    fn execute_with_optional_web(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut super::ModelHandoff<'_>,
        deadline: std::time::Instant,
    ) -> Result<String> {
        let endpoint = self
            .responses_endpoint()
            .context("model adapter does not support optional web search")?;
        let body = responses::Request::new(&self.model, &self.content)?;
        self.execute_request(
            &body,
            endpoint,
            responses::parse,
            progress,
            handoff,
            Some(deadline),
        )
    }
}

pub(crate) fn image_part(base64_image: &str) -> JsonValue {
    image_url_part(format!("{PNG_DATA_PREFIX}{base64_image}"))
}

fn image_url_part(url: String) -> JsonValue {
    let mut part = json!({
        "type": "image_url",
        "image_url": { "detail": "high" }
    });
    // Move the full page into the request. Passing the URL through json! copies it.
    part["image_url"]["url"] = JsonValue::String(url);
    part
}

impl OpenAI {
    fn execute_guarded(
        &mut self,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut super::ModelHandoff<'_>,
        deadline: Option<std::time::Instant>,
    ) -> Result<String> {
        let body = ChatRequest {
            max_completion_tokens: 4000,
            messages: [UserMessage {
                content: &self.content,
                role: "user",
            }],
            model: &self.model,
        };
        self.execute_request(
            &body,
            format!("{}/v1/chat/completions", self.base_url),
            parse_response,
            progress,
            handoff,
            deadline,
        )
    }

    fn execute_request(
        &self,
        body: &(impl Serialize + Sync),
        endpoint: String,
        parse: fn(&str) -> Result<String>,
        progress: &mut dyn FnMut() -> Result<()>,
        handoff: &mut super::ModelHandoff<'_>,
        deadline: Option<std::time::Instant>,
    ) -> Result<String> {
        // Refuse before dispatch if the caller has already canceled/lost admission.
        let preflight = std::time::Instant::now();
        progress()?;
        let run = crate::measurement::context();
        let _timing = crate::measurement::Span::new("provider.wait_with_progress");
        // The request worker borrows the page images until it is joined.
        debug!(
            "Request: model={} content_parts={}",
            self.model,
            self.content.len()
        );
        let api_key = &self.api_key;
        let timeout = self.timeout;
        // An admitted deadline owns one submission. Transport redirects or
        // retries must not create another POST outside that handoff.
        let single_request = self.single_request || deadline.is_some();
        let (cancel, mut canceled) = tokio::sync::watch::channel(false);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let mut task = Some(move || {
            let _run = crate::measurement::Run::enter(run);
            let result = (|| -> Result<String> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .context("Create provider runtime")?;
                runtime.block_on(async {
                    let request = async {
                        let timeout = match deadline {
                            Some(deadline) => timeout
                                .min(deadline.saturating_duration_since(std::time::Instant::now())),
                            None => timeout,
                        };
                        anyhow::ensure!(
                            !timeout.is_zero(),
                            "model request expired before dispatch"
                        );
                        let _timing = crate::measurement::Span::new("provider.request");
                        let client = reqwest::Client::builder()
                            .timeout(timeout)
                            .hickory_dns(true);
                        let client = if single_request {
                            client
                                .redirect(reqwest::redirect::Policy::none())
                                .retry(reqwest::retry::never())
                        } else {
                            client
                        };
                        #[cfg(test)]
                        let client = if single_request {
                            client.no_proxy()
                        } else {
                            client
                        };
                        let client = client
                            .build()
                            .context("Create asynchronous provider transport")?;
                        let mut response = client
                            .post(endpoint)
                            .bearer_auth(api_key)
                            .json(body)
                            .send()
                            .await
                            .map_err(provider_error)?
                            .error_for_status()
                            .map_err(response_status_error)?;
                        // Preserve the previous bounded response behavior, including unknown lengths.
                        const MAX_RESPONSE: usize = 10 * 1024 * 1024;
                        anyhow::ensure!(
                            response
                                .content_length()
                                .is_none_or(|size| size <= MAX_RESPONSE as u64),
                            "Model response exceeds bound"
                        );
                        let mut bytes = Vec::new();
                        while let Some(chunk) = response.chunk().await.map_err(provider_error)? {
                            anyhow::ensure!(
                                chunk.len() <= MAX_RESPONSE.saturating_sub(bytes.len()),
                                "Model response exceeds bound"
                            );
                            bytes.extend_from_slice(&chunk);
                        }
                        let text =
                            String::from_utf8(bytes).context("Decode model response text")?;
                        parse(&text)
                    };
                    tokio::pin!(request);
                    tokio::select! {
                        biased;
                        _ = canceled.changed() => Err(anyhow::anyhow!("Model request canceled")),
                        result = &mut request => result,
                    }
                })
                // Dropping this runtime stops async I/O; no blocking HTTP/DNS task
                // is spawned or leaked via a shutdown timeout/background escape.
            })();
            let _ = sender.send(result);
        });
        std::thread::scope(|scope| {
            let mut owned = None;
            let mut submit = || {
                let task = task
                    .take()
                    .context("model request was already handed off")?;
                let worker = std::thread::Builder::new()
                    .name("buddy-provider-request".into())
                    .spawn_scoped(scope, task)
                    .context("Start provider request")?;
                owned = Some(OwnedRequest {
                    cancel: cancel.clone(),
                    worker: Some(worker),
                });
                Ok(())
            };
            handoff(&mut submit)?;
            let mut owned = owned.context("model request was not handed off")?;
            let mut due = preflight
                + crate::workflow::indicator::next_deadline(
                    std::time::Duration::ZERO,
                    preflight.elapsed(),
                );
            let result = loop {
                match receiver
                    .recv_timeout(due.saturating_duration_since(std::time::Instant::now()))
                {
                    Ok(result) => break result,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        break Err(anyhow::anyhow!("Model worker disconnected"))
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        let started = std::time::Instant::now();
                        if let Err(error) = progress() {
                            break Err(error);
                        }
                        due = started
                            + crate::workflow::indicator::next_deadline(
                                std::time::Duration::ZERO,
                                started.elapsed(),
                            );
                    }
                }
            };
            owned.finish()?;
            result
        })
    }
}

/// Always cancel and join owned request work, including callback unwinding.
struct OwnedRequest<'scope> {
    cancel: tokio::sync::watch::Sender<bool>,
    worker: Option<std::thread::ScopedJoinHandle<'scope, ()>>,
}
impl OwnedRequest<'_> {
    fn finish(&mut self) -> Result<()> {
        let _ = self.cancel.send(true);
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("Model worker panicked"))?;
        }
        Ok(())
    }
}
impl Drop for OwnedRequest<'_> {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn provider_error(error: reqwest::Error) -> anyhow::Error {
    if error.is_timeout() {
        anyhow::anyhow!("Model request timeout")
    } else {
        anyhow::Error::from(error.without_url()).context("Model request")
    }
}

fn is_definite_rejection(status: reqwest::StatusCode) -> bool {
    use reqwest::StatusCode;
    // Invalid request, invalid credentials, denied access, unavailable endpoint
    // or model, and rejected input. Timeouts, conflicts, rate limits, and
    // unknown statuses carry no definitive rejection for outcome recording.
    matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::UNAUTHORIZED
            | StatusCode::FORBIDDEN
            | StatusCode::NOT_FOUND
            | StatusCode::UNPROCESSABLE_ENTITY
    )
}

fn response_status_error(error: reqwest::Error) -> anyhow::Error {
    if error.status().is_some_and(is_definite_rejection) {
        ProviderRefused.into()
    } else {
        anyhow::Error::from(error.without_url()).context("Model response status")
    }
}

fn parse_response(body_text: &str) -> Result<String> {
    let json: JsonValue = serde_json::from_str(body_text).context("Decode model response JSON")?;
    info!(
        "API usage: prompt_tokens={:?} completion_tokens={:?} total_tokens={:?}",
        json["usage"]["prompt_tokens"].as_u64(),
        json["usage"]["completion_tokens"].as_u64(),
        json["usage"]["total_tokens"].as_u64()
    );
    debug!("Provider response decoded");

    let message = &json["choices"][0]["message"];
    let content = &message["content"];
    let no_answer =
        content.is_null() || content.as_str().is_some_and(|text| text.trim().is_empty());
    if no_answer
        && message["refusal"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
    {
        return Err(ProviderRefused.into());
    }
    let response_text = content
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("No response content found"))?;

    // Some compatible endpoints omit the finish reason. When supplied, only
    // a normal stop completes the text; a length-limited draft can look valid.
    if let Some(reason) = json["choices"][0].get("finish_reason") {
        anyhow::ensure!(
            reason.as_str() == Some("stop"),
            "Model did not return a complete text response"
        );
    }

    Ok(response_text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{is_definite_rejection, parse_response, ProviderRefused};
    use reqwest::StatusCode;

    #[test]
    fn raw_and_encoded_page_images_produce_the_same_model_input() {
        use super::{LLMEngine, OpenAI};

        let mut model = OpenAI::new("test".into(), String::new(), None);
        model.add_png_content(b"\x89PNG\r\n\x1a\n");
        model.add_image_content("iVBORw0KGgo=");
        let expected = serde_json::json!({
            "type": "image_url",
            "image_url": { "url": "data:image/png;base64,iVBORw0KGgo=", "detail": "high" }
        });
        assert_eq!(model.content, [expected.clone(), expected]);
    }

    #[test]
    fn definite_refusal_is_typed_and_hides_provider_text() {
        for message in [
            r#"{"refusal":"PRIVATE_PROVIDER_DIAGNOSTIC"}"#,
            r#"{"content":null,"refusal":"PRIVATE_PROVIDER_DIAGNOSTIC"}"#,
            r#"{"content":"","refusal":"PRIVATE_PROVIDER_DIAGNOSTIC"}"#,
            r#"{"content":" \t\n","refusal":"PRIVATE_PROVIDER_DIAGNOSTIC"}"#,
        ] {
            let body = format!(r#"{{"choices":[{{"message":{message}}}]}}"#);
            let error = parse_response(&body).unwrap_err();
            assert!(error.is::<ProviderRefused>());
            assert_eq!(
                format!("{error:#}"),
                "response service refused this request"
            );
        }
        for body in [
            r#"{"choices":[{"message":{"content":null}}]}"#,
            r#"{"choices":[{"message":{"content":null,"refusal":" \t"}}]}"#,
        ] {
            assert!(!parse_response(body).unwrap_err().is::<ProviderRefused>());
        }
        assert_eq!(
            parse_response(
                r#"{"choices":[{"message":{"content":" Answer text ","refusal":"declined"}}]}"#
            )
            .unwrap(),
            " Answer text "
        );
    }

    #[test]
    fn only_allowlisted_http_rejections_are_definite() {
        for status in 100..=599 {
            let expected = matches!(status, 400 | 401 | 403 | 404 | 422);
            assert_eq!(
                is_definite_rejection(StatusCode::from_u16(status).unwrap()),
                expected,
                "HTTP {status}",
            );
        }
    }

    #[test]
    fn only_complete_text_choices_are_returned_when_a_finish_reason_is_present() {
        use serde_json::json;

        let mut choice = json!({"message": {"content": "  Original wording.\n"}});
        for reason in [
            json!("length"),
            json!("content_filter"),
            json!("tool_calls"),
            json!("function_call"),
            json!("private-provider-reason"),
            serde_json::Value::Null,
        ] {
            choice["finish_reason"] = reason;
            let body = json!({"choices": [&choice]}).to_string();
            let error = parse_response(&body).unwrap_err();
            assert_eq!(
                error.to_string(),
                "Model did not return a complete text response"
            );
        }
        choice["finish_reason"] = json!("stop");
        let body = json!({"choices": [choice]}).to_string();
        assert_eq!(parse_response(&body).unwrap(), "  Original wording.\n");
    }

    #[test]
    fn response_errors_do_not_panic_or_echo_response_content() {
        for body in [
            "private invalid body",
            "{}",
            r#"{"choices":[{"message":{"content":null}}]}"#,
        ] {
            let error = parse_response(body).unwrap_err().to_string();
            assert!(!error.contains("private invalid body"));
        }
        assert_eq!(
            parse_response(r#"{"choices":[{"message":{"content":"NONE"}}]}"#).unwrap(),
            "NONE"
        );
    }
}
