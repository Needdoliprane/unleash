// SPDX-License-Identifier: Apache-2.0
//! Authentification des pairs Unix (`LOCAL_PEERCRED` / `SO_PEERCRED`), résolution serveur
//! d'`actor_ref`, rejet d'usurpation et matrice de capacités (`REQ-CORE-004`).

use std::collections::HashSet;
use std::sync::Arc;

use unleash_domain::{ActorId, ProjectId};
use unleash_platform::{PeerCredentials, effective_uid, verify_peer_uid};
use unleash_protocol::{
    AdminProof, ClientKind, CommandEnvelope, ErrorCode, HelloRequest, IpcError, QueryEnvelope,
    ReasonCode, RetryClass, SubscribeEventsRequest,
};

/// Capacité atomique vérifiée côté daemon pour chaque opération IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// Capacité octroyée après vérification de la preuve de cette incarnation.
    Administer,
    /// Lecture de diagnostic public (`GetDaemonStatus`).
    QueryDaemonDiagnostic,
    /// Lecture de projections et reçus (`GetStateSnapshot`, `GetCommandReceipt`, `SubscribeEvents`).
    QueryState,
    /// Création et gestion de projets (`CreateProject`).
    ManageProjects,
    /// Création et pilotage de missions et affectation de tâches.
    ManageMissions,
    /// Arrêt contrôlé du daemon (`StopDaemon`).
    StopDaemon,
    /// Opérations réservées aux workers authentifiés (`RecordClaim`, `RecordObservation`, `RecordJudgment`).
    WorkerReport,
}

/// Session client authentifiée côté serveur à l'issue du handshake `Hello`.
#[derive(Debug, Clone)]
pub struct AuthenticatedSession {
    /// Identifiants noyau extraits du socket Unix.
    pub peer_creds: PeerCredentials,
    /// Nature déclarée du client.
    pub client_kind: ClientKind,
    /// Référence d'acteur résolue côté serveur (jamais contrôlée par le client).
    pub actor_ref: String,
    /// Identifiant d'acteur utilisé comme clé d'idempotence en base.
    pub actor_id: ActorId,
    /// Capacités accordées pour cette session.
    pub capabilities: HashSet<Capability>,
    /// Restriction optionnelle aux projets autorisés (`None` = tous projets de l'utilisateur).
    pub allowed_projects: Option<HashSet<ProjectId>>,
}

/// Port d'authentification des pairs et d'attribution de capacités lors du `Hello`.
pub trait AuthVerifierPort: Send + Sync {
    /// Valide les credentials noyau et la requête `HelloRequest` et construit la session.
    ///
    /// # Errors
    /// Retourne [`IpcError`] (`AuthenticationFailed` ou `CapabilityDenied`) en cas de rejet.
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError>;
}

/// Vérificateur par défaut vérifiant l'UID effectif local et les capacités selon `ClientKind`.
#[derive(Debug, Default, Clone, Copy)]
pub struct PeerUidAuthVerifier;

/// Enveloppe serveur : retire les droits privés sans preuve du daemon courant.
pub(crate) struct AdministrativeAuthVerifier {
    pub(crate) inner: Arc<dyn AuthVerifierPort>,
    pub(crate) expected: AdminProof,
}

const CAPABILITY_OPERATOR_ACTOR_PREFIX: &str = "unleash.operator:";
const MAX_ATTESTED_OPERATOR_LEN: usize = 108;

fn is_valid_attested_operator_actor(actor: &str) -> bool {
    if actor.is_empty()
        || actor.len() > MAX_ATTESTED_OPERATOR_LEN
        || actor.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let Some(suffix) = actor
        .strip_prefix("oidc:")
        .or_else(|| actor.strip_prefix("password:"))
        .or_else(|| actor.strip_prefix("otp:"))
        .or_else(|| actor.strip_prefix("proxy:"))
        .or_else(|| actor.strip_prefix("aiguard:"))
    else {
        return false;
    };
    !suffix.is_empty() && ActorId::new(actor).is_ok()
}

fn parse_attested_operator_actor(capabilities: &[String]) -> Result<Option<String>, IpcError> {
    let mut found: Option<&str> = None;
    for cap in capabilities {
        if let Some(actor) = cap.strip_prefix(CAPABILITY_OPERATOR_ACTOR_PREFIX) {
            if found.is_some() {
                return Err(IpcError::new(
                    ErrorCode::AuthenticationFailed,
                    None,
                    "Capacité opérateur dupliquée dans Hello",
                    RetryClass::Never,
                ));
            }
            if !is_valid_attested_operator_actor(actor) {
                return Err(IpcError::new(
                    ErrorCode::AuthenticationFailed,
                    None,
                    "Identité opérateur Hello invalide",
                    RetryClass::Never,
                ));
            }
            found = Some(actor);
        }
    }
    Ok(found.map(str::to_owned))
}

