// SPDX-License-Identifier: Apache-2.0
//! Transaction OIDC scellée (`OPUS-025`, `ADR-27`) : `state`, `nonce`, `code_verifier`,
//! `redirect_uri` et `iat` voyagent chiffrés en AES-256-GCM dans le cookie de liaison `HttpOnly`,
//! au lieu d'un magasin en RAM propre au Pod. La clé est dérivée par HKDF-SHA256 de
//! `session_signing_key_file` (partagée entre réplicas) ou, à défaut, d'un aléa du processus
//! (mono-Pod : même portée qu'avant).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hkdf;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::WebError;

const SEALED_PREFIX: &str = "t1.";
const HKDF_SALT: &[u8] = b"unleash.web.oidc_tx";
const HKDF_INFO: &[u8] = b"unleash-oidc-tx-v1";
const MAX_SEALED_BYTES: usize = 1_024;

/// Contenu chiffré du cookie de liaison (jamais journalisé).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SealedOidcTx {
    pub(crate) v: u8,
    pub(crate) state: String,
    pub(crate) nonce: String,
    pub(crate) code_verifier: String,
    pub(crate) redirect_uri: String,
    pub(crate) iat: i64,
}

/// Clé AEAD dérivée et données associées liées à `issuer` + `client_id`.
pub(crate) struct OidcTxSealer {
    key: LessSafeKey,
    aad: Vec<u8>,
}

