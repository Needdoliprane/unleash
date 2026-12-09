// SPDX-License-Identifier: Apache-2.0
//! Contrôle structurel des trois profils, sans résolution de références.

use std::collections::{BTreeMap, BTreeSet};
use std::mem::discriminant;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::profile::{MAX_GUARD_DEPTH, MAX_GUARD_TERMS, MAX_NODE_DEPTH, MAX_NODES, Profile};
use crate::values::{Counter, Identifier, ProjectionPath, Root, Scalar, VersionRef};

use super::json::{self, Entries, Json};
use super::{
    ActionInput, ActionNode, Binding, Budget, ChoiceCase, ChoiceNode, DecodeError, Definition,
    FailNode, ForEachNode, Guard, GuardOp, Join, ModelPolicy, Node, NodeKind, NodeKindName,
    ParallelNode, RepeatNode, SequenceNode, TaskNode,
};

/// Décode les octets d'une définition selon son profil déclaré (REQ-COMP-002).
///
/// Vérifie la forme, les limites structurelles et la politique modèle déclarée.
/// La résolution des bindings, scopes, références et opérations appartient à
/// la compilation sémantique.
///
/// # Errors
/// Retourne [`DecodeError`] pour une syntaxe invalide, une clé dupliquée,
/// une borne dépassée ou une structure étrangère au profil annoncé.
pub fn decode(bytes: &[u8]) -> Result<Definition, DecodeError> {
    let mut fields = Fields::new(json::read(bytes)?, String::new())?;
    let profile: Profile = fields.tag("schema_version")?;
    let model_policy = if profile.supports_actions() {
        Some(fields.tag("model_policy")?)
    } else {
        None
    };
    let mut decoder = Decoder {
        profile,
        model_policy,
        nodes: 0,
        source: bytes,
    };
    let mut completion = fields.object("completion")?;
    let definition = Definition {
        profile,
        workflow_id: fields.field("workflow_id")?,
        version: fields.field("version")?,
        name: fields.field("name")?,
        description: fields.field("description")?,
        model_policy,
        bindings: decode_bindings(fields.object("bindings")?, profile)?,
        budget: decode_budget(fields.object("budget")?, profile, model_policy)?,
        body: decoder.node(fields.take("body")?, fields.at("body"), 1)?,
        success_when: decoder.guard_field(&mut completion, "success_when")?,
    };
    completion.finish()?;
    fields.finish()?;
    Ok(definition)
}

fn decode_bindings(
    fields: Fields<'_>,
    profile: Profile,
) -> Result<BTreeMap<Identifier, Binding>, DecodeError> {
    let min = usize::from(!profile.supports_actions());
    let (bindings, pointer) = fields.bounded_entries(min, 64)?;
    bindings
        .into_iter()
        .map(|(name, value)| {
            let location = property_pointer(&pointer, &name);
            let slot = Identifier::try_from(name)
                .map_err(|_| invalid(location.clone(), "identifiant de slot invalide"))?;
            let mut binding = Fields::new(value, location)?;
            let value = match binding.tag("mode")? {
                BindingMode::Fixed => Binding::Fixed {
                    role: binding.reference("role")?,
                },
                BindingMode::Late => decode_late_binding(&mut binding)?,
            };
            binding.finish()?;
            Ok((slot, value))
        })
        .collect()
}

