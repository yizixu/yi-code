use clap::Parser;
use yi_code::cli::{self, Arguments, Command};

fn main() -> std::process::ExitCode {
    let args = Arguments::parse();
    if matches!(args.command, Command::Mcp) {
        return match cli::mcp::run(args.data_dir.unwrap_or_else(cli::default_data_dir)) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("yi mcp: {error:#}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    let result = if matches!(args.command, Command::Whoami) {
        Ok(cli::identity())
    } else {
        cli::call(args.data_dir.as_deref(), args.command)
    };
    match result {
        Ok(result) => {
            if args.json {
                println!("{}", serde_json::json!({"ok": true, "result": result}));
            } else {
                println!("{}", serde_json::to_string_pretty(&result).unwrap());
            }
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            if args.json {
                println!(
                    "{}",
                    serde_json::json!({"ok": false, "error": format!("{error:#}")})
                );
            } else {
                eprintln!("yi: {error:#}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}
