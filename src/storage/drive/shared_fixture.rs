//! Test-only append/exclusive HTTP model used by real Worker/GoogleDrive tests.
//! It supplies no production provider qualification or configurable transport.
use super::*;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
};

pub(crate) const CLIENT_ID: &str = "shared-wire-app.apps.googleusercontent.com";

#[derive(Clone)]
struct File {
    metadata: Value,
    bytes: Vec<u8>,
}
struct Uploading {
    metadata: Value,
    total: usize,
    bytes: Vec<u8>,
}
type RequestObserver = Arc<dyn Fn(&str) + Send + Sync>;
#[derive(Default)]
struct Model {
    files: BTreeMap<String, File>,
    uploads: BTreeMap<String, Uploading>,
    next: u64,
    requests: Vec<String>,
    lose_create: Option<String>,
    fail_get_once: Option<String>,
    incomplete_listing: bool,
    omit_from_listing: Option<String>,
    slot_posts: Vec<String>,
    uploads_sent: Vec<(String, Value)>,
    expire_once: bool,
    lose_marker_once: bool,
    about_status: Option<u16>,
    transient_about_failures: usize,
    drop_about_body: bool,
    next_token_ttl: Option<u64>,
    next_token_scope: Option<Value>,
    rotating_refresh: Option<&'static str>,
    lose_root_once: bool,
    observer: Option<RequestObserver>,
}
pub(crate) struct Wire {
    base: String,
    model: Arc<Mutex<Model>>,
    stop: Arc<AtomicBool>,
    server: Option<thread::JoinHandle<()>>,
}
impl Wire {
    pub fn incomplete_listing(&self, incomplete: bool) {
        self.model.lock().unwrap().incomplete_listing = incomplete;
    }