impl AuthVerifierPort for AdministrativeAuthVerifier {
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        let mut session = self.inner.authenticate_peer(peer, hello)?;
        let permitted_kind = matches!(
            hello.client_kind,
            ClientKind::Cli | ClientKind::Tui | ClientKind::Gui
        );
        let valid = permitted_kind
            && hello
                .admin_proof
                .as_ref()
                .is_some_and(|p| p.matches(&self.expected));
        if let Some(op_actor) = parse_attested_operator_actor(&hello.capabilities)? {
            if !valid || hello.client_kind != ClientKind::Gui {
                return Err(IpcError::new(
                    ErrorCode::AuthenticationFailed,
                    None,
                    "Attestation d'identité opérateur refusée sans preuve administrative GUI valide",
                    RetryClass::Never,
                ));
            }
            session.actor_id = ActorId::new(&op_actor).map_err(|e| {
                IpcError::new(
                    ErrorCode::AuthenticationFailed,
                    None,
                    e.to_string(),
                    RetryClass::Never,
                )
            })?;
            session.actor_ref = op_actor;
        }
        // Une capacité ajoutée par un port injecté ne remplace jamais la preuve de transport.
        session.capabilities.remove(&Capability::Administer);
        if valid {
            session.capabilities.insert(Capability::Administer);
            // Les clients humains (CLI/TUI/GUI) ne détiennent jamais la capacité worker.
            session.capabilities.remove(&Capability::WorkerReport);
        } else if hello.client_kind == ClientKind::Worker {
            // Un worker authentifié sur le socket local conserve uniquement son canal
            // d'observation/rapport (`WorkerReport`) et le diagnostic public, jamais `Administer`.
            session.capabilities.retain(|cap| {
                matches!(
                    cap,
                    Capability::QueryDaemonDiagnostic | Capability::WorkerReport
                )
            });
        } else {
            session
                .capabilities
                .retain(|cap| *cap == Capability::QueryDaemonDiagnostic);
        }
        Ok(session)
    }
}

impl AuthVerifierPort for PeerUidAuthVerifier {
    fn authenticate_peer(
        &self,
        peer: PeerCredentials,
        hello: &HelloRequest,
    ) -> Result<AuthenticatedSession, IpcError> {
        verify_peer_uid(peer, effective_uid()).map_err(|e| {
            IpcError::new(
                ErrorCode::AuthenticationFailed,
                None,
                e.to_string(),
                RetryClass::Never,
            )
        })?;

        if hello
            .capabilities
            .iter()
            .any(|cap| cap == "cap:expired" || cap == "cap:revoked")
        {
            return Err(IpcError::from_reason(
                ReasonCode::OperationNotAuthorized,
                "Capacité client expirée ou révoquée",
            ));
        }
        if parse_attested_operator_actor(&hello.capabilities)?.is_some()
            && hello.client_kind != ClientKind::Gui
        {
            return Err(IpcError::new(
                ErrorCode::AuthenticationFailed,
                None,
                "Attestation d'identité opérateur réservée au client GUI",
                RetryClass::Never,
            ));
        }

        let (actor_ref, capabilities) = match hello.client_kind {
            ClientKind::Cli | ClientKind::Tui | ClientKind::Gui => {
                let mut caps = HashSet::new();
                caps.insert(Capability::QueryDaemonDiagnostic);
                caps.insert(Capability::QueryState);
                caps.insert(Capability::ManageProjects);
                caps.insert(Capability::ManageMissions);
                caps.insert(Capability::StopDaemon);
                (format!("uid:{}", peer.uid), caps)
            }
            ClientKind::Worker => {
                let mut caps = HashSet::new();
                caps.insert(Capability::QueryDaemonDiagnostic);
                caps.insert(Capability::WorkerReport);
                (
                    format!("worker:uid:{}:pid:{}", peer.uid, peer.pid.unwrap_or(0)),
                    caps,
                )
            }
            ClientKind::Probe => {
                let mut caps = HashSet::new();
                caps.insert(Capability::QueryDaemonDiagnostic);
                (
                    format!("probe:uid:{}:pid:{}", peer.uid, peer.pid.unwrap_or(0)),
                    caps,
                )
            }
            _ => {
                return Err(IpcError::new(
                    ErrorCode::AuthenticationFailed,
                    None,
                    "Nature de client inconnue",
                    RetryClass::Never,
                ));
            }
        };

        let actor_id = ActorId::new(&actor_ref).map_err(|e| {
            IpcError::new(
                ErrorCode::AuthenticationFailed,
                None,
                e.to_string(),
                RetryClass::Never,
            )
        })?;

        Ok(AuthenticatedSession {
            peer_creds: peer,
            client_kind: hello.client_kind,
            actor_ref,
            actor_id,
            capabilities,
            allowed_projects: None,
        })
    }
}

