//! How many tokens a turn's model is served with: read from the server that
//! serves it on this machine, where the server says, else as the operator
//! set it, else as its provider reports it for the model, and otherwise
//! unknown and never enforced. A request that wouldn't fit is never
//! sent: a server that cuts a prompt to its window says nothing of it, and
//! its model answers what it was left with.

use serde_json::Value;

use crate::config::{DriveAuthMode, DriveConfig};
use crate::http::{
    HttpMethod, LoopbackProbeTransport, ReqwestHttpTransport, RuntimeHttpHeader,
    RuntimeHttpRequest, RuntimeHttpTransport,
};

/// The room a request keeps for its reply, in tokens.
pub(crate) const REPLY_ROOM: u64 = 1024;

/// How long a read of what the server says may take: a server that doesn't
/// answer it soon says nothing, and nothing is enforced.
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The port Ollama serves on unless told otherwise. Only a model served
/// there is asked how it's served: no other local server is sent anything
/// but its model's own requests.
const OLLAMA_PORT: u16 = 11434;

/// What runx asks Ollama of how it serves the model: the runners it has
/// loaded, and to load one that isn't, as the turn's first request would.
const PROBES: [(HttpMethod, &str); 2] = [
    (HttpMethod::Get, "/api/ps"),
    (HttpMethod::Post, "/api/generate"),
];

/// Who says how many tokens the model is served with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowFrom {
    Ollama,
    /// `agent.context_tokens`, for a server that doesn't say.
    Setting,
    /// The model's provider, as its models API reports the model.
    Provider,
}

/// The tokens a request to the model may take, and who says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelWindow {
    pub(crate) tokens: u64,
    pub(crate) from: WindowFrom,
}

/// How a turn's opening stands against its model's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fit {
    /// It fits.
    Fits,
    /// It doesn't: it needs `needs` tokens, as its server counted or its
    /// bytes say, or at least that many, `least`, where even the fewest its
    /// bytes could be is past the room. No count could let in one that is.
    Over { needs: u64, least: bool },
    /// Uncounted, the most its bytes could be is past the room and the
    /// fewest isn't: only its server's count can say, and `needs` is the
    /// most where no count is made.
    Unsure { needs: u64 },
}

impl ModelWindow {
    /// Whether a request of about `needs` tokens, with room for its reply,
    /// fits.
    pub(crate) const fn fits(&self, needs: u64) -> bool {
        needs.saturating_add(REPLY_ROOM) <= self.tokens
    }

    /// The opening keeps room for the transcript as the turn proceeds.
    const fn opening_tokens(&self) -> u64 {
        let share = self.tokens.saturating_mul(2) / 3;
        let after_reply = self.tokens.saturating_sub(REPLY_ROOM);
        if share < after_reply {
            share
        } else {
            after_reply
        }
    }

    /// The tokens a turn's opening may take: for one that works in rounds,
    /// what leaves room for them; for one answered in one, all but its
    /// reply's room.
    const fn opening_room(&self, works: bool) -> u64 {
        if works {
            self.opening_tokens()
        } else {
            self.tokens.saturating_sub(REPLY_ROOM)
        }
    }

    /// How a turn's opening of `bytes` stands, `works` for one that works
    /// in rounds: from its server's count, `counted`, where there is one,
    /// else from its bytes, the most and the fewest they could be.
    pub(crate) fn opening(&self, works: bool, bytes: u64, counted: Option<(u64, u64)>) -> Fit {
        let room = self.opening_room(works);
        let needs = needs(bytes, counted);
        if needs <= room {
            return Fit::Fits;
        }
        if counted.is_some() {
            return Fit::Over {
                needs,
                least: false,
            };
        }
        match fewest(bytes) {
            fewest if fewest > room => Fit::Over {
                needs: fewest,
                least: true,
            },
            _ => Fit::Unsure { needs },
        }
    }

    pub(crate) fn opening_bytes(&self) -> usize {
        usize::try_from(self.opening_tokens().saturating_mul(DENSEST.0) / DENSEST.1)
            .unwrap_or(usize::MAX)
    }