    pub fn omit_from_listing(&self, id: Option<&str>) {
        self.model.lock().unwrap().omit_from_listing = id.map(str::to_owned);
    }

    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let model = Arc::new(Mutex::new(Model::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let captured = model.clone();
        let ended = stop.clone();
        let endpoint = base.clone();
        let server = thread::spawn(move || {
            let mut children = Vec::new();
            while !ended.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let model = captured.clone();
                        let base = endpoint.clone();
                        children.push(thread::spawn(move || serve(stream, &base, &model)));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(e) => panic!("shared fixture accept: {e}"),
                }
            }
            for child in children {
                child.join().unwrap();
            }
        });
        Self {
            base,
            model,
            stop,
            server: Some(server),
        }
    }
    pub fn client(&self, credential_path: PathBuf, group: Uuid) -> GoogleDrive {
        files::directory(credential_path.parent().unwrap()).unwrap();
        files::atomic_json(
            &credential_path,
            &Credentials {
                credential_version: 1,
                client_id: CLIENT_ID.into(),
                client_secret: None,
                access_token: "shared-wire-token".into(),
                refresh_token: "shared-wire-refresh".into(),
                expires_at: now() + 3600,
                scopes: vec![APP_SCOPE.into()],
                account_permission_id: "shared-wire-account".into(),
                collection: group,
            },
        )
        .unwrap();
        self.reopen_client(credential_path)
    }
    pub fn reopen_client(&self, credential_path: PathBuf) -> GoogleDrive {
        self.route(GoogleDrive::open(credential_path).unwrap())
    }
    #[cfg(target_os = "linux")]
    pub fn reopen_registered(
        &self,
        store: &crate::storage::Store,
        config: &Path,
        allowed_client_id: &str,
    ) -> Result<GoogleDrive> {
        Ok(self.route(GoogleDrive::open_registered_isolated(
            store,
            config,
            allowed_client_id,
        )?))
    }
    #[cfg(target_os = "linux")]
    pub fn reply_with_scope(&self, scope: Value) {
        self.model.lock().unwrap().next_token_scope = Some(scope);
    }
    fn route(&self, mut client: GoogleDrive) -> GoogleDrive {
        client.api = format!("{}/drive/v3", self.base);
        client.upload_api = format!("{}/upload/drive/v3", self.base);
        client.token_url = format!("{}/token", self.base);
        client.token_info_url = format!("{}/tokeninfo", self.base);
        client
    }
    pub fn install_grant(&self, credential_path: PathBuf, group: Uuid) -> String {
        self.client(credential_path, group).binding_digest()
    }
    pub fn object(&self, id: &str, group: Uuid, bytes: Vec<u8>) {
        let tag = Tag {
            collection: group,
            kind: "object".into(),
            sha256: digest(&bytes),
        };
        self.model.lock().unwrap().files.insert(
            id.into(),
            File {
                metadata: json!({"id":id,"appProperties":tag.properties(),"trashed":false}),
                bytes,
            },
        );
    }
    pub fn immutable(&self, id: &str, properties: &BTreeMap<String, String>, bytes: Vec<u8>) {
        self.model.lock().unwrap().files.insert(
            id.into(),
            File {
                metadata: json!({"id":id,"appProperties":properties,"trashed":false}),
                bytes,
            },
        );
    }
    pub fn uploads_sent(&self) -> Vec<(String, Value)> {
        self.model.lock().unwrap().uploads_sent.clone()
    }
    pub fn lose_marker_once(&self) {
        self.model.lock().unwrap().lose_marker_once = true;
    }
    pub fn lose_root_once(&self) {
        self.model.lock().unwrap().lose_root_once = true;
    }
    pub fn expire_once(&self) {
        self.model.lock().unwrap().expire_once = true;
    }
    pub fn about_status(&self, status: u16) {
        self.model.lock().unwrap().about_status = Some(status);
    }
    #[cfg(target_os = "linux")]
    pub fn rotate_refresh_once(&self) {
        self.model.lock().unwrap().rotating_refresh = Some("shared-wire-refresh");
    }
    #[cfg(target_os = "linux")]
    pub fn fail_about_reads(&self, count: usize) {
        self.model.lock().unwrap().transient_about_failures = count;
    }
    #[cfg(target_os = "linux")]
    pub fn truncate_about_once(&self) {
        self.model.lock().unwrap().drop_about_body = true;
    }
    #[cfg(target_os = "linux")]
    pub fn expire_next_bearer(&self) {
        self.model.lock().unwrap().next_token_ttl = Some(1);
    }
    pub fn slot(&self, binding: &slot::SlotBinding, id: &str, bytes: Vec<u8>) {
        self.object(id, binding.group, bytes.clone());
        self.model.lock().unwrap().files.insert(
            binding.slot_id.clone(),
            File {
                metadata: json!({"id":binding.slot_id,"trashed":false,
            "appProperties":{"buddy_protocol":"1","kind":"commit-slot","collection":binding.group,
                "descriptor_id":id,"sha256":digest(&bytes),"scope_sha256":binding.scope_sha256}}),
                bytes: vec![],
            },
        );
    }
    pub fn remove_fixture_object(&self, id: &str) {
        assert!(self.model.lock().unwrap().files.remove(id).is_some());
    }
    pub fn fail_get_once(&self, id: &str) {
        self.model.lock().unwrap().fail_get_once = Some(id.into());
    }
    pub fn slot_posts(&self) -> Vec<String> {
        self.model.lock().unwrap().slot_posts.clone()
    }
    pub fn requests(&self) -> Vec<String> {
        self.model.lock().unwrap().requests.clone()
    }
    pub fn lose_create(&self, id: &str) {
        self.model.lock().unwrap().lose_create = Some(id.into());
    }
    pub fn observe_requests(&self, observer: impl Fn(&str) + Send + Sync + 'static) {
        self.model.lock().unwrap().observer = Some(Arc::new(observer));
    }
}
impl Drop for Wire {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.server.take().unwrap().join().unwrap();
    }
}
fn find(bytes: &[u8], needle: &[u8]) -> usize {
    bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("shared fixture framing")
}
fn serve(mut stream: TcpStream, base: &str, model: &Arc<Mutex<Model>>) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    let end = loop {
        let n = stream.read(&mut buffer).unwrap();
        assert!(n > 0);
        bytes.extend_from_slice(&buffer[..n]);
        if let Some(p) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        assert!(bytes.len() < 65536);
    };
    let headers = String::from_utf8(bytes[..end].to_vec()).unwrap();
    let header = |key: &str| {
        headers.lines().find_map(|line| {
            line.split_once(':')
                .filter(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v.trim().to_owned())
        })
    };
    let length = header("content-length")
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(0);
    assert!(length <= 32 * 1024 * 1024);
    while bytes.len() < end + length {
        let n = stream.read(&mut buffer).unwrap();
        assert!(n > 0);
        bytes.extend_from_slice(&buffer[..n]);
    }
    let first = headers.lines().next().unwrap();
    let mut request = first.split_whitespace();
    let method = request.next().unwrap();
    let target = request.next().unwrap();
    let path = target.split('?').next().unwrap();
    let body = &bytes[end..end + length];
    let observer = model.lock().unwrap().observer.clone();
    if let Some(observer) = observer {
        observer(first);
    }
    let mut model = model.lock().unwrap();
    model.requests.push(first.into());
    let mut extra = Vec::<(String, String)>::new();
    let (status, response) = if method == "POST" && path == "/tokeninfo" {
        assert_eq!(
            header("authorization").as_deref(),
            Some("Bearer shared-wire-token")
        );
        (
            200,
            serde_json::to_vec(&json!({"aud":CLIENT_ID,"expires_in":"3600","scope":APP_SCOPE}))
                .unwrap(),
        )
    } else if method == "GET" && path == "/drive/v3/about" {
        if std::mem::take(&mut model.drop_about_body) {
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 48\r\nConnection: close\r\n\r\n{")
                .unwrap();
            return;
        }
        let status = if model.transient_about_failures > 0 {
            model.transient_about_failures -= 1;
            503
        } else {
            model.about_status.unwrap_or(200)
        };
        (
            status,
            serde_json::to_vec(&json!({"user":{"permissionId":"shared-wire-account"}})).unwrap(),
        )
    } else if method == "GET" && path == "/drive/v3/files/generateIds" {
        model.next += 1;
        (
            200,
            serde_json::to_vec(&json!({"ids":[format!("generated-{}",model.next)]})).unwrap(),
        )
    } else if method == "GET" && path == "/drive/v3/files" {
        let query = target.split_once('?').and_then(|(_, parameters)| {
            parameters
                .split('&')
                .find_map(|part| part.strip_prefix("q="))
        });
        // Drop the fixed trashed predicate before splitting private properties.
        let filters: Vec<_> = if let Some(query) = query {
            let decoded = query.replace('+', " ");
            let decoded = percent_encoding::percent_decode_str(&decoded)
                .decode_utf8()
                .unwrap();
            decoded
                .strip_prefix("trashed = false and ")
                .unwrap()
                .split(" } and ")
                .map(|part| {
                    let part = part
                        .trim_end_matches(" }")
                        .strip_prefix("appProperties has { key='")
                        .unwrap();
                    let (key, value) = part.split_once("' and value='").unwrap();
                    (key.to_owned(), value.trim_end_matches('\'').to_owned())
                })
                .collect()
        } else {
            Vec::new()
        };
        let entries: Vec<_> = model
            .files
            .values()
            .filter(|file| {
                (model.omit_from_listing.is_none()
                    || file.metadata["id"].as_str() != model.omit_from_listing.as_deref())
                    && filters.iter().all(|(key, value)| {
                        file.metadata["appProperties"][key].as_str() == Some(value)
                    })
            })
            .map(|file| file.metadata.clone())
            .collect();
        (
            200,
            serde_json::to_vec(
                &json!({"files":entries,"incompleteSearch":model.incomplete_listing}),
            )
            .unwrap(),
        )
    } else if method == "GET" && path.starts_with("/drive/v3/files/") {
        let id = path.trim_start_matches("/drive/v3/files/");
        if model.fail_get_once.as_deref() == Some(id) {
            model.fail_get_once = None;
            (503, b"{}".to_vec())
        } else {
            match model.files.get(id) {
                Some(file) if target.contains("alt=media") => (200, file.bytes.clone()),
                Some(file)
                    if target.contains("mimeType")
                        && matches!(
                            file.metadata["appProperties"]["kind"].as_str(),
                            Some("marker" | "object")
                        ) =>
                {
                    let mut metadata = file.metadata.clone();
                    let actual = metadata.as_object_mut().unwrap();
                    actual
                        .entry("spaces")
                        .or_insert_with(|| json!(["appDataFolder"]));
                    actual
                        .entry("mimeType")
                        .or_insert_with(|| json!("application/octet-stream"));
                    actual
                        .entry("size")
                        .or_insert_with(|| json!(file.bytes.len().to_string()));
                    (200, serde_json::to_vec(&metadata).unwrap())
                }
                Some(file) => (200, serde_json::to_vec(&file.metadata).unwrap()),
                None => (404, b"{}".to_vec()),
            }
        }
    } else if method == "POST" && path == "/drive/v3/files" {
        let mut metadata: Value = serde_json::from_slice(body).unwrap();
        let id = metadata["id"].as_str().unwrap().to_owned();
        let isolated_root = metadata["appProperties"]["buddy_isolated"] == "1"
            && metadata["appProperties"]["kind"] == "root";
        if isolated_root {
            metadata["spaces"] = json!(["appDataFolder"]);
            metadata["size"] = json!("0");
            metadata["trashed"] = json!(false);
        }
        model.slot_posts.push(id.clone());
        let status = if model.files.contains_key(&id) {
            409
        } else {
            model.files.insert(
                id.clone(),
                File {
                    metadata,
                    bytes: vec![],
                },
            );
            201
        };
        if model.lose_create.as_deref() == Some(&id) {
            model.lose_create = None;
            return;
        }
        if isolated_root && model.lose_root_once {
            model.lose_root_once = false;
            model.fail_get_once = Some(id.clone());
            return;
        }
        (status, serde_json::to_vec(&json!({"id":id})).unwrap())
    } else if method == "POST"
        && path == "/upload/drive/v3/files"
        && target.contains("uploadType=multipart")
    {
        let boundary = header("content-type")
            .unwrap()
            .split("boundary=")
            .nth(1)
            .unwrap()
            .to_owned();
        let start = find(body, b"\r\n\r\n") + 4;
        let separator = format!("\r\n--{boundary}\r\n");
        let split = start + find(&body[start..], separator.as_bytes());
        let metadata: Value = serde_json::from_slice(&body[start..split]).unwrap();
        let data_start = split + separator.len();
        let data_start = data_start + find(&body[data_start..], b"\r\n\r\n") + 4;
        let ending = format!("\r\n--{boundary}--\r\n");
        assert!(body.ends_with(ending.as_bytes()));
        let data = body[data_start..body.len() - ending.len()].to_vec();
        let id = metadata["id"].as_str().unwrap().to_owned();
        let kind = metadata["appProperties"]["kind"].clone();
        model
            .uploads_sent
            .push((id.clone(), metadata["appProperties"].clone()));
        let status = if model.files.contains_key(&id) {
            409
        } else {
            model.files.insert(
                id.clone(),
                File {
                    metadata,
                    bytes: data,
                },
            );
            200
        };
        if kind == "marker" && model.lose_marker_once {
            model.lose_marker_once = false;
            return;
        }
        (status, serde_json::to_vec(&json!({"id":id})).unwrap())
    } else if method == "POST"
        && path == "/upload/drive/v3/files"
        && target.contains("uploadType=resumable")
    {
        let metadata: Value = serde_json::from_slice(body).unwrap();
        let id = metadata["id"].as_str().unwrap().to_owned();
        model
            .uploads_sent
            .push((id.clone(), metadata["appProperties"].clone()));
        if model.files.contains_key(&id) {
            (409, b"{}".to_vec())
        } else {
            let total = header("x-upload-content-length").unwrap().parse().unwrap();
            model.uploads.insert(
                id.clone(),
                Uploading {
                    metadata,
                    total,
                    bytes: vec![],
                },
            );
            extra.push((
                "Location".into(),
                format!("{base}/upload/drive/v3/session/{id}"),
            ));
            (200, b"{}".to_vec())
        }
    } else if method == "PUT" && path.starts_with("/upload/drive/v3/session/") {
        let id = path
            .trim_start_matches("/upload/drive/v3/session/")
            .to_owned();
        if model.expire_once {
            model.expire_once = false;
            model.uploads.remove(&id);
        }
        if let Some(upload) = model.uploads.get_mut(&id) {
            let range = header("content-range").unwrap();
            if !range.starts_with("bytes */") {
                let start = range
                    .strip_prefix("bytes ")
                    .unwrap()
                    .split('-')
                    .next()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                assert_eq!(start, upload.bytes.len());
                upload.bytes.extend_from_slice(body);
                assert!(upload.bytes.len() <= upload.total);
            }
            if upload.bytes.len() == upload.total {
                let upload = model.uploads.remove(&id).unwrap();
                model.files.insert(
                    id.clone(),
                    File {
                        metadata: upload.metadata,
                        bytes: upload.bytes,
                    },
                );
                (200, serde_json::to_vec(&json!({"id":id})).unwrap())
            } else {
                if !upload.bytes.is_empty() {
                    extra.push((
                        "Range".into(),
                        format!("bytes=0-{}", upload.bytes.len() - 1),
                    ));
                }
                (308, b"{}".to_vec())
            }
        } else {
            (404, b"{}".to_vec())
        }
    } else if method == "POST" && path == "/token" {
        let mut reply =
            json!({"access_token":"shared-wire-token","expires_in":3600,"scope":APP_SCOPE});
        if let Some(scope) = model.next_token_scope.take() {
            reply["scope"] = scope;
        }
        let mut status = 200;
        if let Some(expected) = model.rotating_refresh {
            let sent = std::str::from_utf8(body)
                .unwrap()
                .split('&')
                .find_map(|field| field.strip_prefix("refresh_token="));
            if sent != Some(expected) {
                status = 400;
                reply = json!({"error":"invalid_grant"});
            } else if expected == "shared-wire-refresh" {
                model.rotating_refresh = Some("wire-replacement");
                reply["refresh_token"] = json!("wire-replacement");
                reply["access_token"] = json!("wire-new-bearer");
                reply["expires_in"] = json!(7200);
            }
        }
        if let Some(ttl) = model.next_token_ttl.take() {
            reply["expires_in"] = json!(ttl);
        }
        (status, serde_json::to_vec(&reply).unwrap())
    } else {
        panic!("unexpected shared wire request: {first}")
    };
    drop(model);
    write!(
        stream,
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.len()
    )
    .unwrap();
    for (key, value) in extra {
        write!(stream, "{key}: {value}\r\n").unwrap();
    }
    stream.write_all(b"\r\n").unwrap();
    stream.write_all(&response).unwrap();
}

#[test]
fn download_accepts_exact_bound_and_rejects_extra_bytes() {
    let wire = Wire::new();
    let root = std::env::temp_dir().join(format!("buddy-download-bound-{}", Uuid::new_v4()));
    let group = Uuid::new_v4();
    wire.object("bounded-object", group, b"exact bytes".to_vec());
    let mut client = wire.client(root.join("drive.json"), group);
    assert_eq!(
        client.download("bounded-object", 11).unwrap(),
        b"exact bytes"
    );
    assert!(client.download("bounded-object", 10).is_err());
    assert!(client.download("bounded-object", 0).is_err());
    drop(client);
    std::fs::remove_dir_all(root).unwrap();
}