/// Retourne la capacité atomique requise pour une commande du catalogue canonique (111 commandes).
///
/// Renvoie `None` si `command_type` n'appartient pas au catalogue V1 fermé.
#[expect(
    clippy::too_many_lines,
    reason = "Table exhaustive 1-à-1 des 111 commandes du catalogue V1"
)]
#[must_use]
pub fn required_command_capability(command_type: &str) -> Option<Capability> {
    match command_type {
        // Projets, démarrage guidé, brouillons/publication workflows/automations/skills/rôles,
        // affectations documentaires et retrait de worktree (43 commandes)
        "CreateProject"
        | "ReviseProject"
        | "CreateGuidedSetupDraft"
        | "SaveGuidedSetupDraft"
        | "ValidateGuidedSetup"
        | "ApplyGuidedSetup"
        | "CreateWorkflowDraft"
        | "DraftWorkflowFromIntent"
        | "SaveWorkflowDraft"
        | "NormalizeWorkflowDraft"
        | "ValidateWorkflowDraft"
        | "SimulateWorkflow"
        | "PublishWorkflowVersion"
        | "CreateAutomationDraft"
        | "SaveAutomationDraft"
        | "LearnAutomation"
        | "ValidateAutomationDraft"
        | "EvaluateAutomationDraft"
        | "PublishAutomationVersion"
        | "DeprecateAutomationVersion"
        | "RevokeAutomationVersion"
        | "ImportAutomationData"
        | "ValidateAutomationData"
        | "RepairAutomation"
        | "CreateSkillDraft"
        | "SaveSkillDraft"
        | "ValidateSkill"
        | "RequestSkillEvaluation"
        | "PublishSkillVersion"
        | "DeprecateSkillVersion"
        | "RevokeSkillVersion"
        | "CreateRoleDraft"
        | "SaveRoleDraft"
        | "ValidateRole"
        | "PublishRoleVersion"
        | "DeprecateRoleVersion"
        | "RevokeRoleVersion"
        | "AssignResource"
        | "AssignDocumentScope"
        | "RemoveAssignment"
        | "ConfigureWatch"
        | "RefreshResource"
        | "RetireWorktree" => Some(Capability::ManageProjects),

        // Administration, politiques, sécurité, secrets, fournisseurs, connecteurs OAuth,
        // sauvegardes/restauration, maintenance et réconciliation d'actions (25 commandes)
        "SetSettings"
        | "SetPolicy"
        | "ConfigureGuard"
        | "PurgeHistory"
        | "RequestBackup"
        | "ValidateBackup"
        | "RestoreBackup"
        | "RebuildIndex"
        | "SetProviderProfile"
        | "TestProviderProfile"
        | "BeginSecretImport"
        | "SetSecretReference"
        | "RevokeSecretReference"
        | "ResolveActionApproval"
        | "SuspendSubject"
        | "ResumeSubject"
        | "RevokeSubject"
        | "ReconcileAction"
        | "ResolveActionOutcome"
        | "ResumeRecoveredInvocation"
        | "RecordDeclassificationDecision"
        | "ConnectAccount"
        | "CancelAccountConnection"
        | "DisconnectAccount"
        | "TestConnectorAccount" => Some(Capability::Administer),

        // Objectifs, missions, agents, conversations, runs, découverte, intégration,
        // terminaux/processus et rapports/exports (39 commandes)
        "CreateGoal"
        | "ReviseGoal"
        | "RecordGoalDecision"
        | "AssignMission"
        | "ReviseMission"
        | "PauseMission"
        | "ResumeMission"
        | "CancelMission"
        | "RecordMissionDecision"
        | "CreateAgent"
        | "AssignTask"
        | "RequestAgentReassignment"
        | "RequestInterruption"
        | "RequestContextCompaction"
        | "SendHumanMessage"
        | "CreateRun"
        | "StartRun"
        | "PauseRun"
        | "ResumeRun"
        | "CancelRun"
        | "AcceptStep"
        | "RequestCorrection"
        | "BindRole"
        | "DeclareWorkIntent"
        | "DiscoverResources"
        | "RecordDiscoveryDecision"
        | "AttachDiscoveryReceipt"
        | "RequestDependency"
        | "PrepareIntegration"
        | "PublishIntegration"
        | "AcquireTerminal"
        | "SendTerminalInput"
        | "ResizeTerminal"
        | "ReleaseTerminal"
        | "StopProcess"
        | "ReconcileProcess"
        | "CreateReportSnapshot"
        | "ExportBundle"
        | "ExportReport" => Some(Capability::ManageMissions),

        // Arrêt contrôlé du daemon (1 commande)
        "StopDaemon" => Some(Capability::StopDaemon),

        // Canal worker/harness authentifié uniquement — interdit aux clients GUI/TUI/CLI (3 commandes)
        "RecordClaim" | "RecordObservation" | "RecordJudgment" => Some(Capability::WorkerReport),

        _ => None,
    }
}

