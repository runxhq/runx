//! The stored runs whose purchase was in flight when runx stopped
//! (run-across-upgrades §3, "The exception lifts"): a skill step that buys a
//! method the registry sells, stopped at each moment a purchase can be left
//! at. Cloud is a stand-in whose purchases and request log live in the run's
//! own root, so a resume meets Cloud as the run left it, and what Cloud was
//! asked is checked request by request, never by what it deduplicated.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{TestResult, runx};

/// Where runx is told Cloud answers: a name, with no port, so the account a
/// purchase is bound to is the same wherever the stand-in listens. runx
/// reaches it through the stand-in, as a proxy.
const CLOUD: &str = "http://cloud.localhost";
/// The token the buyer's runx presents, and the account Cloud says it is.
const TOKEN: &str = "rxk_corpus_buyer";
const BUYER: &str = "buyer-1";
/// The paid method's route, its price and what the buyer's balance holds.
const ROUTE: &str = "/v1/skills/acme/echo/run";
const PRICE_MINOR: u64 = 125;
const BALANCE_MICRO: u64 = 10_000_000;
/// When every quote expires: after any run of the corpus.
const EXPIRES: &str = "2099-01-01T00:00:00Z";

/// Cloud as a purchase sees it, its state and log kept in `dir`.
struct Cloud {
    proxy: String,
}

impl Cloud {
    /// The stand-in at `dir`, as the run there last left it.
    fn serve(dir: &Path) -> TestResult<Self> {
        fs::create_dir_all(dir)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let proxy = format!("http://{}", listener.local_addr()?);
        let dir = Arc::new(dir.to_path_buf());
        let lock = Arc::new(Mutex::new(()));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (dir, lock) = (Arc::clone(&dir), Arc::clone(&lock));
                std::thread::spawn(move || {
                    let _guard = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = answer(&dir, stream);
                });
            }
        });
        Ok(Self { proxy })
    }

    /// Point `command` at this Cloud as the buyer.
    fn apply(&self, command: &mut std::process::Command) {
        command
            .env("RUNX_PUBLIC_API_BASE_URL", CLOUD)
            .env("RUNX_PUBLIC_API_TOKEN", TOKEN)
            .env("RUNX_PUBLIC_API_ALLOW_PRIVATE_NETWORK", "1")
            .env("HTTP_PROXY", &self.proxy)
            .env("http_proxy", &self.proxy)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy");
    }
}

/// One request Cloud was asked, as it logged it.
#[derive(Debug, PartialEq, Eq)]
struct Asked {
    method: String,
    path: String,
    key: String,
    body: String,
}

/// Every request Cloud was asked, in order.
fn asked(dir: &Path) -> TestResult<Vec<Asked>> {
    let log = match fs::read_to_string(dir.join("requests")) {
        Ok(log) => log,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    log.lines()
        .map(|line| match line.splitn(4, '\t').collect::<Vec<_>>()[..] {
            [method, path, key, body] => Ok(Asked {
                method: method.to_owned(),
                path: path.to_owned(),
                key: key.to_owned(),
                body: body.to_owned(),
            }),
            _ => Err(format!("Cloud logged {line:?}").into()),
        })
        .collect()
}

/// Answer one request at the Cloud whose state is in `dir`, logging it.
fn answer(dir: &Path, mut stream: TcpStream) -> TestResult {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, target) = (
        parts.next().unwrap_or_default().to_owned(),
        parts.next().unwrap_or_default().to_owned(),
    );
    let (mut length, mut key, mut accept) = (0_usize, String::new(), String::new());
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse()?,
                "idempotency-key" => key = value.trim().to_owned(),
                "accept" => accept = value.trim().to_owned(),
                _ => {}
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let body = String::from_utf8(body)?;
    let path = target.strip_prefix(CLOUD).unwrap_or(&target).to_owned();
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("requests"))
        .and_then(|mut log| writeln!(log, "{method}\t{path}\t{key}\t{body}"))?;
    let mut state = read_state(dir)?;
    let (status, answered) = respond(&mut state, &method, &path, &key, &accept, &body)?;
    fs::write(
        dir.join("state.json"),
        serde_json::to_string_pretty(&state)?,
    )?;
    let answered = answered.to_string();
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answered}",
        answered.len()
    )?;
    Ok(())
}

