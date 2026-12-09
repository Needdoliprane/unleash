// SPDX-License-Identifier: Apache-2.0
//! Tranche TR-D — `hierarchy::check` : trois niveaux (`N+2`, `N+1`, `N`), owner unique, ni cycle ni quatrième niveau (`INV-015`, `ADR-12`, `REQ-ORCH-001`, `REQ-ORCH-002`).

use std::collections::BTreeSet;

use thiserror::Error;
use unleash_domain::{AgentId, AgentLevel, AgentState, MissionId, ProjectId};

/// Profondeur maximale autorisée dans l'arbre hiérarchique des agents (`N+2` -> `N+1` -> `N`).
pub const MAX_HIERARCHY_LEVELS: usize = 3;

/// Rang ordinal strict d'un niveau (`N=0 < N+1=1 < N+2=2`).
#[must_use]
pub const fn level_rank(level: AgentLevel) -> u8 {
    match level {
        AgentLevel::N => 0,
        AgentLevel::NPlus1 => 1,
        AgentLevel::NPlus2 => 2,
    }
}

/// Analyse la représentation textuelle canonique d'un niveau (`N`, `N+1`, `N+2`).
///
/// Refuse tout quatrième niveau (ex: `N+3`, `N-1`) avec [`HierarchyError::FourthLevelForbidden`].
///
/// # Errors
/// Retourne [`HierarchyError`] si la chaîne désigne un 4e niveau ou un niveau inconnu.
pub fn parse_level(raw: &str) -> Result<AgentLevel, HierarchyError> {
    match raw {
        "N" => Ok(AgentLevel::N),
        "N+1" => Ok(AgentLevel::NPlus1),
        "N+2" => Ok(AgentLevel::NPlus2),
        other if looks_like_extra_level(other) => Err(HierarchyError::FourthLevelForbidden {
            reason: format!(
                "le niveau '{other}' dépasse la limite stricte de {MAX_HIERARCHY_LEVELS} niveaux (N+2/N+1/N)"
            ),
        }),
        other => Err(HierarchyError::UnknownLevel {
            level: other.to_owned(),
        }),
    }
}

fn looks_like_extra_level(raw: &str) -> bool {
    if let Some(rest) = raw.strip_prefix("N+") {
        return rest.parse::<u32>().is_ok_and(|n| n >= 3);
    }
    if let Some(rest) = raw.strip_prefix("N-") {
        return rest.parse::<u32>().is_ok_and(|n| n >= 1);
    }
    false
}

/// Nœud logique d'agent inspecté dans le graphe organisationnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentNode {
    /// Identifiant de l'agent.
    pub agent_id: AgentId,
    /// Niveau hiérarchique.
    pub level: AgentLevel,
    /// État courant dans son cycle de vie.
    pub state: AgentState,
    /// Projet de rattachement éventuel (`None` pour un `N+2` global).
    pub project_id: Option<ProjectId>,
    /// Parent organisationnel direct éventuel.
    pub organization_parent_id: Option<AgentId>,
}

/// Autorité appelante vérifiée côté serveur pour une création ou mutation d'arbre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreatorAuthority {
    /// Opérateur humain authentifié.
    HumanOperator,
    /// Agent principal résolu côté serveur depuis son principal actif.
    Agent {
        /// Identifiant de l'agent appelant.
        agent_id: AgentId,
        /// Niveau vérifié de l'agent appelant.
        level: AgentLevel,
        /// État courant de l'agent appelant.
        state: AgentState,
        /// Projet éventuel de l'agent appelant.
        project_id: Option<ProjectId>,
    },
}

/// Propriétaire effectif courant d'une mission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectiveMissionOwner {
    /// Aucun propriétaire agent assigné jusqu'ici.
    Unassigned,
    /// Propriétaire humain explicite sans owner agent attribué.
    HumanPrincipal(String),
    /// Un unique agent propriétaire effectif est déjà en place.
    Agent(AgentId),
}

/// Vue de propriété d'une mission contrôlée lors de la délégation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissionOwnershipSpec {
    /// Identifiant de la mission.
    pub mission_id: MissionId,
    /// Projet propriétaire de la mission.
    pub project_id: ProjectId,
    /// Propriétaire effectif courant.
    pub current_effective_owner: EffectiveMissionOwner,
    /// Leader agent actuel éventuel de la mission.
    pub current_leader_agent_id: Option<AgentId>,
}