fn decode_late_binding(fields: &mut Fields<'_>) -> Result<Binding, DecodeError> {
    let capability_ceiling: Vec<Identifier> = fields.array("capability_ceiling", 1, 64)?;
    if capability_ceiling.iter().collect::<BTreeSet<_>>().len() != capability_ceiling.len() {
        return Err(fields.error_at("capability_ceiling", "capacité déclarée plusieurs fois"));
    }
    Ok(Binding::Late {
        level: fields.tag("level")?,
        capability_ceiling,
        contract_profile: fields.reference("contract_profile")?,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum BindingMode {
    Fixed,
    Late,
}

fn decode_budget(
    mut fields: Fields<'_>,
    profile: Profile,
    model_policy: Option<ModelPolicy>,
) -> Result<Budget, DecodeError> {
    let budget = Budget {
        duration_seconds: fields.field("max_duration_seconds")?,
        step_activations: fields.field("max_step_activations")?,
        llm_calls: fields.field("max_llm_calls")?,
        output_tokens: fields.field("max_output_tokens")?,
        cost_microusd: fields.field("max_cost_microusd")?,
        agent_executions: fields.field("max_agent_executions")?,
        concurrent_action_executions: if profile.supports_actions() {
            Some(fields.field("max_concurrent_action_executions")?)
        } else {
            None
        },
    };
    for (field, limit) in [
        ("max_llm_calls", budget.llm_calls.get()),
        ("max_output_tokens", budget.output_tokens.get()),
        ("max_cost_microusd", budget.cost_microusd.get()),
        ("max_agent_executions", budget.agent_executions.get()),
    ] {
        if !profile.supports_actions() && limit == 0 {
            return Err(fields.error_at(field, "plafond strictement positif en v1"));
        }
        if model_policy == Some(ModelPolicy::Forbidden) && limit != 0 {
            return Err(fields.error_at(field, "plafond nul requis sous model_policy=forbidden"));
        }
    }
    fields.finish()?;
    Ok(budget)
}

struct Decoder<'a> {
    profile: Profile,
    model_policy: Option<ModelPolicy>,
    nodes: usize,
    source: &'a [u8],
}

impl Decoder<'_> {
    fn node(
        &mut self,
        value: Json<'_>,
        pointer: String,
        depth: usize,
    ) -> Result<Node, DecodeError> {
        if depth > MAX_NODE_DEPTH {
            return Err(invalid(pointer, "profondeur des nœuds excessive"));
        }
        if self.nodes >= MAX_NODES {
            return Err(invalid(pointer, "nombre total de nœuds excessif"));
        }
        self.nodes += 1;
        let mut fields = Fields::new(value, pointer)?;
        let id = fields.field("id")?;
        let kind = match fields.tag("kind")? {
            NodeKindName::Task if self.model_policy == Some(ModelPolicy::Forbidden) => {
                return Err(
                    fields.error_at("kind", "nœud task interdit sous model_policy=forbidden")
                );
            }
            NodeKindName::Task => NodeKind::Task(decode_task(&mut fields, self.source)?),
            NodeKindName::Sequence => NodeKind::Sequence(SequenceNode {
                steps: self.children(&mut fields, "steps", 1, MAX_NODES, depth)?,
            }),
            NodeKindName::Parallel => NodeKind::Parallel(self.parallel(&mut fields, depth)?),
            NodeKindName::Choice => NodeKind::Choice(self.choice(&mut fields, depth)?),
            NodeKindName::Repeat => NodeKind::Repeat(RepeatNode {
                body: Box::new(self.child(&mut fields, "body", depth)?),
                until: self.guard_field(&mut fields, "until")?,
                max_iterations: fields.field("max_iterations")?,
            }),
            NodeKindName::Fail => NodeKind::Fail(decode_fail(&mut fields)?),
            NodeKindName::Action if self.profile.supports_actions() => {
                NodeKind::Action(self.action(&mut fields)?)
            }
            NodeKindName::ForEach if self.profile.supports_iteration() => {
                NodeKind::ForEach(self.for_each(&mut fields, depth)?)
            }
            NodeKindName::Action | NodeKindName::ForEach => {
                return Err(fields.error_at("kind", "variante de nœud étrangère au profil"));
            }
        };
        fields.finish()?;
        Ok(Node { id, kind })
    }

    fn child(
        &mut self,
        fields: &mut Fields<'_>,
        field: &str,
        depth: usize,
    ) -> Result<Node, DecodeError> {
        self.node(fields.take(field)?, fields.at(field), depth + 1)
    }

    fn children(
        &mut self,
        fields: &mut Fields<'_>,
        field: &str,
        min: usize,
        max: usize,
        depth: usize,
    ) -> Result<Vec<Node>, DecodeError> {
        let pointer = fields.at(field);
        fields
            .list(field, min, max)?
            .into_iter()
            .enumerate()
            .map(|(index, value)| self.node(value, index_pointer(&pointer, index), depth + 1))
            .collect()
    }

    fn parallel(
        &mut self,
        fields: &mut Fields<'_>,
        depth: usize,
    ) -> Result<ParallelNode, DecodeError> {
        let join = fields.tag("join")?;
        let required_successes: Option<Counter<1, 50>> = if join == Join::Quorum {
            Some(fields.field("required_successes")?)
        } else {
            None
        };
        let branches = self.children(fields, "branches", 2, 50, depth)?;
        if let Some(threshold) = required_successes
            && usize::try_from(threshold.get()).is_ok_and(|count| count > branches.len())
        {
            return Err(fields.error_at(
                "required_successes",
                "quorum supérieur au nombre de branches",
            ));
        }
        Ok(ParallelNode {
            branches,
            join,
            required_successes,
        })
    }

    fn choice(&mut self, fields: &mut Fields<'_>, depth: usize) -> Result<ChoiceNode, DecodeError> {
        let pointer = fields.at("cases");
        let cases = fields
            .list("cases", 1, 64)?
            .into_iter()
            .enumerate()
            .map(|(index, value)| {
                let mut fields = Fields::new(value, index_pointer(&pointer, index))?;
                let when = self.guard_field(&mut fields, "when")?;
                let then = self.child(&mut fields, "then", depth)?;
                fields.finish()?;
                Ok(ChoiceCase { when, then })
            })
            .collect::<Result<Vec<_>, DecodeError>>()?;
        let otherwise = Box::new(self.child(fields, "otherwise", depth)?);
        Ok(ChoiceNode { cases, otherwise })
    }

    fn action(&self, fields: &mut Fields<'_>) -> Result<ActionNode, DecodeError> {
        let (inputs, pointer) = fields.object("inputs")?.bounded_entries(0, 128)?;
        let inputs = inputs
            .into_iter()
            .map(|(name, value)| {
                let input =
                    self.action_input(Fields::new(value, property_pointer(&pointer, &name))?)?;
                Ok((name, input))
            })
            .collect::<Result<BTreeMap<_, _>, DecodeError>>()?;
        Ok(ActionNode {
            operation: fields.reference("operation")?,
            contract_profile: fields.reference("contract_profile")?,
            scope_key: fields.field("scope_key")?,
            inputs,
            timeout_seconds: fields.field("timeout_seconds")?,
            max_attempts: fields.field("max_attempts")?,
            retry_policy: fields.tag("retry_policy")?,
        })
    }

    fn action_input(&self, mut fields: Fields<'_>) -> Result<ActionInput, DecodeError> {
        let input = match fields.tag("source")? {
            InputSource::Literal => {
                ActionInput::Literal(fields.take("value")?.literal(self.source)?)
            }
            InputSource::Path => ActionInput::Path {
                path: self.projection_path(&mut fields)?,
            },
        };
        fields.finish()?;
        Ok(input)
    }

    fn for_each(
        &mut self,
        fields: &mut Fields<'_>,
        depth: usize,
    ) -> Result<ForEachNode, DecodeError> {
        let mut items = fields.object("items")?;
        if items.tag::<InputSource>("source")? != InputSource::Path {
            return Err(items.error_at("source", "source path requise pour for_each"));
        }
        let items_path = self.projection_path(&mut items)?;
        if !matches!(items_path.root(), Root::Input | Root::Items) {
            return Err(items.error_at("path", "racine input ou items requise pour for_each"));
        }
        items.finish()?;
        let body = Box::new(self.child(fields, "body", depth)?);
        let after_batch = fields
            .entries
            .remove("after_batch")
            .map(|value| {
                self.node(value, fields.at("after_batch"), depth + 1)
                    .map(Box::new)
            })
            .transpose()?;
        Ok(ForEachNode {
            items_path,
            max_items: fields.field("max_items")?,
            batch_size: fields.field("batch_size")?,
            body,
            after_batch,
        })
    }

    fn projection_path(&self, fields: &mut Fields<'_>) -> Result<ProjectionPath, DecodeError> {
        let path: ProjectionPath = fields.field("path")?;
        if path.root() == Root::Items && !self.profile.supports_iteration() {
            return Err(fields.error_at("path", "racine items réservée au profil v1.2"));
        }
        Ok(path)
    }

    fn guard_field(&self, fields: &mut Fields<'_>, field: &str) -> Result<Guard, DecodeError> {
        self.guard(fields.take(field)?, fields.at(field), 1)
    }

    fn guard(&self, value: Json<'_>, pointer: String, depth: usize) -> Result<Guard, DecodeError> {
        if depth > MAX_GUARD_DEPTH {
            return Err(invalid(pointer, "profondeur de garde excessive"));
        }
        let mut fields = Fields::new(value, pointer)?;
        let op = fields.tag("op")?;
        let guard = match op {
            GuardOp::Eq => Guard::Eq {
                path: self.projection_path(&mut fields)?,
                value: fields.field("value")?,
            },
            GuardOp::Ne => Guard::Ne {
                path: self.projection_path(&mut fields)?,
                value: fields.field("value")?,
            },
            GuardOp::Lt => Guard::Lt {
                path: self.projection_path(&mut fields)?,
                value: fields.field("value")?,
            },
            GuardOp::Lte => Guard::Lte {
                path: self.projection_path(&mut fields)?,
                value: fields.field("value")?,
            },
            GuardOp::Gt => Guard::Gt {
                path: self.projection_path(&mut fields)?,
                value: fields.field("value")?,
            },
            GuardOp::Gte => Guard::Gte {
                path: self.projection_path(&mut fields)?,
                value: fields.field("value")?,
            },
            GuardOp::In => Guard::In {
                path: self.projection_path(&mut fields)?,
                values: guard_values(&mut fields)?,
            },
            GuardOp::Exists => Guard::Exists {
                path: self.projection_path(&mut fields)?,
            },
            GuardOp::All | GuardOp::Any => {
                let pointer = fields.at("terms");
                let terms = fields
                    .list("terms", 1, MAX_GUARD_TERMS)?
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| {
                        self.guard(value, index_pointer(&pointer, index), depth + 1)
                    })
                    .collect::<Result<_, _>>()?;
                if op == GuardOp::All {
                    Guard::All { terms }
                } else {
                    Guard::Any { terms }
                }
            }
            GuardOp::Not => Guard::Not {
                term: Box::new(self.guard(fields.take("term")?, fields.at("term"), depth + 1)?),
            },
        };
        fields.finish()?;
        Ok(guard)
    }
}

