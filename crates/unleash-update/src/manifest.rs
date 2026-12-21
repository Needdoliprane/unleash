// SPDX-License-Identifier: Apache-2.0
//! Modèle fermé et canonicalisation RFC 8785 des manifestes de release (`Q-16`).

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::{Deserialize, Serialize};

use crate::error::UpdateError;

const fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

const fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Analyse un tag `CalVer` OVPT strict `vYY.MM.DD.FIX[-pre]` (avec validation du calendrier
/// grégorien, ex. `v26.12.20.0`, `v28.02.29.2-rc.1`, rejet de `v26.02.29.0` et `v1.2.3`)
/// et retourne sa projection `SemVer` strictement monotone `YY.(MM*100+DD).FIX[-pre]`.
///
/// # Errors
/// Retourne [`UpdateError::InvalidManifest`] si le tag n'est pas un `CalVer` OVPT valide.
pub fn parse_calver_tag(raw: &str) -> Result<semver::Version, UpdateError> {
    let trimmed = raw.trim();
    if trimmed != raw || trimmed.is_empty() {
        return Err(UpdateError::InvalidManifest(format!(
            "tag CalVer invalide '{raw}' : espaces ou chaîne vide interdits"
        )));
    }
    let Some(without_v) = trimmed.strip_prefix('v') else {
        return Err(UpdateError::InvalidManifest(format!(
            "tag CalVer '{raw}' doit commencer par 'v' (attendu vYY.MM.DD.FIX)"
        )));
    };
    parse_calver_core(without_v, raw)
}

fn parse_calver_core(without_v: &str, original: &str) -> Result<semver::Version, UpdateError> {
    let (core, pre_opt) = match without_v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_v, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let [yy_s, mm_s, dd_s, fix_s] = parts.as_slice() else {
        return Err(UpdateError::InvalidManifest(format!(
            "tag CalVer '{original}' invalide : exactement 4 composantes YY.MM.DD.FIX requises"
        )));
    };
    if yy_s.len() != 2
        || mm_s.len() != 2
        || dd_s.len() != 2
        || fix_s.is_empty()
        || !yy_s.bytes().all(|b| b.is_ascii_digit())
        || !mm_s.bytes().all(|b| b.is_ascii_digit())
        || !dd_s.bytes().all(|b| b.is_ascii_digit())
        || !fix_s.bytes().all(|b| b.is_ascii_digit())
        || (fix_s.len() > 1 && fix_s.starts_with('0'))
    {
        return Err(UpdateError::InvalidManifest(format!(
            "tag CalVer '{original}' invalide : format attendu vYY.MM.DD.FIX"
        )));
    }
    let yy: u32 = yy_s
        .parse()
        .map_err(|_| UpdateError::InvalidManifest(format!("année CalVer invalide '{original}'")))?;
    let mm: u32 = mm_s
        .parse()
        .map_err(|_| UpdateError::InvalidManifest(format!("mois CalVer invalide '{original}'")))?;
    let dd: u32 = dd_s
        .parse()
        .map_err(|_| UpdateError::InvalidManifest(format!("jour CalVer invalide '{original}'")))?;
    let fix: u32 = fix_s.parse().map_err(|_| {
        UpdateError::InvalidManifest(format!("correctif CalVer invalide '{original}'"))
    })?;
    if fix > 999 {
        return Err(UpdateError::InvalidManifest(format!(
            "tag CalVer '{original}' hors borne : FIX ({fix}) > 999"
        )));
    }
    let year = 2000 + yy;
    let max_day = days_in_month(year, mm);
    if max_day == 0 || dd == 0 || dd > max_day {
        return Err(UpdateError::InvalidManifest(format!(
            "date grégorienne invalide dans le tag CalVer '{original}' ({year:04}-{mm:02}-{dd:02})"
        )));
    }
    let mmdd = mm * 100 + dd;
    let normalized = match pre_opt {
        Some(pre) => {
            if pre.is_empty() || pre.to_ascii_lowercase().contains("latest") {
                return Err(UpdateError::InvalidManifest(format!(
                    "pré-release CalVer invalide dans '{original}'"
                )));
            }
            format!("{yy}.{mmdd}.{fix}-{pre}")
        }
        None => format!("{yy}.{mmdd}.{fix}"),
    };
    semver::Version::parse(&normalized).map_err(|err| {
        UpdateError::InvalidManifest(format!(
            "pré-release CalVer invalide dans '{original}' : {err}"
        ))
    })
}

/// Analyse une version de release OVPT : accepte soit un tag `CalVer` `vYY.MM.DD.FIX[-pre]`
/// (normalisé en `YY.(MM*100+DD).FIX[-pre]`), soit une version `SemVer` historique (`1.0.0`, `v1.0.0`).
///
/// # Errors
/// Retourne [`UpdateError::InvalidManifest`] si la version est invalide (ex. `v26.02.29.0`).
pub fn parse_release_version(raw: &str) -> Result<semver::Version, UpdateError> {
    let trimmed = raw.trim();
    if trimmed != raw || trimmed.is_empty() {
        return Err(UpdateError::InvalidManifest(format!(
            "version invalide '{raw}'"
        )));
    }
    let core_part = trimmed
        .strip_prefix('v')
        .unwrap_or(trimmed)
        .split_once('-')
        .map_or_else(|| trimmed.strip_prefix('v').unwrap_or(trimmed), |(c, _)| c);
    if core_part.split('.').count() == 4 {
        let without_v = trimmed.strip_prefix('v').unwrap_or(trimmed);
        return parse_calver_core(without_v, raw);
    }
    let semver_str = trimmed.strip_prefix('v').unwrap_or(trimmed);
    semver::Version::parse(semver_str).map_err(|err| {
        UpdateError::InvalidManifest(format!(
            "version '{raw}' invalide (attendu CalVer vYY.MM.DD.FIX ou SemVer) : {err}"
        ))
    })
}

/// Version courante du schéma de manifeste de release.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Préfixe de séparation de domaine appliqué aux octets canoniques signés par Ed25519.
pub const RELEASE_MANIFEST_SIGNATURE_DOMAIN: &[u8] = b"ovpt.unleash.release_manifest.v1\0";

const MAX_PLATFORM_LEN: usize = 128;

/// Canal de distribution autorisé pour une mise à jour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseChannel {
    /// Canal stable (aucune pré-release admise).
    Stable,
    /// Canal bêta.
    Beta,
}