    /// Why an opening of `needs` tokens, or at least that many, `least`,
    /// isn't sent to the model, and what would let it be.
    pub(crate) fn opening_refusal(&self, works: bool, needs: u64, least: bool) -> (String, String) {
        let about = if least { "at least" } else { "about" };
        let said = if works {
            format!(
                "this turn's opening needs {about} {} tokens, and the {}-token model has room for {} while reserving space for the rest of the turn",
                thousands(needs),
                thousands(self.tokens),
                thousands(self.opening_tokens())
            )
        } else {
            format!(
                "your model is served with a {}-token context, and this turn needs {about} {}",
                thousands(self.tokens),
                thousands(needs)
            )
        };
        (said, self.room(needs))
    }

    /// Whether a reply to a request of `bytes` came from a request its
    /// server cut: the server counted fewer tokens than any request of that
    /// size takes. Said only of Ollama, whose count is the whole prompt, its
    /// cached tokens among it.
    pub(crate) fn cut(&self, bytes: u64, counted: u64) -> bool {
        self.from == WindowFrom::Ollama && counted < bytes / SPARSEST
    }

    /// Why a request of about `needs` tokens isn't sent, and what would let
    /// it be.
    pub(crate) fn refusal(&self, needs: u64) -> (String, String) {
        self.opening_refusal(false, needs, false)
    }

    /// Why a reply its server answered from a cut request isn't used.
    pub(crate) fn kept(&self, needs: u64, counted: u64) -> (String, String) {
        (
            format!(
                "your model is served with a {}-token context, and its server kept {} tokens of this turn's request of about {}, so its reply isn't used",
                thousands(self.tokens),
                thousands(counted),
                thousands(needs)
            ),
            self.room(needs),
        )
    }

    /// What makes room for a turn whose request is about `needs` tokens: a
    /// window that holds it as it grows in its later rounds, with its reply.
    fn room(&self, needs: u64) -> String {
        let more = (needs.saturating_mul(3) / 2 + REPLY_ROOM)
            .next_power_of_two()
            .max(8192);
        match self.from {
            WindowFrom::Ollama => format!(
                "set Ollama's context length to at least {more}, in its settings or as OLLAMA_CONTEXT_LENGTH={more}, or pick a model with more room"
            ),
            WindowFrom::Setting => format!(
                "serve the model with at least a {more}-token context and set it with `runx config set agent.context_tokens {more}`, or pick a model with more room"
            ),
            WindowFrom::Provider => {
                "pick a model with more room, as its provider lists each model's".to_owned()
            }
        }
    }
}

/// The fewest bytes a token takes, rounded down from the densest requests
/// recorded: their tool schemas, JSON, run 2.6 to 3.3 bytes a token, so a
/// request counted at 2.5 is never counted low.
const DENSEST: (u64, u64) = (5, 2);

/// The most bytes a token takes: no request runs sparser than this, so a
/// server that counts fewer tokens than a sixth of its bytes cut it.
const SPARSEST: u64 = 6;

/// The fewest tokens a request of `bytes` could take, whatever its model's
/// tokenizer: none runs sparser than `SPARSEST` bytes a token.
pub(crate) const fn fewest(bytes: u64) -> u64 {
    bytes / SPARSEST
}