/// Mutation candidate sur l'arbre hiérarchique `N+2 / N+1 / N`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HierarchyMutation<'a> {
    /// Création d'un nouvel agent (`CreateAgent`).
    CreateAgent {
        /// Nouvel identifiant d'agent cible.
        new_agent_id: AgentId,
        /// Niveau demandé pour le nouvel agent.
        new_level: AgentLevel,
        /// Projet cible éventuel.
        target_project_id: Option<ProjectId>,
        /// Parent organisationnel demandé.
        organization_parent_id: Option<AgentId>,
        /// Agent propriétaire effectif de la mission pour cette délégation.
        owner_agent_id: Option<AgentId>,
        /// Autorité appelante vérifiée côté serveur.
        creator: &'a CreatorAuthority,
        /// Mission associée lorsque la création est rattachée à une mission.
        mission: Option<&'a MissionOwnershipSpec>,
        /// Chaîne des ancêtres ordonnée de bas en haut en partant de `organization_parent_id`.
        ancestor_chain: &'a [AgentNode],
        /// Enregistrement du propriétaire proposé s'il existe.
        proposed_owner_node: Option<&'a AgentNode>,
    },
    /// Réattachement organisationnel d'un agent existant (`RequestAgentReassignment`).
    ReparentAgent {
        /// Agent ciblé.
        agent: &'a AgentNode,
        /// Nouveau parent organisationnel.
        new_parent_id: AgentId,
        /// Chaîne des ancêtres ordonnée de bas en haut en partant de `new_parent_id`.
        ancestor_chain: &'a [AgentNode],
        /// Profondeur maximale des descendants actuels de `agent` (`0` pour une feuille).
        descendant_max_depth: usize,
        /// Niveaux des enfants directs de `agent`.
        child_levels: &'a [AgentLevel],
    },
}

/// Résultat validé d'une vérification hiérarchique.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckedHierarchy {
    /// Profondeur effective dans l'arbre (`1..=3`).
    pub depth: usize,
    /// Niveau vérifié du nœud ciblé.
    pub effective_level: AgentLevel,
    /// Agent propriétaire effectif vérifié si applicable.
    pub effective_owner: Option<AgentId>,
}

/// Erreur métier pure émise par [`check`] et [`parse_level`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HierarchyError {
    /// Chaîne de niveau inconnue hors `{N, N+1, N+2}`.
    #[error("niveau hiérarchique inconnu : '{level}'")]
    UnknownLevel {
        /// Chaîne reçue.
        level: String,
    },
    /// Tentative de créer un quatrième niveau ou de placer un enfant sous `N`.
    #[error("quatrième niveau interdit : {reason}")]
    FourthLevelForbidden {
        /// Détail précis de la violation de profondeur.
        reason: String,
    },
    /// Cycle direct ou transitif détecté dans l'arbre organisationnel.
    #[error("cycle détecté dans la hiérarchie organisationnelle : {reason}")]
    CycleDetected {
        /// Détail du cycle.
        reason: String,
    },
    /// Rang hiérarchique invalide entre parent et enfant (`rank(parent) <= rank(enfant)`).
    #[error(
        "hiérarchie invalide : le parent ({parent_level}) doit être strictement supérieur à ({child_level})"
    )]
    InvalidParentRank {
        /// Niveau du parent.
        parent_level: AgentLevel,
        /// Niveau de l'enfant.
        child_level: AgentLevel,
    },
    /// Parent organisationnel absent du graphe.
    #[error("parent organisationnel {parent_id} introuvable")]
    MissingParent {
        /// Identifiant manquant.
        parent_id: AgentId,
    },
    /// Parent ou ancêtre déjà retiré.
    #[error("parent organisationnel {parent_id} retiré")]
    RetiredParent {
        /// Identifiant du parent retiré.
        parent_id: AgentId,
    },
    /// L'agent cible lui-même est déjà retiré.
    #[error("agent cible {agent_id} retiré et immuable")]
    RetiredTargetAgent {
        /// Identifiant de l'agent retiré.
        agent_id: AgentId,
    },
    /// Délégation d'un agent `N` sans mission ni propriétaire effectif.
    #[error("owner_agent_id manquant ou introuvable pour cette délégation")]
    MissingOwner,
    /// Délégation d'un agent `N` sans mission rattachée.
    #[error("un agent de niveau N ne peut pas être créé sans mission")]
    MissingMissionForLevelN,
    /// Deux propriétaires effectifs concurrents ou incompatibles sur la même mission.
    #[error(
        "owner effectif unique violé sur mission {mission_id} : existant {existing_owner}, demandé {requested_owner}"
    )]
    MultipleEffectiveOwners {
        /// Mission concernée.
        mission_id: MissionId,
        /// Owner déjà en place.
        existing_owner: AgentId,
        /// Owner conflictuel demandé.
        requested_owner: AgentId,
    },
    /// Un agent de niveau `N` ne peut jamais être owner d'une mission.
    #[error("un agent de niveau N ({agent_id}) ne peut pas être owner d'une mission")]
    OwnerCannotBeLevelN {
        /// Identifiant de l'agent `N`.
        agent_id: AgentId,
    },
    /// L'agent owner proposé est retiré.
    #[error("owner proposé {owner_id} retiré")]
    RetiredOwner {
        /// Identifiant de l'owner retiré.
        owner_id: AgentId,
    },
    /// L'autorité appelante n'a pas le droit de créer un agent (`N` ou `N+1` ou retiré).
    #[error("autorité non habilitée à créer ou déléguer un agent : {reason}")]
    CreatorNotAuthorized {
        /// Détail du refus d'autorité.
        reason: String,
    },
    /// Incohérence de projet entre mission, parent, owner et nouvel agent.
    #[error("incohérence de projet dans la hiérarchie : {reason}")]
    ProjectScopeMismatch {
        /// Détail de l'incohérence de portée.
        reason: String,
    },
}