impl fmt::Display for ReleaseChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stable => f.write_str("stable"),
            Self::Beta => f.write_str("beta"),
        }
    }
}

/// Manifeste strict d'un artefact de release signé.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    /// Version de schéma du manifeste (actuellement `1`).
    pub schema_version: u32,
    /// Version sémantique de la release candidate.
    pub version: semver::Version,
    /// Canal de publication (`stable` ou `beta`).
    pub channel: ReleaseChannel,
    /// Cible plateforme (ex. `aarch64-apple-darwin`).
    pub platform: String,
    /// URL HTTPS de l'artefact à télécharger.
    pub asset_url: String,
    /// Empreinte SHA-256 hexadécimale en minuscules (64 caractères).
    pub sha256: String,
    /// Taille exacte attendue de l'artefact en octets.
    pub size_bytes: u64,
    /// Version minimale compatible requise pour appliquer cette mise à jour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_compatible_version: Option<semver::Version>,
}

pub(crate) fn parse_sha256_hex(raw: &str) -> Result<[u8; 32], UpdateError> {
    if raw.len() != 64 || !raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(UpdateError::InvalidManifest(String::from(
            "sha256 doit contenir exactement 64 chiffres hexadécimaux en minuscules",
        )));
    }
    let decoded = hex::decode(raw)
        .map_err(|e| UpdateError::InvalidManifest(format!("sha256 hex invalide : {e}")))?;
    decoded
        .try_into()
        .map_err(|_| UpdateError::InvalidManifest(String::from("longueur sha256 invalide")))
}

pub(crate) fn validate_key_id(key_id: &str) -> bool {
    !key_id.is_empty() && key_id.trim() == key_id
}

pub(crate) fn parse_and_validate_base_url(raw_url: &str) -> Result<url::Url, UpdateError> {
    if raw_url.trim() != raw_url || raw_url.bytes().any(|b| b.is_ascii_control()) {
        return Err(UpdateError::InsecureUrlRejected(String::from(
            "espaces en bordure ou caractères de contrôle interdits dans l'URL",
        )));
    }
    let parsed = url::Url::parse(raw_url)
        .map_err(|e| UpdateError::InvalidManifest(format!("asset_url invalide : {e}")))?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err(UpdateError::InsecureUrlRejected(raw_url.to_owned()));
    }
    let authority_has_at = raw_url
        .split_once(':')
        .map(|(_, rest)| rest.trim_start_matches(['/', '\\']))
        .and_then(|rest| rest.split(['/', '?', '#', '\\']).next())
        .is_some_and(|authority| authority.contains('@'));
    if authority_has_at || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(UpdateError::InsecureUrlRejected(String::from(
            "identifiants ou '@' interdits dans l'autorité de l'URL",
        )));
    }
    if parsed.fragment().is_some() || raw_url.contains('#') {
        return Err(UpdateError::InsecureUrlRejected(String::from(
            "fragment '#' interdit dans l'URL",
        )));
    }
    if parsed.host().is_none() || parsed.host_str().is_none_or(str::is_empty) {
        return Err(UpdateError::InvalidManifest(String::from(
            "asset_url doit inclure un hôte valide",
        )));
    }
    Ok(parsed)
}

