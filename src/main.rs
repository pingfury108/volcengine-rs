use clap::{Parser, Subcommand};
use std::{env, error::Error, process::ExitCode};

mod cli;

/// A CLI tool for interacting with Volcengine APIs
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Commands for the Visual (CV) service
    Visual(cli::visual::VisualCommand),
    /// Speech synthesis and voice cloning (Speech API key authentication)
    Speech(cli::speech::SpeechCommand),
}

#[tokio::main]
async fn main() -> ExitCode {
    env_logger::init();
    let cli = Cli::parse();
    dotenv::dotenv().ok();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), Box<dyn Error>> {
    match cli.command {
        Commands::Visual(cmd) => {
            let access_key = env_var("VOLC_ACCESS_KEY")?;
            let secret_key = env_var("VOLC_SECRET_KEY")?;
            cli::visual::handle(cmd, &access_key, &secret_key).await
        }
        Commands::Speech(cmd) => {
            let api_key = cli::speech::api_key()?;
            cli::speech::handle(cmd, &api_key).await
        }
    }
}

fn env_var(key: &str) -> Result<String, Box<dyn Error>> {
    let value = env::var(key).map_err(|_| format!("set {key} in the environment or .env"))?;
    if value.trim().is_empty() {
        return Err(format!("{key} must not be empty").into());
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clap_command_structure_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn help_and_version_are_parsed_without_credentials() {
        assert_eq!(
            Cli::try_parse_from(["volc", "--help"]).unwrap_err().kind(),
            clap::error::ErrorKind::DisplayHelp
        );
        assert_eq!(
            Cli::try_parse_from(["volc", "--version"])
                .unwrap_err()
                .kind(),
            clap::error::ErrorKind::DisplayVersion
        );
        assert_eq!(
            Cli::try_parse_from(["volc", "speech", "tts", "--help"])
                .unwrap_err()
                .kind(),
            clap::error::ErrorKind::DisplayHelp
        );
    }
}
