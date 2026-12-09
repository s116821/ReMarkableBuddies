use remarkable_reader_buddy::simulator::scenario::Scenario;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn fixture() -> Value {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut value: Value = serde_json::from_slice(
        &std::fs::read(root.join("docs/simulator/scenarios/blank-answer.json")).unwrap(),
    )
    .unwrap();
    value["pages"][0]["image"] = root
        .join("docs/validation/images/rem13/final-input.png")
        .to_string_lossy()
        .to_string()
        .into();
    value["llm"] = json!({"mode":"live","model":"local-fixture","max_calls":2,"timeout_seconds":2});
    value["replies"] = json!([]);
    value["output"] = "result".into();
    value
}

fn directory() -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "live-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn invoke(path: &Path, value: &Value, endpoint: &str, key: &str) -> std::process::Output {
    let scenario = path.join("scenario.json");
    std::fs::write(&scenario, serde_json::to_vec(value).unwrap()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_reader-buddy"))
        .current_dir(path)
        .args(["--simulate", scenario.to_str().unwrap()])
        .env("OPENAI_API_KEY", key)
        .env("OPENAI_BASE_URL", endpoint)
        .output()
        .unwrap()
}

fn server(replies: Vec<String>, stall: bool) -> (String, thread::JoinHandle<Vec<Value>>) {
    server_with_delay(replies, stall, Duration::ZERO)
}

fn server_with_delay(
    replies: Vec<String>,
    stall: bool,
    delay: Duration,
) -> (String, thread::JoinHandle<Vec<Value>>) {
    server_with_metadata(replies, stall, delay, json!({"model":"local-fixture"}))
}

fn server_with_metadata(
    replies: Vec<String>,
    stall: bool,
    delay: Duration,
    response_fields: Value,
) -> (String, thread::JoinHandle<Vec<Value>>) {
    server_with_witness(replies, stall, delay, response_fields, None)
}

fn server_with_witness(
    replies: Vec<String>,
    stall: bool,
    delay: Duration,
    response_fields: Value,
    request_received: Option<std::sync::mpsc::SyncSender<()>>,
) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let mut bodies = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(15);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "No local fixture request");
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            assert!(
                reader.read_line(&mut line).unwrap() > 0,
                "local fixture request-line EOF"
            );
            assert!(line.starts_with("POST /v1/chat/completions "));
            let mut length = 0;
            let mut authorized = false;
            loop {
                line.clear();
                assert!(
                    reader.read_line(&mut line).unwrap() > 0,
                    "local fixture header EOF before terminator"
                );
                if line == "\r\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
                if lower.trim() == "authorization: bearer local-test-secret-not-real" {
                    authorized = true;
                }
            }
            assert!(authorized);
            assert!((1..10_000_000).contains(&length));
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            bodies.push(serde_json::from_slice(&body).unwrap());
            if let Some(witness) = &request_received {
                witness.send(()).unwrap();
            }
            if stall {
                thread::sleep(Duration::from_secs(3));
                continue;
            }
            thread::sleep(delay);
            let mut response = response_fields.clone();
            response["choices"] = json!([{"message":{"content":reply}}]);
            let body = response.to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
        }
        bodies
    });
    (endpoint, handle)
}

