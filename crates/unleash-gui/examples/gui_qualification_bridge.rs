// SPDX-License-Identifier: Apache-2.0
//! Qualification-only STDIO adapter for the public Tauri command implementation.
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::ipc::{Channel, InvokeResponseBody};
use unleash_client::ClientConfig;
use unleash_gui::commands::gui_render_markdown_ast;
use unleash_gui::{
    GuiAppState, GuiErrorPayload, GuiStreamNotification, exposed_gui_operations, tauri_command_name,
};
use unleash_protocol::{ClientKind, OperationKind, OperationName};

#[derive(Deserialize)]
struct Request {
    id: u64,
    command: String,
    input: Value,
    channel: Option<u32>,
}

fn emit(value: &Value) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)?;
    out.flush()
}

async fn process(
    state: &GuiAppState,
    operations: &BTreeMap<String, OperationName>,
    request: Request,
) -> Result<Value, Value> {
    fn invalid(error: impl std::fmt::Display) -> Value {
        json!({"code":"INVALID_ARGUMENT","message":error.to_string()})
    }
    fn gui_error(error: &unleash_gui::GuiError) -> Value {
        json!(GuiErrorPayload::from(error))
    }
    let input = request.input;
    if request.command == "gui_list_exposed_operations" {
        return Ok(json!(exposed_gui_operations()));
    }
    if request.command == "gui_render_markdown_ast" {
        let typed = serde_json::from_value(input).map_err(invalid)?;
        return serde_json::to_value(
            gui_render_markdown_ast(typed).map_err(|error| gui_error(&error))?,
        )
        .map_err(invalid);
    }
    if matches!(
        request.command.as_str(),
        "gui_subscribe_events" | "op_subscribe_events"
    ) {
        let channel_id = request
            .channel
            .ok_or_else(|| invalid("missing channel ID"))?;
        let typed = serde_json::from_value(input).map_err(invalid)?;
        let index = AtomicU64::new(0);
        let channel = Channel::<GuiStreamNotification>::new(move |body| {
            let InvokeResponseBody::Json(body) = body else {
                return Ok(());
            };
            let message: Value = serde_json::from_str(&body)
                .map_err(|error| tauri::Error::Io(std::io::Error::other(error)))?;
            emit(&json!({
                "channel": channel_id,
                "envelope": {"message": message, "index": index.fetch_add(1, Ordering::Relaxed)}
            }))
            .map_err(tauri::Error::Io)
        });
        return serde_json::to_value(
            state
                .subscribe_events(typed, channel)
                .await
                .map_err(|error| gui_error(&error))?,
        )
        .map_err(invalid);
    }
    let op = *operations
        .get(&request.command)
        .ok_or_else(|| invalid("unknown command"))?;
    let result = match op.kind() {
        OperationKind::Query => {
            let typed = serde_json::from_value(input).map_err(invalid)?;
            serde_json::to_value(
                state
                    .execute_query(op, typed)
                    .await
                    .map_err(|error| gui_error(&error))?,
            )
        }
        OperationKind::Command => {
            let typed = serde_json::from_value(input).map_err(invalid)?;
            serde_json::to_value(
                state
                    .submit_command(op, typed)
                    .await
                    .map_err(|error| gui_error(&error))?,
            )
        }
        _ => return Err(invalid("unexpected opcode")),
    };
    result.map_err(invalid)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let socket = PathBuf::from(std::env::args_os().nth(1).ok_or("missing socket")?);
    let config = ClientConfig::new(socket, ClientKind::Gui, env!("CARGO_PKG_VERSION"));
    let state = GuiAppState::new(Some(config));
    let operations = exposed_gui_operations()
        .into_iter()
        .map(|operation| (tauri_command_name(operation), operation))
        .collect();
    for line in std::io::stdin().lock().lines() {
        let request: Request = serde_json::from_str(&line?)?;
        let id = request.id;
        let output = match process(&state, &operations, request).await {
            Ok(value) => json!({"id":id,"ok":true,"value":value}),
            Err(value) => json!({"id":id,"ok":false,"error":value}),
        };
        emit(&output)?;
    }
    Ok(())
}
