//! Process loss in the decision fixture only. The claims use the supervisor's
//! exclusive file primitive. No unit, service API or native lease is involved.
use super::*;
use crate::workflow::resident_supervisor::{open_at, private_directory, tests::Fixture};
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

const STOP: &str = "stop-claim";
const START: &str = "start-claim";
const DELIVERY: &str = "simulated-delivery";
const EXIT: i32 = 73;

fn claim(directory: &File, name: &str, nonce: &str) -> io::Result<()> {
    let mut file = open_at(directory, name, false, true)?;
    file.write_all(nonce.as_bytes())?;
    file.sync_all()?;
    directory.sync_all()
}

fn matches_claim(directory: &File, name: &str, nonce: &str) -> io::Result<bool> {
    let mut bytes = Vec::new();
    open_at(directory, name, false, false)?
        .take(nonce.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes == nonce.as_bytes())
}

fn resume(directory: &File, nonce: &str) -> Journal {
    if !matches_claim(directory, STOP, nonce).unwrap_or(false) {
        return Journal::Blocked;
    }
    match matches_claim(directory, START, nonce) {
        Ok(true) => Journal::StartClaimed,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Journal::StopClaimed,
        _ => Journal::Blocked,
    }
}

#[test]
#[ignore = "only entered by the bounded process-loss test"]
fn interrupted_child() {
    let nonce = env::var("BUDDY_RM1_TEST_NONCE").unwrap();
    assert_eq!(Uuid::parse_str(&nonce).unwrap().simple().to_string(), nonce);
    let path = env::current_dir().unwrap();
    let root = path.parent().unwrap();
    assert_eq!(path, root.join("lease"));
    assert_eq!(
        root.parent().unwrap(),
        env::temp_dir().canonicalize().unwrap()
    );
    let id = root
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("buddy-supervisor-")
        .unwrap();
    assert_eq!(Uuid::parse_str(id).unwrap().simple().to_string(), id);
    private_directory(root).unwrap();
    let dir = private_directory(&path).unwrap();
    let mut journal = resume(&dir, &nonce);
    assert_eq!(journal, Journal::StopClaimed);
    assert_eq!(journal.recover(180, DRAINED), Decision::StartEditor);
    match env::var("BUDDY_RM1_TEST_POINT").unwrap().as_str() {
        "partial" => claim(&dir, START, &nonce[..8]).unwrap(),
        "before" => claim(&dir, START, &nonce).unwrap(),
        "after" => {
            claim(&dir, START, &nonce).unwrap();
            claim(&dir, DELIVERY, &nonce).unwrap();
        }
        _ => panic!("unknown interruption point"),
    }
    // No Rust unwinding, journal serialization or acknowledgement.
    std::process::exit(EXIT);
}

#[test]
fn interrupted_process_cannot_repeat_an_uncertain_editor_start() {
    for point in ["partial", "before", "after"] {
        let fixture = Fixture::new();
        let path = fixture.lease_dir();
        let nonce = Uuid::new_v4().simple().to_string();
        let mut journal = Journal::Fresh;
        assert_eq!(journal.admit(0, SAFE), Decision::StopEditor);
        claim(&private_directory(&path).unwrap(), STOP, &nonce).unwrap();

        let module = module_path!().split_once("::").unwrap().1;
        let mut child = Command::new(env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                &format!("{module}::interrupted_child"),
            ])
            .current_dir(&path)
            .env("BUDDY_RM1_TEST_NONCE", &nonce)
            .env("BUDDY_RM1_TEST_POINT", point)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                child.wait().unwrap();
                panic!("interruption child timed out at {point}");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.code(), Some(EXIT), "{point}");

        let dir = private_directory(&path).unwrap();
        assert!(matches_claim(&dir, STOP, &nonce).unwrap());
        let expected = if point == "partial" {
            &nonce[..8]
        } else {
            &nonce
        };
        assert!(matches_claim(&dir, START, expected).unwrap());
        if point == "after" {
            assert!(matches_claim(&dir, DELIVERY, &nonce).unwrap());
        } else {
            assert_eq!(
                matches_claim(&dir, DELIVERY, &nonce).unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        }
        assert_eq!(
            claim(&dir, START, "replacement").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(matches_claim(&dir, START, expected).unwrap());
        let mut recovered = resume(&dir, &nonce);
        if point == "partial" {
            assert_eq!(recovered, Journal::Blocked);
            assert_eq!(recovered.recover(181, DRAINED), Decision::Refuse);
            assert_eq!(recovered.recover(182, READY), Decision::Refuse);
        } else {
            assert_eq!(recovered, Journal::StartClaimed);
            assert_eq!(recovered.recover(181, DRAINED), Decision::Wait);
            assert_eq!(
                recovered.recover(
                    182,
                    Sample {
                        broker: Broker::Absent,
                        ..READY
                    }
                ),
                Decision::Wait
            );
            assert_eq!(recovered.recover(183, READY), Decision::Restored);
        }
    }
}
