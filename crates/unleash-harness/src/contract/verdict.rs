// SPDX-License-Identifier: Apache-2.0
//! Agrégation des résultats des règles de clôture d'un contrat.

/// Effet d'une règle sur la clôture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuleSeverity {
    /// La règle contribue au verdict et à la décision de clôture.
    Required,
    /// Le résultat reste visible dans le rapport.
    Informational,
}

/// Politique publiée pour le résultat inconnu d'une règle obligatoire.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnUnknown {
    /// Attendre les preuves requises.
    Block,
    /// Faire échouer l'étape.
    Fail,
}

/// Résultat d'une règle ou verdict global.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VerdictStatus {
    /// Le contrôle réussit.
    Pass,
    /// Le contrôle échoue.
    Fail,
    /// Le contrôle ne peut pas conclure.
    Unknown,
}

/// Résultat évalué d'une règle applicable à la clôture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuleResult {
    /// Caractère obligatoire ou informatif de la règle.
    pub severity: RuleSeverity,
    /// Politique sur l'inconnu publiée avec la règle.
    pub on_unknown: OnUnknown,
    /// Résultat individuel de l'évaluation.
    pub status: VerdictStatus,
}

/// Conséquence du verdict pour la clôture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompletionDecision {
    /// Le contrat permet la clôture.
    Allowed,
    /// La clôture attend des preuves.
    NeedEvidence,
    /// Le contrat impose l'échec de l'étape.
    Failed,
}

/// Agrégation des règles de clôture et conséquence prévue par le contrat.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompletionVerdict<'a> {
    status: VerdictStatus,
    completion: CompletionDecision,
    rule_results: &'a [RuleResult],
}

impl<'a> CompletionVerdict<'a> {
    /// Verdict global des règles obligatoires.
    pub const fn status(&self) -> VerdictStatus {
        self.status
    }

    /// Décision de clôture après application de la politique publiée.
    pub const fn completion(&self) -> CompletionDecision {
        self.completion
    }

    /// Résultats des règles dans l'ordre fourni.
    pub const fn rule_results(&self) -> &'a [RuleResult] {
        self.rule_results
    }
}

/// Agrège les résultats déjà évalués des règles applicables à la clôture.
///
/// Un échec obligatoire prime sur les résultats inconnus. En l'absence d'échec,
/// la politique `Fail` fait échouer la clôture tout en conservant le verdict
/// `Unknown`.
#[must_use]
pub fn evaluate_completion(rules: &[RuleResult]) -> CompletionVerdict<'_> {
    let mut status = VerdictStatus::Pass;
    let mut completion = CompletionDecision::Allowed;

    for rule in rules {
        if rule.severity == RuleSeverity::Informational {
            continue;
        }

        match rule.status {
            VerdictStatus::Pass => {}
            VerdictStatus::Fail => {
                status = VerdictStatus::Fail;
                completion = CompletionDecision::Failed;
                break;
            }
            VerdictStatus::Unknown => {
                status = VerdictStatus::Unknown;
                if rule.on_unknown == OnUnknown::Fail {
                    completion = CompletionDecision::Failed;
                } else if completion == CompletionDecision::Allowed {
                    completion = CompletionDecision::NeedEvidence;
                }
            }
        }
    }

    CompletionVerdict {
        status,
        completion,
        rule_results: rules,
    }
}