/// Vérifie purement la validité structurelle d'une mutation hiérarchique (`INV-015`, `ADR-12`).
///
/// Contrôle :
/// - l'absence de cycle direct ou transitif ;
/// - le plafond strict de 3 niveaux (`N+2 > N+1 > N`, interdisant tout enfant sous `N` ou 4e niveau) ;
/// - l'unicité de l'owner effectif de la mission ;
/// - la cohérence de portée projet et d'état non retiré des participants.
///
/// # Errors
/// Retourne [`HierarchyError`] dès qu'une règle d'arbre, d'autorité ou d'unicité d'owner est violée.
pub fn check(mutation: &HierarchyMutation<'_>) -> Result<CheckedHierarchy, HierarchyError> {
    match mutation {
        HierarchyMutation::CreateAgent {
            new_agent_id,
            new_level,
            target_project_id,
            organization_parent_id,
            owner_agent_id,
            creator,
            mission,
            ancestor_chain,
            proposed_owner_node,
        } => check_create_agent(&CreateCheckContext {
            new_agent_id: *new_agent_id,
            new_level: *new_level,
            target_project_id: *target_project_id,
            organization_parent_id: *organization_parent_id,
            owner_agent_id: *owner_agent_id,
            creator,
            mission: *mission,
            ancestor_chain,
            proposed_owner_node: *proposed_owner_node,
        }),
        HierarchyMutation::ReparentAgent {
            agent,
            new_parent_id,
            ancestor_chain,
            descendant_max_depth,
            child_levels,
        } => check_reparent_agent(
            agent,
            *new_parent_id,
            ancestor_chain,
            *descendant_max_depth,
            child_levels,
        ),
    }
}

struct CreateCheckContext<'a> {
    new_agent_id: AgentId,
    new_level: AgentLevel,
    target_project_id: Option<ProjectId>,
    organization_parent_id: Option<AgentId>,
    owner_agent_id: Option<AgentId>,
    creator: &'a CreatorAuthority,
    mission: Option<&'a MissionOwnershipSpec>,
    ancestor_chain: &'a [AgentNode],
    proposed_owner_node: Option<&'a AgentNode>,
}

