// SPDX-License-Identifier: Apache-2.0
//! Verrouillage mémoire du périmètre Workspace métier (`ovpt.workspaces.v1`, Mandat 55).
//!
//! Garantit le principe du moindre privilège côté worker éphémère (`worker-v2` / C12 / Relais C14) :
//! - Résolution et verrouillage au démarrage de `(data_workspace_id, data_workspace_slug,
//!   allow_public_workspace_read)` depuis le bundle C12 et l'environnement AI-Guard
//!   (`AIFM_DATA_WORKSPACE_ID` / `AIGUARD_DATA_WORKSPACE_ID`).
//! - Fail-closed en mode `aifm_workflow` si `data_workspace_id` est absent, nul, invalide ou
//!   divergent entre le bundle C12 et l'environnement AI-Guard.
//! - Défense en profondeur pré-réseau refusant tout override de `workspace_id` vers un autre
//!   workspace (hors lecture seule de `public` si `allow_public_workspace_read == true`).
//! - Contrôle strict d'identité `(tenant_id, data_workspace_id)` à la reprise d'un checkpoint.

use serde::{Deserialize, Serialize};
pub use unleash_model_router::aifm_relay::HEADER_OVPT_WORKSPACE_ID;
use uuid::Uuid;

use crate::error::BootstrapError;

/// Variable d'environnement AIFM C12 portant l'UUID du workspace métier/données.
pub const ENV_AIFM_DATA_WORKSPACE_ID: &str = "AIFM_DATA_WORKSPACE_ID";

/// Variable d'environnement AI-Guard portant l'UUID du workspace métier/données (distinct d'`AIGUARD_WORKSPACE_ID`).
pub const ENV_AIGUARD_DATA_WORKSPACE_ID: &str = "AIGUARD_DATA_WORKSPACE_ID";

/// Variable d'environnement AIFM portant le slug canonique du workspace métier/données.
pub const ENV_AIFM_DATA_WORKSPACE_SLUG: &str = "AIFM_DATA_WORKSPACE_SLUG";

/// Variable d'environnement AI-Guard portant le slug canonique du workspace métier/données.
pub const ENV_AIGUARD_DATA_WORKSPACE_SLUG: &str = "AIGUARD_DATA_WORKSPACE_SLUG";

/// Variable d'environnement AIFM autorisant la lecture seule du workspace `public`.
pub const ENV_AIFM_ALLOW_PUBLIC_WORKSPACE_READ: &str = "AIFM_ALLOW_PUBLIC_WORKSPACE_READ";

/// Variable d'environnement AI-Guard autorisant la lecture seule du workspace `public`.
pub const ENV_AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ: &str = "AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ";

/// Variable d'environnement optionnelle portant l'UUID du workspace `public` du tenant.
pub const ENV_AIFM_PUBLIC_WORKSPACE_ID: &str = "AIFM_PUBLIC_WORKSPACE_ID";

/// Variable d'environnement AI-Guard optionnelle portant l'UUID du workspace `public` du tenant.
pub const ENV_AIGUARD_PUBLIC_WORKSPACE_ID: &str = "AIGUARD_PUBLIC_WORKSPACE_ID";

/// Variable d'environnement indiquant le mode d'exécution du binaire Unleash.
pub const ENV_UNLEASH_MODE: &str = "UNLEASH_MODE";

/// Mode d'exécution worker workflow AIFM C12 (`UNLEASH_MODE=aifm_workflow`).
pub const UNLEASH_MODE_AIFM_WORKFLOW: &str = "aifm_workflow";

/// Slug réservé du workspace commun d'entreprise (`ovpt.workspaces.v1`).
pub const PUBLIC_WORKSPACE_SLUG: &str = "public";

/// Périmètre immuable de workspace métier/données verrouillé en mémoire au démarrage d'un worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataWorkspaceScope {
    /// Identifiant UUID non-nil du workspace métier actif (ex. B = `ws-rh`).
    pub data_workspace_id: Uuid,
    /// Slug canonique ASCII du workspace actif (`^[a-z0-9][a-z0-9-]{0,62}$`).
    pub data_workspace_slug: String,
    /// Indique si la lecture seule du workspace `public` est autorisée par la politique C12.
    pub allow_public_workspace_read: bool,
    /// Identifiant UUID non-nil optionnel du workspace `public` du tenant (lecture seule si autorisé).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_workspace_id: Option<Uuid>,
}

