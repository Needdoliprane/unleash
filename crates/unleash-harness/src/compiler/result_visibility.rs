//! Visibilité des résultats et des données d'itération du workflow (REQ-COMP-004).

use std::collections::BTreeMap;

use crate::ast::{ActionInput, Definition, Guard, Node, NodeKind};
use crate::values::{Identifier, ProjectionPath, Root};

/// Diagnostic de portée d'une lecture de résultat ou de donnée d'itération.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResultVisibilityDiagnostic {
    /// JSON Pointer du chemin de lecture dans la définition source.
    pub pointer: String,
    /// Cause et, lorsqu'il est nommé, identifiant du nœud demandé.
    pub problem: ResultVisibilityProblem,
}

/// Cause de l'indisponibilité d'une lecture dans la projection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResultVisibilityProblem {
    /// Le producteur n'est pas garanti terminé au point de lecture.
    NotDominated(Identifier),
    /// Le producteur appartient à une branche parallèle hors de la portée du lecteur.
    CrossBranchRead(Identifier),
    /// Le résultat ou le champ demandé est indisponible dans la portée d'itération du lecteur.
    IterationLocalRead(Identifier),
    /// Une lecture de `/items` doit nommer une boucle.
    ItemReadRequiresLoop,
}

/// Vérifie la disponibilité des résultats nommés et des données d'itération lus par la définition.
///
/// À appeler après [`super::validate_local_references`], qui contrôle
/// l'unicité et l'existence des identifiants. La visibilité dépend de l'ordre
/// des nœuds et de leurs portées lexicales. Chaque alternative est examinée.
/// Les diagnostics suivent l'ordre des lectures dans le parcours du corps,
/// puis dans la garde de réussite.
#[must_use]
pub fn validate_result_visibility(definition: &Definition) -> Vec<ResultVisibilityDiagnostic> {
    let mut analysis = Analysis::default();
    analysis.node(definition.body(), "/body");
    analysis.guard(definition.success_when(), "/completion/success_when");
    analysis.diagnostics()
}

