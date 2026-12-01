// Module rationale: credential delivery is one secret-handling trust surface; secret
// string/env types, redaction, and the delivery boundary stay colocated so the
// "secrets never leak" review happens against the whole module at once.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use base64::Engine as _;
use runx_contracts::{
    JsonObject, JsonValue, ProofKind, Reference, ReferenceType, sha256_hex, sha256_prefixed,
};
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::Zeroize;

mod observation;

pub use observation::{
    CredentialDeliveryMode, CredentialDeliveryObservation, CredentialDeliveryObservationSchema,
    CredentialDeliveryObservationStatus, CredentialDeliveryPurpose, CredentialMaterialRole,
};

const REDACTED_CREDENTIAL: &str = "[redacted-credential]";
const MAX_STRUCTURED_REDACTION_DEPTH: usize = 128;

#[derive(Clone)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED_CREDENTIAL)
    }
}

impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.as_bytes().ct_eq(other.0.as_bytes()))
    }
}

impl Eq for SecretString {}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecretEnv {
    values: BTreeMap<String, SecretString>,
}

impl SecretEnv {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.values
            .iter()
            .map(|(key, value)| (key.as_str(), value.expose()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CredentialDelivery {
    inner: Arc<CredentialDeliveryState>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CredentialDeliveryState {
    secret_env: SecretEnv,
    secret_taint: SecretTaint,
    public_observation: Option<CredentialDeliveryObservation>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SecretTaint {
    derived: Vec<SecretString>,
}

impl SecretTaint {
    fn from_secret_env(secret_env: &SecretEnv) -> Self {
        let values = secret_env
            .iter()
            .flat_map(|(_, delivered)| {
                let fields = serde_json::from_str::<BTreeMap<String, String>>(delivered)
                    .map(BTreeMap::into_values)
                    .unwrap_or_default();
                std::iter::once(delivered.to_owned())
                    .chain(fields)
                    .map(SecretString::new)
            })
            .collect::<Vec<_>>();
        Self::from_values(values.iter().map(SecretString::expose))
    }

    /// Each secret as text may carry it: itself, with a form's `+` for each
    /// space, and its base64 forms. Percent escapes need no variant: text is
    /// searched with its escapes decoded, so any escaping of any byte
    /// matches.
    pub(crate) fn from_values<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        let mut variants = BTreeSet::new();
        for secret in values {
            if secret.is_empty() {
                continue;
            }
            variants.insert(secret.to_owned());
            if secret.contains(' ') {
                variants.insert(secret.replace(' ', "+"));
            }
            // Tiny encodings collide with ordinary text; raw values remain secret.
            if secret.len() >= 6 {
                Self::encodings(secret, &mut variants);
            }
        }
        let mut derived = variants
            .into_iter()
            .map(SecretString::new)
            .collect::<Vec<_>>();
        derived.sort_by_key(|value| std::cmp::Reverse(value.expose().len()));
        Self { derived }
    }

    /// A presenter may derive new material (for example an OAuth signature).
    /// Retain it in this call's existing taint, including encoded echoes.
    pub(crate) fn include(&mut self, value: &str) {
        if value.is_empty()
            || self
                .derived
                .iter()
                .any(|existing| existing.expose() == value)
        {
            return;
        }
        for variant in Self::from_values([value]).derived {
            if !self.derived.iter().any(|existing| existing == &variant) {
                self.derived.push(variant);
            }
        }
        self.derived
            .sort_by_key(|value| std::cmp::Reverse(value.expose().len()));
    }

    fn encodings(secret: &str, variants: &mut BTreeSet<String>) {
        let encoded = [
            base64::engine::general_purpose::STANDARD.encode(secret),
            base64::engine::general_purpose::STANDARD_NO_PAD.encode(secret),
            base64::engine::general_purpose::URL_SAFE.encode(secret),
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret),
        ];
        for value in encoded {
            if value != secret && value.len() >= 8 {
                variants.insert(value);
            }
        }
    }
}

impl SecretTaint {
    pub(crate) fn redact_value(&self, mut value: JsonValue) -> JsonValue {
        self.redactor().json_value_at_depth(&mut value, 0);
        value
    }

    #[must_use]
    pub(crate) fn redact_text(&self, text: impl Into<String>) -> String {
        self.redactor().text(text.into())
    }

    /// Redact a final output string that may itself be a JSON document. JSON
    /// strings nested inside that document are handled recursively because
    /// process output can legitimately carry structured output inside a string
    /// field.
    #[must_use]
    pub(crate) fn redact_output_text(&self, text: impl Into<String>) -> String {
        self.redactor().output_text_at_depth(text.into(), 0)
    }

    /// One redaction's finders, one for each secret, borrowing it: built
    /// once for every string a document holds, and no copy of a secret
    /// outlives the redaction.
    fn redactor(&self) -> Redactor<'_> {
        Redactor {
            finders: self
                .derived
                .iter()
                .map(|secret| memchr::memmem::Finder::new(secret.expose().as_bytes()))
                .collect(),
        }
    }
}

/// A redaction under way: each of a taint's secrets with its finder.
struct Redactor<'a> {
    finders: Vec<memchr::memmem::Finder<'a>>,
}

impl Redactor<'_> {
    /// A percent escape and the byte it encodes are the same character (RFC
    /// 3986 §2.1), so a secret is found in `text` read with its escapes
    /// decoded, however many of its bytes are escaped and in whatever case,
    /// and each place it is found is replaced in `text` itself: provider
    /// bytes no secret is in stay as they were. Overlapping finds are
    /// replaced as one.
    fn text(&self, text: String) -> String {
        if self.finders.is_empty() {
            return text;
        }
        // Text with no escape in it is its own decoding: it's searched as it
        // is, each byte its own span.
        let view = memchr::memchr(b'%', text.as_bytes()).map(|_| DecodedView::of(&text));
        let bytes = view
            .as_ref()
            .map_or(text.as_bytes(), |view| view.bytes.as_slice());
        let span = |at: usize| match &view {
            Some(view) => view.spans.get(at).copied(),
            None => (at < text.len()).then_some((at, at + 1)),
        };
        let mut found = Vec::new();
        for finder in &self.finders {
            let mut from = 0;
            while let Some(at) = bytes.get(from..).and_then(|rest| finder.find(rest)) {
                found.push((from + at, from + at + finder.needle().len()));
                from += at + 1;
            }
        }
        if found.is_empty() {
            return text;
        }
        found.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::with_capacity(found.len());
        for (start, end) in found {
            match spans.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => spans.push((start, end)),
            }
        }
        let mut redacted = String::with_capacity(text.len());
        let mut copied = 0;
        for (start, end) in spans {
            let (Some((from, _)), Some((_, to))) = (span(start), span(end - 1)) else {
                return REDACTED_CREDENTIAL.to_owned();
            };
            // Every place a secret is found starts and ends at a character
            // boundary; a text it does not is withheld whole.
            let Some(before) = text.get(copied..from) else {
                return REDACTED_CREDENTIAL.to_owned();
            };
            if !text.is_char_boundary(to) {
                return REDACTED_CREDENTIAL.to_owned();
            }
            redacted.push_str(before);
            redacted.push_str(REDACTED_CREDENTIAL);
            copied = to;
        }
        match text.get(copied..) {
            Some(rest) => {
                redacted.push_str(rest);
                redacted
            }
            None => REDACTED_CREDENTIAL.to_owned(),
        }
    }

    /// Redact delivered credential material from every string-bearing JSON
    /// position after decoding. Callers must not redact a serialized
    /// representation and then parse it, because JSON escapes can otherwise
    /// reconstruct the secret after the redaction pass.
    fn json_value_at_depth(&self, value: &mut JsonValue, depth: usize) {
        if depth >= MAX_STRUCTURED_REDACTION_DEPTH {
            *value = JsonValue::String(REDACTED_CREDENTIAL.to_owned());
            return;
        }
        match value {
            JsonValue::String(text) => {
                *text = self.output_text_at_depth(std::mem::take(text), depth + 1);
            }
            JsonValue::Array(values) => {
                for child in values {
                    self.json_value_at_depth(child, depth + 1);
                }
            }
            JsonValue::Object(object) => self.json_object_at_depth(object, depth),
            JsonValue::Null | JsonValue::Bool(_) | JsonValue::Number(_) => {}
        }
    }

    fn json_object_at_depth(&self, object: &mut JsonObject, depth: usize) {
        let mut redacted = JsonObject::new();
        for (key, mut value) in std::mem::take(object) {
            self.json_value_at_depth(&mut value, depth + 1);
            let base = self.output_text_at_depth(key, depth + 1);
            let mut candidate = base.clone();
            let mut suffix = 2_u64;
            while redacted.contains_key(&candidate) {
                candidate = format!("{base}#{suffix}");
                suffix = suffix.saturating_add(1);
            }
            redacted.insert(candidate, value);
        }
        *object = redacted;
    }

    fn output_text_at_depth(&self, text: String, depth: usize) -> String {
        if self.finders.is_empty() {
            return text;
        }
        if depth >= MAX_STRUCTURED_REDACTION_DEPTH {
            return REDACTED_CREDENTIAL.to_owned();
        }
        if !matches!(
            text.trim_start().as_bytes().first(),
            Some(b'{') | Some(b'[') | Some(b'"')
        ) {
            return self.text(text);
        }
        match serde_json::from_str::<JsonValue>(&text) {
            Ok(mut value) => {
                self.json_value_at_depth(&mut value, depth);
                // `JsonValue` serialization is infallible in practice. Keep this
                // boundary fail-closed nevertheless: falling back to the encoded
                // source text would recreate the escape bypass this branch exists
                // to prevent.
                match serde_json::to_string(&value) {
                    Ok(serialized) => serialized,
                    Err(_) => REDACTED_CREDENTIAL.to_owned(),
                }
            }
            Err(_) => self.text(text),
        }
    }
}