/// Cloud's purchases: each quote's key to the purchase it admitted, and each
/// purchase, unpaid or paid under the key that paid it.
fn read_state(dir: &Path) -> TestResult<Value> {
    match fs::read_to_string(dir.join("state.json")) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(json!({"quotes": {}, "purchases": {}}))
        }
        Err(error) => Err(error.into()),
    }
}

/// What Cloud answers `method` at `path` with, and how its state changes.
fn respond(
    state: &mut Value,
    method: &str,
    path: &str,
    key: &str,
    accept: &str,
    body: &str,
) -> TestResult<(&'static str, Value)> {
    if method == "GET" && path == "/v1/me" {
        return Ok((
            "200 OK",
            json!({"status": "success", "principal": {"principal_id": BUYER}}),
        ));
    }
    // Cloud answers runx's quote only under this profile, byte for byte.
    if method == "POST"
        && path == ROUTE
        && accept
            == "application/json; profile=\"https://schemas.runx.ai/runx/payment/quote-purchase/result/v1.json\""
    {
        // A quote under a key Cloud has seen is the purchase it admitted then.
        let id = match state["quotes"][key].as_str() {
            Some(id) => id.to_owned(),
            None => {
                let id = format!(
                    "paid_{}",
                    state["purchases"].as_object().map_or(0, |all| all.len()) + 1
                );
                state["quotes"][key] = json!(id);
                state["purchases"][&id] = json!({"paid_by": null, "body": body});
                id
            }
        };
        return Ok(("402 Payment Required", quoted(&id)?));
    }
    if method == "POST" && path == ROUTE {
        let sent: Value = serde_json::from_str(body)?;
        let id = sent["purchase_id"]
            .as_str()
            .or_else(|| sent["account_payment"]["purchase_id"].as_str())
            .ok_or("the purchase names no purchase")?
            .to_owned();
        let purchase = &mut state["purchases"][&id];
        if purchase.is_null() {
            return Ok((
                "404 Not Found",
                json!({"status": "error", "error": {"code": "not_found"}}),
            ));
        }
        match purchase["paid_by"].as_str() {
            Some(paid_by) if paid_by != key => {
                return Ok((
                    "409 Conflict",
                    json!({"status": "error", "error": {"code": "already_paid"}}),
                ));
            }
            _ => purchase["paid_by"] = json!(key),
        }
        return Ok(("200 OK", reading(&id, true)?));
    }
    if let (true, Some(id)) = (method == "GET", path.strip_prefix("/v1/purchases/")) {
        let paid = !state["purchases"][id]["paid_by"].is_null();
        return Ok(("200 OK", reading(id, paid)?));
    }
    Ok((
        "404 Not Found",
        json!({"status": "error", "error": {"code": "not_found"}}),
    ))
}

/// The quote for purchase `id`: the unpaid purchase and the one way it can
/// be paid besides the buyer's balance.
fn quoted(id: &str) -> TestResult<Value> {
    let payload = json!({
        "x402Version": 2,
        "resource": {"url": format!("{CLOUD}{ROUTE}")},
        "accepts": [{
            "scheme": "exact",
            "network": "eip155:8453",
            "amount": (PRICE_MINOR * 10_000).to_string(),
            "asset": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
            "payTo": "0x00000000000000000000000000000000000000aa",
            "maxTimeoutSeconds": 300
        }],
        "extensions": {"runx.purchase": {"info": {"purpose": "purchase", "purchase_id": id}}}
    });
    let digest = runx_contracts::sha256_prefixed(&runx_contracts::to_canonical_bytes(
        &serde_json::from_value::<runx_contracts::JsonValue>(payload.clone())?,
    )?);
    Ok(json!({
        "status": "admitted",
        "value": {
            "purchase": reading(id, false)?["purchase"],
            "payment_options": [{
                "settlement_family": "x402",
                "protocol_version": "2",
                "media_type": "application/json",
                "payload_digest": digest,
                "payload": payload,
                "quote_ref": {"type": "receipt", "uri": format!("runx:receipt:quote:{id}")},
                "quote_expires_at": EXPIRES,
                "payment_method": {
                    "method": "exact", "network": "eip155:8453",
                    "asset": "USDC", "pay_to": "0x00000000000000000000000000000000000000aa"
                }
            }]
        }
    }))
}

