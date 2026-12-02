//! A link's sessions, sealed between the client and runx (`docs/link.md`,
//! "Sessions"): runx's link key, the proof that answers a client's link, and
//! each session's keys, agreed when it opens. A relay or a proxy between them
//! carries sealed bytes it can't read, change or replay.
//!
//! Both ends are here: runx's, and the client's, which the app speaks in
//! `apps/app/src/runx/seal.ts` and runx's own tests speak through this.

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::{aead, agreement, digest, hkdf, hmac, signature};

/// What each session's transcript, keys and words begin with.
const VERSION: &str = "runx-seal-1";

/// The SPKI of a P-256 key, before its uncompressed point.
const SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// Base64url, without padding.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Base64url, with or without padding.
#[must_use]
pub fn decode(text: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .ok()
}

/// The uncompressed point of a P-256 SPKI.
#[must_use]
pub fn point(spki: &[u8]) -> Option<&[u8]> {
    (spki.len() == 91 && spki[..26] == SPKI_PREFIX).then(|| &spki[26..])
}

/// The SPKI of an uncompressed P-256 point.
#[must_use]
pub fn spki(point: &[u8]) -> Vec<u8> {
    [SPKI_PREFIX.as_slice(), point].concat()
}

/// A P-256 signing key: runx's link key, or a client's in runx's tests.
pub struct SigningKey(signature::EcdsaKeyPair);

impl SigningKey {
    /// A new key, as base64url PKCS#8.
    ///
    /// # Errors
    ///
    /// Returns why no key could be made.
    pub fn generate() -> Result<String, String> {
        signature::EcdsaKeyPair::generate_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &SystemRandom::new(),
        )
        .map(|pkcs8| encode(pkcs8.as_ref()))
        .map_err(|_| "no randomness for a key".to_owned())
    }

    /// The key kept as base64url PKCS#8.
    ///
    /// # Errors
    ///
    /// Returns why it isn't a P-256 key.
    pub fn from_pkcs8(kept: &str) -> Result<Self, String> {
        let pkcs8 = decode(kept).ok_or("the link key isn't base64url")?;
        signature::EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &pkcs8,
            &SystemRandom::new(),
        )
        .map(Self)
        .map_err(|_| "the link key isn't a P-256 key".to_owned())
    }

    /// Its public key, as base64url SPKI.
    #[must_use]
    pub fn public(&self) -> String {
        use signature::KeyPair as _;
        encode(&spki(self.0.public_key().as_ref()))
    }

    /// Its signature over `words`: r and s, 64 bytes.
    ///
    /// # Errors
    ///
    /// Returns why it couldn't sign.
    pub fn sign(&self, words: &[u8]) -> Result<Vec<u8>, String> {
        self.0
            .sign(&SystemRandom::new(), words)
            .map(|signed| signed.as_ref().to_vec())
            .map_err(|_| "the link key couldn't sign".to_owned())
    }
}

/// Whether `signature` (r and s, base64url) is `key`'s (base64url SPKI) over
/// `words`.
#[must_use]
pub fn signed_by(key: &str, words: &[u8], signature: &str) -> bool {
    let (Some(key), Some(signature)) = (decode(key), decode(signature)) else {
        return false;
    };
    point(&key).is_some_and(|point| {
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
            .verify(words, &signature)
            .is_ok()
    })
}

/// The words a client signs to open a session: when, its session's point,
/// and the `initialize` it sends.
#[must_use]
pub fn opening_words(time: &str, seal: &str, body: &str) -> String {
    format!("runx-link-2\n{time}\n{seal}\n{body}")
}

/// runx's proof, keyed by the code a client linked with, that the key it
/// answers with is the key of the runx that printed the code.
#[must_use]
pub fn link_proof(
    code: &str,
    home: &str,
    client: &str,
    runx_key: &str,
    client_key: &str,
) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, code.as_bytes());
    let words = format!("runx-link-1\n{home}\n{client}\n{runx_key}\n{client_key}");
    encode(hmac::sign(&key, words.as_bytes()).as_ref())
}

/// The transcript runx signs as a session opens: whose session, which, and
/// both its points.
#[must_use]
pub fn transcript(
    home: &str,
    client: &str,
    session: &str,
    app_point: &str,
    runx_point: &str,
) -> String {
    format!("{VERSION}\n{home}\n{client}\n{session}\n{app_point}\n{runx_point}")
}