/// Retourne la capacité atomique requise pour une requête du catalogue canonique (91 requêtes).
///
/// Renvoie `None` si `query_type` n'appartient pas au catalogue V1 fermé.
#[must_use]
pub fn required_query_capability(query_type: &str) -> Option<Capability> {
    match query_type {
        // Diagnostic public autorisé sans preuve administrative (1 requête)
        "GetDaemonStatus" => Some(Capability::QueryDaemonDiagnostic),

        // Toutes les lectures d'état, projections, connaissances, rapports, connecteurs
        // et réglages protégées par la preuve administrative et `QueryState` (90 requêtes)
        "BrowseResources"
        | "CompareContexts"
        | "CompareReports"
        | "DiscoverTerminals"
        | "GetAccountConnection"
        | "GetActivitySnapshot"
        | "GetAgent"
        | "GetAutomationDataRevision"
        | "GetAutomationDraft"
        | "GetAutomationEvaluation"
        | "GetAutomationVersion"
        | "GetBackupManifest"
        | "GetBinding"
        | "GetClientCapabilities"
        | "GetCommandReceipt"
        | "GetConnectorAccount"
        | "GetContextManifest"
        | "GetConversation"
        | "GetDecision"
        | "GetDependency"
        | "GetDiscoveryReceipt"
        | "GetEvaluationReport"
        | "GetGoal"
        | "GetGuidedSetupDraft"
        | "GetGuidedSetupValidation"
        | "GetHealth"
        | "GetIntegration"
        | "GetInvocation"
        | "GetInvocationManifest"
        | "GetMessage"
        | "GetMission"
        | "GetOperation"
        | "GetOverview"
        | "GetProcess"
        | "GetProject"
        | "GetProviderProfile"
        | "GetReportSnapshot"
        | "GetResource"
        | "GetRoleDraft"
        | "GetRoleVersion"
        | "GetRun"
        | "GetSecretReferenceStatus"
        | "GetSetupPreview"
        | "GetSkillDraft"
        | "GetSkillVersion"
        | "GetSnapshot"
        | "GetStateSnapshot"
        | "GetVersionDiff"
        | "GetWorkflowDraft"
        | "GetWorkflowSimulation"
        | "GetWorkflowValidation"
        | "GetWorkflowVersion"
        | "GetWorkspace"
        | "GetWorkspaceDiff"
        | "GetWorktree"
        | "InspectRecovery"
        | "ListAgents"
        | "ListAlerts"
        | "ListAssignments"
        | "ListConnectorAccounts"
        | "ListConversations"
        | "ListDecisions"
        | "ListDependencies"
        | "ListGoals"
        | "ListGuidedTemplates"
        | "ListInvocations"
        | "ListMissions"
        | "ListProcesses"
        | "ListProjects"
        | "ListProviderProfiles"
        | "ListReports"
        | "ListRuns"
        | "ListVersionUsages"
        | "ListWorkflows"
        | "ListWorkspaces"
        | "ListWorktrees"
        | "PreviewResource"
        | "ReadArtifact"
        | "ReadEvidence"
        | "ReadGuardHealth"
        | "ReadPolicySummary"
        | "ReadSettings"
        | "ReadTerminalLog"
        | "SearchAutomations"
        | "SearchConversations"
        | "SearchEvents"
        | "SearchKnowledge"
        | "SearchResources"
        | "SearchRoles"
        | "SearchSkills" => Some(Capability::QueryState),

        _ => None,
    }
}

/// Vérifie l'identité d'acteur, la capacité et le périmètre projet d'une commande entrante.
///
/// Les commandes du canal worker (`RecordClaim`, `RecordObservation`, `RecordJudgment`) exigent
/// exclusivement un client [`ClientKind::Worker`] muni de [`Capability::WorkerReport`] (sans
/// [`Capability::Administer`]). Toutes les autres commandes du catalogue exigent à la fois la
/// preuve administrative [`Capability::Administer`] et la capacité métier propre à la commande.
///
/// # Errors
/// - [`ErrorCode::AuthenticationFailed`] si `cmd.actor_ref` est fourni et diverge de `session.actor_ref`.
/// - [`ErrorCode::CapabilityDenied`] (`OPERATION_NOT_AUTHORIZED`) si l'opération dépasse les droits.
/// - [`ErrorCode::ScopeDenied`] (`ACCESS_DENIED`) si le projet ciblé est hors du scope autorisé.
/// - [`ErrorCode::InvalidArgument`] si `command_type` est inconnu.
pub fn authorize_command(
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<(), IpcError> {
    if let Some(ref claimed) = cmd.actor_ref
        && claimed != &session.actor_ref
    {
        return Err(IpcError::new(
            ErrorCode::AuthenticationFailed,
            None,
            format!(
                "Usurpation d'actor_ref refusée : session authentifiée '{}'",
                session.actor_ref
            ),
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id));
    }

    let Some(required) = required_command_capability(cmd.command_type.as_str()) else {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Type de commande inconnu ou non supporté",
            RetryClass::Never,
        )
        .with_command_id(cmd.command_id));
    };

    if required == Capability::WorkerReport {
        if session.client_kind != ClientKind::Worker
            || !session.capabilities.contains(&Capability::WorkerReport)
        {
            return Err(IpcError::from_reason(
                ReasonCode::OperationNotAuthorized,
                format!(
                    "Opération réservée au canal worker authentifié pour '{}' (client {:?})",
                    cmd.command_type, session.client_kind
                ),
            )
            .with_command_id(cmd.command_id));
        }
    } else {
        if session.client_kind == ClientKind::Worker {
            return Err(IpcError::from_reason(
                ReasonCode::OperationNotAuthorized,
                format!(
                    "Commande administrative refusée au canal worker pour '{}'",
                    cmd.command_type
                ),
            )
            .with_command_id(cmd.command_id));
        }
        if !session.capabilities.contains(&Capability::Administer) {
            return Err(IpcError::from_reason(
                ReasonCode::OperationNotAuthorized,
                "Preuve administrative requise",
            )
            .with_command_id(cmd.command_id));
        }
        if !session.capabilities.contains(&required) {
            return Err(IpcError::from_reason(
                ReasonCode::OperationNotAuthorized,
                format!(
                    "Capacité requise absente pour '{}' (client {:?})",
                    cmd.command_type, session.client_kind
                ),
            )
            .with_command_id(cmd.command_id));
        }
    }

    if let Some(ref allowed) = session.allowed_projects {
        match cmd.project_id {
            Some(pid) if allowed.contains(&pid) => {}
            _ => {
                return Err(IpcError::from_reason(
                    ReasonCode::AccessDenied,
                    "Projet hors du périmètre autorisé pour cette session",
                )
                .with_command_id(cmd.command_id));
            }
        }
    }

    Ok(())
}