/// Purchase `id` as its buyer reads it: unpaid, beside the buyer's balance,
/// or paid from it and fulfilled.
fn reading(id: &str, paid: bool) -> TestResult<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/contracts/purchase/purchase-read-fulfilled.json");
    let mut reading = serde_json::from_str::<Value>(&fs::read_to_string(path)?)?["payload"].clone();
    let object = reading.as_object_mut().ok_or("the template is no object")?;
    object.shift_remove("leases");
    let purchase = &mut reading["purchase"];
    purchase["purchase_id"] = json!(id);
    purchase["amount_minor"] = json!(PRICE_MINOR);
    purchase["currency"] = json!("USD");
    purchase["expires_at"] = json!(EXPIRES);
    purchase["accepted_settlement_families"] = json!(["runx_balance", "x402"]);
    purchase["buyer_ref"] = json!({"type": "principal", "uri": format!("runx:principal:{BUYER}")});
    purchase["skill_ref"] =
        json!({"type": "skill_binding", "uri": "runx:skill:acme/echo@1.0.0#default"});
    if paid {
        purchase["settlement_family"] = json!("runx_balance");
        reading["result"] = json!({"result": {"said": "stored"}});
    } else {
        purchase["payment_state"] = json!("unpaid");
        purchase["execution_state"] = json!("unstarted");
        purchase["outcome_gate"] = json!("open");
        let purchase = purchase
            .as_object_mut()
            .ok_or("the purchase is no object")?;
        for field in ["act_ref", "payment_ref", "settlement_family"] {
            purchase.shift_remove(field);
        }
        let object = reading.as_object_mut().ok_or("the reading is no object")?;
        object.shift_remove("receipt");
        object.shift_remove("result");
        object.insert("balance_micro".to_owned(), json!(BALANCE_MICRO));
    }
    Ok(reading)
}

/// The paid method's package, as acme publishes it.
const ECHO_SKILL_MD: &str = "---\nname: echo\ndescription: Says it back, sold by acme.\n---\n# Echo\n\nSay it back.\n\n## Agent task: echo\n\nEcho the input as the result.\n";
const ECHO_RUN_YAML: &str = "minimum_runx: 0.12.0
methods:
  default:
    offer:
      price: {basis: fixed, amount_minor: 125}
      currency: USD
      accepts: [runx_balance, x402]
    steps:
      - id: default
        agent: echo
        outputs:
          result: {type: object}
";

/// The buyer's skill: one step that buys acme's echo.
const BUYER_SKILL_MD: &str =
    "---\nname: buyer\ndescription: Buys acme's echo.\n---\n# Buyer\n\nBuy the echo.\n";
const BUYER_RUN_YAML: &str = "minimum_runx: 0.12.0
methods:
  buy:
    steps:
      - id: buy
        skill: registry:acme/echo@1.0.0#default
        outputs:
          result: {type: object}
";

/// The workspace at `root` holding the buyer, with acme's echo installed
/// from a registry that is gone once it's installed.
fn workspace(root: &Path) -> TestResult {
    let registry = crate::registry_fixture::LoopbackRegistry::serve()?;
    registry.publish(crate::registry_fixture::Publication::new(
        "acme",
        "1.0.0",
        ECHO_SKILL_MD,
        Some(ECHO_RUN_YAML),
    ))?;
    let buyer = root.join("skills/buyer");
    fs::create_dir_all(&buyer)?;
    fs::write(buyer.join("SKILL.md"), BUYER_SKILL_MD)?;
    fs::write(buyer.join("run.yaml"), BUYER_RUN_YAML)?;
    let installed = runx(root)
        .envs(registry.env()?)
        .args([
            "registry",
            "install",
            "acme/echo@1.0.0",
            "--registry",
            &registry.url,
            "--json",
        ])
        .output()?;
    if !installed.status.success() {
        return Err(format!(
            "installing acme/echo: {}{}",
            String::from_utf8_lossy(&installed.stdout),
            String::from_utf8_lossy(&installed.stderr)
        )
        .into());
    }
    // The registry's key, trusted for acme from where the echo was installed,
    // as the person's runx keeps trusting it once the registry is gone.
    fs::write(
        root.join("registry-keys.json"),
        registry.registry_keys("acme")?,
    )?;
    Ok(())
}

