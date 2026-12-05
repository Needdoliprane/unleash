// SPDX-License-Identifier: Apache-2.0
//! Prépare le catalogue natif de la recette GUI Agents dans un répertoire neuf.

#[cfg(not(test))]
#[allow(
    dead_code,
    unused_imports,
    reason = "Réutilise le catalogue et les constructeurs éprouvés par le témoin F006"
)]
#[path = "../tests/t_f006_publish_workflow_ipc.rs"]
mod publication_fixture;

#[cfg(not(test))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;

    let mut args = std::env::args_os().skip(1);
    let Some(root) = args.next().map(std::path::PathBuf::from) else {
        return Err("Indiquer la racine absolue de la fixture Agents".into());
    };
    if !root.is_absolute() || args.next().is_some() {
        return Err("Indiquer une seule racine absolue de la fixture Agents".into());
    }
    std::fs::create_dir(&root)?;
    let seed = publication_fixture::prepare_gui_agent_run_link_catalogue(&root.join("data"));
    let receipt = root.join("seed.json");
    std::fs::write(&receipt, serde_json::to_vec_pretty(&seed)?)?;
    writeln!(std::io::stdout().lock(), "{}", receipt.display())?;
    Ok(())
}
