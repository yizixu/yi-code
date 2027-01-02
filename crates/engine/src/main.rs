use clap::Parser;
use std::io::Write;
use yi_engine::{
    acp,
    cli::{self, Arguments, Client, Command, Session, background},
    headless,
};

fn main() -> std::process::ExitCode {
    yi_engine::i18n::init_from_data_dir(&cli::default_data_dir());
    if background::is_mcp_worker() {
        return finish(cli::mcp::run(cli::default_data_dir()));
    }
    if let Some(id) = acp::worker::worker_id() {
        return finish(acp::worker::run(id));
    }
    if let Some((dir, kind)) = acp::mux::mux_args() {
        return finish(acp::mux::run(dir, kind));
    }
    if background::is_host() {
        return serve(cli::default_data_dir(), None);
    }
    let args = Arguments::parse();
    if let Some(caller) = args.caller_session
        && let Err(error) = cli::set_caller_session(caller)
    {
        if args.json {
            println!("{}", cli::error_response(&error));
        } else {
            eprintln!("yi: {error:#}");
        }
        return std::process::ExitCode::FAILURE;
    }
    let client = match args.cloud {
        Some(device) => Client::cloud(device),
        None => {
            let dir = args.data_dir.unwrap_or_else(cli::default_data_dir);
            match args.command {
                Command::Serve(options) => return serve(dir, options.share),
                Command::Mcp { action: None } => return finish(cli::mcp::run(dir)),
                _ => Ok(Client::local(dir)),
            }
        }
    };
    if let Command::Session {
        action:
            action @ (Session::Watch { .. } | Session::WatchGroup { .. } | Session::WatchList { .. }),
    } = args.command
    {
        let mut out = std::io::stdout().lock();
        return match client.and_then(|client| {
            client.watch(action, |snapshot| {
                writeln!(out, "{{\"ok\":true,\"result\":{snapshot}}}")?;
                out.flush()?;
                Ok(())
            })
        }) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                let line = cli::error_response(&error);
                let _ = writeln!(out, "{line}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    match client.and_then(|client| client.call(args.command)) {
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
                println!("{}", cli::error_response(&error));
            } else {
                eprintln!("yi: {error:#}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn serve(dir: std::path::PathBuf, share: Option<String>) -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    yi_engine::command::load_login_path();
    finish(headless::run(dir, share))
}

fn finish(result: anyhow::Result<()>) -> std::process::ExitCode {
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("yi: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