/// Vérifie les capacités et le scope projet pour une requête [`QueryEnvelope`].
///
/// # Errors
/// Retourne [`IpcError`] (`CapabilityDenied`, `ScopeDenied`, `InvalidArgument`).
pub fn authorize_query(
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<(), IpcError> {
    if query.query_type != "GetDaemonStatus"
        && !session.capabilities.contains(&Capability::Administer)
    {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "Preuve administrative requise",
        ));
    }
    let Some(required) = required_query_capability(query.query_type.as_str()) else {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "Type de requête inconnu ou non supporté",
            RetryClass::Never,
        ));
    };

    if !session.capabilities.contains(&required) {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            format!(
                "Capacité requise absente pour la requête '{}'",
                query.query_type
            ),
        ));
    }

    if let Some(ref allowed) = session.allowed_projects
        && let Some(pid) = query.project_id
        && !allowed.contains(&pid)
    {
        return Err(IpcError::from_reason(
            ReasonCode::AccessDenied,
            "Projet hors du périmètre autorisé pour cette requête",
        ));
    }

    Ok(())
}

/// Vérifie la capacité `QueryState` et le périmètre projet d'un abonnement `SubscribeEvents`.
///
/// # Errors
/// Retourne [`IpcError`] (`CapabilityDenied` ou `ScopeDenied`) en cas de rejet.
pub fn authorize_subscription(
    session: &AuthenticatedSession,
    req: &SubscribeEventsRequest,
) -> Result<(), IpcError> {
    if !session.capabilities.contains(&Capability::Administer) {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "Preuve administrative requise",
        ));
    }
    if !session.capabilities.contains(&Capability::QueryState) {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "Capacité QueryState requise pour SubscribeEvents",
        ));
    }

    if let Some(ref allowed) = session.allowed_projects
        && let Some(pid) = req.project_id
        && !allowed.contains(&pid)
    {
        return Err(IpcError::from_reason(
            ReasonCode::AccessDenied,
            "Projet hors du périmètre autorisé pour SubscribeEvents",
        ));
    }

    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
mod tests {
    use serde_json::Map;
    use unleash_domain::{AuthorityGeneration, CommandId, RequestId, Revision, Sequence, StreamId};
    use unleash_protocol::{ProtocolVersion, SubscribeEventsRequest};

    use super::*;

    fn local_peer() -> PeerCredentials {
        PeerCredentials {
            uid: effective_uid(),
            gid: 0,
            pid: Some(std::process::id()),
        }
    }

    #[test]
    fn peer_uid_verifier_resolves_roles_and_rejects_bad_uid_or_revoked_caps() {
        let v = PeerUidAuthVerifier;
        let cli = v
            .authenticate_peer(
                local_peer(),
                &HelloRequest {
                    protocol_version: ProtocolVersion,
                    client_kind: ClientKind::Cli,
                    client_version: String::from("0.1.0"),
                    capabilities: Vec::new(),
                    admin_proof: None,
                },
            )
            .unwrap();
        assert_eq!(cli.actor_ref, format!("uid:{}", effective_uid()));
        assert!(cli.capabilities.contains(&Capability::StopDaemon));
        assert!(cli.allowed_projects.is_none());

        let worker = v
            .authenticate_peer(
                local_peer(),
                &HelloRequest {
                    protocol_version: ProtocolVersion,
                    client_kind: ClientKind::Worker,
                    client_version: String::from("0.1.0"),
                    capabilities: Vec::new(),
                    admin_proof: None,
                },
            )
            .unwrap();
        assert!(worker.actor_ref.starts_with("worker:uid:"));
        assert!(worker.capabilities.contains(&Capability::WorkerReport));
        assert!(!worker.capabilities.contains(&Capability::StopDaemon));

        let wrong_uid = v
            .authenticate_peer(
                PeerCredentials {
                    uid: effective_uid().saturating_add(99),
                    gid: 0,
                    pid: None,
                },
                &HelloRequest {
                    protocol_version: ProtocolVersion,
                    client_kind: ClientKind::Cli,
                    client_version: String::from("0.1.0"),
                    capabilities: Vec::new(),
                    admin_proof: None,
                },
            )
            .unwrap_err();
        assert_eq!(wrong_uid.code, ErrorCode::AuthenticationFailed);

        let revoked = v
            .authenticate_peer(
                local_peer(),
                &HelloRequest {
                    protocol_version: ProtocolVersion,
                    client_kind: ClientKind::Cli,
                    client_version: String::from("0.1.0"),
                    capabilities: vec![String::from("cap:revoked")],
                    admin_proof: None,
                },
            )
            .unwrap_err();
        assert_eq!(revoked.code, ErrorCode::CapabilityDenied);
        assert_eq!(
            revoked.reason_code,
            Some(ReasonCode::OperationNotAuthorized)
        );
    }

