// SPDX-License-Identifier: Apache-2.0
//! Dialogue explicite avec le daemon et inspection de sa provenance durable.

use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};
use unleash_client::UnleashClient;
use unleash_domain::{AuthorityGeneration, ProjectId, RequestId, Revision};
use unleash_protocol::dto::GetConversationQuery;
use unleash_protocol::{CommandEnvelope, ProtocolVersion, QueryEnvelope};
use uuid::Uuid;

use crate::configuration::ConfigurationCommandIdentity;
use crate::{CliError, next_uuid};

/// Actions disponibles sur les conversations.
#[derive(Debug, Subcommand)]
pub enum ConversationCommand {
    /// Liste les fils autorisés du projet.
    List(ConversationListArgs),
    /// Lit les messages et la provenance des tours IA persistés.
    Show(ConversationShowArgs),
    /// Envoie un message, avec réponse IA si un profil exact est choisi.
    Send(ConversationSendArgs),
    /// Demande l'interruption d'une réponse par son invocation.
    Stop(ConversationStopArgs),
}

/// Portée et pagination d'une liste de conversations.
#[derive(Debug, Args)]
pub struct ConversationListArgs {
    /// Projet propriétaire des fils. Omettre pour la portée utilisateur.
    #[arg(long)]
    project_id: Option<Uuid>,
    /// Taille de la page demandée.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=100))]
    page_size: u32,
    /// Curseur opaque de la page précédente.
    #[arg(long)]
    cursor: Option<String>,
}

/// Coordonnées d'un fil dont le contenu est lu.
#[derive(Debug, Args)]
pub struct ConversationShowArgs {
    /// Identifiant du fil.
    conversation_id: Uuid,
    /// Projet propriétaire du fil.
    #[arg(long)]
    project_id: Option<Uuid>,
    /// Taille de la page de messages, 50 par défaut.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100))]
    page_size: Option<u32>,
    /// Curseur opaque `next_cursor` renvoyé pour la page suivante du fil.
    #[arg(long)]
    cursor: Option<String>,
}

/// Message et demande d'inférence explicite.
#[derive(Debug, Args)]
pub struct ConversationSendArgs {
    /// Identifiant du fil, créé si absent à révision zéro.
    #[arg(long)]
    conversation_id: Uuid,
    /// Projet propriétaire du fil.
    #[arg(long)]
    project_id: Option<Uuid>,
    /// Révision exacte lue, ou zéro pour un nouveau fil.
    #[arg(long)]
    expected_revision: u64,
    /// Message à enregistrer.
    #[arg(long)]
    body: String,
    /// Citations autorisées, option répétable.
    #[arg(long)]
    citation: Vec<String>,
    /// Profil exact pour une réponse IA. Omettre pour un message humain seul.
    #[arg(long, requires = "profile_version")]
    profile_id: Option<Uuid>,
    /// Version immuable du profil choisi.
    #[arg(long, requires = "profile_id", value_parser = clap::value_parser!(u64).range(1..=9_007_199_254_740_991))]
    profile_version: Option<u64>,
    /// Politique modèle vérifiée par le daemon.
    #[arg(long, default_value = "allowed_bounded", value_parser = ["allowed_bounded", "forbidden"])]
    model_policy: String,
    /// Borne de sortie en jetons, entre 1 et 4096.
    #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u32).range(1..=4096))]
    max_output_tokens: u32,
    /// Échéance du tour assistant, file et génération comprises, entre 1 et 60 000 ms.
    #[arg(long, default_value_t = 60_000, value_parser = clap::value_parser!(u64).range(1..=60_000))]
    assistant_timeout_ms: u64,
    #[command(flatten)]
    identity: ConfigurationCommandIdentity,
}

/// Coordonnées d'une invocation à interrompre.
#[derive(Debug, Args)]
pub struct ConversationStopArgs {
    /// Invocation renvoyée par conversation show.
    invocation_id: Uuid,
    /// Projet de l'invocation.
    #[arg(long)]
    project_id: Option<Uuid>,
    /// Révision exacte renvoyée par `GetInvocation`.
    #[arg(long)]
    expected_revision: u64,
    /// Motif consigné avec l'intention d'interruption.
    #[arg(long, default_value = "Arrêt demandé depuis la conversation")]
    reason: String,
    #[command(flatten)]
    identity: ConfigurationCommandIdentity,
}