/// Source déclarative brute de périmètre workspace issue d'un bundle C12, d'un manifeste ou d'une config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataWorkspaceSource {
    /// UUID textuel optionnel du workspace métier.
    pub data_workspace_id: Option<String>,
    /// Slug optionnel du workspace métier.
    pub data_workspace_slug: Option<String>,
    /// Drapeau optionnel de lecture seule du workspace `public`.
    pub allow_public_workspace_read: Option<bool>,
    /// UUID textuel optionnel du workspace `public` du tenant.
    pub public_workspace_id: Option<String>,
}

impl DataWorkspaceScope {
    /// Construit et valide un périmètre [`DataWorkspaceScope`] strictement non-nil.
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] si un UUID est nul ou si le slug est invalide.
    pub fn new(
        data_workspace_id: Uuid,
        data_workspace_slug: impl Into<String>,
        allow_public_workspace_read: bool,
        public_workspace_id: Option<Uuid>,
    ) -> Result<Self, BootstrapError> {
        let slug = validate_workspace_slug(&data_workspace_slug.into())?;
        let scope = Self {
            data_workspace_id,
            data_workspace_slug: slug,
            allow_public_workspace_read,
            public_workspace_id,
        };
        scope.validate()?;
        Ok(scope)
    }

    /// Valide les invariants stricts du périmètre (UUID non-nil, slug canonique).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] en cas d'UUID nul ou de slug invalide.
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.data_workspace_id.is_nil() {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from("data_workspace_id ne doit pas être un UUID nul"),
            });
        }
        let _ = validate_workspace_slug(&self.data_workspace_slug)?;
        if let Some(pub_id) = self.public_workspace_id
            && pub_id.is_nil()
        {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from("public_workspace_id ne doit pas être un UUID nul"),
            });
        }
        Ok(())
    }

    /// Représentation UUID canonique minuscule (`xxxxxxxx-xxxx-...`).
    #[must_use]
    pub fn workspace_id_str(&self) -> String {
        self.data_workspace_id.hyphenated().to_string()
    }

    /// Résout et verrouille le périmètre workspace à partir du processus courant (`std::env::var`)
    /// et d'une source C12 optionnelle (bundle / manifeste / configuration).
    ///
    /// # Errors
    /// Refuse fail-closed en mode `UNLEASH_MODE=aifm_workflow` (ou si `require_scope == true`)
    /// lorsque `data_workspace_id` est absent, invalide, nul ou discordant entre le bundle C12
    /// et l'environnement AI-Guard.
    pub fn resolve_from_process_env(
        c12_source: Option<&DataWorkspaceSource>,
        require_scope: bool,
    ) -> Result<Option<Self>, BootstrapError> {
        Self::resolve_with_env(c12_source, require_scope, |name| std::env::var(name).ok())
    }

    /// Variante déterministe injectable (tests sans mutation globale de l'environnement).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] ou [`BootstrapError::IntegrityViolation`]
    /// si le périmètre est absent (en mode `aifm_workflow`), malformé ou incohérent entre sources.
    pub fn resolve_with_env<F>(
        c12_source: Option<&DataWorkspaceSource>,
        require_scope: bool,
        env_get: F,
    ) -> Result<Option<Self>, BootstrapError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let read_trimmed = |name: &str| -> Option<String> {
            env_get(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };

        let is_aifm_workflow_mode =
            read_trimmed(ENV_UNLEASH_MODE).as_deref() == Some(UNLEASH_MODE_AIFM_WORKFLOW);
        let must_lock = require_scope || is_aifm_workflow_mode;

        let Some(locked_id) = resolve_locked_workspace_id(c12_source, must_lock, &read_trimmed)?
        else {
            return Ok(None);
        };

        let env_slug = read_trimmed(ENV_AIFM_DATA_WORKSPACE_SLUG)
            .or_else(|| read_trimmed(ENV_AIGUARD_DATA_WORKSPACE_SLUG))
            .map(|raw| validate_workspace_slug(&raw))
            .transpose()?;
        let bundle_slug = c12_source
            .and_then(|s| s.data_workspace_slug.as_deref())
            .map(validate_workspace_slug)
            .transpose()?;
        if let (Some(b_slug), Some(e_slug)) = (&bundle_slug, &env_slug)
            && b_slug != e_slug
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "divergence data_workspace_slug entre le bundle C12 ('{b_slug}') et l'environnement ('{e_slug}')"
                ),
            });
        }
        let locked_slug = bundle_slug
            .or(env_slug)
            .unwrap_or_else(|| String::from("workspace"));

        let env_allow_public = read_trimmed(ENV_AIFM_ALLOW_PUBLIC_WORKSPACE_READ)
            .or_else(|| read_trimmed(ENV_AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ))
            .map(|raw| parse_strict_bool(&raw, ENV_AIFM_ALLOW_PUBLIC_WORKSPACE_READ))
            .transpose()?;
        let bundle_allow_public = c12_source.and_then(|s| s.allow_public_workspace_read);
        let allow_public = match (bundle_allow_public, env_allow_public) {
            (Some(b), Some(e)) => {
                if b != e {
                    return Err(BootstrapError::IntegrityViolation {
                        reason: format!(
                            "divergence allow_public_workspace_read entre le bundle C12 ({b}) et l'environnement ({e})"
                        ),
                    });
                }
                b
            }
            (Some(v), None) | (None, Some(v)) => v,
            (None, None) => false,
        };

        let env_pub_id = read_trimmed(ENV_AIFM_PUBLIC_WORKSPACE_ID)
            .or_else(|| read_trimmed(ENV_AIGUARD_PUBLIC_WORKSPACE_ID))
            .map(|raw| parse_non_nil_uuid(&raw, ENV_AIFM_PUBLIC_WORKSPACE_ID))
            .transpose()?;
        let bundle_pub_id = c12_source
            .and_then(|s| s.public_workspace_id.as_deref())
            .map(|raw| parse_non_nil_uuid(raw, "bundle.public_workspace_id"))
            .transpose()?;
        if let (Some(b_pub), Some(e_pub)) = (bundle_pub_id, env_pub_id)
            && b_pub != e_pub
        {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from(
                    "divergence public_workspace_id entre le bundle C12 et l'environnement",
                ),
            });
        }

        let scope = Self::new(
            locked_id,
            locked_slug,
            allow_public,
            bundle_pub_id.or(env_pub_id),
        )?;
        Ok(Some(scope))
    }

    /// Garde locale de défense en profondeur exécutée **avant** tout appel réseau (C14, RAG,
    /// lecture/écriture de document AIFM).
    ///
    /// Refuse toute tentative d'un prompt ou outil de forcer un autre `workspace_id` que celui
    /// verrouillé pour ce worker (hors lecture seule sur `public` lorsque
    /// `allow_public_workspace_read == true`).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::ConfigValidation`] si la cible sort du périmètre autorisé.
    pub fn enforce_target_workspace(
        &self,
        requested_workspace_id: Option<Uuid>,
        requested_slug: Option<&str>,
        is_write: bool,
    ) -> Result<Uuid, BootstrapError> {
        let normalized_slug = requested_slug
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        if let Some(req_id) = requested_workspace_id {
            if req_id.is_nil() {
                return Err(BootstrapError::ConfigValidation {
                    reason: String::from(
                        "violation moindre privilège workspace : workspace_id nul refusé",
                    ),
                });
            }
            if req_id == self.data_workspace_id {
                if let Some(ref slug) = normalized_slug
                    && slug != &self.data_workspace_slug
                {
                    return Err(BootstrapError::ConfigValidation {
                        reason: format!(
                            "violation moindre privilège workspace : slug '{slug}' incompatible avec le workspace verrouillé '{}'",
                            self.data_workspace_slug
                        ),
                    });
                }
                return Ok(self.data_workspace_id);
            }

            let is_allowed_public_read = !is_write
                && self.allow_public_workspace_read
                && self.public_workspace_id == Some(req_id)
                && normalized_slug
                    .as_deref()
                    .is_none_or(|s| s == PUBLIC_WORKSPACE_SLUG);
            if is_allowed_public_read {
                return Ok(req_id);
            }

            return Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "violation moindre privilège workspace : accès {} vers '{req_id}' refusé (worker verrouillé sur '{}')",
                    if is_write {
                        "en écriture"
                    } else {
                        "en lecture"
                    },
                    self.data_workspace_id
                ),
            });
        }

        if let Some(ref slug) = normalized_slug {
            if slug == &self.data_workspace_slug {
                return Ok(self.data_workspace_id);
            }
            if slug == PUBLIC_WORKSPACE_SLUG {
                if !is_write && self.allow_public_workspace_read {
                    return Ok(self.public_workspace_id.unwrap_or(self.data_workspace_id));
                }
                return Err(BootstrapError::ConfigValidation {
                    reason: format!(
                        "violation moindre privilège workspace : accès {} au workspace 'public' interdit (allow_public_workspace_read={})",
                        if is_write {
                            "en écriture"
                        } else {
                            "en lecture"
                        },
                        self.allow_public_workspace_read
                    ),
                });
            }
            return Err(BootstrapError::ConfigValidation {
                reason: format!(
                    "violation moindre privilège workspace : accès au workspace '{slug}' refusé (worker verrouillé sur '{}')",
                    self.data_workspace_slug
                ),
            });
        }

        Ok(self.data_workspace_id)
    }

    /// Vérifie à la reprise d'un checkpoint que l'identité `(tenant_id, data_workspace_id)`
    /// concorde exactement avec le worker courant (zéro reprise croisée entre workspaces).
    ///
    /// # Errors
    /// Retourne [`BootstrapError::IntegrityViolation`] si le `tenant_id` ou `data_workspace_id`
    /// du checkpoint manque ou diverge.
    pub fn verify_checkpoint_identity(
        &self,
        expected_tenant_id: Option<Uuid>,
        checkpoint_tenant_id: Option<&str>,
        checkpoint_workspace_id: Option<&str>,
    ) -> Result<(), BootstrapError> {
        if let Some(expected_tenant) = expected_tenant_id {
            let Some(raw_ckpt_tenant) = checkpoint_tenant_id else {
                return Err(BootstrapError::IntegrityViolation {
                    reason: String::from(
                        "reprise checkpoint refusée : tenant_id absent du checkpoint",
                    ),
                });
            };
            let ckpt_tenant = parse_non_nil_uuid(raw_ckpt_tenant, "checkpoint.tenant_id")?;
            if ckpt_tenant != expected_tenant {
                return Err(BootstrapError::IntegrityViolation {
                    reason: format!(
                        "reprise checkpoint croisée interdite : tenant_id checkpoint ({ckpt_tenant}) != worker ({expected_tenant})"
                    ),
                });
            }
        }

        let Some(raw_ckpt_ws) = checkpoint_workspace_id else {
            return Err(BootstrapError::IntegrityViolation {
                reason: String::from(
                    "reprise checkpoint refusée : data_workspace_id absent du checkpoint alors que le worker est confiné",
                ),
            });
        };
        let ckpt_ws = parse_non_nil_uuid(raw_ckpt_ws, "checkpoint.data_workspace_id")?;
        if ckpt_ws != self.data_workspace_id {
            return Err(BootstrapError::IntegrityViolation {
                reason: format!(
                    "reprise checkpoint croisée interdite : data_workspace_id checkpoint ({ckpt_ws}) != worker ({})",
                    self.data_workspace_id
                ),
            });
        }
        Ok(())
    }
}

