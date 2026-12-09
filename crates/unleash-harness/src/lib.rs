// SPDX-License-Identifier: Apache-2.0
//! # unleash-harness
//!
//! Responsabilité exclusive : machine d'état **pure** du daemon — moteur de workflow
//! (reducer, dispatch, automatisations), compilateur de workflow, moteur de contrats et
//! règles d'orchestration hiérarchique. Un seul moteur : aucune seconde logique dans les prompts.
//!
//! La crate ne fait aucune I/O : ni réseau, ni horloge, ni aléa, ni système de fichiers, ni
//! appel de modèle. Elle reçoit des octets et applique son propre décodage strict et borné
//! ([`ast::decode`]) ; elle ne dépend ni de `unleash-protocol` ni de `unleash-store`.
//!
//! Dépendances admises : `unleash-domain` et la sérialisation. Le dossier de conception
//! `.claude/` n'est lu que par les tests : le produit ne le lit jamais à l'exécution.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod ast;
pub mod compiler;
pub mod contract;
pub mod engine;
pub mod intent_compiler;
pub mod orchestration;
pub mod profile;
pub mod templates;
pub mod values;