fn command(
    generation: AuthorityGeneration,
    identity: &ConfigurationCommandIdentity,
    operation: &str,
    project_id: Option<Uuid>,
    aggregate_id: Uuid,
    revision: u64,
    payload: Map<String, Value>,
) -> Result<CommandEnvelope, CliError> {
    let (command_id, authority_generation) = identity.resolve(generation)?;
    Ok(CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(next_uuid()),
        command_id,
        authority_generation,
        actor_ref: None,
        project_id: project_id.map(ProjectId::from_uuid),
        aggregate_id,
        expected_revision: Revision::new(revision),
        command_type: operation.into(),
        payload,
    })
}

impl ConversationSendArgs {
    fn command(&self, generation: AuthorityGeneration) -> Result<CommandEnvelope, CliError> {
        let mut payload = Map::from_iter([
            ("conversation_id".into(), json!(self.conversation_id)),
            ("body".into(), json!(self.body)),
            ("citations".into(), json!(self.citation)),
        ]);
        if let (Some(profile_id), Some(profile_version)) = (self.profile_id, self.profile_version) {
            payload.insert(
                "assistant_request".into(),
                json!({
                    "profile_id":profile_id, "profile_version":profile_version,
                    "model_policy":self.model_policy, "max_output_tokens":self.max_output_tokens,
                    "timeout_ms":self.assistant_timeout_ms,
                }),
            );
        }
        command(
            generation,
            &self.identity,
            "SendHumanMessage",
            self.project_id,
            self.conversation_id,
            self.expected_revision,
            payload,
        )
    }
}