impl OidcTxSealer {
    /// `shared_key` : clé `session_signing_key_file` (>= 32 octets) ; `None` : aléa du processus.
    pub(crate) fn new(
        shared_key: Option<&[u8]>,
        issuer: &str,
        client_id: &str,
    ) -> Result<Self, WebError> {
        let mut local = Zeroizing::new([0u8; 32]);
        let ikm: &[u8] = if let Some(key) = shared_key {
            key
        } else {
            getrandom::fill(&mut *local)
                .map_err(|err| WebError::Server(format!("aléa OIDC indisponible : {err}")))?;
            &*local
        };
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, HKDF_SALT).extract(ikm);
        let okm = prk
            .expand(&[HKDF_INFO], &AES_256_GCM)
            .map_err(|_| WebError::Server(String::from("dérivation HKDF OIDC impossible")))?;
        Ok(Self {
            key: LessSafeKey::new(UnboundKey::from(okm)),
            aad: format!("unleash-oidc-tx-v1\0{issuer}\0{client_id}").into_bytes(),
        })
    }

    /// Scelle la transaction : `t1.<nonce b64url>.<chiffré+tag b64url>`.
    pub(crate) fn seal(&self, tx: &SealedOidcTx) -> Result<Zeroizing<String>, WebError> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce)
            .map_err(|err| WebError::Server(format!("aléa OIDC indisponible : {err}")))?;
        let mut buf = Zeroizing::new(
            serde_json::to_vec(tx)
                .map_err(|err| WebError::Server(format!("transaction OIDC : {err}")))?,
        );
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(self.aad.as_slice()),
                &mut *buf,
            )
            .map_err(|_| WebError::Server(String::from("scellement OIDC impossible")))?;
        Ok(Zeroizing::new(format!(
            "{SEALED_PREFIX}{}.{}",
            URL_SAFE_NO_PAD.encode(nonce),
            URL_SAFE_NO_PAD.encode(&*buf)
        )))
    }

    /// Ouvre le cookie ; refuse une version inconnue, un âge `>= ttl_secs` et un `iat` futur
    /// au-delà de `skew_secs`.
    pub(crate) fn open(
        &self,
        raw: &str,
        now_unix: i64,
        ttl_secs: i64,
        skew_secs: i64,
    ) -> Option<SealedOidcTx> {
        if raw.len() > MAX_SEALED_BYTES {
            return None;
        }
        let (nonce_b64, ct_b64) = raw.strip_prefix(SEALED_PREFIX)?.split_once('.')?;
        let nonce =
            Nonce::try_assume_unique_for_key(&URL_SAFE_NO_PAD.decode(nonce_b64).ok()?).ok()?;
        let mut buf = Zeroizing::new(URL_SAFE_NO_PAD.decode(ct_b64).ok()?);
        let plain = self
            .key
            .open_in_place(nonce, Aad::from(self.aad.as_slice()), buf.as_mut_slice())
            .ok()?;
        let tx: SealedOidcTx = serde_json::from_slice(plain).ok()?;
        let age = now_unix.saturating_sub(tx.iat);
        (tx.v == 1 && age >= -skew_secs && age < ttl_secs).then_some(tx)
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    const ISS: &str = "https://sso.example.test/realms/unleash";
    const NOW: i64 = 1_800_000_000;

    fn tx(iat: i64) -> SealedOidcTx {
        SealedOidcTx {
            v: 1,
            state: "S".repeat(43),
            nonce: "N".repeat(43),
            code_verifier: "V".repeat(43),
            redirect_uri: String::from("https://unleash.example.test/api/v1/auth/oidc/callback"),
            iat,
        }
    }

    fn sealer(key: Option<&[u8]>, client_id: &str) -> OidcTxSealer {
        OidcTxSealer::new(key, ISS, client_id).expect("sealer")
    }

    #[test]
    fn opus_025_transaction_sealed_on_pod_a_opens_on_pod_b() {
        let shared = [0x25u8; 32];
        let (pod_a, pod_b) = (
            sealer(Some(&shared), "unleash-web"),
            sealer(Some(&shared), "unleash-web"),
        );
        let cookie = pod_a.seal(&tx(NOW)).expect("seal");
        assert!(cookie.starts_with("t1.") && cookie.len() < MAX_SEALED_BYTES);
        for clear in ["SSSS", "NNNN", "VVVV", "callback"] {
            assert!(
                !cookie.contains(clear),
                "{clear} ne doit pas apparaître en clair"
            );
        }
        let opened = pod_b
            .open(&cookie, NOW + 5, 300, 30)
            .expect("open on pod B");
        assert_eq!(opened.state, "S".repeat(43));
        assert_eq!(opened.code_verifier, "V".repeat(43));
        assert_eq!(opened.nonce, "N".repeat(43));
        assert_eq!(opened.redirect_uri, tx(NOW).redirect_uri);
        assert_ne!(
            cookie.as_str(),
            pod_a.seal(&tx(NOW)).expect("seal 2").as_str(),
            "nonce AEAD aléatoire"
        );
    }

    #[test]
    fn opus_025_open_rejects_foreign_key_other_client_and_tampering() {
        let shared = [0x25u8; 32];
        let pod_a = sealer(Some(&shared), "unleash-web");
        let cookie = pod_a.seal(&tx(NOW)).expect("seal");
        assert!(
            sealer(Some(&[0x52u8; 32]), "unleash-web")
                .open(&cookie, NOW, 300, 30)
                .is_none()
        );
        assert!(
            sealer(Some(&shared), "autre-client")
                .open(&cookie, NOW, 300, 30)
                .is_none()
        );
        let mid = cookie.len() / 2;
        let flipped = if &cookie[mid..=mid] == "A" { "B" } else { "A" };
        let tampered = format!("{}{flipped}{}", &cookie[..mid], &cookie[mid + 1..]);
        assert!(pod_a.open(&tampered, NOW, 300, 30).is_none());
        assert!(
            pod_a
                .open(&cookie[..cookie.len() - 4], NOW, 300, 30)
                .is_none()
        );
        assert!(
            pod_a
                .open(&cookie.replacen("t1.", "t2.", 1), NOW, 300, 30)
                .is_none()
        );
        assert!(
            pod_a
                .open(&"A".repeat(MAX_SEALED_BYTES + 1), NOW, 300, 30)
                .is_none()
        );
        assert!(
            pod_a
                .open("opaque-binding-token-avant-opus-025", NOW, 300, 30)
                .is_none()
        );
        let mut v2 = tx(NOW);
        v2.v = 2;
        assert!(
            pod_a
                .open(&pod_a.seal(&v2).expect("seal v2"), NOW, 300, 30)
                .is_none()
        );
    }

    #[test]
    fn opus_025_open_enforces_ttl_and_inter_pod_clock_skew() {
        let pod = sealer(Some(&[0x25u8; 32]), "unleash-web");
        let at = |iat: i64| {
            pod.open(&pod.seal(&tx(iat)).expect("seal"), NOW, 300, 30)
                .is_some()
        };
        assert!(at(NOW - 299));
        assert!(!at(NOW - 300), "TTL 5 min");
        assert!(at(NOW + 30), "dérive d'horloge tolérée");
        assert!(!at(NOW + 31), "iat trop futur");
    }

    #[test]
    fn opus_025_without_shared_key_scope_stays_per_process() {
        let (pod_a, pod_b) = (sealer(None, "unleash-web"), sealer(None, "unleash-web"));
        let cookie = pod_a.seal(&tx(NOW)).expect("seal");
        assert!(pod_a.open(&cookie, NOW, 300, 30).is_some());
        assert!(pod_b.open(&cookie, NOW, 300, 30).is_none());
    }
}
