//! Loopback Mem for the selected stock Writer application test.
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

#[derive(Default)]
struct State {
    requests: Vec<String>,
    note: Option<Value>,
    lose_ack: bool,
}

pub(super) struct Mem {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<State>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Mem {
    pub(super) fn new(lose_ack: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State {
            lose_ack,
            ..State::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let state = state.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                for socket in listener.incoming() {
                    let socket = socket.unwrap();
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    respond(socket, &state);
                }
            })
        };
        Self {
            address,
            stop,
            state,
            worker: Some(worker),
        }
    }

    pub(super) fn destination(&self) -> crate::note_export::dispatch::ConfiguredDestination {
        use crate::note_export::{dispatch::ConfiguredDestination, mem::MemDestination};
        ConfiguredDestination::Mem(
            MemDestination::loopback_fixture(
                &format!("http://{}/", self.address),
                "fixture-note-token",
            )
            .unwrap(),
        )
    }

    pub(super) fn writes(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|method| *method == "POST")
            .count()
    }

    pub(super) fn requests(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }

    pub(super) fn note(&self) -> Option<Value> {
        self.state.lock().unwrap().note.clone()
    }
}

impl Drop for Mem {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.address);
        self.worker.take().unwrap().join().unwrap();
    }
}

fn respond(mut socket: TcpStream, state: &Mutex<State>) {
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let mut request = first.split_whitespace();
    let method = request.next().unwrap();
    let path = request.next().unwrap();
    let mut length = 0;
    let mut authorized = false;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.split_once(':').unwrap();
        if key.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse::<usize>().unwrap();
            assert!(length <= 256 * 1024);
        }
        authorized |= key.eq_ignore_ascii_case("authorization")
            && value.trim() == "Bearer fixture-note-token";
    }
    assert!(authorized);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    drop(reader);
    let mut state = state.lock().unwrap();
    state.requests.push(method.into());
    let (status, response) = match (method, path) {
        ("POST", "/v2/notes") => {
            assert!(state.note.is_none(), "duplicate note create");
            let body: Value = serde_json::from_slice(&body).unwrap();
            let content = body["content"].as_str().unwrap();
            let note = json!({
                "id": body["id"], "content": content, "version": 1,
                "title": content.lines().next().unwrap().trim_start_matches("# "),
            });
            state.note = Some(note.clone());
            if std::mem::take(&mut state.lose_ack) {
                return;
            }
            (200, note)
        }
        ("GET", path) if path.starts_with("/v2/notes?") => {
            let notes: Vec<_> = state.note.iter().collect();
            (
                200,
                json!({"results": notes, "total": notes.len(), "next_page": null}),
            )
        }
        ("GET", path) if path.starts_with("/v2/notes/") => {
            match state
                .note
                .as_ref()
                .filter(|note| note["id"].as_str() == path.strip_prefix("/v2/notes/"))
            {
                Some(note) => (200, note.clone()),
                None => (404, json!({"error": "not_found"})),
            }
        }
        _ => panic!("unexpected controlled Mem request {method} {path}"),
    };
    drop(state);
    let body = serde_json::to_vec(&response).unwrap();
    let _ = write!(socket, "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
        .and_then(|()| socket.write_all(&body));
}