/// Exécute une opération conversationnelle avec l'autorité du daemon.
pub(super) async fn run_conversation_command(
    client: &mut UnleashClient,
    action: &ConversationCommand,
) -> Result<Value, CliError> {
    match action {
        ConversationCommand::List(args) => {
            let response = client
                .query(&QueryEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_uuid(next_uuid()),
                    query_type: "ListConversations".into(),
                    project_id: args.project_id.map(ProjectId::from_uuid),
                    payload: Map::from_iter([
                        ("page_size".into(), json!(args.page_size)),
                        ("opaque_cursor".into(), json!(args.cursor)),
                    ]),
                })
                .await?;
            Ok(json!({"result":response.result,"watermark":response.watermark}))
        }
        ConversationCommand::Show(args) => {
            let page = GetConversationQuery {
                conversation_id: args.conversation_id.to_string(),
                page_size: args.page_size,
                opaque_cursor: args.cursor.clone(),
            };
            let (result, watermark) = client
                .get_conversation_page(
                    RequestId::from_uuid(next_uuid()),
                    args.project_id.map(ProjectId::from_uuid),
                    &page,
                )
                .await?;
            Ok(json!({"result":result,"watermark":watermark}))
        }
        ConversationCommand::Send(args) => {
            let envelope = args.command(client.hello().authority_generation)?;
            Ok(serde_json::to_value(client.send_command(&envelope).await?)?)
        }
        ConversationCommand::Stop(args) => {
            let envelope = command(
                client.hello().authority_generation,
                &args.identity,
                "RequestInterruption",
                args.project_id,
                args.invocation_id,
                args.expected_revision,
                Map::from_iter([
                    ("target_kind".into(), json!("invocation")),
                    ("target_id".into(), json!(args.invocation_id)),
                    ("reason".into(), json!(args.reason)),
                ]),
            )?;
            Ok(serde_json::to_value(client.send_command(&envelope).await?)?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn t_v2_cli_conversation_pins_profile_and_retains_human_only_send() {
        let base = [
            "unleash",
            "conversation",
            "send",
            "--conversation-id",
            "00000000-0000-4000-8000-000000000102",
            "--expected-revision",
            "0",
            "--body",
            "Question",
        ];
        let generation = AuthorityGeneration::from_u128(1);
        for (extra, expected) in [
            (vec![], None),
            (
                vec![
                    "--profile-id",
                    "00000000-0000-4000-8000-000000000103",
                    "--profile-version",
                    "2",
                    "--model-policy",
                    "forbidden",
                ],
                Some(json!({
                    "profile_id":"00000000-0000-4000-8000-000000000103","profile_version":2,
                    "model_policy":"forbidden","max_output_tokens":512,"timeout_ms":60000
                })),
            ),
        ] {
            let parsed = Cli::try_parse_from(base.into_iter().chain(extra)).unwrap();
            let Commands::Conversation {
                action: ConversationCommand::Send(args),
            } = parsed.command
            else {
                panic!("send attendu");
            };
            let envelope = args.command(generation).unwrap();
            assert_eq!(envelope.command_type, "SendHumanMessage");
            assert_eq!(envelope.expected_revision, Revision::INITIAL);
            assert_eq!(envelope.payload.get("assistant_request").cloned(), expected);
        }
        for args in [
            vec!["--profile-id", "00000000-0000-4000-8000-000000000103"],
            vec!["--profile-version", "2"],
            vec!["--model-policy", "cloud_fallback"],
            vec!["--assistant-timeout-ms", "0"],
        ] {
            assert!(Cli::try_parse_from(base.into_iter().chain(args)).is_err());
        }
    }

    #[test]
    fn t_v2_cli_conversation_enforces_assistant_request_bounds() {
        let base = [
            "unleash",
            "conversation",
            "send",
            "--conversation-id",
            "00000000-0000-4000-8000-000000000102",
            "--expected-revision",
            "0",
            "--body",
            "Question",
            "--profile-id",
            "00000000-0000-4000-8000-000000000103",
            "--profile-version",
            "2",
        ];
        let parsed = Cli::try_parse_from(base.into_iter().chain([
            "--max-output-tokens",
            "4096",
            "--assistant-timeout-ms",
            "60000",
        ]))
        .unwrap();
        let Commands::Conversation {
            action: ConversationCommand::Send(args),
        } = parsed.command
        else {
            panic!("send attendu");
        };
        let envelope = args.command(AuthorityGeneration::from_u128(1)).unwrap();
        let request = envelope.payload.get("assistant_request").unwrap();
        assert_eq!(request.get("max_output_tokens"), Some(&json!(4096)));
        assert_eq!(request.get("timeout_ms"), Some(&json!(60_000)));

        for invalid in [
            ["--max-output-tokens", "4097"],
            ["--assistant-timeout-ms", "60001"],
        ] {
            let error = Cli::try_parse_from(base.into_iter().chain(invalid)).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
        }
    }

    #[test]
    fn t_v2_cli_conversation_keeps_ipc_and_assistant_deadlines_distinct() {
        let parsed = Cli::try_parse_from([
            "unleash",
            "--timeout-ms",
            "80000",
            "conversation",
            "send",
            "--conversation-id",
            "00000000-0000-4000-8000-000000000102",
            "--expected-revision",
            "0",
            "--body",
            "Question",
            "--profile-id",
            "00000000-0000-4000-8000-000000000103",
            "--profile-version",
            "2",
        ])
        .unwrap();
        assert_eq!(parsed.timeout_ms, 80_000);
        let Commands::Conversation {
            action: ConversationCommand::Send(args),
        } = parsed.command
        else {
            panic!("send attendu");
        };
        let envelope = args.command(AuthorityGeneration::from_u128(1)).unwrap();
        assert_eq!(
            envelope
                .payload
                .get("assistant_request")
                .and_then(|request| request.get("timeout_ms")),
            Some(&json!(60_000))
        );
    }

    #[test]
    fn t_v2_cli_conversation_show_accepts_daemon_cursor() {
        Cli::try_parse_from([
            "unleash",
            "conversation",
            "show",
            "00000000-0000-4000-8000-000000000102",
            "--page-size",
            "40",
            "--cursor",
            "p_40",
        ])
        .unwrap();
    }
}