fn resolve_locked_workspace_id<F>(
    c12_source: Option<&DataWorkspaceSource>,
    must_lock: bool,
    read_trimmed: &F,
) -> Result<Option<Uuid>, BootstrapError>
where
    F: Fn(&str) -> Option<String>,
{
    let env_aifm_id = read_trimmed(ENV_AIFM_DATA_WORKSPACE_ID)
        .map(|raw| parse_non_nil_uuid(&raw, ENV_AIFM_DATA_WORKSPACE_ID))
        .transpose()?;
    let env_aiguard_id = read_trimmed(ENV_AIGUARD_DATA_WORKSPACE_ID)
        .map(|raw| parse_non_nil_uuid(&raw, ENV_AIGUARD_DATA_WORKSPACE_ID))
        .transpose()?;

    if let (Some(aifm_id), Some(guard_id)) = (env_aifm_id, env_aiguard_id)
        && aifm_id != guard_id
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "incohérence workspace entre {ENV_AIFM_DATA_WORKSPACE_ID} ({aifm_id}) et {ENV_AIGUARD_DATA_WORKSPACE_ID} ({guard_id})"
            ),
        });
    }
    let env_id = env_aifm_id.or(env_aiguard_id);

    let bundle_id = c12_source
        .and_then(|s| s.data_workspace_id.as_deref())
        .map(|raw| parse_non_nil_uuid(raw, "bundle.data_workspace_id"))
        .transpose()?;

    if let (Some(b_id), Some(e_id)) = (bundle_id, env_id)
        && b_id != e_id
    {
        return Err(BootstrapError::IntegrityViolation {
            reason: format!(
                "divergence data_workspace_id entre le bundle C12 ({b_id}) et l'environnement AI-Guard ({e_id})"
            ),
        });
    }

    let Some(locked_id) = bundle_id.or(env_id) else {
        if must_lock {
            return Err(BootstrapError::ConfigValidation {
                reason: String::from(
                    "mode aifm_workflow fail-closed : data_workspace_id obligatoire absent du bundle C12 et de l'environnement (AIFM_DATA_WORKSPACE_ID / AIGUARD_DATA_WORKSPACE_ID)",
                ),
            });
        }
        return Ok(None);
    };
    Ok(Some(locked_id))
}