#[derive(Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum InputSource {
    Literal,
    Path,
}

fn decode_task(fields: &mut Fields<'_>, source: &[u8]) -> Result<TaskNode, DecodeError> {
    let (inputs, _) = fields.object("inputs")?.bounded_entries(0, 128)?;
    let inputs = inputs
        .into_iter()
        .map(|(key, value)| value.literal(source).map(|value| (key, value)))
        .collect::<Result<_, _>>()?;
    Ok(TaskNode {
        binding: fields.field("binding")?,
        task_type: fields.tag("task_type")?,
        scope_key: fields.field("scope_key")?,
        inputs,
        timeout_seconds: fields.field("timeout_seconds")?,
        max_attempts: fields.field("max_attempts")?,
    })
}

fn decode_fail(fields: &mut Fields<'_>) -> Result<FailNode, DecodeError> {
    let code: String = fields.field("code")?;
    let mut bytes = code.bytes();
    if !(2..=96).contains(&code.len())
        || !bytes.next().is_some_and(|byte| byte.is_ascii_uppercase())
        || !bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(fields.error_at("code", "code d'échec invalide"));
    }
    Ok(FailNode {
        code,
        message: fields.field("message")?,
    })
}

fn guard_values(fields: &mut Fields<'_>) -> Result<Vec<Scalar>, DecodeError> {
    let values: Vec<Scalar> = fields.array("values", 1, MAX_GUARD_TERMS)?;
    if let Some(first) = values.first()
        && values
            .iter()
            .any(|value| discriminant(value) != discriminant(first))
    {
        return Err(fields.error_at("values", "liste de scalaires hétérogène"));
    }
    Ok(values)
}