/// What a sealed request carries as its additional data: its method, the
/// path and its session.
#[must_use]
pub fn request_words(method: &str, session: &str) -> String {
    format!("{method} /link/mcp {session}")
}

/// What runx's answer carries as its additional data.
#[must_use]
pub fn answer_words(session: &str) -> String {
    format!("answer /link/mcp {session}")
}

/// What runx's stream event carries as its additional data.
#[must_use]
pub fn event_words(session: &str) -> String {
    format!("event /link/mcp {session}")
}

/// Who seals: the app's key seals what the client sends, runx's what runx
/// sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    App,
    Runx,
}

/// A session's two keys, one each way.
pub struct Keys {
    app: aead::LessSafeKey,
    runx: aead::LessSafeKey,
}

impl Keys {
    /// The keys `secret`, the session's ECDH secret, gives for `transcript`.
    fn derive(secret: &[u8], transcript: &str) -> Result<Self, String> {
        let salt = hkdf::Salt::new(
            hkdf::HKDF_SHA256,
            digest::digest(&digest::SHA256, transcript.as_bytes()).as_ref(),
        );
        let prk = salt.extract(secret);
        let key = |side: &str| -> Result<aead::LessSafeKey, String> {
            let info = [format!("{VERSION} {side}")];
            let info = [info[0].as_bytes()];
            let okm = prk
                .expand(&info, &aead::AES_256_GCM)
                .map_err(|_| "the session's keys couldn't be derived".to_owned())?;
            Ok(aead::LessSafeKey::new(aead::UnboundKey::from(okm)))
        };
        Ok(Self {
            app: key("app")?,
            runx: key("runx")?,
        })
    }

    fn key(&self, side: Side) -> &aead::LessSafeKey {
        match side {
            Side::App => &self.app,
            Side::Runx => &self.runx,
        }
    }

    /// `plain`, sealed by `side` as its `seq`th, with `words` bound to it.
    #[must_use]
    pub fn seal(&self, side: Side, seq: u64, words: &str, plain: &[u8]) -> Vec<u8> {
        let mut sealed = plain.to_vec();
        // A key seals once per sequence number, so the nonce is never reused.
        self.key(side)
            .seal_in_place_append_tag(nonce(seq), aead::Aad::from(words.as_bytes()), &mut sealed)
            .map_or_else(|_| Vec::new(), |()| sealed)
    }

    /// What `side` sealed as its `seq`th, if it sealed `sealed` so, with
    /// `words` bound to it.
    #[must_use]
    pub fn open(&self, side: Side, seq: u64, words: &str, sealed: &[u8]) -> Option<Vec<u8>> {
        let mut opened = sealed.to_vec();
        let plain = self
            .key(side)
            .open_in_place(nonce(seq), aead::Aad::from(words.as_bytes()), &mut opened)
            .ok()?;
        Some(plain.to_vec())
    }
}

fn nonce(seq: u64) -> aead::Nonce {
    let mut bytes = [0_u8; 12];
    bytes[4..].copy_from_slice(&seq.to_be_bytes());
    aead::Nonce::assume_unique_for_key(bytes)
}

/// A session's own key pair, made as it opens and used once.
pub struct Ephemeral {
    private: agreement::EphemeralPrivateKey,
    /// Its public point, base64url.
    pub point: String,
}

impl Ephemeral {
    /// A new one.
    ///
    /// # Errors
    ///
    /// Returns why none could be made.
    pub fn new() -> Result<Self, String> {
        let private =
            agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new())
                .map_err(|_| "no randomness for a session's key".to_owned())?;
        let point = private
            .compute_public_key()
            .map_err(|_| "a session's key had no public half".to_owned())?;
        Ok(Self {
            private,
            point: encode(point.as_ref()),
        })
    }

    /// The session's keys, agreed with the other end's `point` (base64url)
    /// for `transcript`.
    ///
    /// # Errors
    ///
    /// Returns why the point isn't a P-256 point.
    pub fn agree(self, point: &str, transcript: &str) -> Result<Keys, String> {
        let point = decode(point).ok_or("the session's point isn't base64url")?;
        agreement::agree_ephemeral(
            self.private,
            &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, point),
            |secret| Keys::derive(secret, transcript),
        )
        .map_err(|_| "the session's point isn't a P-256 point".to_owned())?
    }
}