    #[test]
    fn authorize_command_query_and_subscription_enforce_identity_caps_and_scope() {
        let p_ok = ProjectId::from_u128(0x10);
        let p_bad = ProjectId::from_u128(0x20);
        let mut caps = HashSet::new();
        caps.insert(Capability::Administer);
        caps.insert(Capability::QueryState);
        caps.insert(Capability::ManageMissions);
        let mut allowed = HashSet::new();
        allowed.insert(p_ok);

        let session = AuthenticatedSession {
            peer_creds: local_peer(),
            client_kind: ClientKind::Cli,
            actor_ref: String::from("scoped:uid:1"),
            actor_id: ActorId::new("scoped:uid:1").unwrap(),
            capabilities: caps,
            allowed_projects: Some(allowed),
        };

        let forged = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(1),
            command_id: CommandId::from_u128(2),
            authority_generation: AuthorityGeneration::from_u128(3),
            actor_ref: Some(String::from("root")),
            project_id: Some(p_ok),
            aggregate_id: uuid::Uuid::from_u128(4),
            expected_revision: Revision::INITIAL,
            command_type: String::from("PauseMission"),
            payload: Map::new(),
        };
        assert_eq!(
            authorize_command(&session, &forged).unwrap_err().code,
            ErrorCode::AuthenticationFailed
        );

        let mut scoped_cmd = forged.clone();
        scoped_cmd.actor_ref = None;
        scoped_cmd.project_id = Some(p_bad);
        assert_eq!(
            authorize_command(&session, &scoped_cmd).unwrap_err().code,
            ErrorCode::ScopeDenied
        );
        scoped_cmd.project_id = Some(p_ok);
        assert!(authorize_command(&session, &scoped_cmd).is_ok());
        let mut unknown_command = scoped_cmd.clone();
        unknown_command.command_type = String::from("DO_NOT_ECHO");
        assert!(
            !authorize_command(&session, &unknown_command)
                .unwrap_err()
                .message
                .contains("DO_NOT_ECHO")
        );

