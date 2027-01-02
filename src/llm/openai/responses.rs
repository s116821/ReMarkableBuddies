use super::{ProviderRefused, PNG_DATA_PREFIX};
use crate::llm::{ANSWER_BODY_BYTES, ANSWER_WITH_REFERENCES_BYTES};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::Value;

const MAX_TOOL_CALLS: usize = 4;
const MAX_URL_BYTES: usize = 2048;

#[derive(Serialize)]
pub(super) struct Request<'a> {
    model: &'a str,
    input: [Input<'a>; 1],
    store: bool,
    stream: bool,
    background: bool,
    truncation: &'static str,
    parallel_tool_calls: bool,
    tools: [Tool; 1],
    tool_choice: &'static str,
    max_tool_calls: usize,
    max_output_tokens: u32,
}

#[derive(Serialize)]
struct Input<'a> {
    role: &'static str,
    content: Vec<Part<'a>>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Part<'a> {
    InputText { text: &'a str },
    InputImage { image_url: &'a str, detail: &'a str },
}

#[derive(Serialize)]
struct Tool {
    #[serde(rename = "type")]
    kind: &'static str,
    external_web_access: bool,
}

impl<'a> Request<'a> {
    pub(super) fn new(model: &'a str, content: &'a [Value]) -> Result<Self> {
        ensure!(
            !content.is_empty() && content.len() <= 64,
            "optional web input part limit"
        );
        let mut bytes = 0usize;
        let mut parts = Vec::with_capacity(content.len());
        for part in content {
            let (part, len) = match part["type"].as_str() {
                Some("text") => {
                    let text = part["text"].as_str().context("optional web text absent")?;
                    (Part::InputText { text }, text.len())
                }
                Some("image_url") => {
                    let image = &part["image_url"];
                    let url = image["url"]
                        .as_str()
                        .filter(|url| url.starts_with(PNG_DATA_PREFIX))
                        .context("optional web image is not an inline PNG")?;
                    let detail = image["detail"]
                        .as_str()
                        .filter(|detail| matches!(*detail, "low" | "high" | "auto"))
                        .context("optional web image detail invalid")?;
                    (
                        Part::InputImage {
                            image_url: url,
                            detail,
                        },
                        url.len(),
                    )
                }
                _ => anyhow::bail!("unsupported optional web input part"),
            };
            bytes = bytes.saturating_add(len);
            ensure!(bytes <= 24 * 1024 * 1024, "optional web input byte limit");
            parts.push(part);
        }
        Ok(Self {
            model,
            input: [Input {
                role: "user",
                content: parts,
            }],
            store: false,
            stream: false,
            background: false,
            truncation: "disabled",
            parallel_tool_calls: false,
            tools: [Tool {
                kind: "web_search",
                external_web_access: true,
            }],
            tool_choice: "auto",
            max_tool_calls: MAX_TOOL_CALLS,
            max_output_tokens: 4000,
        })
    }
}

pub(super) fn parse(body: &str) -> Result<String> {
    // Never include a provider body, refusal, field name, or URL in diagnostics.
    const INVALID: &str = "invalid optional web answer response";
    let response = crate::config::inspection::strict_json(body.as_bytes())
        .map_err(|_| anyhow::anyhow!(INVALID))?;
    ensure!(
        response["status"] == "completed"
            && response.get("error").is_none_or(Value::is_null)
            && response
                .get("incomplete_details")
                .is_none_or(Value::is_null),
        INVALID
    );
    let items = response["output"].as_array().context(INVALID)?;
    ensure!(items.len() <= 128, INVALID);
    let mut tools = 0;
    let mut message = None;
    for item in items {
        match item["type"].as_str() {
            Some("reasoning") => ensure!(
                item.get("status")
                    .is_none_or(|status| status.is_null() || status == "completed"),
                INVALID
            ),
            Some("web_search_call") => {
                tools += 1;
                ensure!(
                    tools <= MAX_TOOL_CALLS
                        && item["status"] == "completed"
                        && matches!(
                            item["action"]["type"].as_str(),
                            Some("search" | "open_page" | "find_in_page")
                        ),
                    INVALID
                );
            }
            Some("message") => {
                ensure!(
                    message.is_none()
                        && item["role"] == "assistant"
                        && item["status"] == "completed",
                    INVALID
                );
                // A completed progress message can precede a tool call. Never
                // publish it or treat a refusal as skippable progress.
                if item["phase"] == "commentary" {
                    let parts = item["content"].as_array().context(INVALID)?;
                    ensure!(
                        !parts.is_empty()
                            && parts.iter().all(|part| {
                                part["type"] == "output_text" && part["text"].is_string()
                            }),
                        INVALID
                    );
                    continue;
                }
                ensure!(
                    item["phase"].is_null() || item["phase"] == "final_answer",
                    INVALID
                );
                message = Some(item);
            }
            _ => anyhow::bail!(INVALID),
        }
    }
    let content = message
        .and_then(|message| message["content"].as_array())
        .context(INVALID)?;
    // A refusal is terminal. Do not return a partial answer alongside it.
    if let [part] = content.as_slice() {
        if part["type"] == "refusal"
            && part["refusal"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
        {
            return Err(ProviderRefused.into());
        }
    }
    ensure!(!content.is_empty() && content.len() <= 16, INVALID);
    let mut answer = String::new();
    let mut citations = Vec::new();
    let mut annotation_count = 0;
    for part in content {
        ensure!(part["type"] == "output_text", INVALID);
        let text = part["text"].as_str().context(INVALID)?;
        ensure!(
            answer.len().saturating_add(text.len()) <= ANSWER_BODY_BYTES && !text.contains('\0'),
            INVALID
        );
        answer.push_str(text);
        if let Some(annotations) = part.get("annotations") {
            let annotations = annotations.as_array().context(INVALID)?;
            annotation_count += annotations.len();
            ensure!(annotation_count <= 32, INVALID);
            for annotation in annotations {
                let start = annotation["start_index"].as_u64().context(INVALID)?;
                let end = annotation["end_index"].as_u64().context(INVALID)?;
                ensure!(
                    annotation["type"] == "url_citation"
                        && tools > 0
                        && start < end
                        && end <= text.len() as u64,
                    INVALID
                );
                let url =
                    citation_url(annotation["url"].as_str().context(INVALID)?).context(INVALID)?;
                if !citations.contains(&url) {
                    citations.push(url);
                }
            }
        }
    }
    ensure!(!answer.trim().is_empty(), INVALID);
    log::info!(
        "Reader provider output: completed_web_calls={tools} url_citations={annotation_count}"
    );
    // Preserve the provider's inline wording, including any inline URLs.
    // Keep annotations as HTTPS links even on a plain-text page.
    let mut references = citations
        .iter()
        .filter(|url| !has_inline_link(&answer, url, &citations))
        .peekable();
    if references.peek().is_none() {
        return Ok(answer);
    }
    let mut suffix = String::from("\n\nReferences:\n");
    for url in references {
        suffix.push_str(url);
        suffix.push('\n');
        ensure!(
            answer.len() + suffix.len() <= ANSWER_WITH_REFERENCES_BYTES,
            INVALID
        );
    }
    answer.push_str(&suffix);
    Ok(answer)
}

// A cited page can also be the prefix of a different path, query or fragment.
// Suppress a reference only when the complete link is already in the answer.
fn has_inline_link(answer: &str, url: &str, citations: &[String]) -> bool {
    answer.match_indices(url).any(|(start, _)| {
        let before = &answer[..start];
        if !(before.is_empty()
            || before.ends_with(char::is_whitespace)
            || before.ends_with(['(', '[', '<', '"', '\'', '`']))
        {
            return false;
        }
        let link = &answer[start..];
        let after = &link[url.len()..];
        if after.is_empty() || after.starts_with(char::is_whitespace) {
            return true;
        }
        // Punctuation can be part of a URL. Prefer the longest cited match
        // and keep punctuation inside a Markdown destination significant.
        if before.ends_with("](") && !after.starts_with(')') {
            return false;
        }
        let rest =
            after.trim_start_matches(['.', ',', ';', ':', '!', '?', ')', ']', '>', '"', '\'', '`']);
        (rest.is_empty() || rest.starts_with(char::is_whitespace))
            && !citations
                .iter()
                .any(|other| other.len() > url.len() && link.starts_with(other))
    })
}

fn citation_url(raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw.len() > MAX_URL_BYTES
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() <= MAX_URL_BYTES)
        .then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{
        openai::{OpenAI, DEFAULT_MODEL},
        LLMEngine,
    };
    use serde_json::json;

    fn answer(text: &str, annotations: Vec<Value>) -> Value {
        json!({"type":"message","role":"assistant","status":"completed",
            "content":[{"type":"output_text","text":text,"annotations":annotations}]})
    }

    fn response(output: Vec<Value>) -> String {
        json!({"status":"completed", "output":output}).to_string()
    }

    #[test]
    fn automatic_web_does_not_require_search_and_keeps_https_attribution() {
        let text = "See https://example.invalid/inline and the published result.";
        assert_eq!(parse(&response(vec![answer(text, vec![])])).unwrap(), text);
        let search = json!({"type":"web_search_call","status":"completed",
            "action":{"type":"search"}});
        let citation =
            |url: &str| json!({"type":"url_citation","url":url,"start_index":0,"end_index":3});
        let link = "https://example.invalid/result";
        let annotations = vec![
            citation("https://example.invalid/inline"),
            citation(link),
            citation(link),
        ];
        let mut update = answer(
            "Checking sources.",
            vec![citation("https://example.invalid/progress")],
        );
        update["phase"] = json!("commentary");
        let mut final_reply = answer(text, annotations);
        final_reply["phase"] = json!("final_answer");
        assert_eq!(
            parse(&response(vec![search.clone(), update.clone(), final_reply])).unwrap(),
            format!("{text}\n\nReferences:\n{link}\n")
        );
        for longer in [
            format!("{link}/details"),
            format!("{link}?year=2026"),
            format!("{link}#table"),
            format!("{link}.pdf"),
            format!("{link}!"),
            format!("https://example.invalid/redirect?to={link}"),
        ] {
            for text in [format!("See [data]({longer})."), format!("See {longer}.")] {
                let cited = answer(&text, vec![citation(link), citation(&longer)]);
                assert_eq!(
                    parse(&response(vec![search.clone(), cited])).unwrap(),
                    format!("{text}\n\nReferences:\n{link}\n")
                );
            }
        }
        assert!(parse(&response(vec![update])).is_err());
        assert!(parse(&response(vec![answer("4", vec![]), answer("5", vec![])])).is_err());
        let full = "a".repeat(ANSWER_BODY_BYTES);
        assert_eq!(
            parse(&response(vec![
                search.clone(),
                answer(&full, vec![citation(link)])
            ]))
            .unwrap(),
            format!("{full}\n\nReferences:\n{link}\n")
        );
        assert!(parse(&response(vec![answer(&format!("{full}a"), vec![])])).is_err());
        for bad in [
            "http://example.invalid/result",
            "https://private@invalid.example/result",
            "https://example.invalid/a\nprivate",
        ] {
            assert!(parse(&response(vec![
                search.clone(),
                answer(text, vec![citation(bad)])
            ]))
            .is_err());
        }
        assert!(parse(&response(vec![answer(text, vec![citation(link)])])).is_err());
        let mut incomplete = search.clone();
        incomplete["status"] = json!("in_progress");
        assert!(parse(&response(vec![incomplete, answer(text, vec![])])).is_err());
        let mut over_limit = vec![search; MAX_TOOL_CALLS + 1];
        over_limit.push(answer(text, vec![]));
        assert!(parse(&response(over_limit)).is_err());
        let refusal = json!({"type":"message","role":"assistant","status":"completed",
            "content":[{"type":"refusal","refusal":"private upstream diagnostic"}]});
        assert!(parse(&response(vec![refusal.clone()]))
            .unwrap_err()
            .is::<ProviderRefused>());
        let mut refused_update = refusal;
        refused_update["phase"] = json!("commentary");
        assert!(parse(&response(vec![refused_update, answer("4", vec![])])).is_err());
        assert!(
            !format!("{:#}", parse("private invalid response").unwrap_err()).contains("private")
        );
    }

    #[test]
    fn guarded_optional_web_uses_one_multimodal_responses_request() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            net::TcpListener,
            time::{Duration, Instant},
        };

        assert!(OpenAI::new(DEFAULT_MODEL.into(), String::new(), None).supports_optional_web());
        assert!(!OpenAI::new("other".into(), String::new(), None).supports_optional_web());
        assert!(!OpenAI::new(
            DEFAULT_MODEL.into(),
            String::new(),
            Some("https://api.openai.com.example.org".into())
        )
        .supports_optional_web());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut model = OpenAI::new(DEFAULT_MODEL.into(), "fixture".into(), Some(origin))
            .with_timeout(Duration::from_secs(4));
        assert!(!model.supports_optional_web());
        model = model.with_optional_web_loopback();
        assert!(model.supports_optional_web());
        model.add_text_content("Question");
        model.add_image_content("iVBORw0KGgo=");
        listener.set_nonblocking(true).unwrap();
        let worker = std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(4);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(err)
                        if err.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < end =>
                    {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(err) => panic!("optional web loopback accept failed: {err}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "POST /v1/responses HTTP/1.1\r\n");
            let mut size = None;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        size = Some(value.trim().parse::<usize>().unwrap());
                    }
                }
            }
            let mut body = vec![0; size.unwrap()];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["model"], DEFAULT_MODEL);
            assert_eq!(body["tool_choice"], "auto");
            assert_eq!(body["store"], false);
            assert_eq!(
                body["tools"][0],
                json!({"type":"web_search","external_web_access":true})
            );
            assert_eq!(
                body["input"][0]["content"],
                json!([{"type":"input_text","text":"Question"},
                    {"type":"input_image","image_url":"data:image/png;base64,iVBORw0KGgo=",
                     "detail":"high"}])
            );
            let mut update = answer("Reading the question.", vec![]);
            update["phase"] = json!("commentary");
            let answer = response(vec![update, answer("4", vec![])]);
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            )
            .unwrap();
            listener
        });
        let mut submissions = 0;
        let result = model.execute_with_optional_web(
            &mut || Ok(()),
            &mut |submit| {
                submissions += 1;
                submit()
            },
            Instant::now() + Duration::from_secs(4),
        );
        let listener = worker.join().unwrap();
        assert_eq!(result.unwrap(), "4");
        assert_eq!(submissions, 1);
        assert!(
            matches!(listener.accept(), Err(err) if err.kind() == std::io::ErrorKind::WouldBlock)
        );
    }
}