/// What a turn's opening is made of, in tokens at the density of the whole,
/// `needs` or at least that many, `least`, largest first, for a refusal to
/// say what didn't fit: its parts add up to it.
pub(crate) fn opening_parts(
    sent: &runx_contracts::ModelCallSent,
    needs: u64,
    least: bool,
) -> String {
    let mut parts = [
        ("runx's own words", sent.policy),
        ("its instructions", sent.instructions),
        ("the manuals it loaded", sent.manuals),
        ("its inputs and context", sent.context),
        ("the calls it made", sent.calls),
        ("its tools", sent.tools),
    ];
    parts.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    let total = u128::from(sent.total().max(1));
    let tokens = |bytes: u64| {
        u64::try_from(u128::from(needs).saturating_mul(u128::from(bytes)) / total)
            .unwrap_or(u64::MAX)
    };
    let about = if least { "at least" } else { "about" };
    let said = parts
        .iter()
        .filter(|(_, bytes)| *bytes > 0)
        .enumerate()
        .map(|(at, (part, bytes))| {
            let take = if at == 0 { " take" } else { "" };
            format!("{part}{take} {about} {}", thousands(tokens(*bytes)))
        })
        .collect::<Vec<_>>();
    match said.split_last() {
        None => String::new(),
        Some((last, [])) => format!("Of those, {last}."),
        Some((last, rest)) => format!("Of those, {}, and {last}.", rest.join(", ")),
    }
}

/// About how many tokens a request of `bytes` takes, counted high: from the
/// server's own count of the last request it answered, `counted`, with that
/// request's bytes, where there is one, since a turn's request grows by what
/// each round adds; else from its bytes alone.
pub(crate) fn needs(bytes: u64, counted: Option<(u64, u64)>) -> u64 {
    let densest = |bytes: u64| bytes.saturating_mul(DENSEST.1).div_ceil(DENSEST.0);
    match counted {
        Some((tokens, then)) if bytes >= then => tokens.saturating_add(densest(bytes - then)),
        // Smaller than the last, as a last round that offers only its
        // completion is: as dense as the last was.
        Some((tokens, then)) => u64::try_from(
            u128::from(tokens)
                .saturating_mul(u128::from(bytes))
                .div_ceil(u128::from(then.max(1))),
        )
        .unwrap_or(u64::MAX),
        None => densest(bytes),
    }
}

/// The window the turn's model is served with: what Ollama says, where it
/// serves the model on this machine on its own port; else
/// `agent.context_tokens`; else `None`, which enforces nothing.
pub(crate) fn served_window(config: &DriveConfig) -> Option<ModelWindow> {
    let ollama = config.auth_mode == DriveAuthMode::LocalNone
        && url::Url::parse(&config.endpoint_url)
            .is_ok_and(|endpoint| endpoint.port() == Some(OLLAMA_PORT));
    let said = ollama
        .then(|| {
            // A read is quick or it's nothing; loading a model takes what a
            // model request may.
            let probe = |timeout| {
                ReqwestHttpTransport::for_loopback_probes(&config.endpoint_url, &PROBES)
                    .ok()
                    .map(|probe| probe.with_request_timeout(timeout))
            };
            ollama_served(
                &probe(Some(READ_TIMEOUT))?,
                &probe(config.limits.request_timeout)?,
                &config.endpoint_url,
                &config.model,
            )
        })
        .flatten();
    said.or_else(|| {
        config.limits.context_tokens.map(|tokens| ModelWindow {
            tokens: u64::from(tokens),
            from: WindowFrom::Setting,
        })
    })
    .or_else(|| provider_reported(config))
}

/// What a model's provider says of its window: Gemini's `models.get` its
/// `inputTokenLimit`, Anthropic's Models API its `max_input_tokens`. Read
/// once a process for each endpoint and model; no other provider says.
fn provider_reported(config: &DriveConfig) -> Option<ModelWindow> {
    static SAID: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(String, String), u64>>,
    > = std::sync::OnceLock::new();
    let said = SAID.get_or_init(Default::default);
    let key = (config.endpoint_url.clone(), config.model.clone());
    let window = |tokens| ModelWindow {
        tokens,
        from: WindowFrom::Provider,
    };
    if let Some(tokens) = said.lock().ok()?.get(&key).copied() {
        return Some(window(tokens));
    }
    let host = url::Url::parse(&config.endpoint_url)
        .ok()?
        .host_str()?
        .to_owned();
    let api_key = config.api_key.as_ref()?.expose();
    let model = config.model.trim_start_matches("models/");
    let (url, headers) = match host.as_str() {
        GEMINI_HOST => (
            format!("https://{GEMINI_HOST}/v1beta/models/{model}"),
            vec![RuntimeHttpHeader::new("x-goog-api-key", api_key)],
        ),
        ANTHROPIC_HOST => (
            format!("https://{ANTHROPIC_HOST}/v1/models/{model}"),
            vec![
                RuntimeHttpHeader::new("x-api-key", api_key),
                RuntimeHttpHeader::new(
                    "anthropic-version",
                    super::agent_anthropic_messages::MESSAGES_VERSION,
                ),
            ],
        ),
        _ => return None,
    };
    let response = ReqwestHttpTransport::for_drive()
        .ok()?
        .with_request_timeout(Some(READ_TIMEOUT))
        .send(RuntimeHttpRequest {
            method: HttpMethod::Get,
            url,
            headers,
            body: None,
        })
        .ok()
        .filter(|response| (200..300).contains(&response.status))?;
    let tokens = reported_tokens(&host, &serde_json::from_str(&response.body).ok()?)?;
    said.lock().ok()?.insert(key, tokens);
    Some(window(tokens))
}

