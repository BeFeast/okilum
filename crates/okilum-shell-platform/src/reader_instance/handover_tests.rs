//! A second start whose owner goes away or stays silent (#4342). The fake owner
//! acts on the connection, so nothing here depends on how fast the machine is.
use super::tests::intent;
use super::*;
use ::core::prelude::v1::test;
use std::sync::atomic::{AtomicU64, Ordering};

static ANSWER_DELAY: AtomicU64 = AtomicU64::new(0);

/// Between taking a request and answering it.
pub(super) fn before_answer() {
    std::thread::sleep(Duration::from_millis(ANSWER_DELAY.load(Ordering::SeqCst)));
}

fn launch(state: &Path, link: &str) -> anyhow::Result<Instance> {
    let mut intent = intent();
    intent.link = Some(link.into());
    connect_reserved(state.into(), intent, None)
}

fn is_free(state: &Path) -> bool {
    let lock = open_lock(state).unwrap();
    let free = lock.try_lock().is_ok();
    let _ = lock.unlock();
    free
}

/// Holds the lock, reads `starts` requests and ends without an answer.
fn quitting_owner(state: &Path, starts: usize, for_update: bool) -> std::thread::JoinHandle<()> {
    let lock = open_lock(state).unwrap();
    lock.try_lock().unwrap();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = serde_json::json!({ "port": port, "pid": 1, "nonce": "quitting" });
    let descriptor = state.join(DESCRIPTOR);
    std::fs::write(&descriptor, endpoint.to_string()).unwrap();
    std::thread::spawn(move || {
        // They have all seen the lock held: they are connected.
        let mut asked: Vec<TcpStream> = Vec::new();
        for _ in 0..starts {
            let (mut stream, _) = listener.accept().unwrap();
            std::io::BufReader::new(&mut stream)
                .read_line(&mut String::new())
                .unwrap();
            asked.push(stream);
        }
        drop(listener);
        if for_update {
            std::fs::remove_file(descriptor).unwrap();
        }
        lock.unlock().unwrap();
        drop(asked);
    })
}

#[test]
fn a_start_takes_over_from_an_owner_that_quit_after_the_lock_check() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = quitting_owner(state, 1, false);
    let started = launch(state, "okilum://open?note=a").unwrap();
    owner.join().unwrap();
    let Instance::Primary(_owner, requests) = started else {
        panic!("nobody has this request");
    };
    // The app opens what it was started with; from the queue it came twice.
    assert!(requests.is_empty());
    assert!(!is_free(state));
    // It is an ordinary owner.
    assert!(matches!(
        launch(state, "okilum://open?note=b").unwrap(),
        Instance::Forwarded
    ));
    assert_eq!(
        requests.try_recv().unwrap().link.as_deref(),
        Some("okilum://open?note=b")
    );
}

#[test]
fn of_several_starts_one_takes_over_and_gets_each_other_request_once() {
    const STARTS: usize = 4;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = quitting_owner(state, STARTS, false);
    let links: Vec<_> = (0..STARTS)
        .map(|n| format!("okilum://open?note={n}"))
        .collect();
    let started: Vec<_> = std::thread::scope(|scope| {
        let starts: Vec<_> = (links.iter())
            .map(|link| scope.spawn(move || launch(state, link).unwrap()))
            .collect();
        starts
            .into_iter()
            .map(|start| start.join().unwrap())
            .collect()
    });
    owner.join().unwrap();
    let mut opened = Vec::new();
    let mut owners = 0;
    for (link, started) in links.iter().zip(&started) {
        if let Instance::Primary(_, requests) = started {
            owners += 1;
            opened.push(link.clone());
            opened.extend(std::iter::from_fn(|| requests.try_recv().ok()?.link));
        }
    }
    opened.sort();
    assert_eq!((owners, opened), (1, links));
}

/// The new version must find the lock free, or the helper undoes the update.
#[test]
fn nobody_takes_over_from_an_owner_that_closes_for_an_update() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = quitting_owner(state, 1, true);
    let Err(error) = launch(state, "okilum://open?note=a") else {
        panic!("took the lock from the new version");
    };
    owner.join().unwrap();
    assert_eq!(error.downcast_ref(), Some(&NotHandedOver::Closing));
    assert!(is_free(state));
    assert!(!state.join(DESCRIPTOR).exists());
}