/// Les branches et les portées d'itération délimitent les résultats visibles.
/// Les deux portées de `for_each` portent aussi l'identifiant du frame lisible.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Scope<'a> {
    Choice(&'a Identifier),
    Parallel(&'a Identifier),
    Repeat(&'a Identifier),
    ForEachBody(&'a Identifier),
    ForEachBatch(&'a Identifier),
}

struct Producer<'a> {
    id: &'a Identifier,
    scope: Vec<Scope<'a>>,
    completed_at: usize,
}

enum Read<'a> {
    Result(ResultRead<'a>),
    InvalidItem(ResultVisibilityDiagnostic),
}

struct ResultRead<'a> {
    node_id: &'a str,
    pointer: String,
    scope: Vec<Scope<'a>>,
    completed_count: usize,
}

#[derive(Default)]
struct Analysis<'a> {
    producers: BTreeMap<&'a str, Producer<'a>>,
    reads: Vec<Read<'a>>,
    scope: Vec<Scope<'a>>,
}

impl<'a> Analysis<'a> {
    fn node(&mut self, node: &'a Node, pointer: &str) {
        match node.kind() {
            NodeKind::Sequence(sequence) => {
                for (index, step) in sequence.steps().enumerate() {
                    self.node(step, &format!("{pointer}/steps/{index}"));
                }
            }
            NodeKind::Parallel(parallel) => {
                for (index, branch) in parallel.branches().enumerate() {
                    self.in_scope(Scope::Parallel(branch.id()), |analysis| {
                        analysis.node(branch, &format!("{pointer}/branches/{index}"));
                    });
                }
            }
            NodeKind::Choice(choice) => {
                for (index, case) in choice.cases().enumerate() {
                    let case_pointer = format!("{pointer}/cases/{index}");
                    self.guard(case.when(), &format!("{case_pointer}/when"));
                    let branch = case.then();
                    self.in_scope(Scope::Choice(branch.id()), |analysis| {
                        analysis.node(branch, &format!("{case_pointer}/then"));
                    });
                }
                let otherwise = choice.otherwise();
                self.in_scope(Scope::Choice(otherwise.id()), |analysis| {
                    analysis.node(otherwise, &format!("{pointer}/otherwise"));
                });
            }
            NodeKind::Repeat(repeat) => {
                let body = repeat.body();
                self.in_scope(Scope::Repeat(body.id()), |analysis| {
                    analysis.node(body, &format!("{pointer}/body"));
                    analysis.guard(repeat.until(), &format!("{pointer}/until"));
                });
            }
            NodeKind::ForEach(iteration) => {
                self.path(iteration.items_path(), format!("{pointer}/items/path"));
                let body = iteration.body();
                self.in_scope(Scope::ForEachBody(node.id()), |analysis| {
                    analysis.node(body, &format!("{pointer}/body"));
                });
                if let Some(after_batch) = iteration.after_batch() {
                    self.in_scope(Scope::ForEachBatch(node.id()), |analysis| {
                        analysis.node(after_batch, &format!("{pointer}/after_batch"));
                    });
                }
            }
            NodeKind::Action(action) => {
                for (name, input) in action.inputs() {
                    if let ActionInput::Path { path } = input {
                        let token = name.replace('~', "~0").replace('/', "~1");
                        self.path(path, format!("{pointer}/inputs/{token}/path"));
                    }
                }
            }
            NodeKind::Task(_) | NodeKind::Fail(_) => {}
        }

        // Le rang situe la fin du producteur. La portée exclut les branches
        // et itérations dont le parcours statique précède seulement la lecture.
        let producer = Producer {
            id: node.id(),
            scope: self.scope.clone(),
            completed_at: self.producers.len() + 1,
        };
        self.producers.entry(node.id().as_str()).or_insert(producer);
    }

    fn in_scope(&mut self, scope: Scope<'a>, visit: impl FnOnce(&mut Self)) {
        self.scope.push(scope);
        visit(self);
        let _ = self.scope.pop();
    }

    fn guard(&mut self, guard: &'a Guard, pointer: &str) {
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

    fn path(&mut self, path: &'a ProjectionPath, pointer: String) {
        let mut tokens = path.as_str().split('/').skip(2);
        let node_id = tokens.next();
        match (path.root(), node_id) {
            (Root::Results, Some(node_id)) => self.reads.push(Read::Result(ResultRead {
                node_id,
                pointer,
                scope: self.scope.clone(),
                completed_count: self.producers.len(),
            })),
            (Root::Items, node_id) => {
                if let Some(problem) = self.item_problem(node_id, tokens.next()) {
                    let diagnostic = ResultVisibilityDiagnostic { pointer, problem };
                    self.reads.push(Read::InvalidItem(diagnostic));
                }
            }
            _ => {}
        }
    }

    fn item_problem(
        &self,
        node_id: Option<&str>,
        field: Option<&str>,
    ) -> Option<ResultVisibilityProblem> {
        let Some(node_id) = node_id else {
            return Some(ResultVisibilityProblem::ItemReadRequiresLoop);
        };
        // Chaque frame de boucle englobant garde les champs de sa phase,
        // même lorsque la lecture se trouve dans une autre boucle.
        let visible = self.scope.iter().any(|scope| match scope {
            Scope::ForEachBody(id) if id.as_str() == node_id => {
                matches!(
                    field,
                    None | Some("value" | "index" | "item_digest" | "data_revision_ref")
                )
            }
            Scope::ForEachBatch(id) if id.as_str() == node_id => field == Some("batch"),
            _ => false,
        });
        if visible {
            return None;
        }
        node_id
            .parse()
            .ok()
            .map(ResultVisibilityProblem::IterationLocalRead)
    }

    fn diagnostics(self) -> Vec<ResultVisibilityDiagnostic> {
        self.reads
            .into_iter()
            .filter_map(|read| {
                let read = match read {
                    Read::Result(read) => read,
                    Read::InvalidItem(diagnostic) => return Some(diagnostic),
                };
                let producer = self.producers.get(read.node_id)?;
                let shared_scopes = producer
                    .scope
                    .iter()
                    .zip(&read.scope)
                    .take_while(|(producer_scope, read_scope)| producer_scope == read_scope)
                    .count();
                let id = producer.id;
                let problem = match producer.scope.get(shared_scopes) {
                    Some(Scope::Parallel(_)) => {
                        ResultVisibilityProblem::CrossBranchRead(id.clone())
                    }
                    Some(Scope::Repeat(_) | Scope::ForEachBody(_) | Scope::ForEachBatch(_)) => {
                        ResultVisibilityProblem::IterationLocalRead(id.clone())
                    }
                    None if producer.completed_at <= read.completed_count => return None,
                    Some(Scope::Choice(_)) | None => {
                        ResultVisibilityProblem::NotDominated(id.clone())
                    }
                };
                Some(ResultVisibilityDiagnostic {
                    pointer: read.pointer,
                    problem,
                })
            })
            .collect()
    }
}