impl ReleaseManifest {
    /// Désérialise un manifeste JSON en rejetant tout champ inconnu.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] si le JSON est invalide ou incomplet.
    pub fn parse_strict_json(raw: &str) -> Result<Self, UpdateError> {
        let manifest: Self =
            serde_json::from_str(raw).map_err(|e| UpdateError::InvalidManifest(e.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Valide les invariants structurels du manifeste.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] si un champ viole le contrat.
    pub fn validate(&self) -> Result<(), UpdateError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(UpdateError::InvalidManifest(format!(
                "schema_version non supportée : {}",
                self.schema_version
            )));
        }
        if self.platform.trim().is_empty() || self.platform.len() > MAX_PLATFORM_LEN {
            return Err(UpdateError::InvalidManifest(String::from(
                "plateforme vide ou trop longue",
            )));
        }
        if self.size_bytes == 0 {
            return Err(UpdateError::InvalidManifest(String::from(
                "size_bytes doit être strictement positif",
            )));
        }
        let _ = self.expected_sha256_bytes()?;
        let _ = parse_and_validate_base_url(&self.asset_url)?;
        Ok(())
    }

    /// Sérialise le manifeste au format JSON canonique RFC 8785 après validation.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] ou [`UpdateError::CanonicalizationFailed`].
    pub fn canonical_json_bytes(&self) -> Result<Vec<u8>, UpdateError> {
        self.validate()?;
        serde_jcs::to_vec(self).map_err(|e| UpdateError::CanonicalizationFailed(e.to_string()))
    }

    /// Construit la charge exacte signée/vérifiée par Ed25519 :
    /// [`RELEASE_MANIFEST_SIGNATURE_DOMAIN`] suivi de [`Self::canonical_json_bytes`].
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] ou [`UpdateError::CanonicalizationFailed`].
    pub fn signed_payload_bytes(&self) -> Result<Vec<u8>, UpdateError> {
        let canonical = self.canonical_json_bytes()?;
        let mut payload = Vec::with_capacity(
            RELEASE_MANIFEST_SIGNATURE_DOMAIN
                .len()
                .saturating_add(canonical.len()),
        );
        payload.extend_from_slice(RELEASE_MANIFEST_SIGNATURE_DOMAIN);
        payload.extend_from_slice(&canonical);
        Ok(payload)
    }

    /// Décode le champ `sha256` en 32 octets bruts.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] si l'empreinte n'est pas un hexadécimal valide.
    pub fn expected_sha256_bytes(&self) -> Result<[u8; 32], UpdateError> {
        parse_sha256_hex(&self.sha256)
    }
}

/// Signature Ed25519 détachée couvrant la représentation canonique RFC 8785 du manifeste.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetachedSignature {
    /// Identifiant de clé permettant la rotation multi-clés.
    pub key_id: String,
    /// Signature Ed25519 encodée en base64 standard (64 octets décodés).
    pub signature_base64: String,
}

/// Enveloppe associant un manifeste de release et sa signature détachée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedReleaseManifest {
    /// Charge du manifeste de release.
    pub manifest: ReleaseManifest,
    /// Signature Ed25519 détachée.
    pub signature: DetachedSignature,
}

impl SignedReleaseManifest {
    /// Désérialise une enveloppe signée JSON en rejetant tout champ inconnu.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidManifest`] si le JSON est invalide ou contient des champs inconnus.
    pub fn parse_strict_json(raw: &str) -> Result<Self, UpdateError> {
        let signed: Self =
            serde_json::from_str(raw).map_err(|e| UpdateError::InvalidManifest(e.to_string()))?;
        signed.manifest.validate()?;
        if !validate_key_id(&signed.signature.key_id) {
            return Err(UpdateError::InvalidManifest(String::from(
                "signature.key_id vide ou entouré d'espaces",
            )));
        }
        Ok(signed)
    }
}

/// Clé publique Ed25519 de confiance, identifiée pour la rotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPublicKey {
    key_id: String,
    ed25519_bytes: [u8; 32],
}

