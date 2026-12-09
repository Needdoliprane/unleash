// SPDX-License-Identifier: Apache-2.0
//! Provider wire data is projected into the closed canonical inventory.
//! Additional native metadata is discarded, never qualified or retained.

use serde::Deserialize;

use super::{InventoryError, OllamaInventory, OllamaListedModel, OllamaModelDetails};

// REQ-MODEL-013: `/api/tags` is an extensible provider response, not an
// Unleash protocol DTO. Only known fields are decoded and remain type-checked.
#[derive(Deserialize)]
struct TagsResponse {
    models: Vec<ListedModel>,
}

#[derive(Deserialize)]
struct ListedModel {
    name: String,
    model: Option<String>,
    modified_at: Option<String>,
    size: Option<u64>,
    digest: Option<String>,
    details: Option<ModelDetails>,
}

#[derive(Deserialize)]
struct ModelDetails {
    format: Option<String>,
    family: Option<String>,
    families: Option<Vec<String>>,
    parameter_size: Option<String>,
    quantization_level: Option<String>,
}

pub(super) fn parse_response(body: &[u8]) -> Result<OllamaInventory, InventoryError> {
    let response: TagsResponse =
        serde_json::from_slice(body).map_err(|_| InventoryError::InvalidResponse)?;
    Ok(OllamaInventory {
        models: response
            .models
            .into_iter()
            .map(OllamaListedModel::from)
            .collect(),
    })
}

impl From<ListedModel> for OllamaListedModel {
    fn from(model: ListedModel) -> Self {
        Self {
            name: model.name,
            model: model.model,
            modified_at: model.modified_at,
            size: model.size,
            digest: model.digest,
            details: model.details.map(OllamaModelDetails::from),
        }
    }
}

impl From<ModelDetails> for OllamaModelDetails {
    fn from(details: ModelDetails) -> Self {
        Self {
            format: details.format,
            family: details.family,
            families: details.families,
            parameter_size: details.parameter_size,
            quantization_level: details.quantization_level,
        }
    }
}
