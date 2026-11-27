//! Contrôle des références internes à une définition (REQ-COMP-003).

use std::collections::BTreeSet;

use crate::ast::{ActionInput, Definition, Guard, Node, NodeKind};
use crate::values::{Identifier, ProjectionPath, Root};

/// Diagnostic de référence localisé dans la définition source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalReferenceDiagnostic {
    /// JSON Pointer du champ concerné dans la définition.
    pub pointer: String,
    /// Nature du problème local.
    pub problem: LocalReferenceProblem,
}

/// Incohérence entre une déclaration et les références locales au workflow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalReferenceProblem {
    /// Identifiant de nœud déclaré plus d'une fois.
    DuplicateNode(Identifier),
    /// Slot de binding absent de la définition.
    UnknownBinding(Identifier),
    /// Identifiant de nœud absent de la définition.
    UnknownNode {
        /// Identifiant lu dans le pointeur de projection.
        node_id: String,
        /// Projection dans laquelle le chemin lit le nœud.
        root: Root,
    },
}

/// Vérifie l'unicité des nœuds et l'existence des références internes.
///
/// Les diagnostics suivent le préordre du corps et des gardes. Dans un choix,
/// chaque garde précède sa branche. Les entrées d'action suivent l'ordre
/// des noms de leur table. La garde de réussite vient après le corps.
///
/// Une liste vide établit l'unicité des nœuds et l'existence locale des
/// références. Les portées et le catalogue relèvent des validations suivantes.
#[must_use]
pub fn validate_local_references(definition: &Definition) -> Vec<LocalReferenceDiagnostic> {
    // Une référence à une déclaration plus loin dans le corps existe
    // localement. La domination de cette lecture est vérifiée séparément.
    let declared = definition
        .body()
        .walk()
        .map(|node| node.id().as_str())
        .collect();
    let mut validation = Validation {
        definition,
        declared,
        seen: BTreeSet::new(),
        diagnostics: Vec::new(),
    };
    validation.node(definition.body(), "/body");
    validation.guard(definition.success_when(), "/completion/success_when");
    validation.diagnostics
}

struct Validation<'a> {
    definition: &'a Definition,
    declared: BTreeSet<&'a str>,
    seen: BTreeSet<&'a str>,
    diagnostics: Vec<LocalReferenceDiagnostic>,
}

impl<'a> Validation<'a> {
    fn node(&mut self, node: &'a Node, pointer: &str) {
        if !self.seen.insert(node.id().as_str()) {
            self.diagnose(
                format!("{pointer}/id"),
                LocalReferenceProblem::DuplicateNode(node.id().clone()),
            );
        }
        match node.kind() {
            NodeKind::Task(task) => {
                if self.definition.binding(task.binding()).is_none() {
                    self.diagnose(
                        format!("{pointer}/binding"),
                        LocalReferenceProblem::UnknownBinding(task.binding().clone()),
                    );
                }
            }
            NodeKind::Sequence(sequence) => {
                self.children(sequence.steps(), &format!("{pointer}/steps"));
            }
            NodeKind::Parallel(parallel) => {
                self.children(parallel.branches(), &format!("{pointer}/branches"));
            }
            NodeKind::Choice(choice) => {
                for (index, case) in choice.cases().enumerate() {
                    let case_pointer = format!("{pointer}/cases/{index}");
                    self.guard(case.when(), &format!("{case_pointer}/when"));
                    self.node(case.then(), &format!("{case_pointer}/then"));
                }
                self.node(choice.otherwise(), &format!("{pointer}/otherwise"));
            }
            NodeKind::Repeat(repeat) => {
                self.node(repeat.body(), &format!("{pointer}/body"));
                self.guard(repeat.until(), &format!("{pointer}/until"));
            }
            NodeKind::Action(action) => {
                for (name, input) in action.inputs() {
                    if let ActionInput::Path { path } = input {
                        let token = name.replace('~', "~0").replace('/', "~1");
                        self.path(path, format!("{pointer}/inputs/{token}/path"));
                    }
                }
            }
            NodeKind::ForEach(iteration) => {
                self.path(iteration.items_path(), format!("{pointer}/items/path"));
                self.node(iteration.body(), &format!("{pointer}/body"));
                if let Some(after_batch) = iteration.after_batch() {
                    self.node(after_batch, &format!("{pointer}/after_batch"));
                }
            }
            NodeKind::Fail(_) => {}
        }
    }

    fn children(&mut self, nodes: impl Iterator<Item = &'a Node>, pointer: &str) {
        for (index, node) in nodes.enumerate() {
            self.node(node, &format!("{pointer}/{index}"));
        }
    }

    fn guard(&mut self, guard: &Guard, pointer: &str) {
        match guard {
            Guard::Eq { path, .. }
            | Guard::Ne { path, .. }
            | Guard::Lt { path, .. }
            | Guard::Lte { path, .. }
            | Guard::Gt { path, .. }
            | Guard::Gte { path, .. }
            | Guard::In { path, .. }
            | Guard::Exists { path } => self.path(path, format!("{pointer}/path")),
            Guard::All { terms } | Guard::Any { terms } => {
                for (index, term) in terms.iter().enumerate() {
                    self.guard(term, &format!("{pointer}/terms/{index}"));
                }
            }
            Guard::Not { term } => self.guard(term, &format!("{pointer}/term")),
        }
    }

    fn path(&mut self, path: &ProjectionPath, pointer: String) {
        let root = path.root();
        if !matches!(root, Root::Results | Root::Items) {
            return;
        }
        // La racine seule désigne la projection entière. Dans un chemin
        // de nœud, le premier segment après la racine porte son identifiant.
        if let Some(token) = path.as_str().split('/').nth(2)
            && !self.declared.contains(token)
        {
            // Les identifiants déclarables ne contiennent ni ~ ni /.
            let node_id = token.replace("~1", "/").replace("~0", "~");
            self.diagnose(
                pointer,
                LocalReferenceProblem::UnknownNode { node_id, root },
            );
        }
    }

    fn diagnose(&mut self, pointer: String, problem: LocalReferenceProblem) {
        self.diagnostics
            .push(LocalReferenceDiagnostic { pointer, problem });
    }
}
