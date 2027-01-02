//! Shared loopback Mem and Capacities HTTP fixture.
use super::{CapacitiesDestination, Fault, MemDestination, Store, Uuid};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};
use tokio::sync::watch;

pub(super) fn wire(id: &str, content: &str, version: u64) -> Value {
    json!({"id":id,"title":content.lines().next().unwrap_or("").trim_start_matches("# "),
        "content":content,"version":version,"trashed_at":null})
}
#[derive(Default)]
pub(super) struct RemoteState {
    pub(super) notes: BTreeMap<String, Value>,
    pub(super) requests: Vec<(String, String, Value)>,
    pub(super) lose_ack: bool,
    pub(super) incomplete: bool,
    pub(super) conflict_patch: bool,
    pub(super) cancel_post: Option<watch::Sender<bool>>,
    pub(super) block_post: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    pub(super) capacities: Option<CapacitiesApi>,
    pub(super) fail_capacities_candidate: Option<Arc<Store>>,
}
pub(super) struct CapacitiesApi {
    pub(super) space: Uuid,
    pub(super) object: Uuid,
    pub(super) tag: Uuid,
    pub(super) writable_tags: bool,
    pub(super) writable_content: bool,
    pub(super) valid_tag: bool,
    pub(super) readback_error: Option<(u16, Value)>,
    pub(super) next_write_reply: Option<(u16, Value)>,
    pub(super) page: Option<Value>,
}

impl CapacitiesApi {
    pub(super) fn fixture() -> Self {
        Self {
            space: Uuid::new_v4(),
            object: Uuid::new_v4(),
            tag: Uuid::new_v4(),
            writable_tags: true,
            writable_content: true,
            valid_tag: true,
            readback_error: None,
            next_write_reply: None,
            page: None,
        }
    }

    fn respond(&mut self, method: &str, path: &str, body: &Value) -> (u16, Value) {
        if matches!(
            (method, path),
            ("POST", "/object") | ("PATCH", "/blocks/block")
        ) {
            if let Some(reply) = self.next_write_reply.take() {
                return reply;
            }
        }
        match (method, path) {
            ("GET", "/space") => (
                200,
                json!({"id": self.space, "title": "Fixture space", "icon": null}),
            ),
            ("GET", "/space/structures") => (
                200,
                json!({"structures": [{
                    "id": "RootPage",
                    "propertyDefinitions": [
                        {"id": "title", "type": "title", "writable": true},
                        {"id": "content", "type": "richText", "writable": self.writable_content},
                        {"id": "tags", "type": "entity", "writable": self.writable_tags}
                    ]
                }]}),
            ),
            ("GET", path) if path == format!("/object?id={}", self.tag) => {
                let kind = if self.valid_tag {
                    "RootTag"
                } else {
                    "RootPage"
                };
                (200, json!({"id": self.tag, "structureId": kind}))
            }
            ("GET", path) if path == format!("/object?id={}", self.object) => {
                if let Some(error) = &self.readback_error {
                    error.clone()
                } else {
                    (200, self.page.clone().expect("page must have been created"))
                }
            }
            ("POST", "/object") => {
                assert!(self.page.is_none(), "duplicate Capacities create");
                assert!(body.get("id").is_none());
                assert_eq!(body["structureId"], "RootPage");
                assert_eq!(
                    body["properties"]["tags"]["entity"],
                    json!([{"id": self.tag}])
                );
                let mut page = body.clone();
                page["id"] = json!(self.object);
                page["blocks"]["content"][0]["id"] = json!("marker-id");
                capacities_ids(&mut page["blocks"]["content"][1], "body-id");
                self.page = Some(page.clone());
                (200, page)
            }
            ("PATCH", "/blocks/block") => {
                assert_eq!(body.as_object().unwrap().len(), 4);
                assert_eq!(body["id"], json!(self.object));
                assert_eq!(body["propertyId"], "content");
                assert_eq!(body["block"]["type"], "GroupBlock");
                let group_id = body["blockId"].as_str().unwrap();
                let page = self.page.as_mut().unwrap();
                let block = page["blocks"]["content"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|block| block["id"].as_str() == Some(group_id))
                    .unwrap();
                let mut next = body["block"].clone();
                capacities_ids(&mut next, &format!("replacement-{}", Uuid::new_v4()));
                next["id"] = json!(group_id);
                *block = next.clone();
                (200, next)
            }
            _ => panic!("unexpected Capacities fixture request: {method} {path}"),
        }
    }
}