fn check_create_agent(ctx: &CreateCheckContext<'_>) -> Result<CheckedHierarchy, HierarchyError> {
    validate_creator(ctx.creator, ctx.new_level, ctx.target_project_id)?;

    let depth = validate_ancestors(
        ctx.new_agent_id,
        ctx.new_level,
        ctx.organization_parent_id,
        ctx.target_project_id,
        ctx.ancestor_chain,
        0,
    )?;

    if ctx.new_level == AgentLevel::N && ctx.mission.is_none() {
        return Err(HierarchyError::MissingMissionForLevelN);
    }

    let effective_owner = if let Some(mission) = ctx.mission {
        if ctx.target_project_id != Some(mission.project_id) {
            return Err(HierarchyError::ProjectScopeMismatch {
                reason: format!(
                    "projet cible {:?} différent du projet {} de la mission {}",
                    ctx.target_project_id, mission.project_id, mission.mission_id
                ),
            });
        }
        let requested_owner = ctx.owner_agent_id.ok_or(HierarchyError::MissingOwner)?;
        let owner_node = ctx
            .proposed_owner_node
            .ok_or(HierarchyError::MissingOwner)?;
        if owner_node.agent_id != requested_owner {
            return Err(HierarchyError::MissingOwner);
        }
        if owner_node.state == AgentState::Retired {
            return Err(HierarchyError::RetiredOwner {
                owner_id: requested_owner,
            });
        }
        if owner_node.level == AgentLevel::N {
            return Err(HierarchyError::OwnerCannotBeLevelN {
                agent_id: requested_owner,
            });
        }
        if let Some(owner_proj) = owner_node.project_id
            && owner_proj != mission.project_id
        {
            return Err(HierarchyError::ProjectScopeMismatch {
                reason: format!(
                    "owner {} appartient au projet {} != {}",
                    requested_owner, owner_proj, mission.project_id
                ),
            });
        }
        verify_single_mission_owner(mission, requested_owner, ctx.creator)?;
        let owner_in_lineage = requested_owner == ctx.new_agent_id
            || ctx
                .ancestor_chain
                .iter()
                .any(|node| node.agent_id == requested_owner);
        if !owner_in_lineage {
            return Err(HierarchyError::CreatorNotAuthorized {
                reason: format!(
                    "owner proposé {requested_owner} absent de la lignée hiérarchique du nouvel agent {}",
                    ctx.new_agent_id
                ),
            });
        }
        Some(requested_owner)
    } else {
        ctx.owner_agent_id
    };

    Ok(CheckedHierarchy {
        depth,
        effective_level: ctx.new_level,
        effective_owner,
    })
}

fn check_reparent_agent(
    agent: &AgentNode,
    new_parent_id: AgentId,
    ancestor_chain: &[AgentNode],
    descendant_max_depth: usize,
    child_levels: &[AgentLevel],
) -> Result<CheckedHierarchy, HierarchyError> {
    if agent.state == AgentState::Retired {
        return Err(HierarchyError::RetiredTargetAgent {
            agent_id: agent.agent_id,
        });
    }
    let depth = validate_ancestors(
        agent.agent_id,
        agent.level,
        Some(new_parent_id),
        agent.project_id,
        ancestor_chain,
        descendant_max_depth,
    )?;
    if depth.saturating_add(descendant_max_depth) > MAX_HIERARCHY_LEVELS {
        return Err(HierarchyError::FourthLevelForbidden {
            reason: format!(
                "le réattachement porterait la profondeur totale à {} (> {MAX_HIERARCHY_LEVELS})",
                depth.saturating_add(descendant_max_depth)
            ),
        });
    }
    let self_rank = level_rank(agent.level);
    for child_level in child_levels {
        if level_rank(*child_level) >= self_rank {
            return Err(HierarchyError::InvalidParentRank {
                parent_level: agent.level,
                child_level: *child_level,
            });
        }
    }
    Ok(CheckedHierarchy {
        depth,
        effective_level: agent.level,
        effective_owner: None,
    })
}

fn validate_creator(
    creator: &CreatorAuthority,
    new_level: AgentLevel,
    target_project_id: Option<ProjectId>,
) -> Result<(), HierarchyError> {
    match creator {
        CreatorAuthority::HumanOperator => Ok(()),
        CreatorAuthority::Agent {
            agent_id,
            level,
            state,
            project_id,
        } => {
            if *state == AgentState::Retired {
                return Err(HierarchyError::CreatorNotAuthorized {
                    reason: format!("l'agent créateur {agent_id} est retiré"),
                });
            }
            if *level != AgentLevel::NPlus2 {
                return Err(HierarchyError::CreatorNotAuthorized {
                    reason: format!(
                        "un agent de niveau {level} ({agent_id}) ne peut pas créer d'agent ({new_level})"
                    ),
                });
            }
            if let Some(creator_project) = project_id
                && target_project_id != Some(*creator_project)
            {
                return Err(HierarchyError::ProjectScopeMismatch {
                    reason: format!(
                        "créateur {agent_id} restreint au projet {creator_project} != {target_project_id:?}"
                    ),
                });
            }
            Ok(())
        }
    }
}