#[test]
fn a_silent_owner_is_given_up_within_one_limit() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let lock = open_lock(state).unwrap();
    lock.try_lock().unwrap();
    // It accepts nothing; the system completes the connection.
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = serde_json::json!({ "port": port, "pid": 1, "nonce": "silent" });
    std::fs::write(state.join(DESCRIPTOR), endpoint.to_string()).unwrap();
    let started = Instant::now();
    let Err(error) = launch(state, "okilum://open?note=a") else {
        panic!("a second owner");
    };
    let waited = started.elapsed();
    assert!(waited < Duration::from_secs(20), "{waited:?}");
    assert_eq!(error.downcast_ref(), Some(&NotHandedOver::Silent));
    // It asked once: every more is one that the owner could still find.
    listener.set_nonblocking(true).unwrap();
    let asked = std::iter::from_fn(|| listener.accept().ok()).count();
    assert_eq!(asked, 1);
}

/// Its user was told that nothing was opened.
#[test]
fn an_owner_that_wakes_up_drops_a_request_whose_sender_has_gone() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let Ok(Instance::Primary(_owner, requests)) = connect_reserved(state.into(), intent(), None)
    else {
        panic!("primary expected");
    };
    let descriptor = std::fs::read(state.join(DESCRIPTOR)).unwrap();
    let endpoint: Endpoint = serde_json::from_slice(&descriptor).unwrap();
    let connect = || TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, endpoint.port)).unwrap();
    // The listener is held up here until both of the next ones wait.
    let holding = connect();
    let line = |link: &str| {
        let mut intent = intent();
        intent.link = Some(link.into());
        let mut request = intent.request(state).unwrap();
        request.nonce = endpoint.nonce.clone();
        serde_json::to_string(&request).unwrap() + "\n"
    };
    let mut gone = connect();
    gone.write_all(line("gone").as_bytes()).unwrap();
    drop(gone);
    let mut waiting = connect();
    waiting.write_all(line("waiting").as_bytes()).unwrap();
    drop(holding);
    let mut ack = [0; 3];
    waiting.read_exact(&mut ack).unwrap();
    assert_eq!(
        requests.try_recv().unwrap().link.as_deref(),
        Some("waiting")
    );
    assert!(requests.is_empty());
}

const CHILD: &str = "OKILUM_TEST_QUICK_OWNER";

/// The owner took the request and quits before its "OK" is out: it opens the
/// request, so the sender must not. An owner of its own process, because only
/// the end of a process cuts an answer off.
#[test]
fn a_request_that_a_quitting_owner_took_is_not_opened_by_its_sender_too() {
    const NAME: &str = "reader_instance::handover_tests::a_request_that_a_quitting_owner_took_is_not_opened_by_its_sender_too";
    if let Some(state) = std::env::var_os(CHILD).map(PathBuf::from) {
        ANSWER_DELAY.store(1000, Ordering::SeqCst);
        let Ok(Instance::Primary(owner, requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("primary expected");
        };
        let taken = requests.recv_blocking().unwrap();
        std::fs::write(state.join("taken"), taken.link.unwrap()).unwrap();
        drop(owner);
        std::process::exit(0);
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([NAME, "--exact"])
        .env(CHILD, state)
        .spawn()
        .unwrap();
    while !state.join(DESCRIPTOR).exists() {
        assert!(child.try_wait().unwrap().is_none(), "no owner");
        std::thread::sleep(Duration::from_millis(5));
    }
    let started = launch(state, "okilum://open?note=a").unwrap();
    assert!(child.wait().unwrap().success());
    let taken = std::fs::read_to_string(state.join("taken")).unwrap();
    assert_eq!(taken, "okilum://open?note=a", "control: the owner has it");
    assert!(matches!(started, Instance::Forwarded), "opened twice");
}

/// #4289: if the running owner quits without answering (e.g. SIGTERM or already
/// closing), the helper's refused-update relaunch takes over as Primary so it
/// shows its own launch notice once without duplicating it in the queue.
#[test]
fn a_refused_update_start_takes_over_when_the_owner_quits_without_answering() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = quitting_owner(state, 1, false);
    let mut refused = intent();
    refused.update_refused = Some("disk-full".into());
    let started = connect_reserved(state.into(), refused, None).unwrap();
    owner.join().unwrap();
    let Instance::Primary(_owner, requests) = started else {
        panic!("refused-update start must become primary when owner quits");
    };
    assert!(
        requests.is_empty(),
        "own refusal comes from launch notice, not duplicated in queue"
    );
}