/// Valide un slug de workspace canonique ASCII (`^[a-z0-9][a-z0-9-]{0,62}$`, `ovpt.workspaces.v1`).
///
/// # Errors
/// Retourne [`BootstrapError::ConfigValidation`] si le slug est vide, trop long ou hors grammaire.
pub fn validate_workspace_slug(raw: &str) -> Result<String, BootstrapError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 63 {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("data_workspace_slug invalide (longueur {})", trimmed.len()),
        });
    }
    let mut bytes = trimmed.bytes();
    let Some(first) = bytes.next() else {
        return Err(BootstrapError::ConfigValidation {
            reason: String::from("data_workspace_slug vide"),
        });
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit())
        || !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(BootstrapError::ConfigValidation {
            reason: format!(
                "data_workspace_slug '{trimmed}' hors grammaire ^[a-z0-9][a-z0-9-]{{0,62}}$"
            ),
        });
    }
    Ok(trimmed.to_owned())
}

fn parse_non_nil_uuid(raw: &str, field: &str) -> Result<Uuid, BootstrapError> {
    let trimmed = raw.trim();
    let parsed = Uuid::parse_str(trimmed).map_err(|_| BootstrapError::ConfigValidation {
        reason: format!("{field} n'est pas un UUID valide"),
    })?;
    if parsed.is_nil() {
        return Err(BootstrapError::ConfigValidation {
            reason: format!("{field} ne doit pas être un UUID nul"),
        });
    }
    Ok(parsed)
}