pub(super) fn capacities_ids(block: &mut Value, id: &str) {
    block["id"] = json!(id);
    if let Some(children) = block.get_mut("blocks").and_then(Value::as_array_mut) {
        for (index, child) in children.iter_mut().enumerate() {
            capacities_ids(child, &format!("{id}-{index}"));
        }
    }
}
pub(super) struct Api {
    pub(super) origin: String,
    pub(super) state: Arc<Mutex<RemoteState>>,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) thread: Option<thread::JoinHandle<()>>,
}
impl Api {
    pub(super) fn reply_to_next_capacities_write(&self, status: u16, body: Value) {
        self.state
            .lock()
            .unwrap()
            .capacities
            .as_mut()
            .unwrap()
            .next_write_reply = Some((status, body));
    }

    pub(super) fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}/", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(RemoteState::default()));
        let shared = state.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                let (mut socket, _) = listener.accept().unwrap();
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let (method, path, body) = request(&mut socket);
                let mut state = shared.lock().unwrap();
                state
                    .requests
                    .push((method.clone(), path.clone(), body.clone()));
                let (status, reply) = if let Some(capacities) = state.capacities.as_mut() {
                    capacities.respond(&method, &path, &body)
                } else if method == "GET" && path.starts_with("/v2/notes?") {
                    if state.incomplete {
                        (200, json!({"results":[],"total":2001,"next_page":"more"}))
                    } else {
                        let query = reqwest::Url::parse(&format!("http://fixture{path}")).unwrap();
                        let pairs = query.query_pairs().collect::<BTreeMap<_, _>>();
                        assert_eq!(pairs.get("limit").map(|v| v.as_ref()), Some("100"));
                        assert_eq!(
                            pairs.get("order_by").map(|v| v.as_ref()),
                            Some("created_at")
                        );
                        let offset = pairs.get("page").map_or(0, |value| {
                            value
                                .strip_prefix("fixture /+? ")
                                .unwrap()
                                .parse::<usize>()
                                .unwrap()
                        });
                        let next_page = if offset + 100 < state.notes.len() {
                            Some(format!("fixture /+? {}", offset + 100))
                        } else {
                            None
                        };
                        (
                            200,
                            json!({"results":state.notes.values().map(|note|
                            json!({"id":note["id"],"title":note["title"]})).skip(offset).take(100).collect::<Vec<_>>(),
                            "total":state.notes.len(),"next_page":next_page}),
                        )
                    }
                } else if method == "GET" {
                    match path
                        .strip_prefix("/v2/notes/")
                        .and_then(|id| state.notes.get(id))
                    {
                        Some(note) => (200, note.clone()),
                        None => (404, json!({"error":"not_found"})),
                    }
                } else if method == "POST" && path == "/v2/notes" {
                    let id = body["id"].as_str().unwrap();
                    let content = body["content"].as_str().unwrap();
                    assert!(
                        !state.notes.contains_key(id),
                        "fixture refuses duplicate create"
                    );
                    let note = wire(id, content, 1);
                    state.notes.insert(id.into(), note.clone());
                    (200, note)
                } else if method == "PATCH" {
                    let id = path.strip_prefix("/v2/notes/").unwrap();
                    if state.conflict_patch {
                        let old = state.notes.get_mut(id).unwrap();
                        old["version"] = json!(old["version"].as_u64().unwrap() + 1);
                        old["content"] =
                            json!(format!("{}\nUser edit", old["content"].as_str().unwrap()));
                        state.conflict_patch = false;
                    }
                    let current = state.notes.get(id).unwrap();
                    if current["version"] != body["version"] {
                        (409, json!({"error":"version_conflict"}))
                    } else {
                        let next = wire(
                            id,
                            body["content"].as_str().unwrap(),
                            current["version"].as_u64().unwrap() + 1,
                        );
                        state.notes.insert(id.into(), next.clone());
                        (200, next)
                    }
                } else {
                    panic!("unexpected fixture request: {method} {path}");
                };
                if method == "PATCH" && state.capacities.is_some() {
                    if let Some(store) = state.fail_capacities_candidate.take() {
                        store.set_fault(Fault::BeforeCommit).unwrap();
                    }
                }
                let mutation =
                    method == "POST" || (method == "PATCH" && state.capacities.is_some());
                let drop_reply = mutation && std::mem::take(&mut state.lose_ack);
                let cancel = if method == "POST" {
                    state.cancel_post.take()
                } else {
                    None
                };
                let block = if method == "POST" {
                    state.block_post.take()
                } else {
                    None
                };
                drop(state);
                if let Some((ready, release)) = block {
                    ready.send(()).unwrap();
                    if release.recv_timeout(Duration::from_secs(5)).is_err() {
                        continue;
                    }
                }
                if let Some(cancel) = cancel {
                    cancel.send(true).unwrap();
                    continue;
                }
                if drop_reply {
                    continue;
                }
                let bytes = serde_json::to_vec(&reply).unwrap();
                let header = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len());
                let _ = socket
                    .write_all(header.as_bytes())
                    .and_then(|_| socket.write_all(&bytes));
            }
        });
        Self {
            origin,
            state,
            stop,
            thread: Some(worker),
        }
    }
    pub(super) fn client(&self) -> MemDestination {
        MemDestination::loopback_fixture(&self.origin, "fixture-token").unwrap()
    }
    pub(super) fn capacities_client(&self, space: Uuid, tag: Uuid) -> CapacitiesDestination {
        CapacitiesDestination::loopback_fixture(
            &self.origin,
            "fixture-token",
            space,
            BTreeSet::from([tag]),
        )
        .unwrap()
    }
    pub(super) fn count(&self, method: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(m, _, _)| m == method)
            .count()
    }
    pub(super) fn lists(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(_, p, _)| p.starts_with("/v2/notes?"))
            .count()
    }
}
impl Drop for Api {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(
            self.origin
                .trim_start_matches("http://")
                .trim_end_matches('/'),
        );
        let result = self.thread.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}
