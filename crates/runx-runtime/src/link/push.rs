//! A push to a linked browser (RFC 8030): its content encrypted to the
//! browser (RFC 8291) and the request signed with the home's own push key
//! (RFC 8292), sent only to a browser's push service, and only while it
//! resolves to the public internet.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};

use crate::http::{
    HttpMethod, ReqwestHttpTransport, RuntimeHttpHeader, RuntimeHttpRequest, RuntimeHttpTransport,
};

/// Who a push service may contact about the pushes a runx sends.
const CONTACT: &str = "https://runx.ai";
/// How long a push service keeps a push for a browser that's away.
const KEPT_SECONDS: &str = "3600";
/// How long a push's signed token is good for.
const TOKEN_SECONDS: u64 = 12 * 60 * 60;
/// The one record a push is, at most this long.
const RECORD_SIZE: u32 = 4096;

/// The push services browsers subscribe through, by host, or by the domain
/// their hosts share.
const PUSH_HOSTS: [&str; 4] = [
    "fcm.googleapis.com",
    "android.googleapis.com",
    "updates.push.services.mozilla.com",
    "web.push.apple.com",
];
const PUSH_DOMAINS: [&str; 2] = [".push.apple.com", ".notify.windows.com"];

/// The home's push key: browsers subscribe with its public half, and each
/// push is signed with it.
pub(crate) struct PushKey {
    pair: EcdsaKeyPair,
    /// The key as the home keeps it (PKCS #8).
    kept: Vec<u8>,
}

impl PushKey {
    pub(crate) fn generate() -> Result<Self, String> {
        let kept =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .map_err(|_| "no randomness for a key".to_owned())?;
        Self::kept(kept.as_ref().to_vec())
    }

    /// The key from the text [`PushKey::text`] wrote.
    pub(crate) fn read(text: &str) -> Result<Self, String> {
        let kept = URL_SAFE_NO_PAD
            .decode(text)
            .map_err(|_| "the home's push key isn't base64url".to_owned())?;
        Self::kept(kept)
    }

    fn kept(kept: Vec<u8>) -> Result<Self, String> {
        let pair = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            &kept,
            &SystemRandom::new(),
        )
        .map_err(|_| "the home's push key isn't a P-256 key".to_owned())?;
        Ok(Self { pair, kept })
    }

    /// The key as text, to keep in the home.
    pub(crate) fn text(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.kept)
    }

    /// Its public half, as a browser subscribes with it: the uncompressed
    /// point, base64url.
    pub(crate) fn public(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.pair.public_key().as_ref())
    }

    /// The `Authorization` a push to `endpoint` carries: a token for its push
    /// service's origin, good for twelve hours from `now`, in seconds, and
    /// the key that signed it.
    fn authorization(&self, endpoint: &str, now: u64) -> Result<String, String> {
        let url = url::Url::parse(endpoint).map_err(|error| error.to_string())?;
        let audience = url.origin().ascii_serialization();
        let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = URL_SAFE_NO_PAD.encode(
            serde_json::json!({"aud": audience, "exp": now + TOKEN_SECONDS, "sub": CONTACT})
                .to_string(),
        );
        let signed = format!("{header}.{claims}");
        let signature = self
            .pair
            .sign(&SystemRandom::new(), signed.as_bytes())
            .map_err(|_| "the push's token couldn't be signed".to_owned())?;
        Ok(format!(
            "vapid t={signed}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.as_ref()),
            self.public()
        ))
    }
}

/// A browser's subscription, as it gave it.
pub(crate) struct Subscription<'a> {
    pub(crate) endpoint: &'a str,
    pub(crate) p256dh: &'a str,
    pub(crate) auth: &'a str,
}

/// What a push to one browser came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pushed {
    Sent,
    /// Its push service no longer knows the browser: it's told no more.
    Gone,
    Failed(String),
}