#[cfg(test)]
mod tests {
    use super::{Ephemeral, Keys, Side, SigningKey, link_proof, signed_by, transcript};

    /// A secret and a transcript give the keys the app's WebCrypto gives
    /// (`apps/app/src/runx/seal.test.ts` holds the same bytes): HKDF-SHA256
    /// salted with the transcript's digest, AES-256-GCM, each number in the
    /// nonce's last eight bytes.
    #[test]
    fn a_session_seals_the_bytes_the_app_seals() -> Result<(), String> {
        let secret = (1..=32).collect::<Vec<u8>>();
        let keys = Keys::derive(
            &secret,
            "runx-seal-1\nh_1\nclient_1\ns_1\napp-point\nrunx-point",
        )?;
        let hex = |bytes: &[u8]| runx_contracts::hex_lower(bytes);
        assert_eq!(
            hex(&keys.seal(Side::App, 1, "POST /link/mcp s_1", br#"{"jsonrpc":"2.0"}"#)),
            "119db284e19ff53e5e2df4622fcfe6a39f9399383765dc530988ef7c83dab5a495"
        );
        assert_eq!(
            hex(&keys.seal(Side::Runx, 7, "answer /link/mcp s_1", br#"{"id":1}"#)),
            "481d9b8f51417dd725d256122fa61017987c810b13846de1"
        );
        Ok(())
    }

    /// Both ends agree the same keys; what one seals only the other opens, as
    /// its sequence number and words say, and nothing changed opens.
    #[test]
    fn a_session_is_sealed_one_way_and_opened_the_other() -> Result<(), String> {
        let (app, runx) = (Ephemeral::new()?, Ephemeral::new()?);
        let said = transcript("h_1", "client_1", "s_1", &app.point, &runx.point);
        let (app_point, runx_point) = (app.point.clone(), runx.point.clone());
        let at_app = app.agree(&runx_point, &said)?;
        let at_runx = runx.agree(&app_point, &said)?;
        let sealed = at_app.seal(Side::App, 1, "POST /link/mcp s_1", b"{}");
        assert_eq!(
            at_runx
                .open(Side::App, 1, "POST /link/mcp s_1", &sealed)
                .as_deref(),
            Some(b"{}".as_slice())
        );
        // Another sequence number, other words, the other side's key, a
        // changed byte: none opens.
        assert!(
            at_runx
                .open(Side::App, 2, "POST /link/mcp s_1", &sealed)
                .is_none()
        );
        assert!(
            at_runx
                .open(Side::App, 1, "POST /link/mcp s_2", &sealed)
                .is_none()
        );
        assert!(
            at_runx
                .open(Side::Runx, 1, "POST /link/mcp s_1", &sealed)
                .is_none()
        );
        let mut changed = sealed;
        changed[0] ^= 1;
        assert!(
            at_runx
                .open(Side::App, 1, "POST /link/mcp s_1", &changed)
                .is_none()
        );
        // Another transcript agrees other keys.
        let (app, runx) = (Ephemeral::new()?, Ephemeral::new()?);
        let runx_point = runx.point.clone();
        let at_app = app.agree(&runx_point, "one")?;
        let answer = at_app.seal(Side::Runx, 0, "answer", b"x");
        let other = Ephemeral::new()?.agree(&runx_point, "two")?;
        assert!(other.open(Side::Runx, 0, "answer", &answer).is_none());
        Ok(())
    }

    /// The link key signs what a client checks with its public half, and the
    /// proof is the code's alone.
    #[test]
    fn the_link_key_signs_and_the_proof_is_the_codes() -> Result<(), String> {
        let key = SigningKey::from_pkcs8(&SigningKey::generate()?)?;
        let signed = super::encode(&key.sign(b"words")?);
        assert!(signed_by(&key.public(), b"words", &signed));
        assert!(!signed_by(&key.public(), b"other words", &signed));
        let proof = link_proof("ABC", "h_1", "client_1", "runx", "client");
        assert_eq!(
            proof,
            link_proof("ABC", "h_1", "client_1", "runx", "client")
        );
        assert_ne!(
            proof,
            link_proof("ABD", "h_1", "client_1", "runx", "client")
        );
        assert_ne!(
            proof,
            link_proof("ABC", "h_1", "client_1", "other", "client")
        );
        Ok(())
    }
}