fn validate_ancestors(
    subject_id: AgentId,
    subject_level: AgentLevel,
    organization_parent_id: Option<AgentId>,
    target_project_id: Option<ProjectId>,
    ancestor_chain: &[AgentNode],
    additional_descendant_depth: usize,
) -> Result<usize, HierarchyError> {
    let Some(parent_id) = organization_parent_id else {
        if subject_level != AgentLevel::NPlus2 && !ancestor_chain.is_empty() {
            return Err(HierarchyError::CycleDetected {
                reason: "chaîne d'ancêtres fournie sans parent organisationnel".to_owned(),
            });
        }
        return Ok(1);
    };

    if parent_id == subject_id {
        return Err(HierarchyError::CycleDetected {
            reason: format!("auto-parenté interdite sur {subject_id}"),
        });
    }

    let Some(immediate_parent) = ancestor_chain.first() else {
        return Err(HierarchyError::MissingParent { parent_id });
    };
    if immediate_parent.agent_id != parent_id {
        return Err(HierarchyError::MissingParent { parent_id });
    }

    validate_ancestor_links(subject_id, parent_id, target_project_id, ancestor_chain)?;

    let tier_ancestors = match ancestor_chain.split_last() {
        Some((last, prefix))
            if is_global_n2_cap(subject_level, target_project_id, prefix, last) =>
        {
            prefix
        }
        _ => ancestor_chain,
    };

    let chain_depth = tier_ancestors.len().saturating_add(1);
    let total_depth = chain_depth.saturating_add(additional_descendant_depth);
    if immediate_parent.level == AgentLevel::N {
        return Err(HierarchyError::FourthLevelForbidden {
            reason: format!(
                "impossible de créer un descendant sous l'agent de feuille N {}",
                immediate_parent.agent_id
            ),
        });
    }
    if total_depth > MAX_HIERARCHY_LEVELS {
        return Err(HierarchyError::FourthLevelForbidden {
            reason: format!(
                "profondeur résultante {total_depth} supérieure aux {MAX_HIERARCHY_LEVELS} niveaux autorisés"
            ),
        });
    }

    let mut prev_rank = level_rank(subject_level);
    for node in tier_ancestors {
        let anc_rank = level_rank(node.level);
        if anc_rank <= prev_rank {
            let child_lvl = if node.agent_id == parent_id {
                subject_level
            } else {
                AgentLevel::NPlus1
            };
            return Err(HierarchyError::InvalidParentRank {
                parent_level: node.level,
                child_level: child_lvl,
            });
        }
        prev_rank = anc_rank;
    }

    Ok(chain_depth)
}

fn is_global_n2_cap(
    subject_level: AgentLevel,
    subject_project_id: Option<ProjectId>,
    prefix: &[AgentNode],
    last: &AgentNode,
) -> bool {
    if last.level != AgentLevel::NPlus2
        || last.project_id.is_some()
        || last.organization_parent_id.is_some()
    {
        return false;
    }
    match prefix.last() {
        Some(prev) => prev.level == AgentLevel::NPlus2 && prev.project_id.is_some(),
        None => subject_level == AgentLevel::NPlus2 && subject_project_id.is_some(),
    }
}

