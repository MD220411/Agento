mod config;
mod model;
mod tools;
mod update;
mod worker;

use clap::{Parser, Subcommand};
use config::{Endpoint, Result, ToolMode};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Let one agent work on a task
    Task(TaskArgs),
    /// Update to the latest release on GitHub
    Update {
        /// Only report whether a newer version exists
        #[arg(long)]
        check: bool,
    },
}

#[derive(clap::Args)]
struct TaskArgs {
    /// What the agent should do
    task: String,
    /// Project directory
    #[arg(long, default_value = ".")]
    dir: PathBuf,
    /// Config file [default: agento.toml in the project directory]
    #[arg(long)]
    config: Option<PathBuf>,
    /// Model server, e.g. http://localhost:8080/v1 (replaces configured endpoints)
    #[arg(long)]
    url: Option<String>,
    /// Model name [default: the first one the server reports]
    #[arg(long)]
    model: Option<String>,
    /// Context window per slot in tokens [default: as reported by the server]
    #[arg(long)]
    context: Option<usize>,
    /// How tool calls are exchanged with the model
    #[arg(long, value_enum)]
    tools: Option<ToolMode>,
    /// Model turns per task (replaces `limits.steps` from the config)
    #[arg(long)]
    steps: Option<usize>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Cmd::Task(args) => task(args).await,
        Cmd::Update { check } => update::run(check).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn task(args: TaskArgs) -> Result<()> {
    if !args.dir.is_dir() {
        return Err(format!("{} is not a directory", args.dir.display()).into());
    }
    let root = std::path::absolute(&args.dir)?;
    let path = args.config.unwrap_or_else(|| root.join("agento.toml"));
    let mut config = config::load(&path)?;
    if let Some(steps) = args.steps {
        config.limits.steps = steps;
    }

    let mut endpoint = match args.url {
        Some(url) => Endpoint::new(url),
        None => config
            .endpoints
            .into_iter()
            .next()
            .ok_or("no model server: pass --url or add an [[endpoint]] to agento.toml")?,
    };
    if let Some(model) = args.model {
        endpoint.model = model;
    }
    if let Some(context) = args.context {
        endpoint.context = context;
    }
    if let Some(mode) = args.tools {
        endpoint.tools = mode;
    }

    let model = model::Model::connect(endpoint).await?;
    eprintln!("model: {}, context {}", model.name(), model.context());
    let tools = Arc::new(tools::Tools::new(root, &config.limits));
    let (result, stats) = worker::run(&model, tools, &args.task, &config.limits).await;
    eprintln!(
        "{} steps, model {:.1}s, tools {:.1}s, {} prompt + {} completion tokens",
        stats.steps,
        stats.model.as_secs_f32(),
        stats.tools.as_secs_f32(),
        stats.prompt_tokens,
        stats.completion_tokens
    );
    println!("{}", result?);
    Ok(())
}