const GEMINI_HOST: &str = "generativelanguage.googleapis.com";
const ANTHROPIC_HOST: &str = "api.anthropic.com";

/// The window a provider at `host` reports in its model's listing.
fn reported_tokens(host: &str, model: &Value) -> Option<u64> {
    let field = match host {
        GEMINI_HOST => "inputTokenLimit",
        ANTHROPIC_HOST => "max_input_tokens",
        _ => return None,
    };
    model[field].as_u64().filter(|tokens| *tokens > 0)
}

/// The window Ollama, at `endpoint`'s origin, serves `model` with: the
/// runner it loaded holds the window it truncates to, so a model it hasn't
/// loaded is loaded first, as the turn's first request would load it.
fn ollama_served(
    read: &LoopbackProbeTransport,
    loading: &LoopbackProbeTransport,
    endpoint: &str,
    model: &str,
) -> Option<ModelWindow> {
    let at = |path: &str| {
        url::Url::parse(endpoint)
            .ok()?
            .join(path)
            .ok()
            .map(String::from)
    };
    let running = || -> Option<Value> {
        let response = read
            .send(RuntimeHttpRequest {
                method: HttpMethod::Get,
                url: at("/api/ps")?,
                headers: Vec::new(),
                body: None,
            })
            .ok()?;
        (200..300)
            .contains(&response.status)
            .then(|| serde_json::from_str(&response.body).ok())
            .flatten()
    };
    let window = |tokens| ModelWindow {
        tokens,
        from: WindowFrom::Ollama,
    };
    let now = running()?;
    if let Some(tokens) = ollama_window(&now, model) {
        return Some(window(tokens));
    }
    // Not Ollama's answer: nothing more is asked.
    now["models"].as_array()?;
    loading
        .send(RuntimeHttpRequest {
            method: HttpMethod::Post,
            url: at("/api/generate")?,
            headers: Vec::new(),
            body: Some(serde_json::json!({ "model": model }).to_string().into()),
        })
        .ok()
        .filter(|response| (200..300).contains(&response.status))?;
    ollama_window(&running()?, model).map(window)
}

/// The context Ollama's runner for `model` was loaded with, from `/api/ps`.
fn ollama_window(running: &Value, model: &str) -> Option<u64> {
    let named = |name: &str| name == model || name.strip_suffix(":latest") == Some(model);
    running["models"].as_array()?.iter().find_map(|runner| {
        let name = runner["name"]
            .as_str()
            .or_else(|| runner["model"].as_str())?;
        named(name)
            .then(|| runner["context_length"].as_u64())
            .flatten()
    })
}