fn validate_ancestor_links(
    subject_id: AgentId,
    parent_id: AgentId,
    target_project_id: Option<ProjectId>,
    ancestor_chain: &[AgentNode],
) -> Result<(), HierarchyError> {
    let mut visited = BTreeSet::new();
    visited.insert(subject_id);
    let mut expected_next_id = Some(parent_id);

    for node in ancestor_chain {
        if expected_next_id != Some(node.agent_id) {
            return Err(HierarchyError::MissingParent {
                parent_id: expected_next_id.unwrap_or(parent_id),
            });
        }
        if !visited.insert(node.agent_id) {
            return Err(HierarchyError::CycleDetected {
                reason: format!("cycle transitif détecté via l'ancêtre {}", node.agent_id),
            });
        }
        if node.state == AgentState::Retired {
            return Err(HierarchyError::RetiredParent {
                parent_id: node.agent_id,
            });
        }
        if let Some(anc_proj) = node.project_id
            && let Some(target_proj) = target_project_id
            && anc_proj != target_proj
        {
            return Err(HierarchyError::ProjectScopeMismatch {
                reason: format!(
                    "parent {} du projet {anc_proj} incompatible avec le projet {target_proj}",
                    node.agent_id
                ),
            });
        }
        expected_next_id = node.organization_parent_id;
    }
    Ok(())
}