/// runx in the buyer's workspace at `root`, trusting the registry it
/// installed from and reaching `cloud` as the buyer.
fn buyer_runx(root: &Path, cloud: &Cloud) -> TestResult<std::process::Command> {
    let mut command = runx(root);
    command.env(
        "RUNX_REGISTRY_KEYS",
        fs::read_to_string(root.join("registry-keys.json"))?,
    );
    cloud.apply(&mut command);
    Ok(command)
}

/// The person approves the purchase run `run` waits on, paying from the
/// runx balance, and runx goes on, stopping at `crash` when it's named.
fn decided(root: &Path, cloud: &Cloud, run: &str, crash: Option<&str>) -> TestResult<Value> {
    let read = super::acts::output(buyer_runx(root, cloud)?.args(["history", run, "--json"]))?;
    let approvals = read["waiting"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|waited| waited["request"]["kind"] == "purchase")
        .filter_map(|waited| waited["address"].as_str())
        .map(|address| {
            (
                address.to_owned(),
                json!({"approved": true, "choice": "runx:balance"}),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    if approvals.len() != 1 {
        return Err(format!("it waits on {} purchases: {read}", approvals.len()).into());
    }
    let answers = root.join("decided.json");
    fs::write(
        &answers,
        crate::support::bind_resume(&read, json!({"approvals": approvals}))?.to_string(),
    )?;
    let mut resume = buyer_runx(root, cloud)?;
    resume.args(["resume", run]).arg(&answers).arg("--json");
    match crash {
        Some(crash) => {
            crate::crash_points::crashed(&resume.env("RUNX_CRASH_AT", crash).output()?);
            Ok(Value::Null)
        }
        None => super::acts::output(&mut resume),
    }
}

fn cloud_dir(root: &Path) -> PathBuf {
    root.join("cloud")
}

/// Where a purchase stood when runx stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Moment {
    /// Cloud answered the quote, and nothing of its answer is recorded: only
    /// the quote runx was about to ask stands, while Cloud holds an unpaid
    /// purchase under its key.
    Quoted,
    /// The quote is recorded, and the run waits on the person's decision.
    Waiting,
    /// Decided, its attempt, its link and its reservation are committed
    /// together, and nothing is sent.
    Attempted,
    /// Cloud took the purchase and paid it, and its answer isn't recorded.
    Accepted,
    /// Its answer is recorded, and it isn't read back yet.
    Acknowledged,
}

/// One request Cloud is asked, by what it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    /// Who the buyer's token is.
    Me,
    /// The quote, under its key.
    Quote,
    /// The purchase, read.
    Read,
    /// The purchase, paid from the decided method under its key.
    Pay,
}

const MOMENTS: [Moment; 5] = [
    Moment::Quoted,
    Moment::Waiting,
    Moment::Attempted,
    Moment::Accepted,
    Moment::Acknowledged,
];

impl Moment {
    fn name(self) -> String {
        let moment = match self {
            Self::Quoted => "quoted",
            Self::Waiting => "waiting",
            Self::Attempted => "attempted",
            Self::Accepted => "accepted",
            Self::Acknowledged => "acknowledged",
        };
        format!("purchase_step_{moment}")
    }

    fn run_id(self) -> String {
        format!("run_corpus_{}", self.name())
    }

    /// Where the build that takes it stops: in the pass that quotes, or in
    /// the pass the person's decision goes on with.
    fn crash(self) -> Option<&'static str> {
        match self {
            Self::Quoted => Some("after_quote@buy"),
            Self::Waiting => None,
            Self::Attempted => Some("after_attempt@buy"),
            Self::Accepted => Some("before_acknowledgement@buy"),
            Self::Acknowledged => Some("after_acknowledgement@buy"),
        }
    }

    /// What Cloud had been asked when runx stopped: each pass authenticates
    /// once, and quotes and reads the purchase before it's decided; the
    /// decided pass pays it once.
    fn asked_before(self) -> &'static [Ask] {
        use Ask::{Me, Pay, Quote, Read};
        match self {
            Self::Quoted | Self::Waiting => &[Me, Quote, Read],
            Self::Attempted => &[Me, Quote, Read, Me, Quote, Read],
            Self::Accepted | Self::Acknowledged => &[Me, Quote, Read, Me, Quote, Read, Pay],
        }
    }

    /// What Cloud is asked from the take through the run's end, as the
    /// contract says recovery goes:
    /// - quoted: started again, the quote it recorded is asked again under its
    ///   key, and Cloud answers with the purchase it admitted then; the run
    ///   waits on the person, and their decision's pass pays it once;
    /// - waiting: the decision's pass asks the recorded quote again and pays;
    /// - attempted: nothing was sent, and the purchase is read before it's
    ///   sent, so it's paid once, under its decided key;
    /// - accepted: the purchase is read first, found paid, and never sent
    ///   again;
    /// - acknowledged: its answer is recorded, so it's read back, never sent
    ///   again.
    fn asked(self) -> Vec<Ask> {
        use Ask::{Me, Pay, Quote, Read};
        let after: &[Ask] = match self {
            Self::Quoted => &[Me, Quote, Read, Me, Quote, Read, Pay],
            Self::Waiting => &[Me, Quote, Read, Pay],
            Self::Attempted => &[Me, Read, Pay],
            Self::Accepted | Self::Acknowledged => &[Me, Read],
        };
        [self.asked_before(), after].concat()
    }
}