/// Push `payload` to `to`, signed with `key`, at `now`, in seconds.
pub(crate) fn send(key: &PushKey, to: &Subscription<'_>, payload: &[u8], now: u64) -> Pushed {
    if !is_push_service(to.endpoint) {
        return Pushed::Failed("its endpoint isn't a browser's push service".to_owned());
    }
    let sealed = (|| {
        let browser = URL_SAFE_NO_PAD
            .decode(to.p256dh)
            .map_err(|_| "its key isn't base64url".to_owned())?;
        let auth = URL_SAFE_NO_PAD
            .decode(to.auth)
            .map_err(|_| "its secret isn't base64url".to_owned())?;
        let body = encrypt(&browser, &auth, payload)?;
        Ok::<_, String>((body, key.authorization(to.endpoint, now)?))
    })();
    let (body, authorization) = match sealed {
        Ok(sealed) => sealed,
        Err(why) => return Pushed::Failed(why),
    };
    let request = RuntimeHttpRequest {
        method: HttpMethod::Post,
        url: to.endpoint.to_owned(),
        headers: vec![
            RuntimeHttpHeader::secret("Authorization", authorization),
            RuntimeHttpHeader::new("Content-Encoding", "aes128gcm"),
            RuntimeHttpHeader::new("Content-Type", "application/octet-stream"),
            RuntimeHttpHeader::new("TTL", KEPT_SECONDS),
            RuntimeHttpHeader::new("Urgency", "normal"),
        ],
        body: Some(body.into()),
    };
    // The public transport refuses a host that resolves anywhere but the
    // public internet.
    match ReqwestHttpTransport::new().and_then(|transport| transport.send(request)) {
        Ok(answer) if (200..300).contains(&answer.status) => Pushed::Sent,
        Ok(answer) if matches!(answer.status, 404 | 410) => Pushed::Gone,
        Ok(answer) => Pushed::Failed(format!("the push service answered {}", answer.status)),
        Err(error) => Pushed::Failed(error.to_string()),
    }
}

/// Whether `endpoint` is a push service's: https, on a push service's host,
/// with no credentials or port of its own.
pub(crate) fn is_push_service(endpoint: &str) -> bool {
    let Ok(url) = url::Url::parse(endpoint) else {
        return false;
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return false;
    }
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    PUSH_HOSTS.contains(&host.as_str()) || PUSH_DOMAINS.iter().any(|domain| host.ends_with(domain))
}

/// `plaintext` encrypted to the browser whose key is `browser` and secret
/// `auth`, by a key and salt of its own (RFC 8291 §3.4).
fn encrypt(browser: &[u8], auth: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let random = SystemRandom::new();
    let mut salt = [0_u8; 16];
    random
        .fill(&mut salt)
        .map_err(|_| "no randomness for a push".to_owned())?;
    let sender = EphemeralPrivateKey::generate(&ECDH_P256, &random)
        .map_err(|_| "no randomness for a key".to_owned())?;
    let sender_public = sender
        .compute_public_key()
        .map_err(|_| "no key for a push".to_owned())?;
    agree_ephemeral(
        sender,
        &UnparsedPublicKey::new(&ECDH_P256, browser),
        |shared| {
            seal(
                shared,
                browser,
                sender_public.as_ref(),
                auth,
                plaintext,
                &salt,
            )
        },
    )
    .map_err(|_| "its key isn't a P-256 point".to_owned())?
}

/// `plaintext` sealed with `shared`, the secret the browser's key `browser`
/// and the sender's key `sender` agree, and with `auth` and `salt`: one
/// aes128gcm record with its header (RFC 8188).
fn seal(
    shared: &[u8],
    browser: &[u8],
    sender: &[u8],
    auth: &[u8],
    plaintext: &[u8],
    salt: &[u8; 16],
) -> Result<Vec<u8>, String> {
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(browser);
    key_info.extend_from_slice(sender);
    let ikm = expand(&extract(auth, shared), &key_info, 32);
    let prk = extract(salt, &ikm);
    let cek = expand(&prk, b"Content-Encoding: aes128gcm\0", 16);
    let nonce = expand(&prk, b"Content-Encoding: nonce\0", 12);

    let mut record = plaintext.to_vec();
    // The last record's delimiter, with no padding after it.
    record.push(2);
    let key = ring::aead::LessSafeKey::new(
        ring::aead::UnboundKey::new(&ring::aead::AES_128_GCM, &cek)
            .map_err(|_| "no content key".to_owned())?,
    );
    let nonce =
        ring::aead::Nonce::try_assume_unique_for_key(&nonce).map_err(|_| "no nonce".to_owned())?;
    key.seal_in_place_append_tag(nonce, ring::aead::Aad::empty(), &mut record)
        .map_err(|_| "the push couldn't be sealed".to_owned())?;
    if record.len() + 86 > RECORD_SIZE as usize {
        return Err(format!(
            "a push is at most {RECORD_SIZE} bytes, sealed and with its header"
        ));
    }

    let mut body = Vec::with_capacity(86 + record.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(u8::try_from(sender.len()).map_err(|_| "its key is too long".to_owned())?);
    body.extend_from_slice(sender);
    body.extend_from_slice(&record);
    Ok(body)
}

/// HKDF-Extract with SHA-256 (RFC 5869).
fn extract(salt: &[u8], ikm: &[u8]) -> Vec<u8> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, salt);
    ring::hmac::sign(&key, ikm).as_ref().to_vec()
}