/// `text` as its bytes read with every percent escape decoded, and the span
/// of `text` each of those bytes was read from.
struct DecodedView {
    bytes: Vec<u8>,
    spans: Vec<(usize, usize)>,
}

impl DecodedView {
    fn of(text: &str) -> Self {
        let raw = text.as_bytes();
        let mut view = Self {
            bytes: Vec::with_capacity(raw.len()),
            spans: Vec::with_capacity(raw.len()),
        };
        let mut index = 0;
        while let Some(&byte) = raw.get(index) {
            if byte == b'%'
                && let (Some(high), Some(low)) = (
                    raw.get(index + 1).and_then(hex_digit),
                    raw.get(index + 2).and_then(hex_digit),
                )
            {
                view.bytes.push(high << 4 | low);
                view.spans.push((index, index + 3));
                index += 3;
            } else {
                view.bytes.push(byte);
                view.spans.push((index, index + 1));
                index += 1;
            }
        }
        view
    }
}

fn hex_digit(byte: &u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

impl CredentialDelivery {
    #[must_use]
    pub fn none() -> Self {
        Self::from_parts(SecretEnv::default(), None)
    }

    fn from_parts(
        secret_env: SecretEnv,
        public_observation: Option<CredentialDeliveryObservation>,
    ) -> Self {
        let secret_taint = SecretTaint::from_secret_env(&secret_env);
        Self {
            inner: Arc::new(CredentialDeliveryState {
                secret_env,
                secret_taint,
                public_observation,
            }),
        }
    }

    /// Deliver one credential to a process as an environment variable, with
    /// the non-secret observation the receipt records. The secret is held only
    /// for the lifetime of the run.
    pub fn process_env(
        connector: &str,
        kind: &str,
        env_var: &str,
        material_id: &str,
        secret: impl Into<String>,
    ) -> Result<Self, CredentialDeliveryError> {
        validate_env_name(env_var)?;
        let secret = SecretString::new(secret);
        if secret.expose().trim().is_empty() {
            return Err(CredentialDeliveryError::EmptySecret);
        }
        Ok(Self::from_parts(
            SecretEnv {
                values: BTreeMap::from([(env_var.to_owned(), secret)]),
            },
            Some(build_local_provision_observation(
                connector,
                kind,
                material_id,
            )),
        ))
    }

    #[must_use]
    pub fn secret_env(&self) -> &SecretEnv {
        &self.inner.secret_env
    }

    pub fn reject_process_env_boundary(
        &self,
        boundary: &'static str,
    ) -> Result<(), CredentialDeliveryError> {
        if self.inner.secret_env.is_empty() {
            return Ok(());
        }
        Err(CredentialDeliveryError::ProcessEnvBoundaryUnsupported {
            boundary: boundary.to_owned(),
        })
    }

    pub fn ensure_environment_disjoint(
        &self,
        environment: &BTreeMap<String, String>,
    ) -> Result<(), CredentialDeliveryError> {
        if let Some(name) = self
            .inner
            .secret_env
            .values
            .keys()
            .find(|name| environment.contains_key(*name))
        {
            return Err(CredentialDeliveryError::EnvironmentCollision { name: name.clone() });
        }
        Ok(())
    }

    #[must_use]
    pub fn public_observation(&self) -> Option<&CredentialDeliveryObservation> {
        self.inner.public_observation.as_ref()
    }

    #[must_use]
    pub fn redact_text(&self, text: impl Into<String>) -> String {
        self.inner.secret_taint.redact_text(text)
    }

    #[must_use]
    pub(crate) fn redact_output_text(&self, text: impl Into<String>) -> String {
        self.inner.secret_taint.redact_output_text(text)
    }

    #[must_use]
    /// Redact captured output without trusting its wire representation. Valid
    /// JSON is decoded and redacted structurally before it is serialized again;
    /// all other output is treated as text. This keeps every process-backed
    /// adapter from having to reimplement the same escape-safe boundary.
    pub fn redact_bytes_to_string(&self, bytes: Vec<u8>, limit_bytes: usize) -> String {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let redacted = self.redact_output_text(text);
        crate::bytes::truncate_utf8_bytes(&redacted, limit_bytes)
    }
}

#[derive(Debug, Error)]
pub enum CredentialDeliveryError {
    #[error("the credential is empty")]
    EmptySecret,
    #[error("invalid credential delivery env var '{name}'")]
    InvalidEnvName { name: String },
    #[error("credential process-env delivery is not supported across the '{boundary}' boundary")]
    ProcessEnvBoundaryUnsupported { boundary: String },
    #[error(
        "credential delivery environment variable '{name}' collides with non-secret process environment"
    )]
    EnvironmentCollision { name: String },
}