pub(super) fn request(socket: &mut TcpStream) -> (String, String, Value) {
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    let end = loop {
        let count = socket.read(&mut chunk).unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&chunk[..count]);
        assert!(bytes.len() <= 256 * 1024 + 64 * 1024);
        if let Some(at) = bytes.windows(4).position(|p| p == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let headers = std::str::from_utf8(&bytes[..end]).unwrap();
    let mut line = headers.lines().next().unwrap().split_whitespace();
    let method = line.next().unwrap().to_owned();
    let path = line.next().unwrap().to_owned();
    assert!(headers
        .lines()
        .any(|line| line.eq_ignore_ascii_case("authorization: Bearer fixture-token")));
    if path == "/object" || path == "/blocks/block" {
        assert!(headers
            .lines()
            .any(|line| line.eq_ignore_ascii_case("x-capacities-api-version: 1.0.0")));
    }
    let length = headers
        .lines()
        .find_map(|line| {
            line.split_once(':')
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .map(|(_, v)| v.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    assert!(length <= 256 * 1024);
    while bytes.len() < end + length {
        let count = socket.read(&mut chunk).unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&chunk[..count]);
    }
    let body = if length == 0 {
        Value::Null
    } else {
        serde_json::from_slice(&bytes[end..end + length]).unwrap()
    };
    (method, path, body)
}