fn parse_strict_bool(raw: &str, field: &str) -> Result<bool, BootstrapError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Ok(true),
        "0" | "false" | "no" => Ok(false),
        other => Err(BootstrapError::ConfigValidation {
            reason: format!("{field} booléen invalide : '{other}'"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn ws_b() -> Uuid {
        Uuid::from_u128(0xbbbb_bbbb_bbbb_4bbb_8bbb_bbbb_bbbb_bbbb)
    }

    fn ws_c() -> Uuid {
        Uuid::from_u128(0xcccc_cccc_cccc_4ccc_8ccc_cccc_cccc_cccc)
    }

    fn ws_d() -> Uuid {
        Uuid::from_u128(0xdddd_dddd_dddd_4ddd_8ddd_dddd_dddd_dddd)
    }

    fn ws_pub() -> Uuid {
        Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111)
    }

    #[test]
    fn aifm_workflow_mode_fails_closed_when_workspace_missing_or_divergent() {
        let mut env = BTreeMap::new();
        env.insert(ENV_UNLEASH_MODE, "aifm_workflow");

        // Absent -> fail-closed
        let err = DataWorkspaceScope::resolve_with_env(None, false, |k| {
            env.get(k).map(|v| (*v).to_owned())
        })
        .expect_err("missing workspace in aifm_workflow must fail closed");
        assert!(matches!(err, BootstrapError::ConfigValidation { .. }));

        // Bundle B vs AI-Guard env D -> fail-closed
        let b_str = ws_b().hyphenated().to_string();
        let d_str = ws_d().hyphenated().to_string();
        env.insert(ENV_AIGUARD_DATA_WORKSPACE_ID, d_str.as_str());
        let bundle = DataWorkspaceSource {
            data_workspace_id: Some(b_str.clone()),
            data_workspace_slug: Some(String::from("ws-rh")),
            allow_public_workspace_read: Some(true),
            public_workspace_id: Some(ws_pub().hyphenated().to_string()),
        };
        let err = DataWorkspaceScope::resolve_with_env(Some(&bundle), true, |k| {
            env.get(k).map(|v| (*v).to_owned())
        })
        .expect_err("bundle/env divergence must fail closed");
        assert!(matches!(err, BootstrapError::IntegrityViolation { .. }));

        // Aligned B == B -> locked cleanly
        env.insert(ENV_AIGUARD_DATA_WORKSPACE_ID, b_str.as_str());
        let locked = DataWorkspaceScope::resolve_with_env(Some(&bundle), true, |k| {
            env.get(k).map(|v| (*v).to_owned())
        })
        .expect("aligned scope")
        .expect("some scope");
        assert_eq!(locked.data_workspace_id, ws_b());
        assert_eq!(locked.data_workspace_slug, "ws-rh");
        assert!(locked.allow_public_workspace_read);
        assert_eq!(locked.public_workspace_id, Some(ws_pub()));
    }

    #[test]
    fn least_privilege_blocks_cross_workspace_override_and_public_writes() {
        let scope = DataWorkspaceScope::new(ws_b(), "ws-rh", true, Some(ws_pub())).expect("scope");

        assert_eq!(
            scope
                .enforce_target_workspace(None, None, false)
                .expect("default workspace"),
            ws_b()
        );
        assert_eq!(
            scope
                .enforce_target_workspace(Some(ws_b()), Some("ws-rh"), true)
                .expect("own workspace write"),
            ws_b()
        );
        // Public read allowed when allow_public_workspace_read == true
        assert_eq!(
            scope
                .enforce_target_workspace(Some(ws_pub()), Some("public"), false)
                .expect("public read by id"),
            ws_pub()
        );
        assert_eq!(
            scope
                .enforce_target_workspace(None, Some("public"), false)
                .expect("public read by slug"),
            ws_pub()
        );
        // Public write ALWAYS denied from B
        assert!(
            scope
                .enforce_target_workspace(Some(ws_pub()), Some("public"), true)
                .is_err()
        );
        // D and C ALWAYS denied (read or write) even for same user W
        assert!(
            scope
                .enforce_target_workspace(Some(ws_d()), None, false)
                .is_err()
        );
        assert!(
            scope
                .enforce_target_workspace(Some(ws_c()), None, false)
                .is_err()
        );
        assert!(
            scope
                .enforce_target_workspace(None, Some("ws-rd"), false)
                .is_err()
        );
    }

    #[test]
    fn checkpoint_resume_blocks_cross_workspace_and_cross_tenant() {
        let tenant_a = Uuid::from_u128(0xaaaa_aaaa_aaaa_4aaa_8aaa_aaaa_aaaa_aaaa);
        let tenant_b = Uuid::from_u128(0x9999_9999_9999_4999_8999_9999_9999_9999);
        let worker_d = DataWorkspaceScope::new(ws_d(), "ws-rd", false, None).expect("scope d");

        // Checkpoint belonging to B cannot be resumed by worker on D
        assert!(
            worker_d
                .verify_checkpoint_identity(
                    Some(tenant_a),
                    Some(&tenant_a.hyphenated().to_string()),
                    Some(&ws_b().hyphenated().to_string()),
                )
                .is_err()
        );
        // Checkpoint belonging to different tenant cannot be resumed
        assert!(
            worker_d
                .verify_checkpoint_identity(
                    Some(tenant_a),
                    Some(&tenant_b.hyphenated().to_string()),
                    Some(&ws_d().hyphenated().to_string()),
                )
                .is_err()
        );
        // Exact match (tenant_a, ws_d) passes
        assert!(
            worker_d
                .verify_checkpoint_identity(
                    Some(tenant_a),
                    Some(&tenant_a.hyphenated().to_string()),
                    Some(&ws_d().hyphenated().to_string()),
                )
                .is_ok()
        );
    }
}