/// `tokens` with a comma between each three digits.
fn thousands(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider's listing of the model says its window; one that says
    /// nothing, or another provider's, says none.
    #[test]
    fn a_providers_listing_says_its_models_window() {
        let gemini = serde_json::json!({"name": "models/gemini-3.5-flash-lite", "inputTokenLimit": 1_048_576, "outputTokenLimit": 65_536});
        let anthropic = serde_json::json!({"id": "claude-opus-5-5", "max_input_tokens": 200_000, "max_tokens": 64_000});
        assert_eq!(reported_tokens(GEMINI_HOST, &gemini), Some(1_048_576));
        assert_eq!(reported_tokens(ANTHROPIC_HOST, &anthropic), Some(200_000));
        assert_eq!(reported_tokens(ANTHROPIC_HOST, &gemini), None);
        assert_eq!(reported_tokens("api.openai.com", &gemini), None);
    }

    /// Ollama says the window of the runner it loaded each model in.
    #[test]
    fn ollama_says_the_window_its_runner_was_loaded_with() {
        let running = serde_json::json!({"models": [
            {"name": "llama3:latest", "context_length": 8192},
            {"name": "qwen3:8b", "model": "qwen3:8b", "context_length": 4096},
        ]});
        assert_eq!(ollama_window(&running, "qwen3:8b"), Some(4096));
        assert_eq!(ollama_window(&running, "llama3"), Some(8192));
        assert_eq!(ollama_window(&running, "gemma3"), None);
    }

    /// What a refused opening is made of, largest first, in tokens at the
    /// whole's density, so its parts add up to what it needs; an estimate
    /// that is the fewest it could be says "at least".
    #[test]
    fn a_refused_opening_says_what_its_made_of_in_the_tokens_it_needs() {
        let sent = runx_contracts::ModelCallSent {
            policy: 222 * 5 / 2,
            instructions: 14_448,
            manuals: 0,
            context: 1_900,
            calls: 0,
            tools: 67_742,
            transcript: 0,
        };
        assert_eq!(
            opening_parts(&sent, 20_377, false),
            "Of those, its tools take about 16,307, its instructions about 3,478, its inputs and context about 457, and runx's own words about 133."
        );
        assert!(
            opening_parts(&sent, 14_015, true).starts_with("Of those, its tools take at least ")
        );
        let window = ModelWindow {
            tokens: 8_192,
            from: WindowFrom::Setting,
        };
        assert_eq!(
            window.opening_refusal(true, 14_015, true).0,
            "this turn's opening needs at least 14,015 tokens, and the 8,192-token model has room for 5,461 while reserving space for the rest of the turn"
        );
    }

    /// A request that wouldn't fit says so in the person's words, with
    /// what would make room as the turn grows; one its server cut is told
    /// by the server's own count.
    #[test]
    fn a_request_past_the_window_says_how_big_each_is_and_what_makes_room() {
        let window = ModelWindow {
            tokens: 4096,
            from: WindowFrom::Ollama,
        };
        // The conversation's 87,985-byte first request, which Qwen's
        // tokenizer counted at 26,873 tokens.
        let first = needs(87_985, None);
        assert!(first >= 26_873, "{first}");
        assert!(!window.fits(first));
        assert!(window.fits(2_000));
        assert_eq!(
            window.refusal(first),
            (
                "your model is served with a 4,096-token context, and this turn needs about 35,194"
                    .to_owned(),
                "set Ollama's context length to at least 65536, in its settings or as OLLAMA_CONTEXT_LENGTH=65536, or pick a model with more room"
                    .to_owned()
            )
        );
        // Round 3 of walk 1, 100,662 bytes, after the server counted round 2's
        // 87,985 at 26,873: counted from that, it's past what bytes alone
        // said, and never low.
        assert!(needs(100_662, Some((26_873, 87_985))) >= 26_873 + 5_071);
        // A smaller last round is as dense as the round before it.
        assert_eq!(needs(44_000, Some((26_873, 87_985))), 13_439);
        // Ollama kept 2,050 tokens of it: cut. A whole count isn't.
        assert!(window.cut(87_985, 2_050));
        assert!(!window.cut(87_985, 26_873));
        assert!(
            !ModelWindow {
                tokens: 4096,
                from: WindowFrom::Setting
            }
            .cut(87_985, 2_050)
        );
    }
}