/// Build the non-secret observation that records a local per-run credential
/// provision on the sealed receipt. It carries no secret material: only the
/// provider, profile, scoped credential reference, and a hash of the opaque
/// material ref. The timestamp is captured at observation time because local
/// credential provision is a live trust boundary, not a fixture surface.
/// What a receipt records of one credential delivered to a local process:
/// which connector's credential of which kind, from which instance. Never
/// the secret.
pub(crate) fn build_local_provision_observation(
    provider: &str,
    auth_mode: &str,
    material_id: &str,
) -> CredentialDeliveryObservation {
    let material_id_digest = digest_material_id(material_id);
    let material_id_hex = sha256_hex(material_id.as_bytes());
    CredentialDeliveryObservation {
        schema: CredentialDeliveryObservationSchema::V1,
        observation_id: format!("local-credential-delivery/{material_id_hex}").into(),
        request_id: format!("local-credential-provision/{material_id_hex}").into(),
        response_id: None,
        status: CredentialDeliveryObservationStatus::Delivered,
        run_ref: Reference::with_uri(ReferenceType::Host, "runx:host:local-credential-provision"),
        host_ref: Some(Reference::with_uri(
            ReferenceType::Host,
            "runx:host:local-cli",
        )),
        profile_id: format!("{provider}-{auth_mode}").into(),
        provider: provider.into(),
        purpose: CredentialDeliveryPurpose::ProviderApi,
        delivery_mode: Some(CredentialDeliveryMode::ProcessEnv),
        credential_refs: vec![Reference {
            reference_type: ReferenceType::Credential,
            uri: format!("runx:credential:local:{material_id_hex}").into(),
            provider: Some(provider.to_owned().into()),
            locator: None,
            label: None,
            observed_at: None,
            proof_kind: Some(ProofKind::CredentialResolution),
        }],
        material_id_digest: Some(material_id_digest.into()),
        delivered_roles: vec![CredentialMaterialRole::ApiKey],
        redaction_refs: None,
        observed_at: crate::time::now_iso8601().into(),
    }
}