impl TrustedPublicKey {
    /// Construit une clé publique de confiance à partir de ses 32 octets bruts.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidPublicKey`] si `key_id` est vide ou entouré d'espaces.
    pub fn from_bytes(
        key_id: impl Into<String>,
        ed25519_bytes: [u8; 32],
    ) -> Result<Self, UpdateError> {
        let key_id = key_id.into();
        if !validate_key_id(&key_id) {
            return Err(UpdateError::InvalidPublicKey(String::from(
                "key_id vide ou entouré d'espaces",
            )));
        }
        Ok(Self {
            key_id,
            ed25519_bytes,
        })
    }

    /// Construit une clé publique de confiance à partir d'une chaîne base64 standard de 32 octets.
    ///
    /// # Errors
    /// Retourne [`UpdateError::InvalidPublicKey`] si l'identifiant, le base64 ou la longueur est invalide.
    pub fn from_base64(key_id: impl Into<String>, encoded: &str) -> Result<Self, UpdateError> {
        let raw = BASE64_STANDARD
            .decode(encoded.trim())
            .map_err(|e| UpdateError::InvalidPublicKey(format!("base64 invalide : {e}")))?;
        let ed25519_bytes: [u8; 32] = raw.try_into().map_err(|_| {
            UpdateError::InvalidPublicKey(String::from(
                "une clé publique Ed25519 doit mesurer exactement 32 octets",
            ))
        })?;
        Self::from_bytes(key_id, ed25519_bytes)
    }

    /// Retourne l'identifiant de la clé.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Retourne les 32 octets bruts de la clé publique Ed25519.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.ed25519_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_uppercase_sha256_and_zero_size() {
        let m = ReleaseManifest {
            schema_version: 1,
            version: semver::Version::new(0, 2, 0),
            channel: ReleaseChannel::Stable,
            platform: String::from("aarch64-apple-darwin"),
            asset_url: String::from("https://releases.ovpt.example/app.tar.gz"),
            sha256: "A".repeat(64),
            size_bytes: 10,
            min_compatible_version: None,
        };
        assert!(matches!(m.validate(), Err(UpdateError::InvalidManifest(_))));

        let m_zero = ReleaseManifest {
            sha256: "a".repeat(64),
            size_bytes: 0,
            ..m
        };
        assert!(matches!(
            m_zero.validate(),
            Err(UpdateError::InvalidManifest(_))
        ));
    }

    #[test]
    fn trusted_public_key_validates_base64_and_length() {
        let encoded = BASE64_STANDARD.encode([7_u8; 32]);
        let key = TrustedPublicKey::from_base64("k1", &encoded).expect("valid key");
        assert_eq!(key.key_id(), "k1");
        assert_eq!(key.as_bytes(), &[7_u8; 32]);

        let short = BASE64_STANDARD.encode([7_u8; 16]);
        assert!(matches!(
            TrustedPublicKey::from_base64("k1", &short),
            Err(UpdateError::InvalidPublicKey(_))
        ));
    }

    #[test]
    fn calver_tag_parsing_validates_gregorian_calendar_and_strict_monotonicity() {
        let v_ok = parse_calver_tag("v26.12.20.0").expect("v26.12.20.0 accepted");
        assert_eq!(v_ok.to_string(), "26.1220.0");

        let v_leap_rc = parse_calver_tag("v28.02.29.2-rc.1").expect("leap year 2028 accepted");
        assert_eq!(v_leap_rc.to_string(), "28.229.2-rc.1");

        assert!(
            parse_calver_tag("v26.02.29.0").is_err(),
            "non-leap date v26.02.29.0 must be rejected"
        );
        assert!(
            parse_calver_tag("v1.2.3").is_err(),
            "legacy SemVer v1.2.3 must be rejected in strict CalVer mode"
        );
        assert!(
            parse_release_version("v26.02.29.0").is_err(),
            "parse_release_version must also reject invalid Gregorian date"
        );

        let ordered = [
            parse_release_version("1.0.0").expect("legacy 1.0.0"),
            parse_calver_tag("v26.12.20.0-rc.0").expect("rc.0"),
            parse_calver_tag("v26.12.20.0-rc.1").expect("rc.1"),
            parse_calver_tag("v26.12.20.0").expect("stable 0"),
            parse_calver_tag("v26.12.20.1-rc.0").expect("fix 1 rc.0"),
            parse_calver_tag("v26.12.20.1").expect("fix 1"),
            parse_calver_tag("v26.12.21.0").expect("next day"),
            parse_calver_tag("v27.01.01.0").expect("next year"),
            parse_calver_tag("v28.02.29.2-rc.1").expect("leap rc.1"),
            parse_calver_tag("v28.02.29.2").expect("leap stable"),
        ];
        for pair in ordered.windows(2) {
            if let [earlier, later] = pair {
                assert!(earlier < later, "expected {earlier} < {later}");
            }
        }
    }
}