#[test]
fn default_cli_logs_omit_reader_content_and_arbitrary_provider_metadata() {
    let path = directory();
    let question = "G unc.? PRIVATE_QUESTION_CANARY";
    let answer = "PRIVATE_ANSWER_CANARY: Gravity measurement uncertainty.";
    let (endpoint, handle) = server_with_metadata(
        vec![
            format!("QUESTION: {question}\nQUESTION_BOX: 130,35,200,50\nSELECTION_CENTER: 385,230\n---\nANSWER: {answer}"),
            format!("TRANSCRIPTION: {question}"),
        ],
        false,
        Duration::ZERO,
        json!({"model":"PRIVATE_PROVIDER_MODEL_CANARY", "usage": {
            "prompt_tokens":"PRIVATE_USAGE_CANARY", "completion_tokens":{"private":"PRIVATE_USAGE_OBJECT_CANARY"}, "total_tokens":23
        }}),
    );
    let mut value = fixture();
    value["expect"]["text"] = json!({"0":""});
    value["expect"]["text_contains"] = json!({"1":[question, answer]});
    let scenario = path.join("scenario.json");
    std::fs::write(&scenario, serde_json::to_vec(&value).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_reader-buddy"))
        .current_dir(&path)
        .args(["--simulate", scenario.to_str().unwrap()])
        .env("OPENAI_API_KEY", "local-test-secret-not-real")
        .env("OPENAI_BASE_URL", &endpoint)
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    let requests = handle.join().unwrap();
    let report: Value =
        serde_json::from_slice(&std::fs::read(path.join("result/report.json")).unwrap()).unwrap();
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::remove_dir_all(&path).unwrap();
    assert!(output.status.success(), "{diagnostics}");
    assert_eq!(requests.len(), 2);
    assert_eq!(report["assertion_failures"], json!([]));
    let rendered = report["pages"][1]["text"].as_str().unwrap();
    assert!(rendered.contains(question) && rendered.contains(answer));
    for marker in [
        "PRIVATE_QUESTION_CANARY",
        "PRIVATE_ANSWER_CANARY",
        "PRIVATE_PROVIDER_MODEL_CANARY",
        "PRIVATE_USAGE_CANARY",
        "PRIVATE_USAGE_OBJECT_CANARY",
    ] {
        assert!(
            !diagnostics.contains(marker),
            "Routine default diagnostics leaked synthetic marker {marker}: {diagnostics}"
        );
    }
    assert!(
        diagnostics.contains("total_tokens=Some(23)"),
        "Numeric usage diagnostics disappeared"
    );
}

#[test]
fn delayed_success_checks_the_answer_page_while_the_model_runs() {
    let path = directory();
    let (endpoint, handle) = server_with_delay(replies(), false, Duration::from_millis(1100));
    let mut value = fixture();
    value["llm"]["timeout_seconds"] = 5.into();
    let output = invoke(&path, &value, &endpoint, "local-test-secret-not-real");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(handle.join().unwrap().len(), 2);
    let report: Value =
        serde_json::from_slice(&std::fs::read(path.join("result/report.json")).unwrap()).unwrap();
    std::fs::remove_dir_all(path).unwrap();
    let trace = report["trace"].as_array().unwrap();
    let mut calls = trace.split(|event| event["action"] == "model_request");
    let before_model = calls.next().unwrap();
    assert!(before_model
        .iter()
        .any(|e| e["action"] == "requestguard" && e["page"] == 0));
    assert!(before_model
        .iter()
        .any(|e| e["action"] == "navigation_settled" && e["page"] == 1));
    let calls: Vec<_> = calls.collect();
    assert_eq!(calls.len(), 2);
    for call in calls {
        let response = call
            .iter()
            .position(|e| e["action"] == "model_response")
            .expect("provider request had no response");
        assert!(call[..=response].iter().all(|e| e["page"] == 1));
        assert!(call[..response]
            .iter()
            .any(|e| e["action"] == "requestguard"));
    }
    assert!(report["pages"]
        .as_array()
        .unwrap()
        .iter()
        .all(|page| page["indicator_visible"] == false));
    assert_eq!(report["pages"][0]["unchanged"], true);
}

fn replies() -> Vec<String> {
    let value: Value = serde_json::from_slice(
        &std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("docs/simulator/scenarios/blank-answer.json"),
        )
        .unwrap(),
    )
    .unwrap();
    value["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["text"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn live_schema_rejects_mixed_or_unbounded_configuration() {
    for config in [
        json!({"mode":"live","max_calls":0}),
        json!({"mode":"live","max_calls":201}),
        json!({"mode":"live","timeout_seconds":0}),
        json!({"mode":"live","timeout_seconds":301}),
        json!({"mode":"live","model":" "}),
    ] {
        let mut value = fixture();
        value["llm"] = config;
        assert!(serde_json::from_value::<Scenario>(value)
            .unwrap()
            .validate()
            .is_err());
    }
    let mut value = fixture();
    value["llm"]["api_key"] = "must-not-be-in-scenario".into();
    assert!(serde_json::from_value::<Scenario>(value).is_err());
    let mut value = fixture();
    value["replies"] = json!([{"text":"NONE"}]);
    assert!(serde_json::from_value::<Scenario>(value)
        .unwrap()
        .validate()
        .is_err());
}

#[test]
fn blank_credentials_fail_before_device_or_network() {
    let path = directory();
    let mut value = fixture();
    value["pages"][0]["image"] = "nonexistent.png".into();
    let output = invoke(&path, &value, "http://127.0.0.1:1", "");
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("OPENAI_API_KEY is empty"), "{error}");
    assert!(!path.join("result").exists());
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn live_cli_delegates_real_content_and_exports_without_credentials() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use image::{imageops::FilterType, Rgba};

    let path = directory();
    let mut value = fixture();
    let original_page = image::open(value["pages"][0]["image"].as_str().unwrap()).unwrap();
    let mut native_page = original_page
        .resize_exact(1404, 1872, FilterType::Nearest)
        .to_rgba8();
    // The overview sampler skips x=1. Put a different fine mark in each strip.
    let strip_marks = [(1, 19), (563, 47), (1125, 83)];
    for (y, red) in strip_marks {
        native_page.put_pixel(1, y, Rgba([red, 77, 155, 255]));
    }
    let input = path.join("native.png");
    native_page.save(&input).unwrap();
    let original_file = std::fs::read(&input).unwrap();
    std::fs::write(path.join("strokes.json"), "[[[60,900],[64,900]]]").unwrap();
    value["pages"][0]["image"] = "native.png".into();
    value["pages"][0]["strokes"] = "strokes.json".into();
    value["expect"]["text_contains"] = json!({"1":["6.674215","0.000092"]});
    let (endpoint, handle) = server(replies(), false);
    let output = invoke(&path, &value, &endpoint, "local-test-secret-not-real");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bodies = handle.join().unwrap();
    assert_eq!(bodies.len(), 2);
    for body in bodies {
        assert_eq!(body["model"], "local-fixture");
        let content = body["messages"][0]["content"].as_array().unwrap();
        let images: Vec<_> = content
            .iter()
            .filter_map(|part| part["image_url"]["url"].as_str())
            .map(|url| {
                let bytes = STANDARD
                    .decode(url.strip_prefix("data:image/png;base64,").unwrap())
                    .unwrap();
                image::load_from_memory(&bytes).unwrap().into_rgba8()
            })
            .collect();
        assert_eq!(images.len(), 4);
        assert_eq!(images[0].dimensions(), (768, 1024));
        assert_eq!(images[0].get_pixel(62, 900), &Rgba([0, 0, 0, 255]));
        for (tile, (_, red)) in images[1..].iter().zip(strip_marks) {
            assert_eq!(tile.dimensions(), (1404, 748));
            assert_eq!(tile.get_pixel(1, 1), &Rgba([red, 77, 155, 255]));
        }
        // Overview (62,900) maps to native (114,1646); the last strip starts at 1124.
        assert_eq!(images[3].get_pixel(114, 522), &Rgba([0, 0, 0, 255]));
        assert!(content.iter().any(|part| part["type"] == "text"));
    }
    let report = std::fs::read_to_string(path.join("result/report.json")).unwrap();
    assert!(!report.contains("local-test-secret-not-real"));
    assert!(!report.contains(&endpoint));
    let report: Value = serde_json::from_str(&report).unwrap();
    assert_eq!(report["model_mode"], "live-provider");
    assert_eq!(report["model_calls"], 2);
    let trace = report["trace"].as_array().unwrap();
    let opened = trace
        .iter()
        .position(|event| event["action"] == "navigation_settled" && event["page"] == 1)
        .unwrap();
    let first_request = trace
        .iter()
        .position(|event| event["action"] == "model_request")
        .unwrap();
    assert!(opened < first_request);
    assert_eq!(trace[first_request]["page"], 1);
    assert_eq!(report["pages"][0]["unchanged"], true);
    assert!(path.join("result/page-1.png").exists());
    assert_eq!(std::fs::read(input).unwrap(), original_file);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn landscape_page_reports_accepted_sizes_before_calling_the_provider() {
    let path = directory();
    image::GrayImage::new(1872, 1404)
        .save(path.join("landscape.png"))
        .unwrap();
    let mut value = fixture();
    value["pages"][0]["image"] = "landscape.png".into();
    let output = invoke(
        &path,
        &value,
        "http://127.0.0.1:1",
        "local-test-secret-not-real",
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        error.contains("1872x1404") && error.contains("768x1024 and 1404x1872"),
        "{error}"
    );
    assert!(!path.join("result").exists());
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn report_cannot_replace_a_source_image_even_through_a_hard_link() {
    let path = directory();
    let source = path.join("source.png");
    image::GrayImage::new(1404, 1872).save(&source).unwrap();
    let before = std::fs::read(&source).unwrap();
    std::fs::hard_link(&source, path.join("page-1.png")).unwrap();
    let mut value = fixture();
    value["pages"][0]["image"] = "source.png".into();
    value["output"] = ".".into();
    let output = invoke(
        &path,
        &value,
        "http://127.0.0.1:1",
        "local-test-secret-not-real",
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(error.contains("would overwrite source image"), "{error}");
    assert_eq!(std::fs::read(source).unwrap(), before);
    assert!(!path.join("report.json").exists());
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn call_limit_prevents_second_request_and_retains_report() {
    let path = directory();
    let (endpoint, handle) = server(vec![replies().remove(0)], false);
    let mut value = fixture();
    value["llm"]["max_calls"] = 1.into();
    let output = invoke(&path, &value, &endpoint, "local-test-secret-not-real");
    assert!(!output.status.success());
    assert_eq!(handle.join().unwrap().len(), 1);
    let report: Value =
        serde_json::from_slice(&std::fs::read(path.join("result/report.json")).unwrap()).unwrap();
    assert_eq!(report["model_calls"], 1);
    assert_eq!(report["active_page"], 1);
    assert!(report["trace"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "model_limit"));
    assert_eq!(report["pages"][1]["text"], "");
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn live_timeout_is_bounded_and_retains_failure_evidence() {
    let path = directory();
    let (endpoint, handle) = server(vec!["NONE".into()], true);
    let mut value = fixture();
    value["llm"]["timeout_seconds"] = 1.into();
    let output = invoke(&path, &value, &endpoint, "local-test-secret-not-real");
    assert!(!output.status.success());
    assert_eq!(handle.join().unwrap().len(), 1);
    let report: Value =
        serde_json::from_slice(&std::fs::read(path.join("result/report.json")).unwrap()).unwrap();
    assert_eq!(report["model_calls"], 1);
    assert_eq!(report["active_page"], 1);
    assert_eq!(report["pages"][0]["indicator_visible"], false);
    assert!(report["trace"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "failure_diagnostic"));
    assert_eq!(report["pages"][0]["unchanged"], true);
    assert!(
        !report["trace"].as_array().unwrap().iter().any(|e| matches!(
            e["action"].as_str(),
            Some("statusclear" | "statusstroke" | "line")
        ))
    );
    assert!(String::from_utf8_lossy(&output.stderr)
        .to_lowercase()
        .contains("timeout"));
    assert!(report["trace"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["detail"] == "live error"));
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn pending_http_ticks_on_caller_thread_and_callback_failure_stops_ticks() {
    use remarkable_reader_buddy::{LLMEngine, OpenAI};
    let (sent, received) = std::sync::mpsc::sync_channel(1);
    let (endpoint, handle) = server_with_witness(
        vec!["NONE".into()],
        true,
        Duration::ZERO,
        json!({"model":"local-fixture"}),
        Some(sent),
    );
    let mut model = OpenAI::new(
        "local-fixture".into(),
        "local-test-secret-not-real".into(),
        Some(endpoint),
    )
    .with_timeout(Duration::from_millis(1200));
    model.add_text_content("bounded progress test");
    let caller = thread::current().id();
    let mut ticks = 0;
    let mut witnessed = false;
    let mut pending_ticks = 0;
    let start = Instant::now();
    let result = model.execute_with_progress(&mut || {
        assert_eq!(thread::current().id(), caller);
        ticks += 1;
        if !witnessed {
            match received.try_recv() {
                Ok(()) => witnessed = true,
                Err(std::sync::mpsc::TryRecvError::Empty) => (),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    anyhow::bail!("local fixture request witness unavailable");
                }
            }
        }
        if witnessed {
            pending_ticks += 1;
            if pending_ticks == 2 {
                anyhow::bail!("progress fixture failed");
            }
        }
        Ok(())
    });
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("progress fixture failed"));
    assert!(witnessed);
    assert_eq!(pending_ticks, 2);
    assert!(ticks >= pending_ticks);
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(handle.join().unwrap().len(), 1);
}

// A separate process bounds regressions in the fixture itself: an old EOF loop
// must not leak an unjoinable thread into the main test harness.
#[test]
fn fixture_eof_refuses_in_owned_bounded_children() {
    for case in ["headers", "partial-header", "request-line"] {
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "fixture_eof_child", "--nocapture"])
            .env("RMB_FIXTURE_EOF_NONCE", &nonce)
            .env("RMB_FIXTURE_EOF_CASE", case)
            .env("RUST_BACKTRACE", "0")
            .env_remove("OPENAI_API_KEY")
            .env_remove("OPENAI_BASE_URL")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let timed_out = loop {
            if child.try_wait().unwrap().is_some() {
                break false;
            }
            if Instant::now() >= deadline {
                break true;
            }
            thread::sleep(Duration::from_millis(10));
        };
        if timed_out {
            let _ = child.kill();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            !timed_out,
            "owned EOF fixture child exceeded deadline: {case}; stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.status.success(),
            "EOF fixture child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let marker = format!("fixture-eof-verified:{nonce}:{case}");
        assert!(String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == marker));
    }
}

#[test]
fn fixture_eof_child() {
    let Ok(nonce) = std::env::var("RMB_FIXTURE_EOF_NONCE") else {
        return;
    };
    assert!(!nonce.is_empty());
    let case = std::env::var("RMB_FIXTURE_EOF_CASE").unwrap();
    let (endpoint, handle) = server(vec!["NONE".into()], false);
    let mut client =
        std::net::TcpStream::connect(endpoint.strip_prefix("http://").unwrap()).unwrap();
    let request: &[u8] = match case.as_str() {
        "request-line" => b"",
        "headers" => b"POST /v1/chat/completions HTTP/1.1\r\n",
        "partial-header" => b"POST /v1/chat/completions HTTP/1.1\r\nAuthorization: Bearer local-test-secret-not-real",
        _ => panic!("unsupported owned EOF case"),
    };
    client.write_all(request).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    println!("fixture-eof-sent:{nonce}:{case}");
    std::io::stdout().flush().unwrap();
    let failure = handle
        .join()
        .expect_err("incomplete request must not become an accepted body");
    let message = failure
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| failure.downcast_ref::<String>().map(String::as_str))
        .unwrap();
    assert!(message.contains(if case == "request-line" {
        "local fixture request-line EOF"
    } else {
        "local fixture header EOF before terminator"
    }));
    drop(client);
    println!("fixture-eof-verified:{nonce}:{case}");
}
