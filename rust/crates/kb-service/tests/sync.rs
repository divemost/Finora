//! `sync.*` through the service: one computer starts syncing through a folder, a second joins it through `transfer.import`, and edits
//! travel both ways. Everything here is invented data in temporary folders.
use kb_crypto::slot::Argon2Cost;
use kb_service::{block_on, AppError, AppService, CoreOptions, CoreService, FakeDesktop};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

const T0: i64 = 1_794_650_400_000;
const PASSWORD: &str = "Tulip-Harbour-Lantern-48";

struct Computer {
    service: CoreService,
    _dir: tempfile::TempDir,
}

fn computer(answers: Vec<Option<PathBuf>>) -> Computer {
    let dir = tempfile::tempdir().unwrap();
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(T0)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.desktop = Arc::new(FakeDesktop::new(answers));
    let service = CoreService::open(options).unwrap();
    Computer { service, _dir: dir }
}

impl Computer {
    fn call(&self, op: &str, input: Value) -> Result<Value, AppError> {
        block_on(self.service.invoke(op, input))
    }
    fn names(&self) -> Vec<String> {
        let list = self.call("accounts.list", json!({})).unwrap();
        list.as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_owned()).collect()
    }
}

#[test]
fn a_second_computer_joins_through_a_folder_and_edits_travel_both_ways() {
    let shared = tempfile::tempdir().unwrap();
    let folder = shared.path().to_path_buf();
    let a = computer(vec![Some(folder.clone())]);
    a.call("auth.setup", json!({ "mode": "password", "password": PASSWORD })).unwrap();
    a.call("accounts.create", json!({ "name": "Everyday", "kind": "current", "currency": "EUR", "openingBalanceCents": 100 })).unwrap();
    let status = a.call("sync.start", json!({})).unwrap();
    assert_eq!((status["state"].as_str(), status["kind"].as_str(), status["error"].is_null()), (Some("on"), Some("folder"), true));
    assert!(folder.join("Kasboek sync").join("group.json").is_file());
    // The secrets are not in what the screens get.
    assert!(!status.to_string().contains("syncKey"));

    // The second computer joins: pick, import the snapshot, and it syncs from then on.
    let b = computer(vec![Some(folder.clone())]);
    b.call("auth.setup", json!({ "mode": "password", "password": "Copper-Meadow-Ribbon-41" })).unwrap();
    let picked = b.call("sync.pickJoin", json!({})).unwrap();
    b.call("transfer.import", json!({ "token": picked["token"], "password": PASSWORD })).unwrap();
    assert_eq!(b.names(), ["Everyday"]);
    let on_b = b.call("sync.status", json!({})).unwrap();
    assert_eq!(on_b["state"], "on");

    a.call("accounts.create", json!({ "name": "From A", "kind": "savings", "currency": "EUR", "openingBalanceCents": 0 })).unwrap();
    a.call("sync.now", json!({})).unwrap();
    let after = b.call("sync.now", json!({})).unwrap();
    assert!(after["error"].is_null(), "{after}");
    assert_eq!(b.names(), ["Everyday", "From A"]);
    assert!(after["devices"].as_array().unwrap().len() >= 2);

    b.call("accounts.create", json!({ "name": "From B", "kind": "savings", "currency": "EUR", "openingBalanceCents": 0 })).unwrap();
    b.call("sync.now", json!({})).unwrap();
    a.call("sync.now", json!({})).unwrap();
    assert_eq!(a.names().len(), 3);

    let stopped = a.call("sync.stop", json!({})).unwrap();
    assert_eq!(stopped["state"], "off");
    assert_eq!(a.call("sync.status", json!({})).unwrap()["state"], "off");
    assert!(!a.call("sync.now", json!({})).unwrap()["busy"].as_bool().unwrap());
}

#[test]
fn the_assistant_cannot_reach_sync_and_bad_input_is_refused() {
    let a = computer(vec![]);
    a.call("auth.setup", json!({ "mode": "password", "password": PASSWORD })).unwrap();
    let denied = block_on(a.service.invoke_as(kb_core::Actor::Assistant, "sync.status", json!({}))).unwrap_err();
    assert_eq!(denied.code, "op.denied");
    assert_eq!(a.call("sync.status", json!({ "x": 1 })).unwrap_err().code, "op.invalid_input");
    assert_eq!(
        a.call("sync.start", json!({ "webdav": { "url": "http://example.com/dav", "user": "u", "password": "p" } })).unwrap_err().code,
        "webdav.insecure"
    );
    assert_eq!(
        a.call("sync.start", json!({ "webdav": { "url": "https://x.example/", "user": "u" } })).unwrap_err().code,
        "op.invalid_input"
    );
    // No folder chosen: nothing happens.
    assert_eq!(a.call("sync.start", json!({})).unwrap()["state"], "off");
}