struct Fields<'a> {
    entries: Entries<'a>,
    pointer: String,
}

impl<'a> Fields<'a> {
    fn new(value: Json<'a>, pointer: String) -> Result<Self, DecodeError> {
        match value {
            Json::Object(entries) => Ok(Self { entries, pointer }),
            _ => Err(invalid(pointer, "objet requis")),
        }
    }

    fn at(&self, field: &str) -> String {
        property_pointer(&self.pointer, field)
    }

    fn error_at(&self, field: &str, reason: &'static str) -> DecodeError {
        invalid(self.at(field), reason)
    }

    fn take(&mut self, name: &str) -> Result<Json<'a>, DecodeError> {
        self.entries
            .remove(name)
            .ok_or_else(|| self.error_at(name, "champ requis absent"))
    }

    fn field<T: DeserializeOwned>(&mut self, name: &str) -> Result<T, DecodeError> {
        decode_scalar(self.take(name)?)
            .ok_or_else(|| self.error_at(name, "type ou valeur hors profil"))
    }

    fn tag<T: DeserializeOwned>(&mut self, name: &str) -> Result<T, DecodeError> {
        let Json::String(value) = self.take(name)? else {
            return Err(self.error_at(name, "type ou valeur hors profil"));
        };
        serde_json::from_value(Value::String(value))
            .map_err(|_| self.error_at(name, "type ou valeur hors profil"))
    }

    fn reference(&mut self, name: &str) -> Result<VersionRef, DecodeError> {
        let Json::Object(entries) = self.take(name)? else {
            return Err(self.error_at(name, "type ou valeur hors profil"));
        };
        let mut reference = Self {
            entries,
            pointer: self.at(name),
        };
        let id = reference.field("id")?;
        let version = reference.field("version")?;
        reference.finish()?;
        Ok(VersionRef::new(id, version))
    }

    fn object(&mut self, name: &str) -> Result<Self, DecodeError> {
        Self::new(self.take(name)?, self.at(name))
    }

    fn list(&mut self, name: &str, min: usize, max: usize) -> Result<Vec<Json<'a>>, DecodeError> {
        match self.take(name)? {
            Json::Array(elements) if (min..=max).contains(&elements.len()) => Ok(elements),
            Json::Array(_) => Err(self.error_at(name, "nombre d'éléments hors plage")),
            _ => Err(self.error_at(name, "tableau requis")),
        }
    }

    fn array<T: DeserializeOwned>(
        &mut self,
        name: &str,
        min: usize,
        max: usize,
    ) -> Result<Vec<T>, DecodeError> {
        let pointer = self.at(name);
        self.list(name, min, max)?
            .into_iter()
            .enumerate()
            .map(|(index, value)| {
                decode_scalar(value).ok_or_else(|| {
                    invalid(index_pointer(&pointer, index), "type ou valeur hors profil")
                })
            })
            .collect()
    }

    fn bounded_entries(self, min: usize, max: usize) -> Result<(Entries<'a>, String), DecodeError> {
        if !(min..=max).contains(&self.entries.len()) {
            return Err(invalid(self.pointer, "nombre de propriétés hors plage"));
        }
        Ok((self.entries, self.pointer))
    }

    fn finish(self) -> Result<(), DecodeError> {
        if let Some(name) = self.entries.keys().next() {
            return Err(self.error_at(name, "champ inconnu pour cette forme"));
        }
        Ok(())
    }
}

fn decode_scalar<T: DeserializeOwned>(value: Json<'_>) -> Option<T> {
    serde_json::from_value(value.scalar()?).ok()
}

fn property_pointer(parent: &str, field: &str) -> String {
    let token = field.replace('~', "~0").replace('/', "~1");
    format!("{parent}/{token}")
}

fn index_pointer(parent: &str, index: usize) -> String {
    format!("{parent}/{index}")
}

fn invalid(pointer: String, reason: &'static str) -> DecodeError {
    DecodeError::InvalidStructure { pointer, reason }
}