/// Every purchase stored in flight, resumed by the build that stopped it,
/// is paid once, under the key its decision recorded, with Cloud asked
/// exactly what the contract says and the store and receipts verifying:
/// each stored purchase where this build took it, and each taken again fresh
/// by this build. A stored purchase a build didn't take stays on the one
/// that did, refused, with nothing more asked of Cloud.
#[test]
fn every_purchase_stored_in_flight_is_paid_once_as_it_was_decided() -> TestResult {
    let this = super::acts::this_build(false)?;
    let mut failed = Vec::new();
    for moment in MOMENTS {
        let fresh = crate::support::temp_root(&format!("runx-corpus-fresh-{}", moment.name()));
        if let Err(error) = taken(moment, &fresh).and_then(|()| resumed(moment, &fresh, &this)) {
            failed.push(format!(
                "the purchase {} taken by this build: {error}",
                moment.name()
            ));
        }
        let stored = super::corpus().join(moment.name());
        assert!(
            stored.is_dir(),
            "no run is stored at {}: run `cargo test -p runx-cli --test integration \
             corpus::purchases::take -- --ignored` with this build",
            stored.display()
        );
        let root = crate::support::temp_root(&format!("runx-corpus-{}", moment.name()));
        crate::support::copy_dir(&stored, &root)?;
        super::acts::keyed_home(&root)?;
        super::confirm_restored_workspace(&root, &moment.run_id())?;
        if let Err(error) = resumed(moment, &root, &this) {
            failed.push(format!("the stored purchase {}: {error}", moment.name()));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\n").into())
    }
}

/// Take each purchase this build doesn't store yet, as the acts are taken.
#[test]
#[ignore = "takes the purchases stored in flight: run it once, with --ignored, when one is added or STORE_VERSION moves"]
fn take() -> TestResult {
    for moment in MOMENTS {
        let at = super::corpus().join(moment.name());
        if at.exists() {
            continue;
        }
        let root = crate::support::temp_root(&format!("runx-corpus-take-{}", moment.name()));
        taken(moment, &root)?;
        fs::remove_dir_all(root.join("home/keys"))?;
        super::checkpoint(&root)?;
        crate::support::copy_dir(&root, &at)?;
    }
    Ok(())
}

/// The arguments that start the purchase's run, and start it again by its id.
fn start(moment: Moment) -> Vec<String> {
    [
        "skill",
        "skills/buyer#buy",
        "--max-spend",
        "5",
        "--run-id",
        &moment.run_id(),
        "--json",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The purchase's workspace made at `root`, its run stopped at its moment by
/// this build, and what that left verified.
fn taken(moment: Moment, root: &Path) -> TestResult {
    workspace(root)?;
    super::acts::keyed_home(root)?;
    let cloud = Cloud::serve(&cloud_dir(root))?;
    let mut started = buyer_runx(root, &cloud)?;
    started.args(start(moment));
    match moment {
        Moment::Quoted => {
            crate::crash_points::crashed(
                &started.env("RUNX_CRASH_AT", "after_quote@buy").output()?,
            );
        }
        _ => {
            let waits = super::acts::output(&mut started)?;
            if waits["status"] != "needs_approval" {
                return Err(format!("it didn't wait on its buyer: {waits}").into());
            }
            if moment != Moment::Waiting {
                decided(root, &cloud, &moment.run_id(), moment.crash())?;
            }
        }
    }
    staged(moment, root)
        .map_err(|error| format!("{} didn't stop where it should: {error}", moment.name()).into())
}

/// What the take left, before it's kept: a store whose every chain and blob
/// verifies, the purchase standing at its moment in its stream and in
/// custody, and Cloud asked only what it had been by then.
fn staged(moment: Moment, root: &Path) -> TestResult {
    super::store_verifies(root)?;
    let events = super::acts::events(root)?;
    let purchase = super::acts::of(&events, "purchase")
        .into_iter()
        .map(|event| event.event_type.as_str())
        .collect::<Vec<_>>();
    let effects = super::acts::of(&events, "effect")
        .into_iter()
        .map(|event| event.event_type.as_str())
        .collect::<Vec<_>>();
    let (stream, custody): (&[&str], &[&str]) = match moment {
        Moment::Quoted | Moment::Waiting => (&["quoting"], &[]),
        Moment::Attempted | Moment::Accepted => (&["quoting", "decided"], &["attempted"]),
        Moment::Acknowledged => (&["quoting", "decided", "answered"], &["attempted"]),
    };
    if purchase != stream || effects != custody {
        return Err(format!("its purchase stands {purchase:?} and custody {effects:?}").into());
    }
    let state = read_state(&cloud_dir(root))?;
    let purchases = state["purchases"]
        .as_object()
        .map_or(0, serde_json::Map::len);
    let paid = state["purchases"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, purchase)| !purchase["paid_by"].is_null())
        .count();
    let should_be_paid = usize::from(matches!(moment, Moment::Accepted | Moment::Acknowledged));
    if purchases != 1 || paid != should_be_paid {
        return Err(format!("Cloud holds {purchases} purchases, {paid} paid").into());
    }
    let asked = kinds(&asked(&cloud_dir(root))?)?;
    if asked != moment.asked_before() {
        return Err(format!("Cloud was asked {asked:?} before runx stopped").into());
    }
    on_today(moment, root)
}

/// What Today asks the person at the purchase's moment: a claimed
/// purchase's retry once nothing drives its run, and none while a driver
/// holds it, since the purchase is being worked then; the purchase's own
/// decision, either way.
fn on_today(moment: Moment, root: &Path) -> TestResult {
    use runx_contracts::ResolutionRequest;
    let env = BTreeMap::from([
        ("RUNX_CWD".to_owned(), root.display().to_string()),
        (
            "RUNX_HOME".to_owned(),
            root.join("home").display().to_string(),
        ),
    ]);
    let loops = runx_loops::Loops::open(
        env.clone(),
        root,
        runx_runtime::orchestrator::LocalOrchestrator::with_effects(
            runx_runtime::RuntimeEffectRegistry::local()?,
        ),
    )?;
    let now = chrono::Utc::now();
    let day = runx_loops::Range {
        from: now - chrono::Duration::days(1),
        until: now + chrono::Duration::days(1),
    };
    let host = runx_loops::Host {
        status: runx_contracts::views::HostStatus {
            on: false,
            status: "runx is off".to_owned(),
        },
        troubles: Vec::new(),
    };
    // Each request asked, and whether it's a claim's retry.
    let asked = || -> TestResult<Vec<(String, bool)>> {
        Ok(loops
            .moment(|read| runx_loops::today_part(&loops, read, "work", &host, day, None, now))?
            .waiting
            .into_iter()
            .flat_map(|run| run.requests)
            .map(|request| {
                let retry = matches!(request.waited.request, ResolutionRequest::Retry { .. });
                (request.waited.address.to_string(), retry)
            })
            .collect())
    };
    let undriven = asked()?;
    let driven = {
        let paths = runx_runtime::paths::RunxPaths::resolve(&env, root);
        let _driver = runx_runtime::run_record::DriverLock::acquire(&paths, &moment.run_id())?;
        asked()?
    };
    let decisions = undriven
        .iter()
        .filter(|(_, retry)| !retry)
        .cloned()
        .collect::<Vec<_>>();
    let claimed = undriven.iter().any(|(_, retry)| *retry);
    if undriven.is_empty() || driven != decisions || claimed == (moment == Moment::Waiting) {
        return Err(format!(
            "Today asks the person {undriven:?} with nothing driving the run, and {driven:?} while it's driven"
        )
        .into());
    }
    Ok(())
}

/// What each request Cloud logged asked.
fn kinds(asked: &[Asked]) -> TestResult<Vec<Ask>> {
    asked
        .iter()
        .map(
            |request| match (request.method.as_str(), request.path.as_str()) {
                ("GET", "/v1/me") => Ok(Ask::Me),
                ("GET", path) if path.starts_with("/v1/purchases/") => Ok(Ask::Read),
                ("POST", ROUTE) if request.body.contains("\"account_payment\"") => Ok(Ask::Pay),
                ("POST", ROUTE) => Ok(Ask::Quote),
                _ => Err(format!("Cloud was asked {request:?}").into()),
            },
        )
        .collect()
}

/// Resume the purchase stored at `root` under this build, `this` being the
/// implementation a fresh run starts on: one it didn't take stays on the one
/// that did; one it took is paid once, as it was decided.
fn resumed(moment: Moment, root: &Path, this: &Value) -> TestResult {
    super::store_verifies(root).map_err(|error| format!("as stored: {error}"))?;
    let run = moment.run_id();
    let events = super::acts::events(root)?;
    let started = events
        .iter()
        .find(|event| event.stream == "run" && event.key == run && event.event_type == "started")
        .ok_or("the run never started")?
        .data["implementation"]
        .clone();
    let cloud = Cloud::serve(&cloud_dir(root))?;
    if started != *this {
        let refused = super::acts::output(buyer_runx(root, &cloud)?.args(start(moment)))?;
        if !refused.to_string().contains(
            "a run with an act in flight resumes only under the implementation that started it",
        ) {
            return Err(format!("another build took it further: {refused}").into());
        }
        let asked = kinds(&asked(&cloud_dir(root))?)?;
        if asked != moment.asked_before() {
            return Err(format!("another build asked Cloud {asked:?}").into());
        }
        return super::store_verifies(root);
    }
    let ended = match moment {
        Moment::Waiting => decided(root, &cloud, &run, None)?,
        Moment::Quoted => {
            let again = super::acts::output(buyer_runx(root, &cloud)?.args(start(moment)))?;
            if again["status"] != "needs_approval" {
                return Err(format!("started again, it didn't wait on its buyer: {again}").into());
            }
            decided(root, &cloud, &run, None)?
        }
        _ => super::acts::output(buyer_runx(root, &cloud)?.args(start(moment)))?,
    };
    if ended["status"] != "sealed" || ended["outcome"] != "completed" {
        return Err(format!("it ended {} {}: {ended}", ended["status"], ended["outcome"]).into());
    }
    let events = super::acts::events(root)?;
    // The quote went under one key, the step attempt's, with one body: its
    // purchase's custody key, before any attempt, and the step's first
    // attempt, whichever claim each pass made.
    let custody = runx_contracts::sha256_prefixed(format!("purchase\0{run}\0buy").as_bytes());
    let (sequence, attempt) = (0, 1);
    let quote_key = runx_contracts::sha256_prefixed(
        format!("purchase-quote\0{custody}\0{sequence}\0{attempt}").as_bytes(),
    );
    let asked = asked(&cloud_dir(root))?;
    let kinds = kinds(&asked)?;
    if kinds != moment.asked() {
        return Err(format!("Cloud was asked {kinds:?}, not {:?}", moment.asked()).into());
    }
    let quotes = asked
        .iter()
        .zip(&kinds)
        .filter(|(_, kind)| **kind == Ask::Quote)
        .map(|(request, _)| (request.key.as_str(), request.body.as_str()))
        .collect::<std::collections::BTreeSet<_>>();
    if quotes.len() != 1 || quotes.iter().any(|(key, _)| *key != quote_key) {
        return Err(format!("it quoted under {quotes:?}, not once under {quote_key}").into());
    }
    // It was paid once, under the key its decision recorded.
    let decided_key = super::acts::of(&events, "purchase")
        .into_iter()
        .find(|event| event.event_type == "decided")
        .and_then(|event| event.data["idempotency_key"].as_str().map(str::to_owned))
        .ok_or("no decision is recorded")?;
    let paid = asked
        .iter()
        .zip(&kinds)
        .filter(|(_, kind)| **kind == Ask::Pay)
        .map(|(request, _)| request.key.as_str())
        .collect::<Vec<_>>();
    if paid != [decided_key.as_str()] {
        return Err(format!("it paid under {paid:?}, not once under {decided_key}").into());
    }
    let state = read_state(&cloud_dir(root))?;
    let purchases = state["purchases"]
        .as_object()
        .map_or(0, serde_json::Map::len);
    if purchases != 1 {
        return Err(format!("Cloud holds {purchases} purchases").into());
    }
    // Its custody, found through the claim's purchase link, settled once.
    let custody = super::acts::linked(&events, "purchase")?;
    let types = super::acts::of(&events, "effect")
        .into_iter()
        .filter(|event| event.key == custody)
        .map(|event| event.event_type.as_str())
        .collect::<Vec<_>>();
    if types.last() != Some(&"finalized") || types.contains(&"rejected") {
        return Err(format!("custody {custody} went {types:?}").into());
    }
    super::store_verifies(root).map_err(|error| format!("as resumed: {error}"))?;
    super::receipts_verify(root, &run)?;
    purchase_sealed(root)
}

/// The bought step's receipt seals the purchase as its act, under the term
/// the person's decision issued, with that decision as its approval: who
/// paid what, to whom, and on whose word.
fn purchase_sealed(root: &Path) -> TestResult {
    let dir = root.join(".runx/receipts");
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let receipt: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let bought = receipt["subject"]["kind"] == "step"
            && receipt["subject"]["ref"]["uri"]
                .as_str()
                .is_some_and(|uri| uri.ends_with("#buy"));
        if !bought {
            continue;
        }
        let (act, term) = (&receipt["acts"][0], &receipt["authority"]["terms"][0]);
        return if act["intent"]["legitimacy"] == "runx:authority_term:runx:purchase"
            && act["target_refs"][0]["uri"]
                .as_str()
                .is_some_and(|uri| uri.starts_with("runx:purchase:"))
            && term["term_id"] == "runx:purchase"
            && term["approvals"][0]["approved_by_ref"]["type"] == "principal"
        {
            Ok(())
        } else {
            Err(format!("the purchase's receipt seals no purchase and decision: {receipt}").into())
        };
    }
    Err(format!("no receipt for the buy step in {}", dir.display()).into())
}