        let q_bad = QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(5),
            query_type: String::from("GetStateSnapshot"),
            project_id: Some(p_bad),
            payload: Map::new(),
        };
        assert_eq!(
            authorize_query(&session, &q_bad).unwrap_err().code,
            ErrorCode::ScopeDenied
        );
        let mut unknown_query = q_bad.clone();
        unknown_query.query_type = String::from("DO_NOT_ECHO");
        assert!(
            !authorize_query(&session, &unknown_query)
                .unwrap_err()
                .message
                .contains("DO_NOT_ECHO")
        );

        let sub_bad = SubscribeEventsRequest {
            stream_id: StreamId::from_u128(6),
            after_sequence: Sequence::new(0),
            project_id: Some(p_bad),
            aggregate_id: None,
            batch_limit: 16,
        };
        let sub_err = authorize_subscription(&session, &sub_bad).unwrap_err();
        assert_eq!(sub_err.code, ErrorCode::ScopeDenied);
        assert_eq!(sub_err.reason_code, Some(ReasonCode::AccessDenied));

        let sub_none = SubscribeEventsRequest {
            project_id: None,
            ..sub_bad
        };
        assert!(authorize_subscription(&session, &sub_none).is_ok());
    }

    fn make_command(command_type: &str) -> CommandEnvelope {
        CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(10),
            command_id: CommandId::from_u128(20),
            authority_generation: AuthorityGeneration::from_u128(30),
            actor_ref: None,
            project_id: Some(ProjectId::from_u128(40)),
            aggregate_id: uuid::Uuid::from_u128(50),
            expected_revision: Revision::INITIAL,
            command_type: command_type.to_owned(),
            payload: Map::new(),
        }
    }

    fn make_query(query_type: &str) -> QueryEnvelope {
        QueryEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(60),
            query_type: query_type.to_owned(),
            project_id: Some(ProjectId::from_u128(40)),
            payload: Map::new(),
        }
    }

    fn admin_session(kind: ClientKind) -> AuthenticatedSession {
        let proof = AdminProof::from_bytes([0xAB; 32]);
        let verifier = AdministrativeAuthVerifier {
            inner: Arc::new(PeerUidAuthVerifier),
            expected: proof.clone(),
        };
        verifier
            .authenticate_peer(
                local_peer(),
                &HelloRequest {
                    protocol_version: ProtocolVersion,
                    client_kind: kind,
                    client_version: String::from("0.1.0"),
                    capabilities: Vec::new(),
                    admin_proof: Some(proof),
                },
            )
            .unwrap()
    }

    fn worker_session(with_proof: bool) -> AuthenticatedSession {
        let proof = AdminProof::from_bytes([0xCD; 32]);
        let verifier = AdministrativeAuthVerifier {
            inner: Arc::new(PeerUidAuthVerifier),
            expected: proof.clone(),
        };
        verifier
            .authenticate_peer(
                local_peer(),
                &HelloRequest {
                    protocol_version: ProtocolVersion,
                    client_kind: ClientKind::Worker,
                    client_version: String::from("0.1.0"),
                    capabilities: Vec::new(),
                    admin_proof: with_proof.then_some(proof),
                },
            )
            .unwrap()
    }

    #[test]
    fn catalog_204_operations_all_have_explicit_authorization_rules() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let catalog_path = root.join(".claude/catalog/operations.json");
        let raw = std::fs::read_to_string(&catalog_path)
            .expect("lecture de .claude/catalog/operations.json");
        let parsed: serde_json::Value =
            serde_json::from_str(&raw).expect("JSON valide pour operations.json");
        let ops = parsed["operations"]
            .as_array()
            .expect("tableau 'operations' attendu");
        assert_eq!(ops.len(), 204, "Le catalogue doit contenir 204 opérations");

        let cli = admin_session(ClientKind::Cli);
        let worker = worker_session(false);

        let mut command_count = 0usize;
        let mut query_count = 0usize;
        let mut handshake_count = 0usize;
        let mut stream_count = 0usize;

        for op in ops {
            let name = op["name"].as_str().expect("nom d'opération");
            let kind = op["kind"].as_str().expect("nature d'opération");
            match kind {
                "command" => {
                    command_count += 1;
                    let cap = required_command_capability(name).unwrap_or_else(|| {
                        panic!("Commande du catalogue sans règle d'autorisation : {name}")
                    });
                    let cmd = make_command(name);
                    if cap == Capability::WorkerReport {
                        assert!(
                            authorize_command(&worker, &cmd).is_ok(),
                            "Worker doit être autorisé sur '{name}'"
                        );
                        let err = authorize_command(&cli, &cmd).unwrap_err();
                        assert_eq!(
                            err.code,
                            ErrorCode::CapabilityDenied,
                            "CLI doit être refusé sur '{name}'"
                        );
                    } else {
                        assert!(
                            authorize_command(&cli, &cmd).is_ok(),
                            "CLI authentifié doit être autorisé sur '{name}'"
                        );
                        let err = authorize_command(&worker, &cmd).unwrap_err();
                        assert_eq!(
                            err.code,
                            ErrorCode::CapabilityDenied,
                            "Worker doit être refusé sur '{name}'"
                        );
                    }
                }
                "query" => {
                    query_count += 1;
                    let cap = required_query_capability(name).unwrap_or_else(|| {
                        panic!("Requête du catalogue sans règle d'autorisation : {name}")
                    });
                    let q = make_query(name);
                    assert!(
                        authorize_query(&cli, &q).is_ok(),
                        "CLI authentifié doit être autorisé sur la requête '{name}'"
                    );
                    if cap == Capability::QueryDaemonDiagnostic {
                        assert!(
                            authorize_query(&worker, &q).is_ok(),
                            "Worker doit pouvoir lire le diagnostic public '{name}'"
                        );
                    } else {
                        let err = authorize_query(&worker, &q).unwrap_err();
                        assert_eq!(
                            err.code,
                            ErrorCode::CapabilityDenied,
                            "Worker doit être refusé sur la requête privée '{name}'"
                        );
                    }
                }
                "handshake" => {
                    handshake_count += 1;
                    assert_eq!(name, "Hello");
                }
                "stream" => {
                    stream_count += 1;
                    assert_eq!(name, "SubscribeEvents");
                    let sub = SubscribeEventsRequest {
                        stream_id: StreamId::from_u128(1),
                        after_sequence: Sequence::new(0),
                        project_id: None,
                        aggregate_id: None,
                        batch_limit: 16,
                    };
                    assert!(authorize_subscription(&cli, &sub).is_ok());
                    assert_eq!(
                        authorize_subscription(&worker, &sub).unwrap_err().code,
                        ErrorCode::CapabilityDenied
                    );
                }
                other => panic!("Nature d'opération inconnue dans le catalogue : {other}"),
            }
        }

        assert_eq!(command_count, 111);
        assert_eq!(query_count, 91);
        assert_eq!(handshake_count, 1);
        assert_eq!(stream_count, 1);
        assert_eq!(
            command_count + query_count + handshake_count + stream_count,
            204
        );
    }

    #[test]
    fn worker_authorized_on_worker_reports_and_denied_on_admin_commands() {
        for with_proof in [false, true] {
            let worker = worker_session(with_proof);
            assert!(
                !worker.capabilities.contains(&Capability::Administer),
                "Un worker ne doit jamais obtenir Administer (with_proof={with_proof})"
            );
            assert!(
                worker.capabilities.contains(&Capability::WorkerReport),
                "Un worker doit conserver WorkerReport à travers AdministrativeAuthVerifier"
            );

            for allowed in ["RecordClaim", "RecordObservation", "RecordJudgment"] {
                assert!(
                    authorize_command(&worker, &make_command(allowed)).is_ok(),
                    "Worker doit être autorisé sur {allowed}"
                );
            }

            for denied in [
                "StopDaemon",
                "CreateProject",
                "SetPolicy",
                "PurgeHistory",
                "RestoreBackup",
                "ConfigureGuard",
                "SetSettings",
                "ResolveActionApproval",
                "ConnectAccount",
                "PauseMission",
                "PublishWorkflowVersion",
            ] {
                let err = authorize_command(&worker, &make_command(denied)).unwrap_err();
                assert_eq!(
                    err.code,
                    ErrorCode::CapabilityDenied,
                    "Worker doit être refusé sur {denied}"
                );
                assert_eq!(
                    err.reason_code,
                    Some(ReasonCode::OperationNotAuthorized),
                    "Code de motif OPERATION_NOT_AUTHORIZED attendu sur {denied}"
                );
            }

            // Usurpation d'actor_ref par un worker sur une commande worker -> AuthenticationFailed
            let mut forged_worker_cmd = make_command("RecordClaim");
            forged_worker_cmd.actor_ref = Some(String::from("worker:uid:9999:pid:1"));
            assert_eq!(
                authorize_command(&worker, &forged_worker_cmd)
                    .unwrap_err()
                    .code,
                ErrorCode::AuthenticationFailed
            );
        }
    }

    #[test]
    fn human_clients_denied_on_worker_only_commands() {
        for kind in [ClientKind::Gui, ClientKind::Tui, ClientKind::Cli] {
            let session = admin_session(kind);
            assert!(session.capabilities.contains(&Capability::Administer));
            assert!(!session.capabilities.contains(&Capability::WorkerReport));

            for worker_op in ["RecordClaim", "RecordObservation", "RecordJudgment"] {
                let err = authorize_command(&session, &make_command(worker_op)).unwrap_err();
                assert_eq!(
                    err.code,
                    ErrorCode::CapabilityDenied,
                    "{kind:?} doit être refusé sur {worker_op}"
                );
                assert_eq!(err.reason_code, Some(ReasonCode::OperationNotAuthorized));
            }

            // Même si WorkerReport était injecté par erreur sur une session humaine,
            // le contrôle strict de ClientKind::Worker continue de bloquer.
            let mut tampered = session.clone();
            tampered.capabilities.insert(Capability::WorkerReport);
            for worker_op in ["RecordClaim", "RecordObservation", "RecordJudgment"] {
                let err = authorize_command(&tampered, &make_command(worker_op)).unwrap_err();
                assert_eq!(
                    err.code,
                    ErrorCode::CapabilityDenied,
                    "{kind:?} altéré doit rester refusé sur {worker_op}"
                );
            }
        }
    }

    #[test]
    fn probe_client_limited_to_public_diagnostic_only() {
        let proof = AdminProof::from_bytes([0xEF; 32]);
        let verifier = AdministrativeAuthVerifier {
            inner: Arc::new(PeerUidAuthVerifier),
            expected: proof.clone(),
        };

        for supplied_proof in [None, Some(proof)] {
            let probe = verifier
                .authenticate_peer(
                    local_peer(),
                    &HelloRequest {
                        protocol_version: ProtocolVersion,
                        client_kind: ClientKind::Probe,
                        client_version: String::from("0.1.0"),
                        capabilities: Vec::new(),
                        admin_proof: supplied_proof,
                    },
                )
                .unwrap();

            assert!(probe.actor_ref.starts_with("probe:uid:"));
            assert_eq!(probe.capabilities.len(), 1);
            assert!(
                probe
                    .capabilities
                    .contains(&Capability::QueryDaemonDiagnostic)
            );
            assert!(authorize_query(&probe, &make_query("GetDaemonStatus")).is_ok());

            for denied_q in [
                "GetHealth",
                "ListProjects",
                "GetOverview",
                "InspectRecovery",
            ] {
                assert_eq!(
                    authorize_query(&probe, &make_query(denied_q))
                        .unwrap_err()
                        .code,
                    ErrorCode::CapabilityDenied,
                    "Probe doit être refusé sur la requête {denied_q}"
                );
            }
            for denied_cmd in ["RecordClaim", "CreateProject", "StopDaemon", "SetPolicy"] {
                assert_eq!(
                    authorize_command(&probe, &make_command(denied_cmd))
                        .unwrap_err()
                        .code,
                    ErrorCode::CapabilityDenied,
                    "Probe doit être refusé sur la commande {denied_cmd}"
                );
            }
            let sub = SubscribeEventsRequest {
                stream_id: StreamId::from_u128(1),
                after_sequence: Sequence::new(0),
                project_id: None,
                aggregate_id: None,
                batch_limit: 16,
            };
            assert_eq!(
                authorize_subscription(&probe, &sub).unwrap_err().code,
                ErrorCode::CapabilityDenied
            );
        }

        // Défense en profondeur : même avec Administer injecté à tort, un Worker reste refusé
        // sur toute commande administrative.
        let mut tampered_worker = worker_session(false);
        tampered_worker.capabilities.insert(Capability::Administer);
        tampered_worker.capabilities.insert(Capability::StopDaemon);
        assert_eq!(
            authorize_command(&tampered_worker, &make_command("StopDaemon"))
                .unwrap_err()
                .code,
            ErrorCode::CapabilityDenied
        );
    }
}
