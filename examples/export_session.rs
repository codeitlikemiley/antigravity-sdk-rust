//! Exports a chat session to a text file so it can be handed to an AI
//! agent for debugging, archived, or reviewed by a human.
//!
//! Run with:
//!   cargo run --example `export_session`
//!
//! The example produces three files in `./exported_sessions/`:
//!   * `session.txt`  — plain-text format (default)
//!   * `session.md`   — markdown format
//!   * `session.json` — structured JSON dump
//!
//! Requires `GEMINI_API_KEY` and (optionally) `ANTIGRAVITY_HARNESS_PATH`
//! to be set. If the harness is not available, the example prints a
//! notice and exits cleanly.

use antigravity_sdk_rust::agent::Agent;
use antigravity_sdk_rust::export::{ExportFormat, ExportOptions};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    dotenvy::dotenv().ok();

    let harness_path = std::env::var("ANTIGRAVITY_HARNESS_PATH").ok();
    let api_key = std::env::var("GEMINI_API_KEY").ok();

    let out_dir = PathBuf::from("./exported_sessions");
    std::fs::create_dir_all(&out_dir)?;

    let mut builder = Agent::builder();
    if let Some(path) = harness_path {
        builder = builder.binary_path(path);
    }
    if let Some(key) = api_key {
        builder = builder.api_key(key);
    }
    let agent = builder
        .default_model("gemini-3.5-flash")
        .allow_all()
        .build();

    let started = match agent.start().await {
        Ok(a) => a,
        Err(e) => {
            eprintln!(
                "Skipping live chat: failed to start agent ({e}). \
                 Set GEMINI_API_KEY and ANTIGRAVITY_HARNESS_PATH to run for real."
            );
            return Ok(());
        }
    };

    let prompt1 = "List the files in the current directory.";
    println!("  User: {prompt1}");
    let _ = started.chat(prompt1).await?;

    let prompt2 = "Now show me the README.";
    println!("  User: {prompt2}");
    let _ = started.chat(prompt2).await?;

    write_exports(&started, &out_dir).await?;
    started.stop().await?;

    println!("\nDone. Inspect files in {}", out_dir.display());
    Ok(())
}

async fn write_exports(
    agent: &antigravity_sdk_rust::agent::Agent<antigravity_sdk_rust::agent::Started>,
    out_dir: &std::path::Path,
) -> Result<(), anyhow::Error> {
    let txt_path = out_dir.join("session.txt");
    let md_path = out_dir.join("session.md");
    let json_path = out_dir.join("session.json");

    agent.export_to_file(&txt_path).await?;
    println!("  Wrote plain-text: {}", txt_path.display());

    let md_opts = ExportOptions {
        format: ExportFormat::Markdown,
        ..ExportOptions::default()
    };
    agent.export_to_file_with_options(&md_path, md_opts).await?;
    println!("  Wrote markdown:    {}", md_path.display());

    let json_opts = ExportOptions {
        format: ExportFormat::Json,
        pretty_json: true,
        ..ExportOptions::default()
    };
    agent
        .export_to_file_with_options(&json_path, json_opts)
        .await?;
    println!("  Wrote JSON:        {}", json_path.display());

    Ok(())
}