fn verify_single_mission_owner(
    mission: &MissionOwnershipSpec,
    requested_owner: AgentId,
    creator: &CreatorAuthority,
) -> Result<(), HierarchyError> {
    if let Some(existing_leader) = mission.current_leader_agent_id
        && existing_leader != requested_owner
    {
        return Err(HierarchyError::MultipleEffectiveOwners {
            mission_id: mission.mission_id,
            existing_owner: existing_leader,
            requested_owner,
        });
    }
    match &mission.current_effective_owner {
        EffectiveMissionOwner::Agent(existing) if *existing != requested_owner => {
            return Err(HierarchyError::MultipleEffectiveOwners {
                mission_id: mission.mission_id,
                existing_owner: *existing,
                requested_owner,
            });
        }
        EffectiveMissionOwner::HumanPrincipal(human_owner) => {
            if let CreatorAuthority::Agent { agent_id, .. } = creator
                && *agent_id != requested_owner
                && mission.current_leader_agent_id != Some(requested_owner)
            {
                return Err(HierarchyError::CreatorNotAuthorized {
                    reason: format!(
                        "l'agent {agent_id} ne peut désigner un autre propriétaire {requested_owner} sur la mission détenue par {human_owner}"
                    ),
                });
            }
        }
        EffectiveMissionOwner::Agent(_) | EffectiveMissionOwner::Unassigned => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> AgentId {
        AgentId::from_u128(n)
    }

    fn node(
        n: u128,
        level: AgentLevel,
        parent: Option<u128>,
        project: Option<ProjectId>,
    ) -> AgentNode {
        AgentNode {
            agent_id: id(n),
            level,
            state: AgentState::Dormant,
            project_id: project,
            organization_parent_id: parent.map(id),
        }
    }

    #[test]
    fn direct_n2_delegates_n_under_single_owner() {
        let proj = ProjectId::from_u128(1);
        let mission = MissionOwnershipSpec {
            mission_id: MissionId::from_u128(10),
            project_id: proj,
            current_effective_owner: EffectiveMissionOwner::Agent(id(100)),
            current_leader_agent_id: Some(id(100)),
        };
        let n2 = node(100, AgentLevel::NPlus2, None, Some(proj));
        let creator = CreatorAuthority::Agent {
            agent_id: id(100),
            level: AgentLevel::NPlus2,
            state: AgentState::Dormant,
            project_id: Some(proj),
        };

        let checked = check(&HierarchyMutation::CreateAgent {
            new_agent_id: id(300),
            new_level: AgentLevel::N,
            target_project_id: Some(proj),
            organization_parent_id: Some(id(100)),
            owner_agent_id: Some(id(100)),
            creator: &creator,
            mission: Some(&mission),
            ancestor_chain: &[n2],
            proposed_owner_node: Some(&node(100, AgentLevel::NPlus2, None, Some(proj))),
        })
        .unwrap();

        assert_eq!(checked.depth, 2);
        assert_eq!(checked.effective_level, AgentLevel::N);
        assert_eq!(checked.effective_owner, Some(id(100)));
    }

    #[test]
    fn rejects_fourth_level_cycle_and_multiple_owners() {
        let proj = ProjectId::from_u128(1);
        let n2 = node(100, AgentLevel::NPlus2, None, Some(proj));
        let n1 = node(200, AgentLevel::NPlus1, Some(100), Some(proj));
        let n0 = node(300, AgentLevel::N, Some(200), Some(proj));
        let creator = CreatorAuthority::Agent {
            agent_id: id(100),
            level: AgentLevel::NPlus2,
            state: AgentState::Active,
            project_id: Some(proj),
        };
        let mission = MissionOwnershipSpec {
            mission_id: MissionId::from_u128(10),
            project_id: proj,
            current_effective_owner: EffectiveMissionOwner::Agent(id(100)),
            current_leader_agent_id: Some(id(100)),
        };

        assert!(matches!(
            parse_level("N+3"),
            Err(HierarchyError::FourthLevelForbidden { .. })
        ));

        let fourth = check(&HierarchyMutation::CreateAgent {
            new_agent_id: id(400),
            new_level: AgentLevel::N,
            target_project_id: Some(proj),
            organization_parent_id: Some(id(300)),
            owner_agent_id: Some(id(100)),
            creator: &creator,
            mission: Some(&mission),
            ancestor_chain: &[n0, n1.clone(), n2.clone()],
            proposed_owner_node: Some(&n2),
        });
        assert!(matches!(
            fourth,
            Err(HierarchyError::FourthLevelForbidden { .. })
        ));

        let cycle = check(&HierarchyMutation::CreateAgent {
            new_agent_id: id(401),
            new_level: AgentLevel::N,
            target_project_id: Some(proj),
            organization_parent_id: Some(id(401)),
            owner_agent_id: Some(id(100)),
            creator: &creator,
            mission: Some(&mission),
            ancestor_chain: &[],
            proposed_owner_node: Some(&n2),
        });
        assert!(matches!(cycle, Err(HierarchyError::CycleDetected { .. })));

        let double_owner = check(&HierarchyMutation::CreateAgent {
            new_agent_id: id(402),
            new_level: AgentLevel::N,
            target_project_id: Some(proj),
            organization_parent_id: Some(id(100)),
            owner_agent_id: Some(id(200)),
            creator: &creator,
            mission: Some(&mission),
            ancestor_chain: std::slice::from_ref(&n2),
            proposed_owner_node: Some(&n1),
        });
        assert!(matches!(
            double_owner,
            Err(HierarchyError::MultipleEffectiveOwners { .. })
        ));
    }

    #[test]
    fn rejects_level_n_or_n1_creator() {
        let proj = ProjectId::from_u128(1);
        let n2 = node(100, AgentLevel::NPlus2, None, Some(proj));
        let n1 = node(200, AgentLevel::NPlus1, Some(100), Some(proj));
        let mission = MissionOwnershipSpec {
            mission_id: MissionId::from_u128(10),
            project_id: proj,
            current_effective_owner: EffectiveMissionOwner::Agent(id(100)),
            current_leader_agent_id: Some(id(100)),
        };
        for level in [AgentLevel::N, AgentLevel::NPlus1] {
            let creator = CreatorAuthority::Agent {
                agent_id: id(999),
                level,
                state: AgentState::Active,
                project_id: Some(proj),
            };
            let res = check(&HierarchyMutation::CreateAgent {
                new_agent_id: id(500),
                new_level: AgentLevel::N,
                target_project_id: Some(proj),
                organization_parent_id: Some(id(100)),
                owner_agent_id: Some(id(100)),
                creator: &creator,
                mission: Some(&mission),
                ancestor_chain: std::slice::from_ref(&n2),
                proposed_owner_node: Some(&n2),
            });
            assert!(matches!(
                res,
                Err(HierarchyError::CreatorNotAuthorized { .. })
            ));
        }
        assert_eq!(level_rank(n1.level), 1);
    }

    #[test]
    fn enforces_human_owned_delegation_single_owner_and_reparent_depth() {
        let proj = ProjectId::from_u128(1);
        let n2_a = node(100, AgentLevel::NPlus2, None, Some(proj));
        let n2_b = node(101, AgentLevel::NPlus2, None, Some(proj));
        let n1 = node(200, AgentLevel::NPlus1, Some(100), Some(proj));
        let creator_a = CreatorAuthority::Agent {
            agent_id: id(100),
            level: AgentLevel::NPlus2,
            state: AgentState::Active,
            project_id: Some(proj),
        };
        let human_mission = MissionOwnershipSpec {
            mission_id: MissionId::from_u128(20),
            project_id: proj,
            current_effective_owner: EffectiveMissionOwner::HumanPrincipal("uid:1000".to_owned()),
            current_leader_agent_id: None,
        };
        // Agent A cannot designate a third-party N+2_B on a human-owned mission.
        let hijack = check(&HierarchyMutation::CreateAgent {
            new_agent_id: id(201),
            new_level: AgentLevel::NPlus1,
            target_project_id: Some(proj),
            organization_parent_id: Some(id(101)),
            owner_agent_id: Some(id(101)),
            creator: &creator_a,
            mission: Some(&human_mission),
            ancestor_chain: std::slice::from_ref(&n2_b),
            proposed_owner_node: Some(&n2_b),
        });
        assert!(matches!(
            hijack,
            Err(HierarchyError::CreatorNotAuthorized { .. })
        ));

        // Detached owner outside ancestor_chain is also rejected.
        let detached = check(&HierarchyMutation::CreateAgent {
            new_agent_id: id(301),
            new_level: AgentLevel::N,
            target_project_id: Some(proj),
            organization_parent_id: Some(id(100)),
            owner_agent_id: Some(id(101)),
            creator: &CreatorAuthority::HumanOperator,
            mission: Some(&human_mission),
            ancestor_chain: std::slice::from_ref(&n2_a),
            proposed_owner_node: Some(&n2_b),
        });
        assert!(matches!(
            detached,
            Err(HierarchyError::CreatorNotAuthorized { .. })
        ));

        // ReparentAgent: moving N+1 (which already has an N child, depth 1) under another N+1 causes depth > 3.
        let n1_other = node(202, AgentLevel::NPlus1, Some(100), Some(proj));
        let deep_reparent = check(&HierarchyMutation::ReparentAgent {
            agent: &n1,
            new_parent_id: id(202),
            ancestor_chain: &[n1_other, n2_a],
            descendant_max_depth: 1,
            child_levels: &[AgentLevel::N],
        });
        assert!(matches!(
            deep_reparent,
            Err(HierarchyError::FourthLevelForbidden { .. })
        ));
    }

    #[test]
    fn allows_global_n2_cap_above_project_n2_and_blocks_project_n2_stacking() {
        let proj = ProjectId::from_u128(1);
        let n2_global = node(1, AgentLevel::NPlus2, None, None);
        let n2_proj = node(100, AgentLevel::NPlus2, Some(1), Some(proj));
        let n1_proj = node(200, AgentLevel::NPlus1, Some(100), Some(proj));
        let n0_proj = node(300, AgentLevel::N, Some(200), Some(proj));

        let reparent_under_n1 = check(&HierarchyMutation::ReparentAgent {
            agent: &n0_proj,
            new_parent_id: id(200),
            ancestor_chain: &[n1_proj, n2_proj.clone(), n2_global.clone()],
            descendant_max_depth: 0,
            child_levels: &[],
        })
        .unwrap();
        assert_eq!(reparent_under_n1.depth, 3);

        let project_n2_under_global = check(&HierarchyMutation::ReparentAgent {
            agent: &n2_proj,
            new_parent_id: id(1),
            ancestor_chain: &[n2_global],
            descendant_max_depth: 2,
            child_levels: &[AgentLevel::NPlus1],
        })
        .unwrap();
        assert_eq!(project_n2_under_global.depth, 1);

        // Two project-scoped N+2 agents stacked directly remains forbidden.
        let n2_other_proj = node(101, AgentLevel::NPlus2, None, Some(proj));
        let n1_under_stacked = node(201, AgentLevel::NPlus1, Some(102), Some(proj));
        let stacked = check(&HierarchyMutation::ReparentAgent {
            agent: &n2_proj,
            new_parent_id: id(101),
            ancestor_chain: &[n2_other_proj],
            descendant_max_depth: 0,
            child_levels: &[],
        });
        assert!(matches!(
            stacked,
            Err(HierarchyError::InvalidParentRank { .. })
        ));

        let n0_stacked = check(&HierarchyMutation::ReparentAgent {
            agent: &n0_proj,
            new_parent_id: id(201),
            ancestor_chain: &[
                n1_under_stacked,
                node(102, AgentLevel::NPlus2, Some(103), Some(proj)),
                node(103, AgentLevel::NPlus2, None, Some(proj)),
            ],
            descendant_max_depth: 0,
            child_levels: &[],
        });
        assert!(matches!(
            n0_stacked,
            Err(HierarchyError::FourthLevelForbidden { .. })
        ));
    }
}