/// HKDF-Expand with SHA-256 to `length` bytes, at most one block's.
fn expand(prk: &[u8], info: &[u8], length: usize) -> Vec<u8> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, prk);
    let mut block = info.to_vec();
    block.push(1);
    ring::hmac::sign(&key, &block).as_ref()[..length].to_vec()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn bytes(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).unwrap()
    }

    /// RFC 8291 Appendix A: the secret the two keys agree, the browser's
    /// secret and the salt give exactly the header and ciphertext it shows.
    #[test]
    fn a_push_is_sealed_as_rfc_8291_seals_its_example() {
        let salt: [u8; 16] = bytes("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let sealed = seal(
            &bytes("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs"),
            &bytes(
                "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
            ),
            &bytes(
                "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
            ),
            &bytes("BTBZMqHH6r4Tts7J_aSIgg"),
            b"When I grow up, I want to be a watermelon",
            &salt,
        )
        .unwrap();
        let header = bytes(
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
        );
        let ciphertext =
            bytes("8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEsbI_0LpXMuGvnzQ");
        assert_eq!(header.len(), 86);
        assert_eq!(&sealed[..86], header.as_slice());
        assert_eq!(&sealed[86..], ciphertext.as_slice());
    }

    /// The browser's key, with the key a push's header names, agrees the
    /// secret the push was sealed with.
    #[test]
    fn a_browser_agrees_the_secret_its_push_was_sealed_with() {
        let random = SystemRandom::new();
        let browser = EphemeralPrivateKey::generate(&ECDH_P256, &random).unwrap();
        let browser_public = browser.compute_public_key().unwrap();
        let auth = [7_u8; 16];
        let pushed = encrypt(browser_public.as_ref(), &auth, b"waiting").unwrap();
        let salt: [u8; 16] = pushed[..16].try_into().unwrap();
        let sender = &pushed[21..86];
        let resealed = agree_ephemeral(
            browser,
            &UnparsedPublicKey::new(&ECDH_P256, sender),
            |shared| {
                seal(
                    shared,
                    browser_public.as_ref(),
                    sender,
                    &auth,
                    b"waiting",
                    &salt,
                )
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(resealed, pushed);
    }

    /// The token a push carries is for its push service's origin, signed by
    /// the key it names, which the push service checks it with.
    #[test]
    fn a_pushs_token_is_signed_for_its_services_origin_by_the_key_it_names() {
        let key = PushKey::generate().unwrap();
        let authorization = key
            .authorization("https://fcm.googleapis.com/fcm/send/abc", 1_000)
            .unwrap();
        let (token, named) = authorization
            .strip_prefix("vapid t=")
            .and_then(|rest| rest.split_once(", k="))
            .unwrap();
        assert_eq!(named, key.public());
        let (signed, signature) = token.rsplit_once('.').unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&bytes(signed.split_once('.').unwrap().1)).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["exp"], 1_000 + TOKEN_SECONDS);
        let verifying = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_FIXED,
            bytes(&key.public()),
        );
        assert!(
            verifying
                .verify(signed.as_bytes(), &bytes(signature))
                .is_ok()
        );
        // The key reads back as it was written.
        assert_eq!(PushKey::read(&key.text()).unwrap().public(), key.public());
    }

    #[test]
    fn a_push_goes_only_to_a_browsers_push_service() {
        assert!(is_push_service("https://fcm.googleapis.com/fcm/send/abc"));
        assert!(is_push_service("https://web.push.apple.com/abc"));
        assert!(is_push_service(
            "https://wns2-par02p.notify.windows.com/w/?token=abc"
        ));
        for not in [
            "http://fcm.googleapis.com/fcm/send/abc",
            "https://fcm.googleapis.com:8443/abc",
            "https://user@fcm.googleapis.com/abc",
            "https://evil.example/fcm.googleapis.com",
            "https://notify.windows.com.evil.example/abc",
            "https://127.0.0.1/abc",
        ] {
            assert!(!is_push_service(not), "{not}");
        }
    }
}