fn digest_material_id(material_id: &str) -> String {
    sha256_prefixed(material_id.as_bytes())
}

fn validate_env_name(name: &str) -> Result<(), CredentialDeliveryError> {
    let mut chars = name.chars();
    let valid = chars
        .next()
        .is_some_and(|ch| ch == '_' || ch.is_ascii_uppercase())
        && chars.all(|ch| ch == '_' || ch.is_ascii_uppercase() || ch.is_ascii_digit());
    if valid {
        Ok(())
    } else {
        Err(CredentialDeliveryError::InvalidEnvName {
            name: name.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_free_output_preserves_exact_bytes() {
        let output = b"{\"message\":\"hello\"}\n".to_vec();

        assert_eq!(
            CredentialDelivery::none().redact_bytes_to_string(output, 64 * 1024),
            "{\"message\":\"hello\"}\n"
        );
    }

    #[test]
    fn captured_json_uses_structured_credential_redaction() -> Result<(), Box<dyn std::error::Error>>
    {
        const SECRET: &str = "credential-redaction-sentinel-\"quoted\\slash\ncontrol";
        const MARKER: &str = "credential-redaction-sentinel";
        let delivery = CredentialDelivery::process_env(
            "example",
            "api_key",
            "EXAMPLE_TOKEN",
            "local:example:test",
            SECRET,
        )?;
        let document = JsonValue::Object(JsonObject::from([
            (SECRET.to_owned(), JsonValue::String(SECRET.to_owned())),
            (
                "nested".to_owned(),
                JsonValue::Array(vec![JsonValue::String(SECRET.to_owned())]),
            ),
        ]));
        let encoded = serde_json::to_vec(&JsonValue::Object(JsonObject::from([
            ("document".to_owned(), document.clone()),
            (
                "embedded".to_owned(),
                JsonValue::String(serde_json::to_string(&document)?),
            ),
        ])))?;

        let output = delivery.redact_bytes_to_string(encoded, 64 * 1024);
        let decoded = serde_json::from_str::<JsonValue>(&output)?;

        assert!(output.contains(REDACTED_CREDENTIAL));
        assert!(!output.contains(MARKER));
        assert!(!format!("{decoded:?}").contains(MARKER));
        assert_eq!(delivery.redact_output_text("1e3"), "1e3");
        Ok(())
    }

    #[test]
    fn a_delivery_refuses_an_empty_secret_or_a_bad_variable_name() {
        assert!(matches!(
            CredentialDelivery::process_env(
                "github",
                "api_key",
                "GITHUB_TOKEN",
                "local:github",
                " "
            ),
            Err(CredentialDeliveryError::EmptySecret)
        ));
        assert!(matches!(
            CredentialDelivery::process_env(
                "github",
                "api_key",
                "github-token",
                "local:github",
                "x"
            ),
            Err(CredentialDeliveryError::InvalidEnvName { .. })
        ));
    }

    #[test]
    fn a_delivery_never_prints_its_secret() -> Result<(), CredentialDeliveryError> {
        let delivery = CredentialDelivery::process_env(
            "github",
            "api_key",
            "GITHUB_TOKEN",
            "local:github:main",
            "ghp_secret_value",
        )?;
        assert_eq!(
            delivery.secret_env().iter().collect::<Vec<_>>(),
            [("GITHUB_TOKEN", "ghp_secret_value")]
        );
        assert!(!format!("{delivery:?}").contains("ghp_secret_value"));
        Ok(())
    }

    #[test]
    fn credential_delivery_clones_share_one_zeroizing_secret_owner()
    -> Result<(), CredentialDeliveryError> {
        let delivery = CredentialDelivery::process_env(
            "github",
            "api_key",
            "GITHUB_TOKEN",
            "local:github:shared",
            "ghp_secret_value",
        )?;
        let clone = delivery.clone();

        assert!(Arc::ptr_eq(&delivery.inner, &clone.inner));
        assert_eq!(
            clone.secret_env().iter().collect::<Vec<_>>(),
            [("GITHUB_TOKEN", "ghp_secret_value")]
        );
        Ok(())
    }

    #[test]
    fn each_field_of_a_multi_field_credential_is_redacted_on_its_own() -> Result<(), String> {
        let delivery = CredentialDelivery::process_env(
            "example",
            "oauth1_user",
            "EXAMPLE_USER_AUTH",
            "local:example:user",
            r#"{"consumer_key":"ck-field-sentinel","consumer_secret":"cs-field-sentinel"}"#,
        )
        .map_err(|error| error.to_string())?;
        let printed =
            delivery.redact_text(r#"{"value":"cs-field-sentinel"} and ck-field-sentinel"#);
        assert!(!printed.contains("cs-field-sentinel"), "{printed}");
        assert!(!printed.contains("ck-field-sentinel"), "{printed}");
        Ok(())
    }

    #[test]
    fn a_percent_encoded_echo_is_redacted_whatever_the_case_of_its_hex() {
        let taint = SecretTaint::from_values(["private/token=1"]);
        for echo in [
            "private%2Ftoken%3D1",
            "private%2ftoken%3d1",
            "private%2Ftoken%3d1",
        ] {
            assert_eq!(
                taint.redact_text(format!("a%2fb {echo} c%3d")),
                "a%2fb [redacted-credential] c%3d",
                "{echo}"
            );
        }
    }

    #[test]
    fn an_echo_is_redacted_however_many_of_its_bytes_are_escaped() {
        let taint = SecretTaint::from_values(["private/token", "a/b", "two words"]);
        for (echo, redacted) in [
            // An escape of an unreserved byte is the same character.
            (
                r#"{"echo":"%70rivate%2Ftoken"}"#,
                r#"{"echo":"[redacted-credential]"}"#,
            ),
            // A short secret is matched escaped as well as raw.
            ("path a%2Fb end", "path [redacted-credential] end"),
            // Every byte escaped, in lowercase hex.
            (
                "%70%72%69%76%61%74%65%2f%74%6f%6b%65%6e",
                "[redacted-credential]",
            ),
            // A form's `+` for a space.
            ("q=two+words&x=1", "q=[redacted-credential]&x=1"),
            // Escapes no secret is in stay exactly as they were.
            ("100%25 of a%2fc", "100%25 of a%2fc"),
        ] {
            assert_eq!(taint.redact_text(echo), redacted, "{echo}");
        }
    }

    #[test]
    fn overlapping_secrets_are_redacted_as_one() {
        let taint = SecretTaint::from_values(["abcdef", "efgh"]);
        assert_eq!(
            taint.redact_text("x abcdefgh y"),
            "x [redacted-credential] y"
        );
    }

    #[test]
    fn local_credential_observation_marks_credential_resolution_proof() -> Result<(), String> {
        let delivery = CredentialDelivery::process_env(
            "github",
            "api_key",
            "GITHUB_TOKEN",
            "local:github:grant_1",
            "ghp_secret_value",
        )
        .map_err(|error| error.to_string())?;
        let observation = delivery
            .public_observation()
            .ok_or_else(|| "expected a public observation".to_owned())?;
        let refs = &observation.credential_refs;

        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].reference_type.as_str(), "credential");
        assert_eq!(refs[0].provider.as_deref(), Some("github"));
        assert_eq!(refs[0].proof_kind, Some(ProofKind::CredentialResolution));
        let serialized = serde_json::to_string(observation).map_err(|error| error.to_string())?;
        assert!(!serialized.contains("ghp_secret_value"));
        Ok(())
    }
}
